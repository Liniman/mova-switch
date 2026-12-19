# C API reference

`include/mova_engine.h` is the complete shell interface. The crate builds a static library and a dynamic library.

Create one `MovaEngine` per input stream. Every call on a handle must come from one thread at a time.

## Events

| Call | When the shell sends it |
| --- | --- |
| `mova_engine_key` | A key that belongs to a word: its rendering is a letter in either layout. Pass the `MovaPhysicalKey` position, never an OS key code. |
| `mova_engine_edit` | Backspace, Forward Delete or an arrow inside the current word. The word is then never converted. |
| `mova_engine_boundary` | Before the shell lets Space, Return, Tab or a sentence mark reach the application. Set `is_space` to 1 only for a plain Space. |
| `mova_engine_undo` | The user pressed the undo key right after a conversion. |
| `mova_engine_convert` | The user pressed the convert key with no conversion to undo. |
| `mova_engine_reset` | Focus change, click, Escape, a Command or Control chord, a pause between words, or anything else that makes the buffered text stale. |

## Actions

A result with kind `MOVA_ACTION_REWRITE` asks the shell to switch the input source to `switch_to`, delete `delete_chars` characters, and type `insert_utf8`. The inserted text always has one character per buffered keystroke, so a shell can replay the original keys instead of inserting text.

`span` says what the deletion covers. `MOVA_SPAN_CURRENT_WORD` means the word is the last text in the document. `MOVA_SPAN_WORD_AND_BOUNDARY` means the boundary key the user typed sits after the word. The shell deletes one more character for it and sends that key again after the replay. For a rewrite returned by `mova_engine_boundary`, the shell has held the boundary key back, so it deletes only the word and sends the boundary once.

`insert_utf8` stays valid until the next mutating call on the same handle. `MOVA_ACTION_ERROR` means a null handle or an invalid enum value.

## Sentence-aware rewrites

`mova_engine_sentence_boundary` accepts the literal separator. Space, comma, colon and semicolon can extend a pending run. Period, exclamation mark, question mark and Return end the sentence. Pass zero for other boundaries. Set `retroactive` when the host can verify the caret in the same focused field with no active selection. When a physical key can be punctuation in one layout and a letter in the other, `mova_engine_punctuation_is_separator` can check the buffered word.

The action’s `undecided_words` reports how many finished words the engine still holds. The shell retains that suffix with its separators. In a rewrite, `rider_count` counts the carried words, `delete_chars` counts all characters replaced including those separators, and `word_offset` is the trigger word's byte offset in `insert_utf8`. A sentence-aware retroactive rewrite spans up to five words and 40 characters. Undo uses the same span. The legacy `mova_engine_boundary` API continues to carry up to three words separated by single spaces.

## Learning

The first undo of an automatic conversion only reverts it. The second undo of the same word in the same session sets `learned_exception`. The shell should then persist the bytes of `insert_utf8` from `word_offset` on, with layout `switch_to`, and load them on the next launch with `mova_engine_add_exception`. Carried short words are never learned. First strikes stay in memory. Undoing a manual conversion never teaches an exception.

For opt-in diagnostics, call `mova_engine_inspect_word` before the boundary or a manual conversion. The read-only result gives the predicted boundary verdict, score for each layout, dictionary frequencies, and a rare-bigram flag. The function returns no strings and does not change undo state. `MOVA_DECISION_UNAVAILABLE` covers missing, edited, or oversized words.

Call `mova_engine_free` once for each handle returned by `mova_engine_new`.
