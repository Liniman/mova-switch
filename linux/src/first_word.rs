//! Follows the first word of each message to count how often it is fixed, and how.
//!
//! A message starts after Enter, a focus change, a long pause, or daemon start. Only counts
//! leave the process; the typed word goes to the caller, which stores it only when asked to.

use std::time::{Duration, Instant};

use engine::{KeyStroke, LayoutId};

/// A pause this long between keys starts a new message.
pub const MESSAGE_PAUSE: Duration = Duration::from_secs(10);
/// A word typed in the other layout this soon after the first word was erased retypes it.
pub const RETYPE_WINDOW: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Outcome {
    /// Converted at its own boundary.
    FixedImmediately,
    /// Converted as a rider of the second word.
    FixedWithNextWord,
    /// Converted as a rider of a later word.
    FixedLaterInRun,
    /// A later word typed in the same layout was converted, but the first word was not.
    NotFixed,
    /// The user tapped the undo key after the first word was converted.
    UndoneByUser,
    /// The user erased the first word and typed in the other layout within a few seconds.
    RetypedByUser,
    /// The user tapped the undo key to convert the first word.
    ConvertedByUndoKey,
    /// Nothing in the message suggests a wrong layout.
    Kept,
}

impl Outcome {
    pub const ALL: [Outcome; 8] = [
        Outcome::FixedImmediately,
        Outcome::FixedWithNextWord,
        Outcome::FixedLaterInRun,
        Outcome::NotFixed,
        Outcome::UndoneByUser,
        Outcome::RetypedByUser,
        Outcome::ConvertedByUndoKey,
        Outcome::Kept,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Outcome::FixedImmediately => "fixed-immediately",
            Outcome::FixedWithNextWord => "fixed-with-next-word",
            Outcome::FixedLaterInRun => "fixed-later-in-run",
            Outcome::NotFixed => "not-fixed",
            Outcome::UndoneByUser => "undone-by-user",
            Outcome::RetypedByUser => "retyped-by-user",
            Outcome::ConvertedByUndoKey => "converted-by-undo-key",
            Outcome::Kept => "kept",
        }
    }

    pub fn index(self) -> usize {
        Self::ALL
            .iter()
            .position(|outcome| *outcome == self)
            .unwrap_or(0)
    }

    /// The first word was in the wrong layout and the user had to act, or was wrongly fixed.
    pub fn is_miss(self) -> bool {
        matches!(
            self,
            Outcome::NotFixed
                | Outcome::UndoneByUser
                | Outcome::RetypedByUser
                | Outcome::ConvertedByUndoKey
        )
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FirstWord {
    pub outcome: Outcome,
    /// The layout the word was typed in.
    pub layout: LayoutId,
    pub strokes: Vec<KeyStroke>,
}

impl FirstWord {
    pub fn typed(&self) -> String {
        self.layout.layout().render(&self.strokes)
    }

    pub fn alternate(&self) -> String {
        self.layout.alternate().layout().render(&self.strokes)
    }
}

/// Who asked for a rewrite.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Fix {
    Automatic,
    Undo,
    Convert,
}

/// A rewrite the system made.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Rewritten {
    pub fix: Fix,
    /// The rewrite edits the word still being typed, not a finished one.
    pub current_word: bool,
    pub riders: usize,
    pub from: LayoutId,
    pub deleted: usize,
    pub inserted: usize,
}

struct Erased {
    at: Instant,
    layout: LayoutId,
    strokes: Vec<KeyStroke>,
}

struct First {
    layout: LayoutId,
    strokes: Vec<KeyStroke>,
    /// The longest the word was before backspaces shortened it.
    longest: Vec<KeyStroke>,
    finished: bool,
    /// Finished words in the engine run since the first word started, the first included.
    /// `None` once the run broke, so no rewrite can reach the first word again.
    run_words: Option<usize>,
    outcome: Option<Outcome>,
    /// The last rewrite included the first word, so an undo restores it.
    last_rewrite_covered: bool,
    later_word_converted: bool,
}

#[derive(Default)]
struct Message {
    first: Option<First>,
    erased: Option<Erased>,
    /// Characters typed in this message and still there. `None` once the caret moved.
    chars: Option<usize>,
    /// The first word was typed where words are not converted automatically.
    untracked: bool,
}

#[derive(Default)]
pub struct Tracker {
    message: Option<Message>,
}

impl Tracker {
    /// A tracker whose first message starts now.
    pub fn started() -> Self {
        Self {
            message: Some(Message {
                chars: Some(0),
                ..Message::default()
            }),
        }
    }

    /// Ends the current message and starts the next. Returns the first word's outcome.
    pub fn start_message(&mut self, now: Instant) -> Option<FirstWord> {
        let previous = self.message.take();
        let mut next = Message {
            chars: Some(0),
            ..Message::default()
        };
        let mut finished = None;
        if let Some(mut previous) = previous {
            // An erased first word may be retyped after Enter or a pause.
            if previous.first.is_none() {
                next.erased = previous
                    .erased
                    .take()
                    .filter(|erased| now.saturating_duration_since(erased.at) <= RETYPE_WINDOW);
            }
            finished = previous.finish();
        }
        self.message = Some(next);
        finished
    }

