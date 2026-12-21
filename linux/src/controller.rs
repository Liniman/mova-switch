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

use crate::{
    first_word::{self, FirstWord, Fix, Rewritten, Tracker},
    keymap::{self, *},
};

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
    /// The first word of a message got its final outcome.
    fn first_word(&mut self, _word: &FirstWord) {}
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
    first_word: Tracker,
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
            first_word: Tracker::started(),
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
            Event::Pointer => {
                self.first_word.caret_moved();
                self.reset();
            }
            Event::Focus => {
                self.start_message(Instant::now(), system);
                self.reset();
            }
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
            self.first_word.run_broken();
            self.reset();
            return;
        }
        let policy = system.policy();
        if policy == TypingPolicy::Inert {
            self.reset();
            return;
        }
        let pause = self
            .last_key
            .map(|last| time.saturating_duration_since(last));
        if pause.is_some_and(|pause| pause > first_word::MESSAGE_PAUSE) {
            self.start_message(time, system);
            self.reset();
        } else if self.word_len == 0 && pause.is_some_and(|pause| pause > RUN_PAUSE) {
            self.first_word.run_broken();
            self.reset();
        }
        self.last_key = Some(time);
        if keyboard != self.keyboard {
            self.first_word.run_broken();
            self.reset();
            self.keyboard = keyboard.to_owned();
        }

        if value == 2 {
            // Apps repeat a held key at their own rate, so the text length is unknown now.
            self.first_word.caret_moved();
            self.reset();
            if code != KEY_SPACE {
                // What is typed next may join the rest of this word.
                self.session.handle(SessionEvent::Edit);
            }
            return;
        }

        match code {
            KEY_SPACE => self.boundary(' ', Separator::Space, policy, system),
            KEY_BACKSPACE => {
                self.first_word.backspace(time);
                if self.word_len > 0 {
                    self.word_len -= 1;
                    self.session.handle(SessionEvent::Backspace);
                } else {
                    self.first_word.run_broken();
                    self.reset();
                }
            }
            KEY_ENTER | KEY_KPENTER => {
                // Enter sends the message before the daemon sees it.
                self.start_message(time, system);
                self.reset();
            }
            _ => match keymap::physical_key(code) {
                Some(key) => self.on_character_key(key, policy, time, system),
                // Tab moves the focus. Arrows, Delete and the rest move the caret or edit.
                None => {
                    self.first_word.caret_moved();
                    self.reset();
                }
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
                        self.first_word.run_broken();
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
        time: Instant,
        system: &mut dyn System,
    ) {
        let Some(layout) = system.layout(&self.keyboard) else {
            self.first_word.run_broken();
            self.reset();
            return;
        };
        if self.word_len > 0 && self.word_layout != Some(layout) {
            self.first_word.run_broken();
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
        self.first_word
            .word_key(layout, stroke, policy == TypingPolicy::Automatic, time);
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
            self.first_word.run_broken();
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
        self.first_word.boundary(word_typed);
        if let Some(action) = action {
            self.perform(action, Fix::Automatic, system);
        }
    }

    fn undo_or_convert(&mut self, keyboard: &str, system: &mut dyn System) {
        if keyboard != self.keyboard {
            return;
        }
        let action = match self.session.handle(SessionEvent::Undo) {
            Some(action) => Some((action, Fix::Undo)),
            None => self
                .session
                .handle(SessionEvent::Convert)
                .map(|action| (action, Fix::Convert)),
        };
        if let Some((action, fix)) = action {
            self.perform(action, fix, system);
        }
    }

    fn perform(&mut self, action: Action, fix: Fix, system: &mut dyn System) {
        let Action::Rewrite {
            span,
            delete_chars,
            insert_text,
            riders,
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
                self.first_word.rewritten(Rewritten {
                    fix,
                    current_word: span == Span::CurrentWord,
                    riders,
                    from: rewrite.from,
                    deleted: rewrite.delete,
                    inserted: rewrite.insert.chars().count(),
                });
                if span == Span::CurrentWord {
                    self.word_layout = Some(switch_to);
                }
                if learned_exception {
                    system.exceptions_changed(self.session.exceptions());
                }
            }
            Err(error) => {
                (self.log)(&format!("rewrite skipped: {error}"));
                self.first_word.run_broken();
                self.reset();
            }
        }
    }

    fn start_message(&mut self, now: Instant, system: &mut dyn System) {
        if let Some(word) = self.first_word.start_message(now) {
            system.first_word(&word);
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
        first_words: Vec<(first_word::Outcome, String)>,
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
                first_words: Vec::new(),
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

        fn first_word(&mut self, word: &FirstWord) {
            self.first_words.push((word.outcome, word.typed()));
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

        fn erase(&mut self, characters: usize) {
            for _ in 0..characters {
                self.field.text.pop();
                self.tap(KEY_BACKSPACE);
            }
        }

        /// The user's own layout shortcut, Alt+Shift.
        fn toggle_layout(&mut self) {
            self.press(KEY_LEFTALT, 1);
            self.tap(KEY_LEFTSHIFT);
            self.press(KEY_LEFTALT, 0);
            self.field.layout = self.field.layout.alternate();
        }

        /// Sends the message and returns the recorded first-word outcomes.
        fn send(&mut self) -> Vec<(first_word::Outcome, String)> {
            self.type_text(US, "\n");
            std::mem::take(&mut self.field.first_words)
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
        typist.type_text(UA, "іт ");
        assert_eq!(
            typist.field.text, "привіт ",
            "a typo erased at the end still converts"
        );

        let mut typist = Typist::new(US);
        typist.type_text(UA, "приві");
        typist.tap(105); // Left arrow
        typist.type_text(UA, "т ");
        assert!(
            typist.field.rewrites.is_empty(),
            "a word edited mid-way stays"
        );
    }

    #[test]
    fn a_held_key_leaves_the_word_alone() {
        let mut typist = Typist::new(US);
        typist.type_text(UA, "привітт");
        typist.press(KEY_BACKSPACE, 1);
        typist.press(KEY_BACKSPACE, 2);
        typist.press(KEY_BACKSPACE, 2);
        typist.press(KEY_BACKSPACE, 0);
        // The app repeated three times where the kernel repeated twice.
        for _ in 0..4 {
            typist.field.text.pop();
        }
        typist.type_text(UA, "віт ");
        assert!(typist.field.rewrites.is_empty());
        typist.type_text(UA, "привіт ");
        assert_eq!(typist.field.rewrites.len(), 1);
        assert_eq!(typist.field.rewrites[0].delete, 7);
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

    mod first_words {
        use super::*;
        use crate::first_word::Outcome::*;

        // Ways the counter could lie, each pinned below:
        // - a word fixed at its own Space is not counted as fixed at once;
        // - a word carried by the second word is counted as fixed at once or as missed;
        // - a first word left alone while a later word in the same layout converts is "kept";
        // - an undo of the fix, or the undo key converting the word, is counted as a fix;
        // - erasing the word and retyping it in the other layout is not seen, or is seen
        //   after the retype window, or when the retype is in the same layout;
        // - a correct English word is counted as a miss;
        // - a message typed where words are not converted automatically is counted;
        // - nothing is recorded when the message ends by a focus change or a long pause.

        #[test]
        fn a_word_fixed_at_its_own_space_is_fixed_immediately() {
            let mut typist = Typist::new(US);
            typist.type_text(UA, "привіт як справи ");
            assert_eq!(typist.send(), [(FixedImmediately, "ghbdsn".into())]);
        }

        #[test]
        fn a_word_carried_by_the_second_is_fixed_with_the_next_word() {
            let mut typist = Typist::new(US);
            typist.type_text(UA, "та сьогодні ");
            assert_eq!(typist.send(), [(FixedWithNextWord, "nf".into())]);
        }

        #[test]
        fn a_first_word_left_behind_by_a_pause_is_not_fixed() {
            let mut typist = Typist::new(US);
            typist.type_text(UA, "та ");
            typist.clock += RUN_PAUSE;
            typist.type_text(UA, "сьогодні ");
            assert_eq!(typist.field.text, "nf сьогодні ");
            assert_eq!(typist.send(), [(NotFixed, "nf".into())]);
        }

        #[test]
        fn english_stays_kept() {
            let mut typist = Typist::new(US);
            typist.type_text(US, "hello there ");
            assert_eq!(typist.send(), [(Kept, "hello".into())]);
        }

        #[test]
        fn undoing_the_fix_counts_as_undone() {
            let mut typist = Typist::new(US);
            typist.type_text(UA, "привіт ");
            typist.tap(KEY_RIGHTALT);
            assert_eq!(typist.field.text, "ghbdsn ");
            assert_eq!(typist.send(), [(UndoneByUser, "ghbdsn".into())]);
        }

        #[test]
        fn the_undo_key_converting_the_word_counts_as_a_miss() {
            let mut typist = Typist::new(US);
            typist.type_text(UA, "та");
            typist.tap(KEY_RIGHTALT);
            assert_eq!(typist.field.text, "та");
            assert_eq!(typist.send(), [(ConvertedByUndoKey, "nf".into())]);
        }

        #[test]
        fn erasing_and_retyping_in_the_other_layout_counts_as_retyped() {
            let mut typist = Typist::new(US);
            typist.type_text(UA, "та ");
            typist.erase(3);
            typist.toggle_layout();
            typist.type_text(UA, "та сьогодні ");
            assert_eq!(typist.field.text, "та сьогодні ");
            assert_eq!(typist.send(), [(RetypedByUser, "nf".into())]);
        }

        #[test]
        fn a_retype_after_enter_still_counts() {
            let mut typist = Typist::new(US);
            typist.type_text(UA, "та");
            typist.erase(2);
            assert!(typist.send().is_empty());
            typist.toggle_layout();
            typist.type_text(UA, "та ");
            assert_eq!(typist.send(), [(RetypedByUser, "nf".into())]);
        }

        #[test]
        fn a_slow_or_same_layout_retype_is_a_new_first_word() {
            let mut typist = Typist::new(US);
            typist.type_text(UA, "та ");
            typist.erase(3);
            typist.clock += first_word::RETYPE_WINDOW;
            typist.toggle_layout();
            typist.type_text(UA, "так ");
            assert_eq!(typist.send(), [(Kept, "так".into())]);

            let mut typist = Typist::new(US);
            typist.type_text(US, "teh");
            typist.erase(3);
            typist.type_text(US, "the end ");
            assert_eq!(typist.send(), [(Kept, "the".into())]);
        }

        #[test]
        fn manual_windows_are_not_counted() {
            let mut typist = Typist::new(US);
            typist.field.policy = TypingPolicy::Manual;
            typist.type_text(UA, "привіт ");
            assert!(typist.send().is_empty());
        }

        #[test]
        fn focus_changes_and_long_pauses_end_the_message() {
            let mut typist = Typist::new(US);
            typist.type_text(UA, "привіт ");
            typist.controller.handle(Event::Focus, &mut typist.field);
            assert_eq!(typist.field.first_words.len(), 1);

            typist.toggle_layout();
            typist.type_text(US, "ok ");
            typist.clock += first_word::MESSAGE_PAUSE;
            typist.type_text(US, "then ");
            assert_eq!(typist.field.first_words[1], (Kept, "ok".into()));
            assert_eq!(
                typist.send(),
                [
                    (FixedImmediately, "ghbdsn".into()),
                    (Kept, "ok".into()),
                    (Kept, "then".into())
                ]
            );
        }
    }
}
