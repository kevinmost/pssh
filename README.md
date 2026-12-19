# pssh

`ssh` with predictive local echo for laggy links. Run it exactly like `ssh` — every argument except `--version` is passed straight through to `ssh` untouched.

`pssh` spawns `ssh` in a PTY, passes all I/O through unchanged, and speculatively draws typed characters and line-editing actions (underlined) on the terminal before the remote echo arrives. Predicted keys: printable ASCII (`0x20..=0x7e`), Backspace (`0x7f`), Left/Right arrows (`ESC [ D`/`C` and `ESC O D`/`C`), `Ctrl+W`, and `Alt+Backspace`, including insertion and deletion in the middle of a line. Native terminal scrollback is preserved by undoing any active overlay before writing new server output.

## Install

With [cargo-binstall](https://github.com/cargo-bins/cargo-binstall), which downloads a prebuilt binary (macOS and Linux):

```sh
cargo binstall pssh
```

Or build from source:

```sh
cargo install pssh
```

Prebuilt binaries are also attached to each [GitHub release](https://github.com/kevinmost/pssh/releases).

Then set up your shell so that typing `ssh` runs `pssh` (recommended): see [Using it as `ssh`](#using-it-as-ssh) for zsh, bash, fish and nushell.

## Usage

```sh
pssh [ssh arguments...]
```

Examples:
- `pssh -t "$DEVBOX" "zmx attach a"`
- `./tools/demo.sh 200` (local laggy `zsh` demo via a temporary `pssh.toml`)

## Using it as `ssh`

To have `ssh` run `pssh` in your interactive shell, define a wrapper named `ssh` in your shell's startup file. Each wrapper below keeps the completion you already get for `ssh` (hosts and options). Scripts and other programs such as `git`, `scp` and `rsync` are unaffected, because they never see shell functions.

### zsh and bash

```sh
function ssh { pssh "$@"; }
```

Use a function rather than an alias: the shell then completes it as plain `ssh` with no extra setup, whereas zsh expands an alias before completing and `pssh` has no completion of its own. `command ssh` runs the real `ssh`.

### fish

In `~/.config/fish/config.fish`:

```fish
function ssh
    pssh $argv
end
```

fish looks up completions by command name, so the function keeps fish's `ssh` completions. `command ssh` runs the real `ssh`.

### nushell

In `config.nu`:

```nu
def "nu-complete ssh" [context: string] {
    let completer = $env.config.completions.external.completer?
    if $completer == null { return null }
    do $completer ($context | split row --regex '\s+')
}

def --wrapped ssh [...args: string@"nu-complete ssh"] { ^pssh ...$args }
```

Nushell has no `ssh` completion of its own. This forwards to your external completer (such as carapace) exactly as plain `ssh` would, and falls back to file completion if you have none. A plain `alias ssh = pssh` would ask the completer about `pssh` instead. `^ssh` runs the real `ssh`.

## Configuration

`pssh` has one flag of its own: `pssh --version` prints the pssh version and commit, followed by the output of `ssh -V`. Every other argument, including `-V`, goes to `ssh`. All configuration is via an optional TOML file at `$XDG_CONFIG_HOME/pssh/pssh.toml` (or `~/.config/pssh/pssh.toml` when `XDG_CONFIG_HOME` is unset or empty). If the file does not exist, defaults are used.

| Key | Type / Values | Default | Description |
|---|---|---|---|
| `predict` | `"adaptive"` \| `"always"` \| `"never"` | `"adaptive"` | Show underlined predictions when SRTT ≥ 16 ms; real echo below 16 ms |
| `word_style` | `"alnum"` \| `"space"` | `"alnum"` | Word-deletion boundary for `Ctrl+W` / `Alt+Backspace` (`alnum` matches zsh's bash word style; `space` matches bash's `Ctrl+W`) |
| `log` | string path | unset | Append timestamped debug events and a summary on exit (leading `~/` expands to `$HOME`) |
| `ssh` | string or array of strings | `["ssh"]` | Command to run instead of `ssh` (strings are split on ASCII whitespace) |
| `kitty_ssh` | string, array of strings, or `false` | `kitten ssh` inside kitty | Used instead of `ssh` for interactive sessions when `KITTY_WINDOW_ID` is set; defaults to `kitten ssh` when `kitten` is on `PATH` and `ssh` is unset; `false` disables |
| `reconnect` | boolean | `false` | Restart an interactive session after a dropped connection (exit status `255`) |
| `reconnect_gate_secs` | integer | `30` | Minimum uptime (seconds) of a session before reconnects are enabled |

Example `~/.config/pssh/pssh.toml`:

```toml
reconnect = true
```

If stdin or stdout is not a TTY, or the `ssh` arguments describe a non-interactive invocation (a remote command without `-t`, or flags like `-T`, `-N`, `-O`, `-G`, `-V`, `-f`, `-s`, `-Q`, `-W`, or `-o RequestTTY=no`), `pssh` skips the PTY/prediction loop and `exec`s the plain `ssh` command directly (bypassing `kitty_ssh`). If stderr is redirected (not a TTY), the child inherits stderr directly so `2>file` works.

## Reconnecting

Opt-in and new: with `reconnect = true`, if an interactive session that has been up for at least `reconnect_gate_secs` exits with `ssh`'s connection-error status (`255`), `pssh` prints a notice and re-runs the same command, backing off from `1s` up to `30s`. Press `Ctrl-C` during the wait to quit.

- Failures on the initial connection (before any session lasts `reconnect_gate_secs`) are not retried.
- `~.` also exits with `255`, so it triggers a reconnect too.
- Configure `ServerAliveInterval` and `ServerAliveCountMax` in `~/.ssh/config` so `ssh` notices a dead link. `pssh` never modifies `ssh`'s arguments.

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

## License

Copyright 2026 Kevin Most. Licensed under the [Apache License, Version 2.0](LICENSE).
