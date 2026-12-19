//! Reads physical keyboards and pointers through evdev without grabbing them.

use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    sync::{mpsc::Sender, Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

use evdev::{BusType, Device, EventSummary, KeyCode, LedCode};

use crate::{daemon::Message, hyprland};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    Keyboard,
    Pointer,
}

/// Classifies a device node. Virtual devices (the daemon's own keyboard, ydotool, input
/// methods) are never observed: their keys are not the user's typing.
pub fn classify(path: &Path, device: &Device) -> Option<Kind> {
    if device.input_id().bus_type() == BusType::BUS_VIRTUAL || is_virtual_node(path) {
        return None;
    }
    let keys = device.supported_keys()?;
    if [KeyCode::KEY_A, KeyCode::KEY_Z, KeyCode::KEY_SPACE]
        .iter()
        .all(|key| keys.contains(*key))
    {
        Some(Kind::Keyboard)
    } else if keys.contains(KeyCode::BTN_LEFT) || keys.contains(KeyCode::BTN_TOUCH) {
        Some(Kind::Pointer)
    } else {
        None
    }
}

fn is_virtual_node(path: &Path) -> bool {
    let Some(node) = path.file_name() else {
        return true;
    };
    fs::canonicalize(Path::new("/sys/class/input").join(node).join("device"))
        .map(|sys| sys.starts_with("/sys/devices/virtual"))
        .unwrap_or(true)
}

/// Opens every physical keyboard and pointer not yet watched and starts a reader for each.
/// Returns a summary of the devices started.
fn start_new(watched: &Arc<Mutex<HashSet<PathBuf>>>, tx: &Sender<Message>) -> Vec<String> {
    let mut started = Vec::new();
    for (path, device) in evdev::enumerate() {
        if watched
            .lock()
            .expect("input monitor lock poisoned")
            .contains(&path)
        {
            continue;
        }
        let Some(kind) = classify(&path, &device) else {
            continue;
        };
        let name = hyprland::device_name(device.name().unwrap_or("unnamed"));
        if kind == Kind::Keyboard {
            let caps = device
                .get_led_state()
                .map(|leds| leds.contains(LedCode::LED_CAPSL))
                .unwrap_or(false);
            let _ = tx.send(Message::CapsLock(caps));
        }
        watched
            .lock()
            .expect("input monitor lock poisoned")
            .insert(path.clone());
        started.push(format!("{name} ({kind:?})"));
        let tx = tx.clone();
        let watched = Arc::clone(watched);
        let spawned = thread::Builder::new()
            .name(format!("input {}", path.display()))
            .spawn(move || {
                read(device, kind, &name, &tx);
                watched
                    .lock()
                    .expect("input monitor lock poisoned")
                    .remove(&path);
            });
        if spawned.is_err() {
            started.pop();
        }
    }
    started
}

fn read(mut device: Device, kind: Kind, name: &str, tx: &Sender<Message>) {
    loop {
        let Ok(events) = device.fetch_events() else {
            return;
        };
        for event in events {
            let EventSummary::Key(_, code, value) = event.destructure() else {
                continue;
            };
            let message = match kind {
                Kind::Keyboard if code.code() < 0x100 => Message::Key {
                    code: code.code(),
                    value,
                    keyboard: name.to_owned(),
                    time: Instant::now(),
                },
                Kind::Keyboard => continue,
                Kind::Pointer if value == 1 => Message::Pointer,
                Kind::Pointer => continue,
            };
            if tx.send(message).is_err() {
                return;
            }
        }
    }
}

/// Starts readers for the devices present now and rescans every two seconds for keyboards
/// plugged in later. Returns the devices found at start.
pub fn spawn_input_monitors(tx: Sender<Message>) -> Vec<String> {
    let watched = Arc::new(Mutex::new(HashSet::new()));
    let started = start_new(&watched, &tx);
    let _ = thread::Builder::new()
        .name("input rescan".into())
        .spawn(move || loop {
            thread::sleep(Duration::from_secs(2));
            for device in start_new(&watched, &tx) {
                eprintln!("mova-switch: observing {device}");
            }
        });
    started
}

/// The devices that would be observed, for `mova-switch check`.
pub fn physical_device_summary() -> Vec<String> {
    evdev::enumerate()
        .filter_map(|(path, device)| {
            let kind = classify(&path, &device)?;
            Some(format!(
                "{} {} ({kind:?})",
                path.display(),
                hyprland::device_name(device.name().unwrap_or("unnamed"))
            ))
        })
        .collect()
}
