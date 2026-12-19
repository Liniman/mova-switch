//! Linux key codes and the xkb `us` and `ua` layouts, in the engine's terms.
//!
//! The engine models the Apple layouts. xkb `ua` matches Ukrainian – PC on every key but two:
//! the key left of `1` (TLDE) types the apostrophe, and the key above Enter (BKSL) types `ґ`.
//! Observed key codes are mapped so that the engine renders what xkb `ua` typed, and
//! characters are typed back on the keys xkb puts them on.

use engine::{KeyStroke, LayoutId, PhysicalKey};

pub const KEY_ESC: u16 = 1;
pub const KEY_BACKSPACE: u16 = 14;
pub const KEY_TAB: u16 = 15;
pub const KEY_ENTER: u16 = 28;
pub const KEY_LEFTCTRL: u16 = 29;
pub const KEY_GRAVE: u16 = 41;
pub const KEY_LEFTSHIFT: u16 = 42;
pub const KEY_BACKSLASH: u16 = 43;
pub const KEY_RIGHTSHIFT: u16 = 54;
pub const KEY_LEFTALT: u16 = 56;
pub const KEY_SPACE: u16 = 57;
pub const KEY_CAPSLOCK: u16 = 58;
pub const KEY_KPENTER: u16 = 96;
pub const KEY_RIGHTCTRL: u16 = 97;
pub const KEY_RIGHTALT: u16 = 100;
pub const KEY_PAUSE: u16 = 119;
pub const KEY_LEFTMETA: u16 = 125;
pub const KEY_RIGHTMETA: u16 = 126;
pub const KEY_A: u16 = 30;

/// Evdev codes of the 47 engine keys, in `PhysicalKey::ALL` order, as the keys sit on an
/// ANSI keyboard.
const POSITIONS: [u16; 47] = [
    KEY_GRAVE,
    2,
    3,
    4,
    5,
    6,
    7,
    8,
    9,
    10,
    11,
    12,
    13, // ` 1..0 - =
    16,
    17,
    18,
    19,
    20,
    21,
    22,
    23,
    24,
    25,
    26,
    27,
    KEY_BACKSLASH, // q..p [ ] \
    30,
    31,
    32,
    33,
    34,
    35,
    36,
    37,
    38,
    39,
    40, // a..l ; '
    44,
    45,
    46,
    47,
    48,
    49,
    50,
    51,
    52,
    53, // z..m , . /
];

/// The engine key for an observed key code. TLDE and BKSL trade places so the engine's
/// Ukrainian rendering matches xkb `ua`: TLDE is the apostrophe (`ʼ`) and BKSL is `ґ`.
pub fn physical_key(code: u16) -> Option<PhysicalKey> {
    let code = match code {
        KEY_GRAVE => KEY_BACKSLASH,
        KEY_BACKSLASH => KEY_GRAVE,
        other => other,
    };
    POSITIONS
        .iter()
        .position(|&candidate| candidate == code)
        .map(|index| PhysicalKey::ALL[index])
}

/// The key code and Shift state that type `character` in `layout`, or `None` when xkb
/// puts the character on no plain or shifted key.
pub fn key_for(layout: LayoutId, character: char) -> Option<(u16, bool)> {
    if layout == LayoutId::UkrainianPc {
        match character {
            '\'' => return Some((KEY_GRAVE, false)),
            'ʼ' | '’' => return Some((KEY_GRAVE, true)),
            'ґ' => return Some((KEY_BACKSLASH, false)),
            'Ґ' => return Some((KEY_BACKSLASH, true)),
            '₴' => return None,
            _ => {}
        }
    }
    if character == ' ' {
        return Some((KEY_SPACE, false));
    }
    let stroke = layout.layout().keystroke_for(character)?;
    let index = PhysicalKey::ALL.iter().position(|key| *key == stroke.key)?;
    let code = POSITIONS[index];
    // The two swapped keys of the Ukrainian layout are handled above.
    if layout == LayoutId::UkrainianPc && matches!(code, KEY_GRAVE | KEY_BACKSLASH) {
        return None;
    }
    Some((code, stroke.shift))
}

