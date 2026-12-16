# pssh

`ssh` with predictive local echo for laggy links. Run it exactly like `ssh` — every argument is passed straight through to `ssh` untouched.

`pssh` spawns `ssh` in a PTY, passes all I/O through unchanged, and speculatively draws typed characters and line-editing actions (underlined) on the terminal before the remote echo arrives. Predicted keys: printable ASCII (`0x20..=0x7e`), Backspace (`0x7f`), Left/Right arrows (`ESC [ D`/`C` and `ESC O D`/`C`), `Ctrl+W`, and `Alt+Backspace`, including insertion and deletion in the middle of a line. Native terminal scrollback is preserved by undoing any active overlay before writing new server output.

## Usage

```sh
pssh [ssh arguments...]
```

Examples:
- `pssh -t "$DEVBOX" "zmx attach a"`
- `PSSH_PREDICT=always PSSH_SSH="python3 tools/lag.py 200 -- zsh" pssh`

## Environment Variables

`pssh` has no flags of its own. All configuration is via environment variables:

| Variable | Values | Default | Description |
|---|---|---|---|
| `PSSH_PREDICT` | `adaptive` \| `always` \| `never` | `adaptive` | Show underlined predictions when SRTT ≥ 16 ms; real echo below 16 ms |
| `PSSH_WORD_STYLE` | `alnum` \| `space` | `alnum` | Word-deletion boundary for `Ctrl+W` / `Alt+Backspace` (`alnum` matches zsh's bash word style; `space` matches bash's `Ctrl+W`) |
| `PSSH_LOG` | file path | unset | Append timestamped debug events and a summary on exit |
| `PSSH_SSH` | command string | `ssh` | Command to run instead of `ssh`, split on whitespace (e.g. `kitten ssh`) |

If stdin or stdout is not a TTY, `pssh` `exec`s the underlying `ssh` command directly. If stderr is redirected (not a TTY), the child inherits stderr directly so `2>file` works.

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
cargo install --path .                # installs to ~/.cargo/bin/pssh
```
