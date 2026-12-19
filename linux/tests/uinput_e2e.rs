//! Types a planned rewrite through a real uinput keyboard and reads the events back from the
//! kernel. The test grabs the device node before typing, so the compositor receives nothing;
//! if the grab fails, the test types nothing and stops.
//!
//! Skips (and passes) where /dev/uinput is not writable, as on CI runners.

#![cfg(target_os = "linux")]

use std::{
    fs::OpenOptions,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use engine::LayoutId;
use evdev::{Device, EventSummary};
use mova_switch_linux::{
    controller::Rewrite,
    injection::{key_events, plan_rewrite, UinputKeyboard},
};

#[test]
fn a_rewrite_reaches_the_kernel_as_planned() {
    if let Err(error) = OpenOptions::new().write(true).open("/dev/uinput") {
        eprintln!("skipped: /dev/uinput is not writable ({error})");
        return;
    }
    let rewrite = Rewrite {
        delete: 7,
        insert: "Привіт, пам'ять ".into(),
        from: LayoutId::Us,
        switch_to: LayoutId::UkrainianPc,
    };
    let plan = plan_rewrite(&rewrite).unwrap();
    let expected = key_events(&plan);

    let mut keyboard =
        UinputKeyboard::named("MovaSwitch E2E Keyboard", Duration::from_micros(200)).unwrap();
    let nodes = keyboard.device_nodes().unwrap();
    let node = nodes
        .iter()
        .find(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("event"))
        })
        .expect("the uinput keyboard has an event node");
    let mut reader = match open_when_ready(node) {
        Some(reader) => reader,
        None => {
            eprintln!("skipped: {} is not readable", node.display());
            return;
        }
    };
    if let Err(error) = reader.grab() {
        eprintln!(
            "skipped: cannot grab {} ({error}); typing nothing",
            node.display()
        );
        return;
    }

    let (tx, rx) = mpsc::channel();
    let count = expected.len();
    let collector = thread::spawn(move || {
        let mut seen = Vec::new();
        while seen.len() < count {
            let Ok(events) = reader.fetch_events() else {
                break;
            };
            for event in events {
                if let EventSummary::Key(_, code, value) = event.destructure() {
                    seen.push((code.code(), value));
                }
            }
        }
        let _ = tx.send(seen);
        reader
    });

    keyboard.inject(&plan).unwrap();
    let seen = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("the kernel delivered the injected keys");
    let _ = collector.join().map(|mut reader| reader.ungrab());

    assert_eq!(seen, expected);
    // 7 backspaces, then `Привіт, пам'ять ` with Shift around П and the comma.
    assert_eq!(plan.len(), 7 + rewrite.insert.chars().count());
    assert_eq!(
        seen.iter().filter(|(_, value)| *value == 1).count(),
        plan.len() + 2
    );
}

fn open_when_ready(node: &std::path::Path) -> Option<Device> {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match Device::open(node) {
            Ok(device) => return Some(device),
            Err(_) if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
            Err(_) => return None,
        }
    }
}
