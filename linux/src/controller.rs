//! Turns observed key events into engine events and engine rewrites into text edits.
//!
//! The daemon observes keyboards without grabbing them, so every key has already reached the
//! focused app when the controller sees it. A rewrite therefore deletes the word and the
//! boundary the user typed, switches the layout, and types both again.

use std::time::{Duration, Instant};

use engine::{
    Action, DecisionContext, ExceptionSet, LayoutId, Separator, Session, SessionEvent, Span,
    TokenClass,
};

use crate::keymap::{self, *};

/// A lone tap of the undo key shorter than this undoes or converts.
pub const UNDO_TAP_WINDOW: Duration = Duration::from_millis(300);
/// A pause this long between words closes the retroactive window, as on macOS.
pub const RUN_PAUSE: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TypingPolicy {
    /// Words are converted as they are typed.
    Automatic,
    /// Only the undo key converts (terminals, remote desktops).
    Manual,
    /// Nothing is observed (password managers).
    Inert,
}

/// A text edit at the caret: delete `delete` characters, switch to `switch_to`, type `insert`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Rewrite {
    pub delete: usize,
    pub insert: String,
    /// The layout the deleted text was typed in. The edit is skipped if it is no longer active.
    pub from: LayoutId,
    pub switch_to: LayoutId,
}

pub trait System {
    /// The active layout of the keyboard that sent a key. `None` for an unsupported layout.
    fn layout(&mut self, keyboard: &str) -> Option<LayoutId>;
    fn policy(&mut self) -> TypingPolicy;
    /// Switches the layout and replays the edit. Nothing is typed if the switch fails.
    fn rewrite(&mut self, keyboard: &str, rewrite: &Rewrite) -> Result<(), String>;
    fn exceptions_changed(&mut self, exceptions: &ExceptionSet);
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UndoKey {
    Code(u16),
    Disabled,
}

impl UndoKey {
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name.trim().to_ascii_lowercase().as_str() {
            "" | "rightalt" | "altgr" => Self::Code(KEY_RIGHTALT),
            "rightctrl" => Self::Code(KEY_RIGHTCTRL),
            "rightshift" => Self::Code(KEY_RIGHTSHIFT),
            "pause" => Self::Code(KEY_PAUSE),
            "none" | "off" => Self::Disabled,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Event<'a> {
    /// `value` is 1 for a press, 2 for an autorepeat and 0 for a release.
    Key {
        code: u16,
        value: i32,
        keyboard: &'a str,
        time: Instant,
    },
    /// A pointer button moved the caret or the focus.
    Pointer,
    /// Another window took the focus.
    Focus,
}

const SHIFT_LEFT: u8 = 1;
const SHIFT_RIGHT: u8 = 2;

pub struct Controller {
    session: Session,
    undo_key: UndoKey,
    shift: u8,
    caps_lock: bool,
    /// Held modifiers other than Shift, by key code.
    modifiers: Vec<u16>,
    undo_tap: Option<Instant>,
    keyboard: String,
    word_layout: Option<LayoutId>,
    /// Keys in the word being typed. Each typed one character.
    word_len: usize,
    /// Separators typed after the last finished word, as they appear in the document.
    trailing: String,
    last_key: Option<Instant>,
    log: Box<dyn FnMut(&str) + Send>,
}

impl Controller {
    pub fn new(session: Session, undo_key: UndoKey) -> Self {
        Self {
            session,
            undo_key,
            shift: 0,
            caps_lock: false,
            modifiers: Vec::new(),
            undo_tap: None,
            keyboard: String::new(),
            word_layout: None,
            word_len: 0,
            trailing: String::new(),
            last_key: None,
            log: Box::new(|_| {}),
        }
    }

    pub fn with_log(mut self, log: impl FnMut(&str) + Send + 'static) -> Self {
        self.log = Box::new(log);
        self
    }

    pub fn set_caps_lock(&mut self, on: bool) {
        self.caps_lock = on;
    }

    pub fn handle(&mut self, event: Event<'_>, system: &mut dyn System) {
        match event {
            Event::Pointer | Event::Focus => self.reset(),
            Event::Key {
                code,
                value,
                keyboard,
                time,
            } => self.on_key(code, value, keyboard, time, system),
        }
    }

