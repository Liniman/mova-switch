//! Hyprland IPC over its UNIX sockets: keyboards and layouts, layout switches, focus events.
//!
//! The daemon talks to `.socket.sock` directly instead of spawning `hyprctl`, so a switch costs
//! one socket round trip and works under the unit's `RestrictAddressFamilies=AF_UNIX`.

use std::{
    env,
    io::{BufRead, BufReader, Read, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use anyhow::{anyhow, bail, Context, Result};
use engine::LayoutId;
use serde_json::Value;

use crate::{controller::TypingPolicy, keymap};

/// The Hyprland name of the daemon's own uinput keyboard (`MovaSwitch Virtual Keyboard`).
pub const VIRTUAL_KEYBOARD: &str = "movaswitch-virtual-keyboard";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Keyboard {
    pub name: String,
    /// The `kb_layout` codes, such as `["us", "ua"]`.
    pub layouts: Vec<String>,
    pub active_index: Option<usize>,
    pub active_keymap: String,
    pub main: bool,
}

impl Keyboard {
    pub fn index_of(&self, layout: LayoutId) -> Option<usize> {
        self.layouts
            .iter()
            .position(|code| keymap::layout_for_code(code) == Some(layout))
    }

    pub fn supports_both(&self) -> bool {
        self.index_of(LayoutId::Us).is_some() && self.index_of(LayoutId::UkrainianPc).is_some()
    }

    /// The active layout, read from the keymap name and checked against `kb_layout`.
    pub fn active_layout(&self) -> Option<LayoutId> {
        let layout = keymap::layout_for_keymap(&self.active_keymap)?;
        match self.active_index {
            Some(index) if self.index_of(layout) != Some(index) => None,
            _ => Some(layout),
        }
    }
}

pub fn parse_keyboards(json: &str) -> Result<Vec<Keyboard>> {
    let devices: Value = serde_json::from_str(json).context("parse Hyprland input devices")?;
    let keyboards = devices
        .get("keyboards")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("Hyprland listed no keyboards"))?;
    Ok(keyboards
        .iter()
        .map(|keyboard| {
            let text = |key: &str| {
                keyboard
                    .get(key)
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned()
            };
            Keyboard {
                name: text("name"),
                layouts: text("layout")
                    .split(',')
                    .map(|code| code.trim().to_owned())
                    .collect(),
                active_index: keyboard
                    .get("active_layout_index")
                    .and_then(Value::as_u64)
                    .map(|index| index as usize),
                active_keymap: text("active_keymap"),
                main: keyboard
                    .get("main")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            }
        })
        .collect())
}

/// The window class decides how much the daemon does there.
pub fn typing_policy(class: &str) -> TypingPolicy {
    let class = class.to_ascii_lowercase();
    const SECRETS: &[&str] = &[
        "1password",
        "bitwarden",
        "keepass",
        "keyring",
        "org.gnome.passwordsafe",
        "pinentry",
        "polkit",
    ];
    const MANUAL: &[&str] = &[
        "alacritty",
        "kitty",
        "wezterm",
        "ghostty",
        "konsole",
        "gnome-terminal",
        "org.gnome.console",
        "xterm",
        "foot",
        "remmina",
        "virt-manager",
    ];
    if SECRETS.iter().any(|name| class.contains(name)) {
        TypingPolicy::Inert
    } else if MANUAL.iter().any(|name| class.contains(name)) {
        TypingPolicy::Manual
    } else {
        TypingPolicy::Automatic
    }
}

/// An event from `.socket2.sock` that the daemon acts on.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HyprEvent {
    Layout { keyboard: String, keymap: String },
    Focus { class: String },
}

pub fn parse_event(line: &str) -> Option<HyprEvent> {
    let (name, data) = line.split_once(">>")?;
    match name {
        // The keyboard name never contains a comma; the keymap name may.
        "activelayout" => {
            let (keyboard, keymap) = data.split_once(',')?;
            Some(HyprEvent::Layout {
                keyboard: keyboard.to_owned(),
                keymap: keymap.to_owned(),
            })
        }
        "activewindow" => Some(HyprEvent::Focus {
            class: data
                .split_once(',')
                .map_or(data, |(class, _)| class)
                .to_owned(),
        }),
        _ => None,
    }
}

