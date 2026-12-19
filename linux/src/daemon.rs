//! Wires the controller to Hyprland, evdev and uinput.

use std::{
    collections::HashMap,
    env,
    sync::mpsc::{self, Sender},
    thread,
    time::{Duration, Instant, SystemTime},
};

use anyhow::{bail, Context, Result};
use engine::{Detector, ExceptionSet, LayoutId, Session};

use crate::{
    controller::{Controller, Event, Rewrite, System, TypingPolicy, UndoKey},
    first_word::{FirstWord, Outcome},
    hyprland::{self, HyprEvent, Hyprland, VIRTUAL_KEYBOARD},
    injection::{self, UinputKeyboard},
    input, keymap,
    state::{self, ExceptionStore, FirstWordStats, MissedWordLog},
};

pub enum Message {
    Key {
        code: u16,
        value: i32,
        keyboard: String,
        time: Instant,
    },
    Pointer,
    CapsLock(bool),
    Hypr(HyprEvent),
}

pub fn log(message: &str) {
    eprintln!("mova-switch: {message}");
}

struct Config {
    undo_key: UndoKey,
    key_delay: Duration,
    dry_run: bool,
    /// Count first-word outcomes (`MOVA_STATS=0` turns it off).
    stats: bool,
    /// Also keep missed first words (`MOVA_LOG_WORDS=1`).
    log_words: bool,
}

fn flag(name: &str) -> Option<bool> {
    env::var_os(name).map(|value| value != "0" && !value.is_empty())
}

impl Config {
    fn from_env() -> Result<Self> {
        let undo_name = env::var("MOVA_UNDO_KEY").unwrap_or_default();
        let undo_key = UndoKey::parse(&undo_name).with_context(|| {
            format!(
                "MOVA_UNDO_KEY={undo_name:?} is not rightalt, rightctrl, rightshift, pause or none"
            )
        })?;
        let key_delay = match env::var("MOVA_KEY_DELAY_US") {
            Ok(value) => Duration::from_micros(
                value
                    .parse()
                    .with_context(|| format!("MOVA_KEY_DELAY_US={value:?} is not a number"))?,
            ),
            Err(_) => Duration::from_micros(500),
        };
        Ok(Self {
            undo_key,
            key_delay,
            dry_run: flag("MOVA_DRY_RUN").unwrap_or(false),
            stats: flag("MOVA_STATS").unwrap_or(true),
            log_words: flag("MOVA_LOG_WORDS").unwrap_or(false),
        })
    }
}

struct LinuxSystem {
    hyprland: Hyprland,
    /// Active layout by Hyprland keyboard name. `None`: a layout the engine does not support.
    layouts: HashMap<String, Option<LayoutId>>,
    /// The keyboard to switch when a key came from a device Hyprland names differently.
    fallback: String,
    policy: TypingPolicy,
    keyboard: UinputKeyboard,
    store: ExceptionStore,
    dry_run: bool,
    stats: Option<FirstWordStats>,
    missed_words: Option<MissedWordLog>,
}

impl LinuxSystem {
    fn refresh(&mut self) -> Result<()> {
        for keyboard in self.hyprland.keyboards()? {
            let layout = keyboard
                .supports_both()
                .then(|| keyboard.active_layout())
                .flatten();
            self.layouts.insert(keyboard.name, layout);
        }
        Ok(())
    }

    fn source<'a>(&'a self, keyboard: &'a str) -> &'a str {
        if self.layouts.contains_key(keyboard) {
            keyboard
        } else {
            &self.fallback
        }
    }
}

impl System for LinuxSystem {
    fn layout(&mut self, keyboard: &str) -> Option<LayoutId> {
        if !self.layouts.contains_key(keyboard) {
            if let Err(error) = self.refresh() {
                log(&format!("query Hyprland keyboards: {error:#}"));
            }
        }
        *self.layouts.get(self.source(keyboard))?
    }

    fn policy(&mut self) -> TypingPolicy {
        self.policy
    }

