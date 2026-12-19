//! Types rewrites through a uinput keyboard.

use std::{io, path::PathBuf, thread, time::Duration};

use anyhow::{anyhow, Context, Result};
use evdev::{uinput::VirtualDevice, AttributeSet, EventType, InputEvent, KeyCode};

use crate::{
    controller::Rewrite,
    keymap::{self, KEY_BACKSPACE, KEY_LEFTSHIFT, KEY_SPACE},
};

pub const DEVICE_NAME: &str = "MovaSwitch Virtual Keyboard";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct KeyTap {
    pub code: u16,
    pub shift: bool,
}

/// Backspaces for the deleted text, then the keys that type the new text once the layout
/// has switched.
pub fn plan_rewrite(rewrite: &Rewrite) -> Result<Vec<KeyTap>> {
    let mut taps = vec![
        KeyTap {
            code: KEY_BACKSPACE,
            shift: false,
        };
        rewrite.delete
    ];
    for character in rewrite.insert.chars() {
        let (code, shift) = keymap::key_for(rewrite.switch_to, character).ok_or_else(|| {
            anyhow!(
                "engine emitted a character outside the target layout: {character:?} in {:?}",
                rewrite.switch_to
            )
        })?;
        taps.push(KeyTap { code, shift });
    }
    Ok(taps)
}

/// The key events for `taps`, one key change per report.
pub fn key_events(taps: &[KeyTap]) -> Vec<(u16, i32)> {
    let mut events = Vec::with_capacity(taps.len() * 2);
    for tap in taps {
        if tap.shift {
            events.push((KEY_LEFTSHIFT, 1));
        }
        events.push((tap.code, 1));
        events.push((tap.code, 0));
        if tap.shift {
            events.push((KEY_LEFTSHIFT, 0));
        }
    }
    events
}

pub struct UinputKeyboard {
    device: VirtualDevice,
    delay: Duration,
}

impl UinputKeyboard {
    /// Creates a keyboard with only the keys a rewrite types.
    pub fn named(name: &str, delay: Duration) -> Result<Self> {
        let mut keys = AttributeSet::<KeyCode>::new();
        for code in (1..=127u16).filter(|code| keymap::physical_key(*code).is_some()) {
            keys.insert(KeyCode::new(code));
        }
        for code in [KEY_BACKSPACE, KEY_LEFTSHIFT, KEY_SPACE] {
            keys.insert(KeyCode::new(code));
        }
        let device = VirtualDevice::builder()
            .context("open /dev/uinput")?
            .name(name)
            .with_keys(&keys)
            .context("configure virtual keyboard")?
            .build()
            .context("create virtual keyboard")?;
        Ok(Self { device, delay })
    }

    /// The `/dev/input/event*` nodes of this keyboard.
    pub fn device_nodes(&mut self) -> Result<Vec<PathBuf>> {
        let mut nodes = Vec::new();
        for _ in 0..50 {
            nodes = self
                .device
                .enumerate_dev_nodes_blocking()
                .context("enumerate virtual keyboard nodes")?
                .collect::<io::Result<Vec<_>>>()
                .context("read virtual keyboard node")?;
            if !nodes.is_empty() {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        Ok(nodes)
    }

    pub fn inject(&mut self, taps: &[KeyTap]) -> Result<()> {
        for (code, value) in key_events(taps) {
            self.device
                .emit(&[InputEvent::new(EventType::KEY.0, code, value)])
                .context("inject rewrite")?;
            if !self.delay.is_zero() {
                thread::sleep(self.delay);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use engine::LayoutId;

    use super::*;

    #[test]
    fn plans_backspaces_then_shifted_keys() {
        let taps = plan_rewrite(&Rewrite {
            delete: 3,
            insert: "Ні ".into(),
            from: LayoutId::Us,
            switch_to: LayoutId::UkrainianPc,
        })
        .unwrap();
        let backspace = KeyTap {
            code: KEY_BACKSPACE,
            shift: false,
        };
        assert_eq!(
            taps,
            [
                backspace,
                backspace,
                backspace,
                KeyTap {
                    code: 21,
                    shift: true
                },
                KeyTap {
                    code: 31,
                    shift: false
                },
                KeyTap {
                    code: KEY_SPACE,
                    shift: false
                },
            ]
        );
        assert_eq!(
            key_events(&taps[3..4]),
            [(KEY_LEFTSHIFT, 1), (21, 1), (21, 0), (KEY_LEFTSHIFT, 0)]
        );
    }

    #[test]
    fn refuses_text_the_layout_cannot_type() {
        let error = plan_rewrite(&Rewrite {
            delete: 1,
            insert: "ж".into(),
            from: LayoutId::UkrainianPc,
            switch_to: LayoutId::Us,
        })
        .unwrap_err();
        assert!(error.to_string().contains("outside the target layout"));
    }
}