/// Hyprland's name for an input device: lowercase, spaces as dashes.
pub fn device_name(evdev_name: &str) -> String {
    evdev_name.replace([' ', '\n'], "-").to_lowercase()
}

#[derive(Clone, Debug)]
pub struct Hyprland {
    instance: PathBuf,
}

impl Hyprland {
    /// Finds the running instance. A stale `HYPRLAND_INSTANCE_SIGNATURE` (Hyprland restarted
    /// under a running service) falls back to the newest live instance.
    pub fn discover() -> Result<Self> {
        let runtime =
            env::var_os("XDG_RUNTIME_DIR").ok_or_else(|| anyhow!("XDG_RUNTIME_DIR is not set"))?;
        let root = Path::new(&runtime).join("hypr");
        if let Some(signature) = env::var_os("HYPRLAND_INSTANCE_SIGNATURE") {
            let candidate = Self {
                instance: root.join(signature),
            };
            if candidate.request("version").is_ok() {
                return Ok(candidate);
            }
        }
        let mut instances: Vec<_> = std::fs::read_dir(&root)
            .with_context(|| format!("read {}", root.display()))?
            .filter_map(|entry| entry.ok())
            .filter_map(|entry| {
                let modified = entry.metadata().and_then(|meta| meta.modified()).ok()?;
                Some((modified, entry.path()))
            })
            .collect();
        instances.sort();
        instances
            .into_iter()
            .rev()
            .map(|(_, instance)| Self { instance })
            .find(|candidate| candidate.request("version").is_ok())
            .ok_or_else(|| anyhow!("no running Hyprland instance under {}", root.display()))
    }

    pub fn request(&self, command: &str) -> Result<String> {
        let path = self.instance.join(".socket.sock");
        let mut stream =
            UnixStream::connect(&path).with_context(|| format!("connect to {}", path.display()))?;
        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        stream.write_all(command.as_bytes())?;
        let mut reply = String::new();
        stream.read_to_string(&mut reply)?;
        Ok(reply)
    }

    pub fn keyboards(&self) -> Result<Vec<Keyboard>> {
        parse_keyboards(&self.request("j/devices")?)
    }

    pub fn active_window_class(&self) -> Result<String> {
        let window: Value = serde_json::from_str(&self.request("j/activewindow")?)
            .context("parse active Hyprland window")?;
        Ok(window
            .get("class")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned())
    }

