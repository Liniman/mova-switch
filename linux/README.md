# MovaSwitch for Hyprland

`mova-switch` fixes words typed in the wrong layout on Linux with Hyprland and the xkb `us`
and `ua` layouts. It uses the same engine as the macOS app.

## How it works

1. It reads your physical keyboards through evdev without grabbing them, so your keys reach
   the app as usual.
2. At each space or punctuation mark it asks the engine about the word.
3. To fix a word, it switches the layout through Hyprland's socket, deletes the word and the
   boundary with Backspace, and types both again through its own uinput keyboard
   (`MovaSwitch Virtual Keyboard`).

## Requirements

- Hyprland, with `kb_layout` containing `us` and `ua` (no variant).
- Your user in the `input` group, which can read `/dev/input/event*` and write `/dev/uinput`.

## Install

```sh
cargo build --release -p mova-switch-linux
install -m 755 target/release/mova-switch ~/.local/bin/mova-switch
install -m 644 linux/mova-switch.service ~/.config/systemd/user/mova-switch.service
systemctl --user daemon-reload
systemctl --user enable --now mova-switch.service
```

Run `mova-switch check` to see the keyboards and devices it would use. It types nothing.

## Use

- **Type.** Clear mistakes are fixed at the next space or punctuation mark. A short word that
  could be either language waits for the next word, which fixes both.
- **Tap Right Alt** on its own to undo the last fix. With nothing to undo, the tap converts
  the word you just typed. Undo the same word twice and it is never converted again.
- **Enter, Tab, a click, a shortcut, or a two-second pause** closes the window for fixes.
  Enter has already sent the message, so a one-word message is not fixed.
- In terminals and remote desktops, only the Right Alt tap converts. In password managers,
  nothing happens.

The never-convert list is `$STATE_DIRECTORY/exceptions.tsv`
(`~/.local/state/mova-switch/exceptions.tsv`).

## Settings

| Variable | Default | Meaning |
| --- | --- | --- |
| `MOVA_UNDO_KEY` | `rightalt` | `rightalt`, `rightctrl`, `rightshift`, `pause` or `none` |
| `MOVA_KEY_DELAY_US` | `500` | Pause after each typed key event, in microseconds |
| `MOVA_DRY_RUN` | unset | `1` logs each fix instead of making it |
| `MOVA_STATS` | `1` | `0` stops counting first words |
| `MOVA_LOG_WORDS` | unset | `1` also keeps each missed first word |

## First-word counts

MovaSwitch counts what happens to the first word of each message. A message starts after
Enter, a focus change, or 10 seconds without typing. `mova-switch stats` prints the last 7
days:

| Column | The first word |
| --- | --- |
| fixed now | converted at its own Space or punctuation |
| next word | converted together with the second word |
| later | converted together with a later word |
| not fixed | stayed, while a later word typed in the same layout was converted |
| undone | was converted, then you tapped the undo key |
| retyped | you erased it and typed in the other layout within 5 seconds |
| undo key | you tapped the undo key to convert it |
| kept | nothing hinted at a wrong layout |

Only daily counts are stored, in `first-words.tsv` next to the never-convert list (mode
0600, last 90 days). With `MOVA_LOG_WORDS=1`, missed words also go to `missed-words.tsv`.
Terminals, remote desktops and password managers are never counted or logged. Nothing is
sent anywhere; the service cannot open network sockets.

## Limits

- Keys you type while a fix is being typed can land between its keys.
- On xkb `ua`, the apostrophe is on the key left of `1` and `ґ` is above Enter. In US text, a
  fixed word that contains `` ` `` or `\` gets the other of the two.
- `switchxkblayout all` reports errors for keyboards that have one layout, such as a `wtype`
  keyboard, even though it switched the others. MovaSwitch checks the device list instead of
  the reply and switches the remaining keyboards by name.