    /// A key that typed one character of a word.
    pub fn word_key(&mut self, layout: LayoutId, stroke: KeyStroke, automatic: bool, now: Instant) {
        let Some(message) = &mut self.message else {
            return;
        };
        if let Some(chars) = &mut message.chars {
            *chars += 1;
        }
        match &mut message.first {
            Some(first) => {
                if !first.finished {
                    first.strokes.push(stroke);
                }
            }
            None if message.untracked => {}
            None => {
                let erased = message
                    .erased
                    .take()
                    .filter(|erased| now.saturating_duration_since(erased.at) <= RETYPE_WINDOW);
                if let Some(erased) = erased.filter(|erased| erased.layout != layout) {
                    message.first = Some(First::resolved(erased, Outcome::RetypedByUser));
                } else if automatic {
                    message.first = Some(First::new(layout, stroke));
                } else {
                    message.untracked = true;
                }
            }
        }
    }

    /// A separator was typed. `word_typed`: it finished a word.
    pub fn boundary(&mut self, word_typed: bool) {
        let Some(message) = &mut self.message else {
            return;
        };
        if let Some(chars) = &mut message.chars {
            *chars += 1;
        }
        if !word_typed {
            return;
        }
        if let Some(first) = &mut message.first {
            first.finished = true;
            if let Some(words) = &mut first.run_words {
                *words += 1;
            }
        }
    }

    pub fn backspace(&mut self, now: Instant) {
        let Some(message) = &mut self.message else {
            return;
        };
        let erased_all = match &mut message.chars {
            Some(chars) if *chars > 0 => {
                *chars -= 1;
                *chars == 0
            }
            _ => false,
        };
        let Some(first) = &mut message.first else {
            return;
        };
        if erased_all && first.outcome.is_none() {
            // Everything typed in this message is gone, the unconverted first word with it.
            let first = message.first.take().expect("matched above");
            message.erased = Some(Erased {
                at: now,
                layout: first.layout,
                strokes: if first.longest.len() > first.strokes.len() {
                    first.longest
                } else {
                    first.strokes
                },
            });
        } else if !first.finished {
            if first.strokes.len() > first.longest.len() {
                first.longest = first.strokes.clone();
            }
            first.strokes.pop();
        }
    }

    pub fn rewritten(&mut self, rewrite: Rewritten) {
        let Some(message) = &mut self.message else {
            return;
        };
        if let Some(chars) = &mut message.chars {
            *chars = (*chars + rewrite.inserted).saturating_sub(rewrite.deleted);
        }
        let Some(first) = &mut message.first else {
            return;
        };
        if first.outcome == Some(Outcome::RetypedByUser) {
            return;
        }
        let covers = if rewrite.current_word {
            !first.finished
        } else {
            first
                .run_words
                .is_some_and(|words| rewrite.riders + 1 >= words)
        };
        match rewrite.fix {
            Fix::Automatic if covers => {
                first.outcome = Some(match first.run_words {
                    Some(1) => Outcome::FixedImmediately,
                    Some(2) => Outcome::FixedWithNextWord,
                    _ => Outcome::FixedLaterInRun,
                });
            }
            Fix::Automatic => {
                if rewrite.from == first.layout {
                    first.later_word_converted = true;
                }
            }
            Fix::Undo if first.last_rewrite_covered => {
                first.outcome = Some(Outcome::UndoneByUser);
            }
            Fix::Undo => {}
            Fix::Convert if covers => first.outcome = Some(Outcome::ConvertedByUndoKey),
            Fix::Convert => {}
        }
        first.last_rewrite_covered = covers && rewrite.fix != Fix::Undo;
    }

    /// The engine run ended without a new message: a shortcut, a layout mismatch, a pause.
    pub fn run_broken(&mut self) {
        if let Some(first) = self
            .message
            .as_mut()
            .and_then(|message| message.first.as_mut())
        {
            first.finished = true;
            first.run_words = None;
            first.last_rewrite_covered = false;
        }
    }

    /// The caret moved, so typed and erased characters no longer add up.
    pub fn caret_moved(&mut self) {
        self.run_broken();
        if let Some(message) = &mut self.message {
            message.chars = None;
            message.erased = None;
        }
    }
}

impl First {
    fn new(layout: LayoutId, stroke: KeyStroke) -> Self {
        Self {
            layout,
            strokes: vec![stroke],
            longest: Vec::new(),
            finished: false,
            run_words: Some(0),
            outcome: None,
            last_rewrite_covered: false,
            later_word_converted: false,
        }
    }

    fn resolved(erased: Erased, outcome: Outcome) -> Self {
        Self {
            layout: erased.layout,
            strokes: erased.strokes,
            longest: Vec::new(),
            finished: true,
            run_words: None,
            outcome: Some(outcome),
            last_rewrite_covered: false,
            later_word_converted: false,
        }
    }
}

impl Message {
    fn finish(self) -> Option<FirstWord> {
        if self.untracked {
            return None;
        }
        let first = self.first?;
        let outcome = first.outcome.unwrap_or(if first.later_word_converted {
            Outcome::NotFixed
        } else {
            Outcome::Kept
        });
        Some(FirstWord {
            outcome,
            layout: first.layout,
            strokes: first.strokes,
        })
    }
}
