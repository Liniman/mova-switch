use engine::{Action, DecisionContext, LayoutId, Separator, Session, SessionEvent};

const CASES: &str = include_str!("../../../data/eval/sentences.tsv");

fn main() {
    let mut resolved = 0;
    let mut leads = 0;
    let mut false_conversions = 0;
    let mut correct_words = 0;
    let mut held = Vec::new();

    for row in CASES
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
    {
        let mut fields = row.splitn(3, '\t');
        let mut active = match fields.next().unwrap() {
            "us" => LayoutId::Us,
            "ukrainian-pc" => LayoutId::UkrainianPc,
            _ => panic!("invalid layout"),
        };
        let lead_words: usize = fields.next().unwrap().parse().unwrap();
        let expected = fields.next().unwrap();
        let intended = if expected
            .chars()
            .any(|ch| ('\u{400}'..='\u{4ff}').contains(&ch))
        {
            LayoutId::UkrainianPc
        } else {
            LayoutId::Us
        };
        let mut session = Session::default();
        let mut actual = String::new();
        let mut case_held = 0;
        for ch in expected.chars() {
            if ch.is_alphabetic() {
                let stroke = intended.layout().keystrokes_for(&ch.to_string()).unwrap()[0];
                session.handle(SessionEvent::Key {
                    stroke,
                    current_layout: active,
                });
                actual.push(active.layout().render_key(stroke));
            } else {
                let result = session.handle(SessionEvent::Separator {
                    current_layout: active,
                    context: DecisionContext::default(),
                    separator: match ch {
                        ' ' => Separator::Space,
                        '.' | '!' | '?' | '\n' => Separator::SentenceEnd,
                        mark => Separator::Punctuation(mark),
                    },
                    retroactive: true,
                });
                if let Some(Action::Rewrite {
                    delete_chars,
                    insert_text,
                    switch_to,
                    ..
                }) = result
                {
                    let offset = actual.char_indices().nth_back(delete_chars - 1).unwrap().0;
                    actual.truncate(offset);
                    actual.push_str(&insert_text);
                    active = switch_to;
                }
                actual.push(ch);
                case_held = case_held.max(session.undecided_words());
            }
        }

        let words = |text: &str| -> Vec<String> {
            text.split(|ch: char| !ch.is_alphabetic())
                .filter(|w| !w.is_empty())
                .map(str::to_owned)
                .collect()
        };
        let actual_words = words(&actual);
        let expected_words = words(expected);
        assert_eq!(
            actual_words.len(),
            expected_words.len(),
            "word count for {expected:?}"
        );
        if lead_words > 0 {
            leads += lead_words;
            resolved += actual_words
                .iter()
                .zip(&expected_words)
                .take(lead_words)
                .filter(|(actual, expected)| actual == expected)
                .count();
            held.push(case_held);
            if actual != expected {
                println!("{expected:?} -> {actual:?}");
            }
        } else {
            correct_words += expected_words.len();
            false_conversions += actual_words
                .iter()
                .zip(&expected_words)
                .filter(|(actual, expected)| actual != expected)
                .count();
        }
    }
    held.sort_unstable();
    println!(
        "ambiguous leading words resolved: {resolved}/{leads} ({:.1}%)",
        100.0 * resolved as f64 / leads as f64
    );
    println!(
        "words held pending, median of per-sentence peaks: {}",
        held[(held.len() - 1) / 2]
    );
    println!("false conversions in correct-layout sentences: {false_conversions}/{correct_words}");
    assert!(
        resolved * 100 >= leads * 90,
        "fewer than 90% of ambiguous leads resolved"
    );
    assert_eq!(
        false_conversions, 0,
        "false conversion in the sentence replay"
    );
}
