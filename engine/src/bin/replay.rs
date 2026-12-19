use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use engine::{
    Action, DecisionContext, Detector, LayoutId, Separator, Session, SessionEvent, TokenClass,
};

const CORPUS: &str = include_str!("../../../data/eval/replay.tsv");
const ROUNDS: u32 = 20;

struct Word<'a> {
    text: &'a str,
    layout: LayoutId,
    class: TokenClass,
}

#[derive(Default)]
struct Report {
    // None means that the wrong-layout run ended without a correct switch.
    switches: Vec<Option<usize>>,
    first_word_fixes: usize,
    correct_words: usize,
    false_conversions: usize,
}

#[derive(Default)]
struct Timing {
    keys: usize,
    elapsed: Duration,
    boundaries: Vec<Duration>,
}

fn main() {
    let detector = Detector::embedded();
    let mut reports: BTreeMap<&str, Report> = BTreeMap::new();
    let mut timing = Timing::default();
    for round in 0..ROUNDS {
        for row in CORPUS
            .lines()
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
        {
            let mut fields = row.splitn(3, '\t');
            let group = fields.next().unwrap();
            let starts = match fields.next().unwrap() {
                "both" => &[LayoutId::Us, LayoutId::UkrainianPc][..],
                "us" => &[LayoutId::Us],
                "ukrainian-pc" => &[LayoutId::UkrainianPc],
                layout => panic!("unknown layout {layout}"),
            };
            let words: Vec<_> = fields
                .next()
                .unwrap()
                .split_whitespace()
                .map(parse_word)
                .collect();
            for &start in starts {
                let report = (round == 0).then(|| reports.entry(group).or_default());
                replay(&detector, start, &words, report, &mut timing);
            }
        }
    }
    let mut total = Report::default();
    println!(
        "group | wrong-layout runs | median | p90 | missed | first-word fixes | false conversions"
    );
    for (group, report) in &reports {
        print_report(group, report);
        total.switches.extend_from_slice(&report.switches);
        total.first_word_fixes += report.first_word_fixes;
        total.correct_words += report.correct_words;
        total.false_conversions += report.false_conversions;
    }
    print_report("all", &total);
    timing.boundaries.sort_unstable();
    println!(
        "engine latency: {:.0} ns/keystroke mean ({} keys incl. boundaries, {} rounds); boundary p99 {:.2} us",
        timing.elapsed.as_nanos() as f64 / timing.keys as f64,
        timing.keys,
        ROUNDS,
        timing.boundaries[percentile_index(timing.boundaries.len(), 99)].as_secs_f64() * 1e6,
    );
}

fn parse_word(token: &str) -> Word<'_> {
    let (class, text) = match token.split_once(':') {
        Some(("code", text)) => (TokenClass::Code, text),
        Some(("url", text)) => (TokenClass::Url, text),
        Some(("path", text)) => (TokenClass::Path, text),
        _ => (TokenClass::Plain, token),
    };
    let layout = if text
        .chars()
        .any(|ch| ('\u{0400}'..='\u{04ff}').contains(&ch))
    {
        LayoutId::UkrainianPc
    } else {
        LayoutId::Us
    };
    Word {
        text,
        layout,
        class,
    }
}

fn replay(
    detector: &Detector,
    mut active: LayoutId,
    words: &[Word<'_>],
    mut report: Option<&mut Report>,
    timing: &mut Timing,
) {
    let mut session = Session::new(detector.clone());
    let mut pending = None;
    let mut screen = Vec::new();
    let mut typed_correctly = Vec::new();

    for (index, word) in words.iter().enumerate() {
        let strokes = word
            .layout
            .layout()
            .keystrokes_for(word.text)
            .expect(word.text);
        let correct_layout = active == word.layout;
        if let Some(report) = report.as_deref_mut() {
            if pending.is_some_and(|(_, target)| target != word.layout) {
                report.switches.push(None);
                pending = None;
            }
            if !correct_layout && word.class == TokenClass::Plain && pending.is_none() {
                pending = Some((index, word.layout));
            }
        }
        screen.push(active.layout().render(&strokes));
        typed_correctly.push(correct_layout);
        let start = Instant::now();
        for &stroke in &strokes {
            assert!(session
                .handle(SessionEvent::Key {
                    stroke,
                    current_layout: active
                })
                .is_none());
        }
        let boundary = Instant::now();
        let action = session.handle(SessionEvent::Separator {
            current_layout: active,
            context: DecisionContext {
                token_class: word.class,
                ..DecisionContext::default()
            },
            separator: Separator::Space,
            retroactive: true,
        });
        let end = Instant::now();
        timing.keys += strokes.len() + 1;
        timing.elapsed += end - start;
        timing.boundaries.push(end - boundary);

        if let Some(Action::Rewrite {
            delete_chars,
            insert_text,
            riders,
            switch_to,
            ..
        }) = action
        {
            let first = index.checked_sub(riders).expect("invalid rider count");
            assert_eq!(delete_chars, screen[first..].join(" ").chars().count());
            screen.truncate(first);
            screen.extend(insert_text.split(' ').map(str::to_owned));
            assert_eq!(screen.len(), index + 1);
            active = switch_to;
            if let (Some(report), Some((from, target))) = (report.as_deref_mut(), pending) {
                if active == target && screen[index] == word.text {
                    report.switches.push(Some(index - from + 1));
                    report.first_word_fixes += usize::from(index == from);
                    pending = None;
                }
            }
        }
    }
    if let Some(report) = report {
        if pending.is_some() {
            report.switches.push(None);
        }
        for ((word, rendered), correct) in words.iter().zip(screen).zip(typed_correctly) {
            if correct {
                report.correct_words += 1;
                report.false_conversions += usize::from(word.text != rendered);
            }
        }
    }
}

fn percentile_index(len: usize, percentile: usize) -> usize {
    (len * percentile).div_ceil(100) - 1
}

fn print_report(name: &str, report: &Report) {
    let mut switches: Vec<_> = report
        .switches
        .iter()
        .map(|word| word.unwrap_or(usize::MAX))
        .collect();
    switches.sort_unstable();
    let quantile =
        |percentile| match switches.get(percentile_index(switches.len().max(1), percentile)) {
            Some(&usize::MAX) => "missed".to_owned(),
            Some(words) => words.to_string(),
            None => "n/a".to_owned(),
        };
    println!(
        "{name} | {} | {} | {} | {} | {}/{} ({:.1}%) | {}/{} ({:.3}%)",
        switches.len(),
        quantile(50),
        quantile(90),
        report
            .switches
            .iter()
            .filter(|words| words.is_none())
            .count(),
        report.first_word_fixes,
        switches.len(),
        100.0 * report.first_word_fixes as f64 / switches.len().max(1) as f64,
        report.false_conversions,
        report.correct_words,
        100.0 * report.false_conversions as f64 / report.correct_words.max(1) as f64,
    );
}