    fn on_key(
        &mut self,
        code: u16,
        value: i32,
        keyboard: &str,
        time: Instant,
        system: &mut dyn System,
    ) {
        if self.on_modifier(code, value, keyboard, time, system) {
            return;
        }
        self.undo_tap = None;
        if value == 0 {
            return;
        }
        if !self.modifiers.is_empty() {
            // A shortcut. It may move the caret, select, or paste.
            self.reset();
            return;
        }
        let policy = system.policy();
        if policy == TypingPolicy::Inert {
            self.reset();
            return;
        }
        if self.word_len == 0
            && self
                .last_key
                .is_some_and(|last| time.saturating_duration_since(last) > RUN_PAUSE)
        {
            self.reset();
        }
        self.last_key = Some(time);
        if keyboard != self.keyboard {
            self.reset();
            self.keyboard = keyboard.to_owned();
        }

        match code {
            KEY_SPACE => self.boundary(' ', Separator::Space, policy, system),
            KEY_BACKSPACE if self.word_len > 0 => {
                self.word_len -= 1;
                self.session.handle(SessionEvent::Edit);
            }
            _ => match keymap::physical_key(code) {
                Some(key) => self.on_character_key(key, policy, system),
                // Enter sends the message and Tab moves the focus before the daemon sees
                // them. Arrows, Delete and the rest move the caret or edit.
                None => self.reset(),
            },
        }
    }

    /// Tracks modifier state. Returns true when the event was a modifier key.
    fn on_modifier(
        &mut self,
        code: u16,
        value: i32,
        keyboard: &str,
        time: Instant,
        system: &mut dyn System,
    ) -> bool {
        let is_undo = self.undo_key == UndoKey::Code(code);
        let shift_bit = match code {
            KEY_LEFTSHIFT => SHIFT_LEFT,
            KEY_RIGHTSHIFT => SHIFT_RIGHT,
            _ => 0,
        };
        let modifier = matches!(
            code,
            KEY_LEFTCTRL
                | KEY_RIGHTCTRL
                | KEY_LEFTALT
                | KEY_RIGHTALT
                | KEY_LEFTMETA
                | KEY_RIGHTMETA
        );
        if !is_undo && shift_bit == 0 && !modifier && code != KEY_CAPSLOCK {
            return false;
        }
        match value {
            1 => {
                let others_held = self.shift != 0 || !self.modifiers.is_empty();
                if shift_bit != 0 {
                    self.shift |= shift_bit;
                } else if modifier {
                    self.modifiers.push(code);
                } else if code == KEY_CAPSLOCK {
                    self.caps_lock = !self.caps_lock;
                }
                if is_undo && !others_held {
                    self.undo_tap = Some(time);
                } else {
                    self.undo_tap = None;
                    if modifier || (shift_bit != 0 && others_held) {
                        // A shortcut or a layout toggle such as Alt+Shift starts.
                        self.reset();
                    }
                }
            }
            0 => {
                if shift_bit != 0 {
                    self.shift &= !shift_bit;
                } else if modifier {
                    self.modifiers.retain(|held| *held != code);
                }
                if is_undo {
                    if let Some(start) = self.undo_tap.take() {
                        if time.saturating_duration_since(start) <= UNDO_TAP_WINDOW {
                            self.undo_or_convert(keyboard, system);
                        }
                    }
                }
            }
            _ => {}
        }
        true
    }

    fn on_character_key(
        &mut self,
        key: engine::PhysicalKey,
        policy: TypingPolicy,
        system: &mut dyn System,
    ) {
        let Some(layout) = system.layout(&self.keyboard) else {
            self.reset();
            return;
        };
        if self.word_len > 0 && self.word_layout != Some(layout) {
            self.reset();
        }
        let stroke = keymap::stroke(key, self.shift != 0, self.caps_lock, layout);
        let glyph = layout.layout().render_key(stroke);
        if ".!?,;:".contains(glyph)
            && (!keymap::is_word_key(key)
                || (self.word_len > 0 && self.session.punctuation_is_separator(layout, stroke)))
        {
            let separator = match glyph {
                '.' | '!' | '?' => Separator::SentenceEnd,
                mark => Separator::Punctuation(mark),
            };
            self.boundary(glyph, separator, policy, system);
            return;
        }
        if self.word_len == 0 {
            self.trailing.clear();
        }
        self.word_len += 1;
        self.word_layout = Some(layout);
        self.session.handle(SessionEvent::Key {
            stroke,
            current_layout: layout,
        });
    }

