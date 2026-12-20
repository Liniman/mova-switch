use std::{collections::BTreeMap, mem};

use crate::{
    Confidence, DecisionContext, Detector, ExceptionSet, KeepReason, KeyStroke, LayoutId, Verdict,
};

const MAX_WORD_STROKES: usize = 32;
/// The most short words one conversion carries along. Runs of one to three short words
/// before a long word (`i am`, `а потім`, `and i can`) cover nearly every phrase in the
/// phrase corpora; a longer run keeps only its last three words.
const LEGACY_RUN_WORDS: usize = 3;
const MAX_RETRO_WORDS: usize = 5;
const MAX_RETRO_CHARS: usize = 40;
const STRIKES_TO_LEARN: u8 = 2;

/// Which short words a confident conversion may carry along with it.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RiderPolicy {
    /// Single-word decisions only.
    Off,
    /// Any short word kept as ambiguous whose keys are letters in both layouts.
    AllLetters,
    /// As `AllLetters`, and the other rendering must be a common short word there.
    #[default]
    TargetWords,
}

/// Which text a rewrite replaces.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum Span {
    /// The word is the last thing in the document. Nothing follows it.
    CurrentWord = 0,
    /// The word is followed by the boundary key the user typed. The shell
    /// deletes that boundary too and sends it again after the replay.
    WordAndBoundary = 1,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Rewrite {
        span: Span,
        /// Characters before the boundary: the carried words, their Spaces, and the word.
        delete_chars: usize,
        /// The replacement for those characters, with one character per keystroke.
        insert_text: String,
        /// How many short words before the word this rewrite carries. Each is followed by
        /// one Space in both the deleted and the inserted text.
        riders: usize,
        /// Byte offset of the word that decided the rewrite within `insert_text`.
        word_start: usize,
        switch_to: LayoutId,
        confidence: Confidence,
        learned_exception: bool,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Separator {
    Space,
    Punctuation(char),
    SentenceEnd,
    Other,
}

impl Separator {
    fn carried(self) -> Option<char> {
        match self {
            Self::Space => Some(' '),
            Self::Punctuation(mark) => Some(mark),
            Self::SentenceEnd | Self::Other => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionEvent {
    Key {
        stroke: KeyStroke,
        current_layout: LayoutId,
    },
    /// The user edited inside the current word (Delete, arrows, a Backspace the shell
    /// cannot place).
    Edit,
    /// The user erased the last character of the word being typed, with the caret at its
    /// end. The word keeps its other keys and can still be converted.
    Backspace,
    Boundary {
        current_layout: LayoutId,
        context: DecisionContext,
        /// The boundary key is a plain Space. Only a Space joins short words into a run.
        is_space: bool,
    },
    /// A boundary with sentence context. Only carry text when the shell can validate
    /// the contiguous span and caret in the focused field.
    Separator {
        current_layout: LayoutId,
        context: DecisionContext,
        separator: Separator,
        retroactive: bool,
    },
    /// The user asked for the last automatic conversion to be reverted.
    Undo,
    /// The user asked for the current or just-finished word to be converted.
    Convert,
    Reset,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionPhase {
    Idle,
    Typing,
    Finished,
    Blocked,
    Undo,
}

#[derive(Clone, Debug)]
struct Word {
    strokes: Vec<KeyStroke>,
    layout: LayoutId,
    trailing_mark: Option<char>,
}

impl Word {
    fn chars(&self) -> usize {
        self.strokes.len() + usize::from(self.trailing_mark.is_some())
    }

    fn render(&self, layout: LayoutId) -> String {
        let mut text = layout.layout().render(&self.strokes);
        text.extend(self.trailing_mark);
        text
    }
}

#[derive(Clone, Debug)]
struct PendingWord {
    word: Word,
    separators: String,
}

impl PendingWord {
    fn chars(&self) -> usize {
        self.word.chars() + self.separators.chars().count()
    }
}

#[derive(Clone, Debug)]
struct LastRewrite {
    riders: Vec<PendingWord>,
    word: Word,
    span: Span,
    automatic: bool,
}

#[derive(Debug)]
enum State {
    Idle,
    Typing(Word),
    /// A word ended at a boundary and was kept. Manual conversion still applies to it.
    Finished(Word),
    /// The current word was edited or already rewritten. It is never converted again.
    Blocked,
    Undo(LastRewrite),
}

#[derive(Debug)]
pub struct Session {
    detector: Detector,
    exceptions: ExceptionSet,
    strikes: BTreeMap<(LayoutId, String), u8>,
    state: State,
    /// The contiguous ambiguous suffix in the layout in which it was typed.
    run: Vec<PendingWord>,
    sentence_layout: Option<LayoutId>,
    /// The next word opens a sentence or a message: nothing has been typed since a reset
    /// or a sentence end.
    opening: bool,
    rider_policy: RiderPolicy,
}

impl Default for Session {
    fn default() -> Self {
        Self::new(Detector::embedded())
    }
}

impl Session {
    pub fn new(detector: Detector) -> Self {
        Self::with_exceptions(detector, ExceptionSet::default())
    }

    pub fn with_exceptions(detector: Detector, exceptions: ExceptionSet) -> Self {
        Self {
            detector,
            exceptions,
            strikes: BTreeMap::new(),
            state: State::Idle,
            run: Vec::new(),
            sentence_layout: None,
            opening: true,
            rider_policy: RiderPolicy::default(),
        }
    }

    pub fn with_rider_policy(mut self, rider_policy: RiderPolicy) -> Self {
        self.rider_policy = rider_policy;
        self
    }

    pub fn handle(&mut self, event: SessionEvent) -> Option<Action> {
        match event {
            SessionEvent::Key {
                stroke,
                current_layout,
            } => {
                self.on_key(stroke, current_layout);
                None
            }
            SessionEvent::Edit => {
                self.run.clear();
                self.sentence_layout = None;
                self.state = State::Blocked;
                None
            }
            SessionEvent::Backspace => match &mut self.state {
                State::Typing(word) if word.strokes.len() > 1 => {
                    word.strokes.pop();
                    None
                }
                State::Typing(_) => {
                    self.state = State::Idle;
                    None
                }
                _ => self.handle(SessionEvent::Edit),
            },
            SessionEvent::Boundary {
                current_layout,
                context,
                is_space,
            } => self.on_boundary(
                current_layout,
                context,
                if is_space {
                    Separator::Space
                } else {
                    Separator::Other
                },
                false,
                true,
            ),
            SessionEvent::Separator {
                current_layout,
                context,
                separator,
                retroactive,
            } => self.on_boundary(current_layout, context, separator, true, retroactive),
            SessionEvent::Undo => self.on_undo(),
            SessionEvent::Convert => self.on_convert(),
            SessionEvent::Reset => {
                self.run.clear();
                self.sentence_layout = None;
                self.opening = true;
                self.state = State::Idle;
                None
            }
        }
    }

    pub fn phase(&self) -> SessionPhase {
        match self.state {
            State::Idle => SessionPhase::Idle,
            State::Typing(_) => SessionPhase::Typing,
            State::Finished(_) => SessionPhase::Finished,
            State::Blocked => SessionPhase::Blocked,
            State::Undo(_) => SessionPhase::Undo,
        }
    }

    /// How many finished short words the next conversion may still carry. A shell that
    /// replays keys keeps exactly this many finished words and their boundaries.
    pub fn undecided_words(&self) -> usize {
        self.run.len()
    }

    pub fn exceptions(&self) -> &ExceptionSet {
        &self.exceptions
    }

    pub fn exceptions_mut(&mut self) -> &mut ExceptionSet {
        &mut self.exceptions
    }

    pub(crate) fn inspect_word(
        &self,
        layout: LayoutId,
        context: DecisionContext,
    ) -> Option<crate::detect::DecisionInfo> {
        let word = match &self.state {
            State::Typing(word) | State::Finished(word) => word,
            _ => return None,
        };
        (word.layout == layout && word.strokes.len() <= MAX_WORD_STROKES).then(|| {
            self.detector.inspect(
                &word.strokes,
                layout,
                context,
                &self.exceptions,
                self.sentence_layout,
            )
        })
    }

    fn on_key(&mut self, stroke: KeyStroke, current_layout: LayoutId) {
        if self
            .run
            .first()
            .is_some_and(|entry| entry.word.layout != current_layout)
        {
            self.run.clear();
        }
        self.state = match mem::replace(&mut self.state, State::Idle) {
            State::Typing(mut word) if word.layout == current_layout => {
                word.strokes.push(stroke);
                State::Typing(word)
            }
            State::Blocked => State::Blocked,
            State::Undo(rewrite) if rewrite.span == Span::CurrentWord => State::Blocked,
            State::Idle | State::Typing(_) | State::Finished(_) | State::Undo(_) => {
                State::Typing(Word {
                    strokes: vec![stroke],
                    layout: current_layout,
                    trailing_mark: None,
                })
            }
        };
    }

    fn on_boundary(
        &mut self,
        current_layout: LayoutId,
        context: DecisionContext,
        separator: Separator,
        sentence_aware: bool,
        retroactive: bool,
    ) -> Option<Action> {
        let mut continues = separator.carried();
        let prior = if sentence_aware && retroactive {
            self.sentence_layout
        } else {
            None
        };
        if sentence_aware && (!retroactive || continues.is_none()) {
            self.sentence_layout = None;
        }
        if !retroactive {
            self.run.clear();
        }
        let mut word = match mem::replace(&mut self.state, State::Idle) {
            State::Typing(word) if word.layout == current_layout => word,
            state => {
                if let Some(mark) = continues.filter(|_| sentence_aware && retroactive) {
                    if let State::Finished(word) = state {
                        self.state = State::Finished(word);
                        if let Some(last) = self.run.last_mut() {
                            last.separators.push(mark);
                            self.trim_run(MAX_RETRO_WORDS - 1, MAX_RETRO_CHARS);
                        }
                        return None;
                    }
                }
                self.run.clear();
                if continues.is_none() {
                    self.opening = true;
                }
                return None;
            }
        };

        if sentence_aware {
            // A comma can be a letter at an earlier key position. Once the next
            // separator arrives, test the complete spelling before deciding.
            if let Some(mark) = self.trailing_separator(&word) {
                word.strokes.pop();
                word.trailing_mark = Some(mark);
                if ".!?".contains(mark) {
                    self.sentence_layout = None;
                    continues = None;
                }
            }
        }
        let opening = mem::replace(&mut self.opening, continues.is_none());
        if word.trailing_mark.is_some()
            && !self.exceptions.is_empty()
            && self
                .exceptions
                .contains(word.layout, &word.render(word.layout))
        {
            self.run.clear();
            self.state = State::Finished(word);
            return None;
        }
        if word.chars() <= MAX_WORD_STROKES {
            let verdict = self.detector.decide_with_prior(
                &word.strokes,
                word.layout,
                context,
                &self.exceptions,
                prior,
            );
            // `ys` (ні) and `ot` (ще) open replies. Inside an English sentence they stay
            // ambiguous, so a following word can still carry them.
            let verdict = match verdict {
                Verdict::Switch { .. }
                    if !opening
                        && prior != Some(word.layout.alternate())
                        && self.detector.is_opener_only(&word.strokes, word.layout) =>
                {
                    Verdict::Keep {
                        confidence: Confidence::CERTAIN,
                        reason: KeepReason::ShortAmbiguous,
                    }
                }
                verdict => verdict,
            };
            if retroactive && prior != Some(current_layout) {
                if let Some(mark) = continues {
                    let pending = matches!(
                        verdict,
                        Verdict::Keep {
                            reason: KeepReason::ShortAmbiguous,
                            ..
                        }
                    ) && self.may_ride(&word);
                    let extends = sentence_aware
                        && !self.run.is_empty()
                        && self.rider_policy == RiderPolicy::TargetWords
                        && matches!(
                            verdict,
                            Verdict::Keep {
                                reason: KeepReason::KnownCurrent,
                                ..
                            }
                        )
                        && self.detector.may_extend_pending(&word.strokes, word.layout);
                    if pending || extends {
                        self.run.push(PendingWord {
                            word: word.clone(),
                            separators: mark.to_string(),
                        });
                        let max_words = if sentence_aware {
                            MAX_RETRO_WORDS - 1
                        } else {
                            LEGACY_RUN_WORDS
                        };
                        self.trim_run(max_words, MAX_RETRO_CHARS);
                        self.state = State::Finished(word);
                        return None;
                    }
                }
            }
            match verdict {
                Verdict::Switch { to, confidence } => {
                    if sentence_aware {
                        self.trim_run(MAX_RETRO_WORDS - 1, MAX_RETRO_CHARS - word.chars());
                        if continues.is_some() {
                            self.sentence_layout = Some(to);
                        }
                    }
                    let riders = mem::take(&mut self.run);
                    return Some(self.rewrite(
                        riders,
                        word,
                        to,
                        Span::WordAndBoundary,
                        true,
                        confidence,
                    ));
                }
                Verdict::Keep {
                    reason: KeepReason::KnownCurrent,
                    ..
                } if sentence_aware && continues.is_some() && word.strokes.len() >= 4 => {
                    self.sentence_layout = Some(current_layout);
                }
                Verdict::Keep { .. } => {}
            }
        }
        self.run.clear();
        self.state = State::Finished(word);
        None
    }

    fn trim_run(&mut self, max_words: usize, max_chars: usize) {
        while self.run.len() > max_words
            || self.run.iter().map(PendingWord::chars).sum::<usize>() > max_chars
        {
            self.run.remove(0);
        }
    }

    /// Whether a punctuation key ends the word being typed, or is a letter of it in the other
    /// layout (`,` is `б`, `.` is `ю`).
    pub fn punctuation_is_separator(&self, layout: LayoutId, stroke: KeyStroke) -> bool {
        let State::Typing(word) = &self.state else {
            return false;
        };
        word.layout == layout
            && self.detector.punctuation_is_separator(
                &word.strokes,
                layout,
                stroke,
                &self.exceptions,
                false,
            )
    }

    fn trailing_separator(&self, word: &Word) -> Option<char> {
        let (&stroke, prefix) = word.strokes.split_last()?;
        let current = word.layout;
        let mark = current.layout().render_key(stroke);
        (!prefix.is_empty()
            && ".!?,;:".contains(mark)
            && current
                .alternate()
                .layout()
                .render_key(stroke)
                .is_alphabetic()
            && self.detector.punctuation_is_separator(
                prefix,
                current,
                stroke,
                &self.exceptions,
                true,
            ))
        .then_some(mark)
    }

    fn may_ride(&self, word: &Word) -> bool {
        let require_target_word = match self.rider_policy {
            RiderPolicy::Off => return false,
            RiderPolicy::AllLetters => false,
            RiderPolicy::TargetWords => true,
        };
        self.detector
            .may_ride(&word.strokes, word.layout, require_target_word)
    }

    fn on_convert(&mut self) -> Option<Action> {
        let (word, span) = match mem::replace(&mut self.state, State::Idle) {
            State::Typing(word) => (word, Span::CurrentWord),
            State::Finished(word) => (word, Span::WordAndBoundary),
            other => {
                self.state = other;
                return None;
            }
        };
        self.run.clear();
        self.sentence_layout = None;
        let to = word.layout.alternate();
        Some(self.rewrite(Vec::new(), word, to, span, false, Confidence::CERTAIN))
    }

    fn rewrite(
        &mut self,
        riders: Vec<PendingWord>,
        word: Word,
        to: LayoutId,
        span: Span,
        automatic: bool,
        confidence: Confidence,
    ) -> Action {
        let (insert_text, word_start) = render_run(&riders, &word, to);
        let action = Action::Rewrite {
            span,
            delete_chars: run_keystrokes(&riders, &word),
            insert_text,
            riders: riders.len(),
            word_start,
            switch_to: to,
            confidence,
            learned_exception: false,
        };
        self.state = State::Undo(LastRewrite {
            riders,
            word,
            span,
            automatic,
        });
        action
    }

    /// Restores the whole run and its layout in one step. Only the word that decided the
    /// conversion earns a strike: the carried short words were never judged on their own.
    fn on_undo(&mut self) -> Option<Action> {
        let rewrite = match mem::replace(&mut self.state, State::Idle) {
            State::Undo(rewrite) => rewrite,
            other => {
                self.state = other;
                return None;
            }
        };
        self.sentence_layout = None;
        let original_layout = rewrite.word.layout;
        let (original_text, word_start) =
            render_run(&rewrite.riders, &rewrite.word, original_layout);
        let learned_exception =
            rewrite.automatic && self.record_strike(original_layout, &original_text[word_start..]);
        let action = Action::Rewrite {
            span: rewrite.span,
            delete_chars: run_keystrokes(&rewrite.riders, &rewrite.word),
            insert_text: original_text,
            riders: rewrite.riders.len(),
            word_start,
            switch_to: original_layout,
            confidence: Confidence::CERTAIN,
            learned_exception,
        };
        self.state = match rewrite.span {
            Span::CurrentWord => State::Blocked,
            Span::WordAndBoundary => State::Finished(rewrite.word),
        };
        Some(action)
    }

    fn record_strike(&mut self, layout: LayoutId, text: &str) -> bool {
        let key = (layout, text.to_lowercase());
        let strikes = self.strikes.entry(key.clone()).or_insert(0);
        *strikes += 1;
        if *strikes < STRIKES_TO_LEARN {
            return false;
        }
        self.strikes.remove(&key);
        self.exceptions.insert(layout, key.1)
    }
}

/// Renders each carried word in the selected layout and copies its literal separators.
fn render_run(riders: &[PendingWord], word: &Word, layout: LayoutId) -> (String, usize) {
    let mut text = String::new();
    for rider in riders {
        text.push_str(&rider.word.render(layout));
        text.push_str(&rider.separators);
    }
    let word_start = text.len();
    text.push_str(&word.render(layout));
    (text, word_start)
}

fn run_keystrokes(riders: &[PendingWord], word: &Word) -> usize {
    riders.iter().map(PendingWord::chars).sum::<usize>() + word.chars()
}