    /// Switches every keyboard that has both layouts to `target` and checks that `source`
    /// (the keyboard the user types on) and the daemon's own keyboard now use it.
    ///
    /// `switchxkblayout all N` reports an error for every keyboard whose keymap has fewer
    /// than N + 1 layouts, such as a single-layout virtual keyboard from `wtype` or an input
    /// method, although it switched the others. The reply is therefore only advice: the
    /// device list decides, and named switches retry the keyboards that did not move.
    pub fn switch_to(&self, target: LayoutId, source: &str) -> Result<()> {
        let keyboards = self.keyboards()?;
        let index = keyboards
            .iter()
            .find(|keyboard| keyboard.name == source)
            .or_else(|| keyboards.iter().find(|keyboard| keyboard.supports_both()))
            .and_then(|keyboard| keyboard.index_of(target))
            .ok_or_else(|| anyhow!("no keyboard has both the us and ua layouts"))?;
        let reply = self.request(&format!("switchxkblayout all {index}"))?;
        let mut pending = self.unswitched(target, source)?;
        if pending.is_empty() {
            return Ok(());
        }
        let batch: Vec<_> = pending
            .iter()
            .filter_map(|keyboard| {
                keyboard
                    .index_of(target)
                    .map(|index| format!("switchxkblayout {} {index}", keyboard.name))
            })
            .collect();
        if !batch.is_empty() {
            self.request(&format!("[[BATCH]]{}", batch.join(";")))?;
            pending = self.unswitched(target, source)?;
        }
        let deadline = Instant::now() + Duration::from_millis(50);
        while !pending.is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
            pending = self.unswitched(target, source)?;
        }
        if pending.is_empty() {
            return Ok(());
        }
        let names: Vec<_> = pending
            .iter()
            .map(|keyboard| keyboard.name.as_str())
            .collect();
        bail!(
            "Hyprland did not switch {} to {target:?} (switchxkblayout all replied {:?})",
            names.join(", "),
            reply.trim()
        )
    }

    /// The keyboards that must use `target` before the daemon types: the source keyboard
    /// and the daemon's own. A missing keyboard is not required.
    fn unswitched(&self, target: LayoutId, source: &str) -> Result<Vec<Keyboard>> {
        Ok(self
            .keyboards()?
            .into_iter()
            .filter(|keyboard| keyboard.name == source || keyboard.name == VIRTUAL_KEYBOARD)
            .filter(|keyboard| keyboard.supports_both() && keyboard.active_layout() != Some(target))
            .collect())
    }

    /// Waits until Hyprland lists `name` as a keyboard.
    pub fn wait_for_keyboard(&self, name: &str, timeout: Duration) -> Result<()> {
        let deadline = Instant::now() + timeout;
        loop {
            if self
                .keyboards()?
                .iter()
                .any(|keyboard| keyboard.name == name)
            {
                return Ok(());
            }
            if Instant::now() >= deadline {
                bail!("Hyprland did not register the virtual keyboard {name}");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Reads `.socket2.sock` and calls `on_event` for each layout and focus event.
    pub fn listen(&self, mut on_event: impl FnMut(HyprEvent)) -> Result<()> {
        let path = self.instance.join(".socket2.sock");
        let stream = UnixStream::connect(&path)
            .with_context(|| format!("connect to Hyprland event socket {}", path.display()))?;
        for line in BufReader::new(stream).lines() {
            if let Some(event) = parse_event(&line?) {
                on_event(event);
            }
        }
        bail!("the Hyprland event socket closed")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEVICES: &str = r#"{"mice": [], "keyboards": [
        {"address": "0x1", "name": "metadot---das-keyboard-das-keyboard", "layout": "us,ua",
         "variant": "", "active_keymap": "Ukrainian", "active_layout_index": 1, "main": false},
        {"address": "0x2", "name": "wtype", "layout": "us", "variant": "",
         "active_keymap": "English (US)", "active_layout_index": 0, "main": false},
        {"address": "0x3", "name": "hl-virtual-keyboard-fcitx5", "layout": "us,ua",
         "variant": "", "active_keymap": "English (US)", "active_layout_index": 0, "main": true},
        {"address": "0x4", "name": "pc", "layout": "us,ua(winkeys)", "variant": "",
         "active_keymap": "Ukrainian (Windows)", "active_layout_index": 1, "main": false}
    ]}"#;

    #[test]
    fn reads_layouts_from_the_device_list() {
        let keyboards = parse_keyboards(DEVICES).unwrap();
        assert_eq!(keyboards.len(), 4);
        let das = &keyboards[0];
        assert!(das.supports_both());
        assert_eq!(das.active_layout(), Some(LayoutId::UkrainianPc));
        assert_eq!(das.index_of(LayoutId::Us), Some(0));
        assert!(!keyboards[1].supports_both());
        assert!(keyboards[2].main);
        assert_eq!(keyboards[2].active_layout(), Some(LayoutId::Us));
        // A variant moves punctuation: the daemon does not guess at it.
        assert_eq!(keyboards[3].active_layout(), None);
        assert!(!keyboards[3].supports_both());
    }

    #[test]
    fn parses_layout_and_focus_events() {
        assert_eq!(
            parse_event("activelayout>>metadot---das-keyboard-das-keyboard,English (US)"),
            Some(HyprEvent::Layout {
                keyboard: "metadot---das-keyboard-das-keyboard".into(),
                keymap: "English (US)".into(),
            })
        );
        assert_eq!(
            parse_event("activewindow>>Alacritty,~/projects"),
            Some(HyprEvent::Focus {
                class: "Alacritty".into()
            })
        );
        assert_eq!(parse_event("workspace>>2"), None);
    }

    #[test]
    fn names_and_policies() {
        assert_eq!(
            device_name("Metadot - Das Keyboard Das Keyboard"),
            "metadot---das-keyboard-das-keyboard"
        );
        assert_eq!(device_name("MovaSwitch Virtual Keyboard"), VIRTUAL_KEYBOARD);
        assert_eq!(typing_policy("Alacritty"), TypingPolicy::Manual);
        assert_eq!(typing_policy("1Password"), TypingPolicy::Inert);
        assert_eq!(
            typing_policy("org.telegram.desktop"),
            TypingPolicy::Automatic
        );
    }
}