    fn boundary(
        &mut self,
        glyph: char,
        separator: Separator,
        policy: TypingPolicy,
        system: &mut dyn System,
    ) {
        let Some(layout) = system.layout(&self.keyboard) else {
            self.reset();
            return;
        };
        let word_typed = self.word_len > 0;
        if word_typed && self.word_layout != Some(layout) {
            self.reset();
            return;
        }
        let context = DecisionContext {
            // Manual mode keeps every word; the undo key still converts it.
            token_class: match policy {
                TypingPolicy::Manual => TokenClass::Code,
                _ => TokenClass::Plain,
            },
            ..DecisionContext::default()
        };
        let action = self.session.handle(SessionEvent::Separator {
            current_layout: layout,
            context,
            separator,
            retroactive: true,
        });
        self.word_len = 0;
        self.word_layout = None;
        if word_typed {
            self.trailing.clear();
        }
        self.trailing.push(glyph);
        if let Some(action) = action {
            self.perform(action, system);
        }
    }

    fn undo_or_convert(&mut self, keyboard: &str, system: &mut dyn System) {
        if keyboard != self.keyboard {
            return;
        }
        let action = match self.session.handle(SessionEvent::Undo) {
            Some(action) => Some(action),
            None => self.session.handle(SessionEvent::Convert),
        };
        if let Some(action) = action {
            self.perform(action, system);
        }
    }

    fn perform(&mut self, action: Action, system: &mut dyn System) {
        let Action::Rewrite {
            span,
            delete_chars,
            insert_text,
            switch_to,
            learned_exception,
            ..
        } = action;
        let rewrite = match span {
            Span::CurrentWord => Rewrite {
                delete: delete_chars,
                insert: insert_text,
                from: switch_to.alternate(),
                switch_to,
            },
            Span::WordAndBoundary => Rewrite {
                delete: delete_chars + self.trailing.chars().count(),
                insert: insert_text + &self.trailing,
                from: switch_to.alternate(),
                switch_to,
            },
        };
        match system.rewrite(&self.keyboard, &rewrite) {
            Ok(()) => {
                if span == Span::CurrentWord {
                    self.word_layout = Some(switch_to);
                }
                if learned_exception {
                    system.exceptions_changed(self.session.exceptions());
                }
            }
            Err(error) => {
                (self.log)(&format!("rewrite skipped: {error}"));
                self.reset();
            }
        }
    }

    fn reset(&mut self) {
        self.session.handle(SessionEvent::Reset);
        self.word_len = 0;
        self.word_layout = None;
        self.trailing.clear();
    }
}

#[cfg(test)]
mod tests {
    use engine::KeyStroke;

    use super::*;

    const KEYBOARD: &str = "test-keyboard";

    /// A text field and a keyboard. Keys type into the field as xkb would; rewrites edit it.
    struct Field {
        text: String,
        layout: LayoutId,
        policy: TypingPolicy,
        fail_switch: bool,
        rewrites: Vec<Rewrite>,
        saved: usize,
    }

    impl Field {
        fn new(layout: LayoutId) -> Self {
            Self {
                text: String::new(),
                layout,
                policy: TypingPolicy::Automatic,
                fail_switch: false,
                rewrites: Vec::new(),
                saved: 0,
            }
        }
    }

    impl System for Field {
        fn layout(&mut self, _keyboard: &str) -> Option<LayoutId> {
            Some(self.layout)
        }

        fn policy(&mut self) -> TypingPolicy {
            self.policy
        }

        fn rewrite(&mut self, _keyboard: &str, rewrite: &Rewrite) -> Result<(), String> {
            if self.fail_switch {
                return Err("hyprctl rejected the keyboard layout switch".into());
            }
            assert_eq!(self.layout, rewrite.from);
            let keep = self.text.chars().count() - rewrite.delete;
            self.text = self.text.chars().take(keep).collect();
            self.layout = rewrite.switch_to;
            for character in rewrite.insert.chars() {
                assert!(
                    keymap::key_for(self.layout, character).is_some(),
                    "{character} cannot be typed"
                );
            }
            self.text.push_str(&rewrite.insert);
            self.rewrites.push(rewrite.clone());
            Ok(())
        }

        fn exceptions_changed(&mut self, _exceptions: &ExceptionSet) {
            self.saved += 1;
        }
    }

    struct Typist {
        controller: Controller,
        field: Field,
        clock: Instant,
    }

