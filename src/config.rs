use crate::engine::{PredictMode, WordStyle};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use toml::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub predict: PredictMode,
    pub word_style: WordStyle,
    pub log: Option<PathBuf>,
    pub ssh: Vec<String>,
    pub passthrough_ssh: Vec<String>,
    pub kitty_auto: bool,
    pub reconnect: bool,
    pub reconnect_gate_secs: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            predict: PredictMode::Adaptive,
            word_style: WordStyle::Alnum,
            log: None,
            ssh: vec!["ssh".to_string()],
            passthrough_ssh: vec!["ssh".to_string()],
            kitty_auto: false,
            reconnect: false,
            reconnect_gate_secs: 30,
        }
    }
}

/// Returns the path to `pssh.toml` from `$XDG_CONFIG_HOME` or `$HOME/.config`.
pub fn config_path(xdg_config_home: Option<&str>, home: Option<&str>) -> Option<PathBuf> {
    if let Some(xdg) = xdg_config_home.filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(xdg).join("pssh").join("pssh.toml"));
    }
    home.filter(|v| !v.is_empty())
        .map(|h| PathBuf::from(h).join(".config").join("pssh").join("pssh.toml"))
}

fn parse_predict(val: &Value) -> Result<PredictMode, String> {
    let s = val
        .as_str()
        .ok_or_else(|| format!("`predict` must be a string, got {}", val.type_str()))?;
    match s {
        "adaptive" => Ok(PredictMode::Adaptive),
        "always" => Ok(PredictMode::Always),
        "never" => Ok(PredictMode::Never),
        _ => Err(format!(
            "invalid `predict` value {s:?} (expected \"adaptive\", \"always\", or \"never\")"
        )),
    }
}

fn parse_word_style(val: &Value) -> Result<WordStyle, String> {
    let s = val
        .as_str()
        .ok_or_else(|| format!("`word_style` must be a string, got {}", val.type_str()))?;
    match s {
        "alnum" => Ok(WordStyle::Alnum),
        "space" => Ok(WordStyle::Space),
        _ => Err(format!(
            "invalid `word_style` value {s:?} (expected \"alnum\" or \"space\")"
        )),
    }
}

fn parse_log_path(val: &Value, home: Option<&str>) -> Result<PathBuf, String> {
    let s = val
        .as_str()
        .ok_or_else(|| format!("`log` must be a string, got {}", val.type_str()))?;
    if s.is_empty() {
        return Err("`log` must not be empty".to_string());
    }
    if let Some(rest) = s.strip_prefix("~/") {
        let h = home
            .filter(|v| !v.is_empty())
            .ok_or_else(|| "cannot expand `~/` in `log`: HOME is not set".to_string())?;
        return Ok(PathBuf::from(h).join(rest));
    }
    if s == "~" {
        let h = home
            .filter(|v| !v.is_empty())
            .ok_or_else(|| "cannot expand `~` in `log`: HOME is not set".to_string())?;
        return Ok(PathBuf::from(h));
    }
    Ok(PathBuf::from(s))
}

fn parse_command(key: &str, val: &Value) -> Result<Vec<String>, String> {
    let args: Vec<String> = if let Some(s) = val.as_str() {
        s.split_ascii_whitespace().map(ToString::to_string).collect()
    } else if let Some(arr) = val.as_array() {
        let mut out = Vec::with_capacity(arr.len());
        for (i, item) in arr.iter().enumerate() {
            let s = item.as_str().ok_or_else(|| {
                format!(
                    "`{key}[{i}]` must be a string, got {}",
                    item.type_str()
                )
            })?;
            out.push(s.to_string());
        }
        out
    } else {
        return Err(format!(
            "`{key}` must be a string or array of strings, got {}",
            val.type_str()
        ));
    };

    if args.is_empty() || args[0].is_empty() {
        return Err(format!("`{key}` command must not be empty"));
    }
    Ok(args)
}