/// The engine stroke for a key press. Caps Lock inverts Shift on letter keys only.
pub fn stroke(key: PhysicalKey, shift: bool, caps_lock: bool, layout: LayoutId) -> KeyStroke {
    let plain = layout.layout().render_key(KeyStroke::new(key, false));
    KeyStroke::new(key, shift ^ (caps_lock && plain.is_alphabetic()))
}

/// Whether the key types a letter in either layout. A punctuation glyph on such a key
/// may still be part of a word (`,` is `б`).
pub fn is_word_key(key: PhysicalKey) -> bool {
    [LayoutId::Us, LayoutId::UkrainianPc].iter().any(|layout| {
        let glyph = layout.layout().render_key(KeyStroke::new(key, false));
        glyph.is_alphabetic() || glyph == 'ʼ'
    })
}

/// The layout an xkb layout code from `kb_layout` stands for.
pub fn layout_for_code(code: &str) -> Option<LayoutId> {
    match code.trim() {
        "us" => Some(LayoutId::Us),
        "ua" => Some(LayoutId::UkrainianPc),
        _ => None,
    }
}

/// The layout a keymap description from Hyprland (`English (US)`, `Ukrainian`) stands for.
/// Variants such as `Ukrainian (Windows)` move punctuation and are not supported.
pub fn layout_for_keymap(name: &str) -> Option<LayoutId> {
    match name.trim() {
        "English (US)" => Some(LayoutId::Us),
        "Ukrainian" => Some(LayoutId::UkrainianPc),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_character_types_back_on_the_key_it_was_read_from() {
        for layout in [LayoutId::Us, LayoutId::UkrainianPc] {
            for code in POSITIONS {
                // The swap trades `` ` `` and `\` in US text. Neither is part of a word.
                if layout == LayoutId::Us && matches!(code, KEY_GRAVE | KEY_BACKSLASH) {
                    continue;
                }
                for shift in [false, true] {
                    let key = physical_key(code).unwrap();
                    let character = layout.layout().render_key(KeyStroke::new(key, shift));
                    if character == '₴' {
                        continue;
                    }
                    let (typed, typed_shift) = key_for(layout, character)
                        .unwrap_or_else(|| panic!("{character} in {layout:?}"));
                    // The engine renders TLDE as `ʼ` in both Shift states; xkb puts `ʼ` on
                    // Shift+TLDE and the ASCII apostrophe on plain TLDE.
                    if character == 'ʼ' {
                        assert_eq!((typed, typed_shift), (KEY_GRAVE, true));
                        continue;
                    }
                    assert_eq!(
                        (typed, typed_shift),
                        (code, shift),
                        "{character} in {layout:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn ukrainian_apostrophe_and_ghe_sit_where_xkb_puts_them() {
        let ua = LayoutId::UkrainianPc.layout();
        assert_eq!(
            ua.render_key(KeyStroke::new(physical_key(KEY_GRAVE).unwrap(), false)),
            'ʼ'
        );
        assert_eq!(
            ua.render_key(KeyStroke::new(physical_key(KEY_BACKSLASH).unwrap(), false)),
            'ґ'
        );
        assert_eq!(key_for(LayoutId::Us, '`'), Some((KEY_GRAVE, false)));
        assert_eq!(
            key_for(LayoutId::UkrainianPc, '\''),
            Some((KEY_GRAVE, false))
        );
        assert_eq!(key_for(LayoutId::UkrainianPc, ','), Some((53, true)));
        assert_eq!(key_for(LayoutId::Us, 'Ж'), None);
    }

    #[test]
    fn caps_lock_shifts_letters_only() {
        let a = physical_key(KEY_A).unwrap();
        assert!(stroke(a, false, true, LayoutId::Us).shift);
        assert!(!stroke(a, true, true, LayoutId::Us).shift);
        let one = physical_key(2).unwrap();
        assert!(!stroke(one, false, true, LayoutId::Us).shift);
        // `;` is `ж` in Ukrainian, so Caps Lock shifts it there.
        let semicolon = physical_key(39).unwrap();
        assert!(!stroke(semicolon, false, true, LayoutId::Us).shift);
        assert!(stroke(semicolon, false, true, LayoutId::UkrainianPc).shift);
    }
}
