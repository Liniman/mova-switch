use std::collections::BTreeSet;

use crate::{
    model::{ModelSet, WordScore},
    KeyStroke, LayoutId,
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Confidence(f32);

impl Confidence {
    pub const CERTAIN: Self = Self(1.0);

    pub fn new(value: f32) -> Self {
        Self(value.clamp(0.0, 1.0))
    }

    pub fn get(self) -> f32 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DecisionMoment {
    #[default]
    Boundary,
    MidWord,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(u8)]
pub enum TokenClass {
    #[default]
    Plain,
    Code,
    Email,
    Path,
    Url,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DecisionContext {
    pub moment: DecisionMoment,
    pub token_class: TokenClass,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Verdict {
    Keep {
        confidence: Confidence,
        reason: KeepReason,
    },
    Switch {
        to: LayoutId,
        confidence: Confidence,
    },
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct DecisionInfo {
    pub(crate) verdict: Verdict,
    pub(crate) core_length: usize,
    pub(crate) current_score: Option<WordScore>,
    pub(crate) target_score: Option<WordScore>,
}

/// Why a token stayed in its current layout. Only `ShortAmbiguous` may join an undecided
/// run of short words; every other reason ends the run.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KeepReason {
    /// A learned exception, a non-plain token class, digits, ALLCAPS or inner capitals.
    Protected,
    /// The current rendering is a word of the current language.
    KnownCurrent,
    /// One to three letters that are no known word here and no listed word there.
    ShortAmbiguous,
    /// Four or more letters the language model would not switch.
    InsufficientEvidence,
}

impl Verdict {
    pub fn confidence(self) -> Confidence {
        match self {
            Self::Keep { confidence, .. } | Self::Switch { confidence, .. } => confidence,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct ExceptionSet {
    entries: BTreeSet<(LayoutId, String)>,
}

impl ExceptionSet {
    pub fn insert(&mut self, layout: LayoutId, text: impl Into<String>) -> bool {
        self.entries.insert((layout, text.into().to_lowercase()))
    }

    pub fn contains(&self, layout: LayoutId, text: &str) -> bool {
        self.entries.contains(&(layout, text.to_lowercase()))
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (LayoutId, &str)> {
        self.entries
            .iter()
            .map(|(layout, text)| (*layout, text.as_str()))
    }
}

#[derive(Clone, Copy, Debug)]
pub struct DetectorConfig {
    pub boundary_margin: f32,
    pub mid_word_margin: f32,
    pub minimum_target_score: f32,
}

impl Default for DetectorConfig {
    fn default() -> Self {
        Self {
            boundary_margin: 0.7,
            mid_word_margin: 4.0,
            minimum_target_score: -3.5,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Detector {
    model: &'static ModelSet,
    config: DetectorConfig,
}

impl Default for Detector {
    fn default() -> Self {
        Self::embedded()
    }
}

impl Detector {
    pub fn embedded() -> Self {
        Self {
            model: ModelSet::embedded(),
            config: DetectorConfig::default(),
        }
    }

    pub fn with_config(config: DetectorConfig) -> Self {
        Self {
            model: ModelSet::embedded(),
            config,
        }
    }

    /// Build a detector from another serialized model. The parsed model lives until exit.
    pub fn with_model_source(source: &str, config: DetectorConfig) -> Self {
        Self {
            model: ModelSet::leak(source),
            config,
        }
    }

    pub fn decide(
        &self,
        strokes: &[KeyStroke],
        current_layout: LayoutId,
        context: DecisionContext,
        exceptions: &ExceptionSet,
    ) -> Verdict {
        self.decide_with_prior(strokes, current_layout, context, exceptions, None)
    }

    pub(crate) fn decide_with_prior(
        &self,
        strokes: &[KeyStroke],
        current_layout: LayoutId,
        context: DecisionContext,
        exceptions: &ExceptionSet,
        prior: Option<LayoutId>,
    ) -> Verdict {
        let current_text = current_layout.layout().render(strokes);
        if exceptions.contains(current_layout, &current_text)
            || !is_plain_word(&current_text, context)
        {
            return keep(Confidence::CERTAIN, KeepReason::Protected);
        }

        let target_layout = current_layout.alternate();
        let core = trim_trailing_punctuation(strokes, target_layout);
        let end = current_text
            .char_indices()
            .nth(core.len())
            .map_or(current_text.len(), |(index, _)| index);
        let current_core = &current_text[..end];
        if core.len() < SHORT_WORD_MIN {
            let letter = current_core.to_lowercase();
            let reason = if one_letter_words(current_layout).contains(&letter.as_str()) {
                KeepReason::KnownCurrent
            } else {
                KeepReason::ShortAmbiguous
            };
            return keep(Confidence::CERTAIN, reason);
        }
        let current_score = self.model.language(current_layout).score(current_core);
        if core.len() < MODEL_WORD_MIN {
            let target_core = target_layout.layout().render(core).to_lowercase();
            let verdict = self.decide_short(
                current_layout,
                context,
                current_core,
                &target_core,
                current_score,
            );
            if prior == Some(target_layout)
                && context.moment == DecisionMoment::Boundary
                && matches!(
                    verdict,
                    Verdict::Keep {
                        reason: KeepReason::ShortAmbiguous,
                        ..
                    }
                )
                && self.may_ride(core, current_layout, true)
                && current_score.is_some_and(|written| {
                    self.model
                        .language(target_layout)
                        .score(&target_core)
                        .is_some_and(|decoded| {
                            decoded.frequency.is_some() && decoded.ngram - written.ngram >= 0.8
                        })
                })
            {
                return Verdict::Switch {
                    to: target_layout,
                    confidence: Confidence::new(0.6),
                };
            }
            return verdict;
        }
        if current_score.is_some_and(|score| score.frequency.is_some()) {
            return keep(Confidence::CERTAIN, KeepReason::KnownCurrent);
        }

        let target_core = target_layout.layout().render(core);
        let Some(target_score) = self.model.language(target_layout).score(&target_core) else {
            return keep(Confidence::CERTAIN, KeepReason::InsufficientEvidence);
        };

        let current_total = current_score.map_or(-16.0, |score| score.total());
        let target_total = target_score.total();
        let margin = target_total - current_total;
        let required_margin = match context.moment {
            DecisionMoment::Boundary => {
                let adjustment = match prior {
                    Some(layout)
                        if layout == current_layout
                            && target_score.frequency.is_none()
                            && current_score.is_some_and(|score| !score.rare_pair) =>
                    {
                        0.25
                    }
                    Some(layout) if layout == target_layout && target_score.frequency.is_some() => {
                        -0.25
                    }
                    _ => 0.0,
                };
                self.config.boundary_margin + adjustment
            }
            DecisionMoment::MidWord => self.config.mid_word_margin,
        };

        if target_score.ngram >= self.config.minimum_target_score && margin >= required_margin {
            Verdict::Switch {
                to: target_layout,
                confidence: Confidence::new(0.5 + (margin - required_margin) / 12.0),
            }
        } else {
            keep(
                Confidence::new(0.5 + (required_margin - margin) / 12.0),
                KeepReason::InsufficientEvidence,
            )
        }
    }

    /// A rare dictionary entry such as "ot" can extend a run that is already
    /// ambiguous. Consider it only when both layouts render a plausible short token.
    pub(crate) fn may_extend_pending(&self, strokes: &[KeyStroke], current: LayoutId) -> bool {
        if current != LayoutId::Us
            || strokes.len() >= MODEL_WORD_MIN
            || !self.may_ride(strokes, current, true)
        {
            return false;
        }
        let written = current.layout().render(strokes);
        written.chars().all(char::is_lowercase)
            && self
                .model
                .language(current)
                .score(&written)
                .and_then(|score| score.frequency)
                .is_some_and(|frequency| frequency <= RARE_CONTEXT_ENTRY_MAX_FREQUENCY)
    }

    /// A punctuation glyph in the active layout may be a letter in the other one.
    /// Keep it in the word if that reading completes a known alternate spelling.
    pub(crate) fn punctuation_is_separator(
        &self,
        prefix: &[KeyStroke],
        current: LayoutId,
        stroke: KeyStroke,
        exceptions: &ExceptionSet,
        at_word_end: bool,
    ) -> bool {
        let verdict = self.decide(prefix, current, DecisionContext::default(), exceptions);
        let alternate = current.alternate();
        let is_active_punctuation = !current.layout().render_key(stroke).is_alphabetic();
        let letter_layout = if is_active_punctuation {
            alternate
        } else {
            current
        };
        let layout = letter_layout.layout();
        let mut extended = layout.render(prefix);
        extended.push(layout.render_key(stroke));

        if is_active_punctuation
            && matches!(
                verdict,
                Verdict::Keep {
                    reason: KeepReason::KnownCurrent,
                    ..
                }
            )
        {
            return true;
        }
        let letter_model = self.model.language(letter_layout);
        let is_letter = if at_word_end {
            letter_model
                .score(&extended)
                .is_some_and(|score| score.frequency.is_some())
        } else {
            letter_model.has_word_prefix(&extended)
        };
        if is_letter {
            return false;
        }
        if !is_active_punctuation {
            return matches!(verdict, Verdict::Switch { .. });
        }
        // The dictionary misses common forms such as `чекаю` and `знаю`. A prefix that is
        // only a rare entry (`чека`) is no evidence that the mark ends the word.
        self.may_ride(prefix, current, true)
            || (matches!(verdict, Verdict::Switch { .. })
                && self
                    .model
                    .language(alternate)
                    .score(&alternate.layout().render(prefix))
                    .and_then(|score| score.frequency)
                    .is_some_and(|frequency| frequency > RARE_SHORT_ENTRY_MAX_FREQUENCY))
    }

    /// Compute diagnostics on demand. The live decision path and this inspection use
    /// the same word normalization, model and exception set.
    pub(crate) fn inspect(
        &self,
        strokes: &[KeyStroke],
        current: LayoutId,
        context: DecisionContext,
        exceptions: &ExceptionSet,
        prior: Option<LayoutId>,
    ) -> DecisionInfo {
        let target = current.alternate();
        let core = trim_trailing_punctuation(strokes, target);
        let score = |layout: LayoutId| {
            (!core.is_empty())
                .then(|| {
                    self.model
                        .language(layout)
                        .score(&layout.layout().render(core))
                })
                .flatten()
        };
        DecisionInfo {
            verdict: self.decide_with_prior(strokes, current, context, exceptions, prior),
            core_length: core.len(),
            current_score: score(current),
            target_score: score(target),
        }
    }

    fn decide_short(
        &self,
        current: LayoutId,
        context: DecisionContext,
        written: &str,
        decoded: &str,
        written_score: Option<WordScore>,
    ) -> Verdict {
        let target = current.alternate();
        let lowercase = written.to_lowercase();
        let common_here = rider_targets(current).contains(&lowercase.as_str());
        let listed_target = short_words(target).contains(&decoded);
        let dictionary_word = written_score.is_some_and(|score| score.frequency.is_some());
        // Some rare subtitle entries are initials rather than ordinary words. Allow only
        // a listed Ukrainian target to displace one, with strong n-gram evidence and no
        // capitalization in the input (for example lowercase `oj` for `що`).
        let weak_entry = target == LayoutId::UkrainianPc
            && listed_target
            && written.chars().all(char::is_lowercase)
            && written_score.is_some_and(|score| {
                score.frequency.is_some_and(|frequency| {
                    (score.rare_pair && frequency <= RARE_SHORT_ENTRY_MAX_FREQUENCY)
                        || (OPENERS_OVER_RARE_ENTRY.contains(&decoded)
                            && frequency <= RARE_CONTEXT_ENTRY_MAX_FREQUENCY)
                })
            });
        if common_here || (dictionary_word && !weak_entry) {
            return keep(Confidence::CERTAIN, KeepReason::KnownCurrent);
        }
        if context.moment != DecisionMoment::Boundary {
            return keep(Confidence::CERTAIN, KeepReason::ShortAmbiguous);
        }
        let model_supports_switch = target == LayoutId::UkrainianPc
            && rider_targets(target).contains(&decoded)
            && !SHORT_ENGLISH_ABBREVIATIONS.contains(&lowercase.as_str())
            && written_score.is_some_and(|written| {
                self.model
                    .language(target)
                    .score(decoded)
                    .is_some_and(|decoded| {
                        decoded.ngram >= SHORT_TARGET_MIN_NGRAM
                            && decoded.ngram - written.ngram >= SHORT_NGRAM_MARGIN
                    })
            });
        if (listed_target && (!dictionary_word || weak_entry))
            || model_supports_switch
            || self.titlecase_opening(current, written, decoded, written_score)
        {
            return Verdict::Switch {
                to: target,
                confidence: Confidence::new(0.6),
            };
        }
        keep(Confidence::CERTAIN, KeepReason::ShortAmbiguous)
    }

    /// A capitalized two- or three-letter word with no dictionary entry, such as `Ys` for
    /// `Ні` or `Wt` for `Це`, usually opens a message. The abbreviations these spellings
    /// collide with are written in lowercase or in capitals (which stay protected), so the
    /// capital resolves the opening word without waiting for the next one. Dictionary
    /// entries such as `Oj` stay ambiguous.
    fn titlecase_opening(
        &self,
        current: LayoutId,
        written: &str,
        decoded: &str,
        written_score: Option<WordScore>,
    ) -> bool {
        let mut letters = written.chars();
        let titlecase =
            letters.next().is_some_and(char::is_uppercase) && letters.all(char::is_lowercase);
        let target = current.alternate();
        titlecase
            && rider_targets(target).contains(&decoded)
            && !written_score.is_some_and(|score| score.frequency.is_some())
            && self
                .model
                .language(target)
                .score(decoded)
                .is_some_and(|score| {
                    score.frequency.is_some() && score.ngram >= SHORT_TARGET_MIN_NGRAM
                })
    }

    /// Whether the word converts only when it opens a sentence or a message.
    pub(crate) fn is_opener_only(&self, strokes: &[KeyStroke], current: LayoutId) -> bool {
        current == LayoutId::Us
            && OPENERS_ONLY.contains(
                &LayoutId::UkrainianPc
                    .layout()
                    .render(strokes)
                    .to_lowercase()
                    .as_str(),
            )
    }

    /// Whether a word kept as `ShortAmbiguous` may be rewritten together with a confident
    /// conversion that follows it. Every keystroke must render as a letter in both layouts,
    /// so `a,` (`фб`) or `f.` (`аю`) never ride, and the word must not be a listed common
    /// short word of its own layout. With `require_target_word`, the other rendering must
    /// be a listed common short word of the other language.
    pub fn may_ride(
        &self,
        strokes: &[KeyStroke],
        current_layout: LayoutId,
        require_target_word: bool,
    ) -> bool {
        let target_layout = current_layout.alternate();
        let all_letters = |layout: LayoutId| {
            let layout = layout.layout();
            strokes
                .iter()
                .all(|stroke| layout.render_key(*stroke).is_alphabetic())
        };
        if strokes.is_empty() || !all_letters(current_layout) || !all_letters(target_layout) {
            return false;
        }
        // The dictionary misses some common short words (`is`), so check the list as well.
        let current = current_layout.layout().render(strokes).to_lowercase();
        if rider_targets(current_layout).contains(&current.as_str()) {
            return false;
        }
        let target = target_layout.layout().render(strokes).to_lowercase();
        !require_target_word || rider_targets(target_layout).contains(&target.as_str())
    }
}

const SHORT_WORD_MIN: usize = 2;
const MODEL_WORD_MIN: usize = 4;
const RARE_SHORT_ENTRY_MAX_FREQUENCY: u32 = 500;
const RARE_CONTEXT_ENTRY_MAX_FREQUENCY: u32 = 1_500;
const SHORT_TARGET_MIN_NGRAM: f32 = -2.7;
const SHORT_NGRAM_MARGIN: f32 = 1.1;

/// One-letter words. A single letter outside this list is no word of its layout. The
/// dictionary cannot answer this: its subtitle frequency lists hold almost every letter.
const ONE_LETTER_ENGLISH: &[&str] = &["a", "i"];
const ONE_LETTER_UKRAINIAN: &[&str] = &["а", "в", "ж", "з", "і", "й", "о", "у", "я"];

fn one_letter_words(layout: LayoutId) -> &'static [&'static str] {
    match layout {
        LayoutId::Us => ONE_LETTER_ENGLISH,
        LayoutId::UkrainianPc => ONE_LETTER_UKRAINIAN,
    }
}

/// Common one- to three-letter words that a carried short word may become. The dictionary
/// is no filter here either: it holds nearly every two-letter string (`фб`, `вш`, `hq`).
const RIDER_ENGLISH: &[&str] = &[
    "a", "i", "am", "an", "as", "at", "be", "by", "do", "go", "he", "hi", "if", "in", "is", "it",
    "me", "my", "no", "of", "oh", "ok", "on", "or", "so", "to", "up", "us", "we", "ago", "all",
    "and", "any", "are", "ask", "bad", "big", "bit", "but", "buy", "can", "car", "day", "did",
    "dog", "eat", "end", "far", "few", "for", "fun", "get", "got", "guy", "had", "has", "her",
    "hey", "him", "his", "hot", "how", "its", "job", "let", "lot", "man", "may", "men", "new",
    "not", "now", "off", "old", "one", "our", "out", "own", "pay", "put", "red", "run", "saw",
    "say", "see", "set", "she", "sit", "six", "son", "ten", "the", "too", "top", "try", "two",
    "use", "was", "way", "who", "why", "win", "yes", "yet", "you",
];
const RIDER_UKRAINIAN: &[&str] = &[
    "а", "в", "ж", "з", "і", "й", "о", "у", "я", "би", "бо", "ви", "де", "до", "же", "за", "зі",
    "із", "її", "їй", "їм", "їх", "ми", "на", "не", "ні", "ну", "об", "от", "по", "та", "те", "ти",
    "ті", "то", "ту", "це", "ці", "ця", "цю", "чи", "що", "ще", "як", "аби", "або", "але", "без",
    "був", "вам", "вас", "ваш", "вже", "від", "він", "все", "всі", "два", "дві", "для", "дім",
    "ким", "мій", "моє", "моя", "нам", "нас", "наш", "над", "них", "ним", "ніж", "ось", "під",
    "при", "про", "раз", "рік", "сам", "так", "там", "теж", "тим", "той", "три", "тут", "хай",
    "хоч", "хто", "цей", "час", "чим", "щоб", "яка",
];

fn rider_targets(layout: LayoutId) -> &'static [&'static str] {
    match layout {
        LayoutId::Us => RIDER_ENGLISH,
        LayoutId::UkrainianPc => RIDER_UKRAINIAN,
    }
}

/// Two- and three-letter words that convert without the language model. Each entry was
/// checked against the Latin or Cyrillic gibberish it comes from: `yt` (не), `ns` (ти),
/// `vb` (ми) and similar collide with common abbreviations, so they stay out.
const SHORT_UKRAINIAN: &[&str] = &[
    "що", "як", "бо", "так", "все", "але", "для", "тут", "він", "вже", "які", "хто", "ні", "ще",
];

/// Chat openers that outrank a rare English dictionary entry: `ot` (frequency 1276) is
/// `ще`. Without this the first word of a one-word reply stays wrong.
const OPENERS_OVER_RARE_ENTRY: &[&str] = &["ще"];

/// Listed words whose US spelling (`ys`, `ot`) still reads as initials inside an English
/// sentence. They convert at once only when they open a sentence or a message.
const OPENERS_ONLY: &[&str] = &["ні", "ще"];
const SHORT_ENGLISH: &[&str] = &[
    "is", "in", "on", "to", "at", "we", "me", "my", "so", "do", "go", "no", "up", "be", "he", "if",
    "or", "an", "as", "by", "ok", "hi", "it", "the", "and", "you", "for", "not", "are", "but",
    "was", "can", "how", "why", "yes", "its", "all", "get", "has", "had", "her", "him", "his",
    "our", "out", "one", "two", "now", "new", "who", "did", "let", "use", "way", "day", "too",
    "any", "off", "yet", "got", "see", "she", "hey",
];

// These lowercase initials are also plausible as two-letter Ukrainian words.
// Keep them ambiguous; a following confident decision can still carry them.
// `ys` (ні) is left out: it has no English reading and opens many replies.
const SHORT_ENGLISH_ABBREVIATIONS: &[&str] = &["nf", "vb", "wt", "yt"];

fn short_words(layout: LayoutId) -> &'static [&'static str] {
    match layout {
        LayoutId::Us => SHORT_ENGLISH,
        LayoutId::UkrainianPc => SHORT_UKRAINIAN,
    }
}

fn is_word_character(character: char) -> bool {
    character.is_alphabetic() || matches!(character, '\'' | 'ʼ' | '’')
}

/// Drop the trailing strokes that the target layout renders as punctuation, so `руддщб`
/// is judged as `hello` and still rewritten whole as `hello,`. Leading strokes stay:
/// Ukrainian words that start with `б`, `ю` or `ж` would otherwise lose real letters.
fn trim_trailing_punctuation(strokes: &[KeyStroke], target: LayoutId) -> &[KeyStroke] {
    let layout = target.layout();
    let end = strokes
        .iter()
        .rposition(|stroke| is_word_character(layout.render_key(*stroke)))
        .map_or(0, |index| index + 1);
    &strokes[..end]
}

fn keep(confidence: Confidence, reason: KeepReason) -> Verdict {
    Verdict::Keep { confidence, reason }
}

fn is_plain_word(current_text: &str, context: DecisionContext) -> bool {
    if context.token_class != TokenClass::Plain
        || current_text
            .chars()
            .any(|character| character.is_ascii_digit())
    {
        return false;
    }
    let letters: Vec<_> = current_text
        .chars()
        .filter(|character| character.is_alphabetic())
        .collect();
    let all_caps = letters.len() > 1 && letters.iter().all(|character| character.is_uppercase());
    let camel_case = letters
        .iter()
        .skip(1)
        .any(|character| character.is_uppercase());
    !(all_caps || camel_case)
}