    fn rewrite(&mut self, keyboard: &str, rewrite: &Rewrite) -> Result<(), String> {
        let source = self.source(keyboard).to_owned();
        let plan =
            injection::plan_rewrite(rewrite).map_err(|error| format!("plan rewrite: {error:#}"))?;
        // A layout event can still be in flight. Read the layout the keys were typed in.
        let current = self
            .hyprland
            .keyboards()
            .map_err(|error| format!("query Hyprland keyboards: {error:#}"))?
            .into_iter()
            .find(|candidate| candidate.name == source)
            .and_then(|candidate| candidate.active_layout());
        if current != Some(rewrite.from) {
            return Err(format!(
                "{source} uses {current:?}, not {:?}, so the text is not what the engine saw",
                rewrite.from
            ));
        }
        if self.dry_run {
            log(&format!(
                "dry run: delete {}, switch to {:?}, type {:?}",
                rewrite.delete, rewrite.switch_to, rewrite.insert
            ));
            return Ok(());
        }
        self.hyprland
            .switch_to(rewrite.switch_to, &source)
            .map_err(|error| format!("switch layout for rewrite: {error:#}"))?;
        self.layouts.insert(source, Some(rewrite.switch_to));
        self.keyboard
            .inject(&plan)
            .map_err(|error| format!("{error:#}"))
    }

    fn exceptions_changed(&mut self, exceptions: &ExceptionSet) {
        if let Err(error) = self.store.save(exceptions) {
            log(&format!("save learned exception: {error:#}"));
        }
    }

    fn first_word(&mut self, word: &FirstWord) {
        let Some(stats) = &mut self.stats else {
            return;
        };
        let date = state::local_date(SystemTime::now());
        if let Err(error) = stats.record(&date, word.outcome) {
            log(&format!("save first-word counts: {error:#}"));
        }
        if let Some(missed) = self
            .missed_words
            .as_ref()
            .filter(|_| word.outcome.is_miss())
        {
            if let Err(error) = missed.append(&date, word) {
                log(&format!("save missed word: {error:#}"));
            }
        }
    }
}

fn spawn_event_listener(hyprland: Hyprland, tx: Sender<Message>) {
    let _ = thread::Builder::new()
        .name("hyprland events".into())
        .spawn(move || loop {
            let result = hyprland.listen(|event| {
                let _ = tx.send(Message::Hypr(event));
            });
            if let Err(error) = result {
                log(&format!("{error:#}; reconnecting"));
            }
            thread::sleep(Duration::from_secs(1));
        });
}

pub fn run() -> Result<()> {
    let config = Config::from_env()?;
    let hyprland =
        Hyprland::discover().context("the Linux shell requires a Hyprland Wayland session")?;
    let keyboards = hyprland.keyboards().context("hyprctl devices failed")?;
    let fallback = keyboards
        .iter()
        .filter(|keyboard| keyboard.supports_both())
        .max_by_key(|keyboard| (!keyboard.name.contains("virtual"), keyboard.main))
        .map(|keyboard| keyboard.name.clone())
        .context("no Hyprland keyboard has both the us and ua layouts")?;

    let mut keyboard = UinputKeyboard::named(injection::DEVICE_NAME, config.key_delay)?;
    hyprland.wait_for_keyboard(VIRTUAL_KEYBOARD, Duration::from_secs(3))?;
    let store = ExceptionStore::discover()?;
    let exceptions = store.load()?;
    let policy = hyprland
        .active_window_class()
        .map(|class| hyprland::typing_policy(&class))
        .unwrap_or(TypingPolicy::Automatic);
    if keyboard.device_nodes()?.is_empty() {
        bail!("the virtual keyboard has no evdev event node");
    }

    let mut system = LinuxSystem {
        hyprland: hyprland.clone(),
        layouts: HashMap::new(),
        fallback,
        policy,
        keyboard,
        store,
        dry_run: config.dry_run,
        stats: if config.stats {
            Some(FirstWordStats::discover()?)
        } else {
            None
        },
        missed_words: if config.stats && config.log_words {
            Some(MissedWordLog::discover()?)
        } else {
            None
        },
    };
    system.refresh()?;
    let mut controller = Controller::new(
        Session::with_exceptions(Detector::embedded(), exceptions),
        config.undo_key,
    )
    .with_log(log);

    let (tx, rx) = mpsc::channel();
    let devices = input::spawn_input_monitors(tx.clone());
    if devices.is_empty() {
        bail!("no readable physical keyboard or pointer devices were found (is the user in the input group?)");
    }
    spawn_event_listener(hyprland, tx);
    log(&format!(
        "active; observing {} physical input device(s) without grabbing{}{}",
        devices.len(),
        if config.dry_run { " (dry run)" } else { "" },
        match (config.stats, config.log_words) {
            (false, _) => "; first-word counts off",
            (true, false) => "; counting first words",
            (true, true) => "; counting first words and keeping missed ones",
        }
    ));

    for message in rx {
        match message {
            Message::Key {
                code,
                value,
                keyboard,
                time,
            } => controller.handle(
                Event::Key {
                    code,
                    value,
                    keyboard: &keyboard,
                    time,
                },
                &mut system,
            ),
            Message::Pointer => controller.handle(Event::Pointer, &mut system),
            Message::CapsLock(on) => controller.set_caps_lock(on),
            Message::Hypr(HyprEvent::Layout { keyboard, keymap }) => {
                if system.layouts.get(&keyboard).is_some_and(Option::is_some)
                    || keymap::layout_for_keymap(&keymap).is_none()
                {
                    system
                        .layouts
                        .insert(keyboard, keymap::layout_for_keymap(&keymap));
                } else if let Err(error) = system.refresh() {
                    log(&format!("query Hyprland keyboards: {error:#}"));
                }
            }
            Message::Hypr(HyprEvent::Focus { class }) => {
                system.policy = hyprland::typing_policy(&class);
                controller.handle(Event::Focus, &mut system);
            }
        }
    }
    bail!("input monitors stopped")
}

