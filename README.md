# MovaSwitch

[![MovaSwitch turns ghbdsn into привіт as you type](docs/demo.gif)](video/out/mova-switch.mp4)

[![CI](https://github.com/Liniman/mova-switch/actions/workflows/ci.yml/badge.svg)](https://github.com/Liniman/mova-switch/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
![macOS 13+](https://img.shields.io/badge/macOS-13%2B-lightgrey.svg)

You typed `ghbdsn` and meant `привіт`. MovaSwitch rewrites the word and switches the keyboard layout, so you keep typing. It runs on your Mac and nowhere else.

## Install

You need macOS 13 or later on an Apple silicon Mac. Add the **U.S.** and **Ukrainian – PC** keyboards in **System Settings > Keyboard > Input Sources**.

```sh
curl -fsSL https://raw.githubusercontent.com/Liniman/mova-switch/main/install.sh | sh
```

Run the same line to update. The installer opens **Privacy & Security > Accessibility**. Turn on **MovaSwitch** there.

With Homebrew, run `brew install --HEAD liniman/tap/mova-switch`, then `mova-switch-install`. To build from a clone instead, install the Xcode Command Line Tools and [Rust](https://rustup.rs), then run `mac/install.sh`.

On Linux with Hyprland, build the `mova-switch` daemon instead; see [linux/README.md](linux/README.md).

To remove the app, run `curl -fsSL https://raw.githubusercontent.com/Liniman/mova-switch/main/uninstall.sh | sh`.

## Use

- **Type.** Clear mistakes are fixed at the next word boundary. If a short word is ambiguous, a later word in the same sentence can fix it too, including any punctuation and spaces between the words.
- **Tap Right Option** to undo the whole fix while the caret is still there. The same tap converts the word you just typed or the text you selected.
- **Undo a word twice** and MovaSwitch never converts that word again.
- **Click `МА` in the menu bar** to pause MovaSwitch or set it per app.

Retroactive fixes cover up to five words and 40 characters. The window closes at a sentence ending, a focus or caret change, a selection, or a paste. If the app cannot verify the caret, it leaves the earlier words alone. An ambiguous sentence can stay as typed.

## Languages

Ukrainian ↔ English, on the Apple **Ukrainian – PC** and **U.S.** layouts. No other language is supported.

## Privacy

- MovaSwitch makes no network connections. By default, the never-convert list is the only typed text it saves.
- Switching pauses while macOS Secure Input is on. The Learning Log also skips password controls reported by Accessibility, unrecognized controls, and apps that default to manual-only mode.
- **Learning Log** is off by default. You can turn it on in the menu to save individual decision words, both layout decodings, scores, the app’s bundle ID, and timestamps. It records automatic conversions, Right Option feedback, retroactive repairs with their span lengths, and kept words the dictionary recognizes. It can contain words from your messages and documents.
- With logging enabled, the app keeps up to two 1 MiB JSONL files under `~/Library/Application Support/MovaSwitch/`. **Clear Learning Log** deletes both.

To report a security problem, see [SECURITY.md](SECURITY.md).

## Learning report

From a checkout, run `./mova-switch-report` to count local failures, or pass it JSONL file paths to count a saved sample. Add `--send-to-jev` to classify them with the separate `jev` CLI from TypeSafe AI. That sends failure words, decodings, layout and scores to TypeSafe AI. Bundle IDs and timestamps stay on the machine. Supply the credential through `TYPESAFE_API_KEY` or set `MOVA_JEV_OP_REF` to a 1Password reference. The reporter reads a reference once per run.

The report shows counts and examples by class. Classifications below 0.65 confidence go into `needs-review`. Use representative synthetic examples from the classes to extend `data/eval/replay.tsv`, then run the replay. Keep personal log files and words from them outside the public repository.

## Accuracy

On held-out words, MovaSwitch wrongly rewrites 0.03% of correct words and catches 98% of wrong-layout words of four letters or more. To reproduce the numbers, run `cargo run --release -p engine --bin eval`. Run `cargo run --release -p engine --bin replay` for first-word fixes and time to switch. Run `cargo run --release -p engine --bin sentence_replay` for ambiguous openings and false conversions.

## Plans

- A notarized download
- Conversion while you are still typing the word
- Better handling of one- and two-letter words
- A documented way to add a language
- Intel Macs

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). The engine design is in [engine/ARCHITECTURE.md](engine/ARCHITECTURE.md) and the app design is in [mac/ARCHITECTURE.md](mac/ARCHITECTURE.md).

## License

The code is under the [MIT License](LICENSE). The word data in `data/` is under CC BY-SA 4.0. See [data/NOTICE.md](data/NOTICE.md).
