# pecho

A prototype laptop-side predictive local echo wrapper for interactive terminal commands (e.g. `ssh -t $DEVBOX "zmx attach a"`).

`pecho` spawns the wrapped command in a PTY, passes all I/O through unchanged, and speculatively draws typed ASCII characters and backspaces on the terminal before the remote echo arrives. It preserves native terminal scrollback by undoing any active overlay before writing new server output.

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
- `--log PATH` (`PECHO_LOG`): append timestamped debug events and a summary on exit.

If stdin or stdout is not a TTY, `pecho` `exec`s the wrapped command directly.

## Known Limitations

- ASCII printable characters (`0x20..=0x7e`) and Backspace (`0x7f`) only.
- The first key after Enter, Tab, arrow keys, or other non-predicted input is hidden until one echo confirms the epoch (to avoid echoing passwords).
- No prediction in the last two columns of the terminal.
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