/// `mova-switch check`: what the daemon would see, without typing anything.
pub fn check() -> Result<bool> {
    let mut healthy = true;
    let hyprland = Hyprland::discover()?;
    println!(
        "Hyprland: {}",
        hyprland
            .request("version")?
            .lines()
            .next()
            .unwrap_or_default()
    );
    for keyboard in hyprland.keyboards()? {
        println!(
            "keyboard {}: layouts {:?}, active {:?}{}{}",
            keyboard.name,
            keyboard.layouts,
            keyboard.active_layout(),
            if keyboard.main { ", main" } else { "" },
            if keyboard.supports_both() {
                ""
            } else {
                ", not switched by MovaSwitch"
            },
        );
    }
    if !hyprland
        .keyboards()?
        .iter()
        .any(|keyboard| keyboard.supports_both())
    {
        println!("problem: no keyboard has both the us and ua layouts");
        healthy = false;
    }
    let devices = input::physical_device_summary();
    if devices.is_empty() {
        println!("problem: no readable physical input devices (is the user in the input group?)");
        healthy = false;
    }
    for device in devices {
        println!("observe {device}");
    }
    match std::fs::OpenOptions::new().write(true).open("/dev/uinput") {
        Ok(_) => println!("/dev/uinput: writable"),
        Err(error) => {
            println!("problem: /dev/uinput: {error}");
            healthy = false;
        }
    }
    let store = ExceptionStore::discover()?;
    println!(
        "never-convert list: {} ({} words)",
        store.path().display(),
        store.load()?.len()
    );
    Ok(healthy)
}

/// `mova-switch stats`: first-word outcomes for the last seven days.
pub fn stats() -> Result<()> {
    let stats = FirstWordStats::discover()?;
    let days = stats.recent(SystemTime::now(), 7);
    let labels = [
        "fixed now",
        "next word",
        "later",
        "not fixed",
        "undone",
        "retyped",
        "undo key",
        "kept",
    ];
    println!(
        "First word of each message, last 7 days ({})",
        stats.path().display()
    );
    print!("{:<10}", "date");
    for label in labels {
        print!("  {label:>9}");
    }
    println!("  {:>7}", "missed");
    let mut total = [0u64; Outcome::ALL.len()];
    let row = |name: &str, counts: &[u64; Outcome::ALL.len()]| {
        print!("{name:<10}");
        for count in counts {
            print!("  {count:>9}");
        }
        println!("  {:>7}", miss_share(counts));
    };
    for (date, counts) in &days {
        for (sum, count) in total.iter_mut().zip(counts) {
            *sum += count;
        }
        row(date, counts);
    }
    row("7 days", &total);
    println!(
        "missed = (not fixed + undone + retyped + undo key) / every first word except kept.\n\
         not fixed: a later word in the same layout converted but the first did not; a mixed\n\
         English-then-Ukrainian message also lands here. kept: nothing hinted at a wrong layout."
    );
    let missed = MissedWordLog::discover()?;
    if missed.path().exists() {
        println!(
            "missed words (MOVA_LOG_WORDS=1): {}",
            missed.path().display()
        );
    }
    Ok(())
}

fn miss_share(counts: &[u64; Outcome::ALL.len()]) -> String {
    let missed: u64 = Outcome::ALL
        .iter()
        .filter(|outcome| outcome.is_miss())
        .map(|outcome| counts[outcome.index()])
        .sum();
    let judged: u64 = counts.iter().sum::<u64>() - counts[Outcome::Kept.index()];
    if judged == 0 {
        "-".into()
    } else {
        format!("{:.0}%", missed as f64 * 100.0 / judged as f64)
    }
}
