use std::{slice, str};

use engine::{
    ffi::{
        mova_engine_boundary, mova_engine_convert, mova_engine_edit, mova_engine_free,
        mova_engine_inspect_word, mova_engine_key, mova_engine_new, mova_engine_reset,
        mova_engine_undo, MovaAction, MovaActionKind, MovaEngine,
    },
    LayoutId, Span,
};

#[test]
fn c_api_rewrites_and_undoes_a_word() {
    let handle = mova_engine_new();
    assert!(!handle.is_null());
    type_word(handle, LayoutId::UkrainianPc, "привіт");

    let rewrite = unsafe { mova_engine_boundary(handle, LayoutId::Us as u8, 0, 1) };
    assert_eq!(rewrite.kind, MovaActionKind::Rewrite);
    assert_eq!(rewrite.span, Span::WordAndBoundary as u8);
    assert_eq!(rewrite.delete_chars, 6);
    assert_eq!(action_text(&rewrite), "привіт");
    assert_eq!(rewrite.switch_to, LayoutId::UkrainianPc as u8);

    let undo = unsafe { mova_engine_undo(handle) };
    assert_eq!(undo.kind, MovaActionKind::Rewrite);
    assert_eq!(undo.delete_chars, 6);
    assert_eq!(action_text(&undo), "ghbdsn");
    assert_eq!(undo.switch_to, LayoutId::Us as u8);
    assert_eq!(undo.learned_exception, 0);

    unsafe { mova_engine_free(handle) };
}

#[test]
fn c_api_carries_short_words_and_points_learning_at_the_long_word() {
    let handle = mova_engine_new();
    for learned in [0, 1] {
        type_word(handle, LayoutId::UkrainianPc, "а");
        let kept = unsafe { mova_engine_boundary(handle, LayoutId::Us as u8, 0, 1) };
        assert_eq!(kept.kind, MovaActionKind::None);
        assert_eq!(kept.undecided_words, 1);

        type_word(handle, LayoutId::UkrainianPc, "потім");
        let rewrite = unsafe { mova_engine_boundary(handle, LayoutId::Us as u8, 0, 1) };
        assert_eq!(rewrite.kind, MovaActionKind::Rewrite);
        assert_eq!(rewrite.delete_chars, 7);
        assert_eq!(action_text(&rewrite), "а потім");
        assert_eq!(rewrite.rider_count, 1);
        assert_eq!(rewrite.word_offset, "а ".len());
        assert_eq!(rewrite.undecided_words, 0);

        let undo = unsafe { mova_engine_undo(handle) };
        assert_eq!(undo.delete_chars, 7);
        assert_eq!(action_text(&undo), "f gjnsv");
        assert_eq!(undo.rider_count, 1);
        assert_eq!(&action_text(&undo)[undo.word_offset..], "gjnsv");
        assert_eq!(undo.learned_exception, learned);
        unsafe { mova_engine_reset(handle) };
    }
    unsafe { mova_engine_free(handle) };
}

#[test]
fn c_api_edit_blocks_and_convert_forces() {
    let handle = mova_engine_new();
    type_word(handle, LayoutId::UkrainianPc, "привіт");
    assert_eq!(
        unsafe { mova_engine_edit(handle) }.kind,
        MovaActionKind::None
    );
    assert_eq!(
        unsafe { mova_engine_boundary(handle, LayoutId::Us as u8, 0, 1) }.kind,
        MovaActionKind::None
    );

    type_word(handle, LayoutId::Us, "hello");
    let convert = unsafe { mova_engine_convert(handle) };
    assert_eq!(convert.kind, MovaActionKind::Rewrite);
    assert_eq!(convert.span, Span::CurrentWord as u8);
    assert_eq!(action_text(&convert), "руддщ");
    unsafe { mova_engine_free(handle) };
}

#[test]
fn c_api_inspects_only_the_buffered_word_without_changing_the_decision() {
    let handle = mova_engine_new();
    let us = LayoutId::Us as u8;
    unsafe {
        assert_eq!(mova_engine_inspect_word(handle, us, 0).verdict, 0);
        type_word(handle, LayoutId::UkrainianPc, "що");
        let info = mova_engine_inspect_word(handle, us, 0);
        assert_eq!(info.verdict, 1);
        assert_eq!(info.core_length, 2);
        assert_eq!(info.current.rare_pair, 1);
        assert_ne!(info.target.frequency, 0);
        assert!(info.target.ngram > info.current.ngram);
        let rewrite = mova_engine_boundary(handle, us, 0, 1);
        assert_eq!(rewrite.kind, MovaActionKind::Rewrite);
        assert_eq!(rewrite.confidence, info.confidence);
        assert_eq!(mova_engine_inspect_word(handle, us, 0).verdict, 0);
        assert_eq!(action_text(&rewrite), "що");

        type_word(handle, LayoutId::Us, "hello");
        mova_engine_edit(handle);
        assert_eq!(mova_engine_inspect_word(handle, us, 0).verdict, 0);
        mova_engine_free(handle);
    }
}

