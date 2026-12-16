# pecho

A prototype laptop-side predictive local echo wrapper for interactive terminal commands (e.g. `ssh -t $DEVBOX "zmx attach a"`).

`pecho` spawns the wrapped command in a PTY, passes all I/O through unchanged, and speculatively draws typed characters and line-editing actions on the terminal before the remote echo arrives. Predicted keys: printable ASCII (`0x20..=0x7e`), Backspace (`0x7f`), Left/Right arrows (`ESC [ D`/`C` and `ESC O D`/`C`), `Ctrl+W`, and `Alt+Backspace`, including insertion and deletion in the middle of a line. It preserves native terminal scrollback by undoing any active overlay before writing new server output.

## Usage

```sh
pecho [flags] [--] <cmd> [args...]
```

Examples:
- `pecho ssh -t "$DEVBOX" "zmx attach a"`
- `pecho --predict always -- python3 tools/lag.py 200 -- zsh`

## Flags & Environment Variables

- `--predict adaptive|always|never` (`PECHO_PREDICT`, default `adaptive`): show predictions when the smoothed round-trip time is ≥ 16 ms (one frame); below that the real echo is used.
- `--underline always|never` (`PECHO_UNDERLINE`, default `always`): predicted characters are underlined until confirmed.
- `--word-style alnum|space` (`PECHO_WORD_STYLE`, default `alnum`): word-deletion boundary for `Ctrl+W` / `Alt+Backspace` (`alnum` matches zsh's bash word style; `space` matches bash's `Ctrl+W`).
- `--log PATH` (`PECHO_LOG`): append timestamped debug events and a summary on exit.

If stdin or stdout is not a TTY, `pecho` `exec`s the wrapped command directly. If stderr is redirected (not a TTY), the child inherits stderr directly so `2>file` works.

## Known Limitations

- Predicts printable ASCII (`0x20..=0x7e`), Backspace, Left/Right, `Ctrl+W`, and `Alt+Backspace` only.
- The first key after Enter, Tab, or any other non-predicted key is hidden until one echo confirms the epoch (to avoid echoing passwords).
- Right arrow is not predicted at the end of the typed text (so autosuggestions aren't mispredicted).
- No prediction on lines containing wide characters near the edit, or in the last two columns of the terminal.
- Terminal resize resets prediction.
- Cell restore on undo does not preserve strikethrough, hyperlinks, or underline color.
- Uses blocking writes to the PTY master.

## Build and test

```sh
cargo build --release
cargo test
cargo build && python3 tools/e2e.py   # end-to-end pty tests, use the debug build
cargo install --path .                # installs to ~/.cargo/bin
```