    impl Typist {
        fn new(layout: LayoutId) -> Self {
            Self {
                controller: Controller::new(Session::default(), UndoKey::Code(KEY_RIGHTALT)),
                field: Field::new(layout),
                clock: Instant::now(),
            }
        }

        fn press(&mut self, code: u16, value: i32) {
            self.clock += Duration::from_millis(40);
            self.controller.handle(
                Event::Key {
                    code,
                    value,
                    keyboard: KEYBOARD,
                    time: self.clock,
                },
                &mut self.field,
            );
        }

        fn tap(&mut self, code: u16) {
            self.press(code, 1);
            self.press(code, 0);
        }

        /// Types `text` as the keys that produce it in `intended`, whatever layout is active.
        fn type_text(&mut self, intended: LayoutId, text: &str) {
            for character in text.chars() {
                match character {
                    ' ' => {
                        self.field.text.push(' ');
                        self.tap(KEY_SPACE);
                    }
                    '\n' => {
                        self.field.text.clear();
                        self.tap(KEY_ENTER);
                    }
                    _ => {
                        let (code, shift) = keymap::key_for(intended, character).unwrap();
                        let key = keymap::physical_key(code).unwrap();
                        let shown = self
                            .field
                            .layout
                            .layout()
                            .render_key(KeyStroke::new(key, shift));
                        if shift {
                            self.press(KEY_LEFTSHIFT, 1);
                        }
                        self.field.text.push(shown);
                        self.tap(code);
                        if shift {
                            self.press(KEY_LEFTSHIFT, 0);
                        }
                    }
                }
            }
        }
    }

    const US: LayoutId = LayoutId::Us;
    const UA: LayoutId = LayoutId::UkrainianPc;

    #[test]
    fn rewrites_a_wrong_layout_word_and_its_space() {
        let mut typist = Typist::new(US);
        typist.type_text(UA, "привіт ");
        assert_eq!(typist.field.text, "привіт ");
        assert_eq!(typist.field.layout, UA);
        assert_eq!(
            typist.field.rewrites,
            [Rewrite {
                delete: 7,
                insert: "привіт ".into(),
                from: US,
                switch_to: UA,
            }]
        );
        typist.type_text(UA, "як справи ");
        assert_eq!(typist.field.text, "привіт як справи ");
    }

    #[test]
    fn a_capitalized_first_word_is_fixed_on_its_own() {
        let mut typist = Typist::new(US);
        typist.type_text(UA, "Ні ");
        assert_eq!(typist.field.text, "Ні ");
        let mut typist = Typist::new(UA);
        typist.type_text(US, "Hey ");
        assert_eq!(typist.field.text, "Hey ");
    }

    #[test]
    fn an_ambiguous_first_word_is_carried_by_the_second() {
        let mut typist = Typist::new(US);
        typist.type_text(UA, "та сьогодні ");
        assert_eq!(typist.field.text, "та сьогодні ");
        assert_eq!(typist.field.rewrites.len(), 1);
        assert_eq!(typist.field.rewrites[0].delete, 12);
    }

    #[test]
    fn a_chat_opener_switches_at_once() {
        let mut typist = Typist::new(US);
        typist.type_text(UA, "ні ");
        assert_eq!(typist.field.text, "ні ");
        assert_eq!(typist.field.layout, UA);
    }

    #[test]
    fn english_typed_on_ukrainian_keeps_its_comma() {
        let mut typist = Typist::new(UA);
        typist.type_text(US, "hello, ");
        assert_eq!(typist.field.text, "hello, ");
        assert_eq!(typist.field.layout, US);
    }

    #[test]
    fn the_period_key_inside_a_ukrainian_word_is_a_letter() {
        let mut typist = Typist::new(US);
        typist.type_text(UA, "Чекаю на тебе ");
        assert_eq!(typist.field.text, "Чекаю на тебе ");
    }

    #[test]
    fn apostrophes_type_back_on_the_xkb_key() {
        let mut typist = Typist::new(US);
        typist.type_text(UA, "пам'ять ");
        assert_eq!(typist.field.text, "памʼять ");
    }

    #[test]
    fn a_lone_undo_tap_restores_the_word_and_the_layout() {
        let mut typist = Typist::new(US);
        typist.type_text(UA, "привіт ");
        typist.tap(KEY_RIGHTALT);
        assert_eq!(typist.field.text, "ghbdsn ");
        assert_eq!(typist.field.layout, US);
        // The same tap again converts the finished word.
        typist.tap(KEY_RIGHTALT);
        assert_eq!(typist.field.text, "привіт ");
    }