#[test]
fn c_api_distinguishes_sentence_period_from_ukrainian_letter() {
    use engine::ffi::{mova_engine_punctuation_is_separator, mova_engine_sentence_boundary};
    use engine::PhysicalKey;

    let handle = mova_engine_new();
    let us = LayoutId::Us as u8;
    let ua = LayoutId::UkrainianPc as u8;
    let period = PhysicalKey::Period as u8;
    unsafe {
        type_word(handle, LayoutId::UkrainianPc, "дяку");
        assert_eq!(
            mova_engine_punctuation_is_separator(handle, us, period, 0),
            0
        );
        mova_engine_key(handle, period, 0, us);
        let action = mova_engine_sentence_boundary(handle, us, 0, '!' as u32, 1);
        assert_eq!(action_text(&action), "дякую");

        mova_engine_reset(handle);
        for stroke in LayoutId::Us.layout().keystrokes_for("switching").unwrap() {
            mova_engine_key(handle, stroke.key as u8, u8::from(stroke.shift), ua);
        }
        assert_eq!(
            mova_engine_punctuation_is_separator(handle, ua, period, 0),
            1
        );
        let action = mova_engine_sentence_boundary(handle, ua, 0, '.' as u32, 1);
        assert_eq!(action_text(&action), "switching");
        mova_engine_free(handle);
    }
}

#[test]
fn c_api_keeps_a_deferred_comma_when_completing_the_word() {
    use engine::ffi::{mova_engine_punctuation_is_separator, mova_engine_sentence_boundary};
    use engine::PhysicalKey;

    let handle = mova_engine_new();
    let us = LayoutId::Us as u8;
    let comma = PhysicalKey::Comma as u8;
    unsafe {
        type_word(handle, LayoutId::UkrainianPc, "та");
        // The same stroke can continue the Ukrainian word "табір".
        assert_eq!(
            mova_engine_punctuation_is_separator(handle, us, comma, 0),
            0
        );
        mova_engine_key(handle, comma, 0, us);
        let kept = mova_engine_sentence_boundary(handle, us, 0, ' ' as u32, 1);
        assert_eq!(kept.undecided_words, 1);
        type_word(handle, LayoutId::UkrainianPc, "привіт");
        let retro = mova_engine_sentence_boundary(handle, us, 0, '.' as u32, 1);
        assert_eq!(retro.rider_count, 1);
        assert_eq!(action_text(&retro), "та, привіт");
        let undo = mova_engine_undo(handle);
        assert_eq!(action_text(&undo), "nf, ghbdsn");
        mova_engine_reset(handle);
        type_word(handle, LayoutId::UkrainianPc, "табір");
        let full_word = mova_engine_sentence_boundary(handle, us, 0, ' ' as u32, 1);
        assert_eq!(action_text(&full_word), "табір");
        mova_engine_free(handle);
    }
}

#[test]
fn c_api_rejects_invalid_values_and_null_handles() {
    let handle = mova_engine_new();
    let action = unsafe { mova_engine_key(handle, 200, 0, LayoutId::Us as u8) };
    assert_eq!(action.kind, MovaActionKind::Error);
    let action = unsafe { mova_engine_boundary(handle, 9, 0, 1) };
    assert_eq!(action.kind, MovaActionKind::Error);
    let action = unsafe { mova_engine_undo(std::ptr::null_mut()) };
    assert_eq!(action.kind, MovaActionKind::Error);
    unsafe { mova_engine_free(handle) };
}

fn type_word(handle: *mut MovaEngine, intended: LayoutId, word: &str) {
    for stroke in intended.layout().keystrokes_for(word).unwrap() {
        let action = unsafe {
            mova_engine_key(
                handle,
                stroke.key as u8,
                u8::from(stroke.shift),
                LayoutId::Us as u8,
            )
        };
        assert_eq!(action.kind, MovaActionKind::None);
    }
}

fn action_text(action: &MovaAction) -> &str {
    let bytes = unsafe { slice::from_raw_parts(action.insert_utf8, action.insert_len) };
    str::from_utf8(bytes).unwrap()
}