/// Parses TOML config text into [`Settings`].
pub fn parse(text: &str, home: Option<&str>, in_kitty: bool) -> Result<Settings, String> {
    let table: toml::Table = text.parse().map_err(|e| format!("invalid TOML: {e}"))?;
    let mut settings = Settings::default();
    let mut ssh_cmd: Option<Vec<String>> = None;
    let mut kitty_ssh_cmd: Option<Vec<String>> = None;
    let mut kitty_disabled = false;

    for (key, val) in &table {
        match key.as_str() {
            "predict" => settings.predict = parse_predict(val)?,
            "word_style" => settings.word_style = parse_word_style(val)?,
            "log" => settings.log = Some(parse_log_path(val, home)?),
            "ssh" => ssh_cmd = Some(parse_command("ssh", val)?),
            "kitty_ssh" => {
                if val.as_bool() == Some(false) {
                    kitty_disabled = true;
                } else {
                    kitty_ssh_cmd = Some(parse_command("kitty_ssh", val)?);
                }
            }
            "reconnect" => {
                settings.reconnect = val.as_bool().ok_or_else(|| {
                    format!("`reconnect` must be a boolean, got {}", val.type_str())
                })?;
            }
            "reconnect_gate_secs" => {
                let n = val.as_integer().ok_or_else(|| {
                    format!(
                        "`reconnect_gate_secs` must be a non-negative integer, got {}",
                        val.type_str()
                    )
                })?;
                if n < 0 {
                    return Err(format!(
                        "`reconnect_gate_secs` must be a non-negative integer, got {n}"
                    ));
                }
                settings.reconnect_gate_secs = n as u64;
            }
            _ => return Err(format!("unknown key `{key}`")),
        }
    }

    settings.kitty_auto = in_kitty && !kitty_disabled && kitty_ssh_cmd.is_none() && ssh_cmd.is_none();

    if let Some(cmd) = &ssh_cmd {
        settings.passthrough_ssh = cmd.clone();
    }
    if in_kitty {
        if let Some(cmd) = kitty_ssh_cmd.or(ssh_cmd) {
            settings.ssh = cmd;
        }
    } else if let Some(cmd) = ssh_cmd {
        settings.ssh = cmd;
    }

    Ok(settings)
}

/// Loads [`Settings`] from `path`, returning defaults if the file does not exist.
pub fn load(path: &Path, home: Option<&str>, in_kitty: bool) -> Result<Settings, String> {
    let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == ErrorKind::NotFound => return parse("", home, in_kitty),
        Err(e) => return Err(format!("pssh: {}: {e}", path.display())),
    };
    parse(&text, home, in_kitty).map_err(|e| format!("pssh: {}: {e}", path.display()))
}

/// Returns `false` when `args` clearly describe a non-interactive `ssh` invocation
/// (e.g. a remote command without `-t`, or flags like `-T`, `-N`, `-O`, `-G`, `-V`,
/// `-f`, `-s`, `-Q`, `-W`), so `pssh` can `exec` plain `ssh` directly.
pub fn is_interactive_ssh(args: &[String]) -> bool {
    const ARG_OPTS: &[u8] = b"BbcDEeFIiJLlmOoPpQRSWw";
    const NON_INTERACTIVE_OPTS: &[u8] = b"NGVfsOQW";

    let mut tty_override: Option<bool> = None;
    let mut saw_destination = false;
    let mut has_remote_cmd = false;
    let mut i = 0;

    let parse_o = |opt: &str, tty_override: &mut Option<bool>| {
        let trimmed = opt.trim();
        let mut parts = trimmed.splitn(2, |c: char| c == '=' || c.is_ascii_whitespace());
        let key = parts.next().unwrap_or("");
        let val = parts.next().unwrap_or("").trim();
        if key.eq_ignore_ascii_case("requesttty") {
            if val.eq_ignore_ascii_case("yes") || val.eq_ignore_ascii_case("force") {
                *tty_override = Some(true);
            } else if val.eq_ignore_ascii_case("no") || val.eq_ignore_ascii_case("none") {
                *tty_override = Some(false);
            } else if val.eq_ignore_ascii_case("auto") {
                *tty_override = None;
            }
        }
    };

    while i < args.len() {
        let arg = &args[i];
        if saw_destination {
            has_remote_cmd = true;
            break;
        }
        if arg == "--" {
            if i + 2 < args.len() {
                has_remote_cmd = true;
            }
            break;
        }
        if arg.starts_with("--") {
            // Not a standard OpenSSH option; ignore without consuming next arg.
            i += 1;
            continue;
        }
        if arg.starts_with('-') && arg.len() > 1 {
            let bytes = arg.as_bytes();
            let mut j = 1;
            while j < bytes.len() {
                let ch = bytes[j];
                if NON_INTERACTIVE_OPTS.contains(&ch) {
                    return false;
                }
                if ch == b't' {
                    tty_override = Some(true);
                } else if ch == b'T' {
                    tty_override = Some(false);
                }
                if ARG_OPTS.contains(&ch) {
                    let opt_val = if j + 1 < bytes.len() {
                        &arg[j + 1..]
                    } else if i + 1 < args.len() {
                        i += 1;
                        args[i].as_str()
                    } else {
                        ""
                    };
                    if ch == b'o' {
                        parse_o(opt_val, &mut tty_override);
                    }
                    break;
                }
                j += 1;
            }
            i += 1;
            continue;
        }
        saw_destination = true;
        i += 1;
    }

    match tty_override {
        Some(b) => b,
        None => !has_remote_cmd,
    }
}