    #[test]
    fn undo_twice_learns_the_word() {
        let mut typist = Typist::new(US);
        for _ in 0..2 {
            typist.type_text(UA, "привіт ");
            typist.tap(KEY_RIGHTALT);
            typist.type_text(US, "\n");
        }
        assert_eq!(typist.field.saved, 1);
        typist.type_text(UA, "привіт ");
        assert_eq!(typist.field.text, "ghbdsn ");
    }

    #[test]
    fn the_undo_key_converts_the_word_being_typed() {
        let mut typist = Typist::new(US);
        typist.type_text(UA, "привіт");
        typist.tap(KEY_RIGHTALT);
        assert_eq!(typist.field.text, "привіт");
        assert_eq!(typist.field.layout, UA);
    }

    #[test]
    fn a_held_undo_key_or_a_chord_does_nothing() {
        let mut typist = Typist::new(US);
        typist.type_text(UA, "привіт ");
        typist.press(KEY_RIGHTALT, 1);
        typist.clock += UNDO_TAP_WINDOW;
        typist.press(KEY_RIGHTALT, 0);
        assert_eq!(typist.field.text, "привіт ");
        typist.press(KEY_RIGHTALT, 1);
        typist.tap(KEY_A);
        typist.press(KEY_RIGHTALT, 0);
        assert_eq!(typist.field.rewrites.len(), 1);
    }

    #[test]
    fn enter_shortcuts_pointer_and_edits_close_the_word() {
        let mut typist = Typist::new(US);
        typist.type_text(UA, "та\n");
        typist.type_text(UA, "сьогодні ");
        assert_eq!(typist.field.text, "сьогодні ");
        assert_eq!(typist.field.rewrites[0].delete, 9);

        let mut typist = Typist::new(US);
        typist.type_text(UA, "та ");
        typist.controller.handle(Event::Pointer, &mut typist.field);
        typist.type_text(UA, "сьогодні ");
        assert_eq!(typist.field.rewrites[0].delete, 9);

        let mut typist = Typist::new(US);
        typist.type_text(UA, "приві");
        typist.field.text.pop();
        typist.tap(KEY_BACKSPACE);
        typist.type_text(UA, "віт ");
        assert!(typist.field.rewrites.is_empty(), "an edited word stays");
    }

    #[test]
    fn a_failed_switch_types_nothing_and_forgets_the_word() {
        let mut typist = Typist::new(US);
        typist.field.fail_switch = true;
        typist.type_text(UA, "привіт ");
        assert_eq!(typist.field.text, "ghbdsn ");
        typist.field.fail_switch = false;
        typist.tap(KEY_RIGHTALT);
        assert_eq!(typist.field.text, "ghbdsn ");
    }

    #[test]
    fn manual_and_inert_windows_are_left_alone() {
        let mut typist = Typist::new(US);
        typist.field.policy = TypingPolicy::Manual;
        typist.type_text(UA, "привіт ");
        assert_eq!(typist.field.text, "ghbdsn ");
        typist.tap(KEY_RIGHTALT);
        assert_eq!(typist.field.text, "привіт ");

        let mut typist = Typist::new(US);
        typist.field.policy = TypingPolicy::Inert;
        typist.type_text(UA, "привіт ");
        typist.tap(KEY_RIGHTALT);
        assert_eq!(typist.field.text, "ghbdsn ");
    }

    #[test]
    fn a_pause_closes_the_retroactive_window() {
        let mut typist = Typist::new(US);
        typist.type_text(UA, "та ");
        typist.clock += RUN_PAUSE;
        typist.type_text(UA, "сьогодні ");
        assert_eq!(typist.field.rewrites[0].delete, 9);
    }

    #[test]
    fn undo_keys_parse() {
        assert_eq!(UndoKey::parse(""), Some(UndoKey::Code(KEY_RIGHTALT)));
        assert_eq!(
            UndoKey::parse("RightCtrl"),
            Some(UndoKey::Code(KEY_RIGHTCTRL))
        );
        assert_eq!(UndoKey::parse("none"), Some(UndoKey::Disabled));
        assert_eq!(UndoKey::parse("f13"), None);
    }
}
