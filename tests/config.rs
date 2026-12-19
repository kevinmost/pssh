use pssh::config::{config_path, is_interactive_ssh, load, parse, Settings};
use pssh::engine::{PredictMode, WordStyle};
use std::path::PathBuf;

#[test]
fn defaults_from_empty_toml() {
    assert_eq!(parse("", Some("/home/u"), false).unwrap(), Settings::default());
}

#[test]
fn all_keys_parsed() {
    let toml = r#"
predict = "always"
word_style = "space"
log = "/tmp/pssh.log"
ssh = "myssh -p 2222"
kitty_ssh = "kitten ssh"
"#;
    let s = parse(toml, Some("/home/u"), false).unwrap();
    assert_eq!(s.predict, PredictMode::Always);
    assert_eq!(s.word_style, WordStyle::Space);
    assert_eq!(s.log, Some(PathBuf::from("/tmp/pssh.log")));
    assert_eq!(s.ssh, vec!["myssh", "-p", "2222"]);
}

#[test]
fn array_command_preserves_spaces_inside_elements() {
    let toml = r#"ssh = ["sh", "-c", "echo hello world"]"#;
    let s = parse(toml, None, false).unwrap();
    assert_eq!(s.ssh, vec!["sh", "-c", "echo hello world"]);
}

#[test]
fn kitty_ssh_used_only_when_in_kitty() {
    let toml = r#"
ssh = "plain-ssh"
kitty_ssh = ["kitten", "ssh"]
"#;
    let normal = parse(toml, None, false).unwrap();
    assert_eq!(normal.ssh, vec!["plain-ssh"]);

    let kitty = parse(toml, None, true).unwrap();
    assert_eq!(kitty.ssh, vec!["kitten", "ssh"]);
    assert_eq!(kitty.passthrough_ssh, vec!["plain-ssh"]);

    let kitty_default_only = parse(r#"kitty_ssh = "kitten ssh""#, None, false).unwrap();
    assert_eq!(kitty_default_only.ssh, vec!["ssh"]);
    assert_eq!(kitty_default_only.passthrough_ssh, vec!["ssh"]);

    let kitty_default_in = parse(r#"kitty_ssh = "kitten ssh""#, None, true).unwrap();
    assert_eq!(kitty_default_in.ssh, vec!["kitten", "ssh"]);
    assert_eq!(kitty_default_in.passthrough_ssh, vec!["ssh"]);
}

#[test]
fn log_expands_tilde_slash() {
    let s = parse(r#"log = "~/logs/pssh.log""#, Some("/Users/kmost"), false).unwrap();
    assert_eq!(s.log, Some(PathBuf::from("/Users/kmost/logs/pssh.log")));
}

#[test]
fn rejects_unknown_key() {
    let err = parse(r#"colour = "red""#, None, false).unwrap_err();
    assert!(err.contains("unknown key `colour`"), "got: {err}");
}

#[test]
fn rejects_wrong_types() {
    let err = parse("predict = 123", None, false).unwrap_err();
    assert!(err.contains("`predict` must be a string"), "got: {err}");

    let err = parse("ssh = [1, 2]", None, false).unwrap_err();
    assert!(err.contains("`ssh[0]` must be a string"), "got: {err}");

    let err = parse("kitty_ssh = true", None, false).unwrap_err();
    assert!(
        err.contains("`kitty_ssh` must be a string or array of strings"),
        "got: {err}"
    );
}

#[test]
fn rejects_bad_enum_values_and_empty_commands() {
    let err = parse(r#"predict = "bogus""#, None, false).unwrap_err();
    assert!(err.contains("invalid `predict` value"), "got: {err}");

    let err = parse(r#"word_style = "camel""#, None, false).unwrap_err();
    assert!(err.contains("invalid `word_style` value"), "got: {err}");

    let err = parse(r#"ssh = """#, None, false).unwrap_err();
    assert!(err.contains("`ssh` command must not be empty"), "got: {err}");

    let err = parse(r#"ssh = []"#, None, false).unwrap_err();
    assert!(err.contains("`ssh` command must not be empty"), "got: {err}");
}

#[test]
fn config_path_resolution() {
    assert_eq!(
        config_path(Some("/tmp/xdg"), Some("/Users/u")),
        Some(PathBuf::from("/tmp/xdg/pssh/pssh.toml"))
    );
    assert_eq!(
        config_path(Some(""), Some("/Users/u")),
        Some(PathBuf::from("/Users/u/.config/pssh/pssh.toml"))
    );
    assert_eq!(
        config_path(None, Some("/Users/u")),
        Some(PathBuf::from("/Users/u/.config/pssh/pssh.toml"))
    );
    assert_eq!(config_path(None, None), None);
}

#[test]
fn load_missing_file_returns_defaults() {
    let missing = PathBuf::from("/tmp/definitely-missing-pssh-config-12345/pssh.toml");
    assert_eq!(load(&missing, Some("/Users/u"), false).unwrap(), Settings::default());
}

fn svec(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

#[test]
fn interactive_ssh_detection() {
    for args in [
        &[][..],
        &["host"],
        &["-p", "2222", "user@host"],
        &["-p2222", "host"],
        &["-t", "host", "zmx attach a"],
        &["-vt", "host", "zsh"],
        &["-o", "RequestTTY=yes", "host", "cmd"],
        &["-oRequestTTY=force", "host", "cmd"],
        &["--", "host"],
        &["--predict", "-t", "host"],
        &["-c", "exit 7"],
    ] {
        assert!(is_interactive_ssh(&svec(args)), "expected interactive: {args:?}");
    }

    for args in [
        &["host", "zmx list"][..],
        &["host", "ls", "-t"],
        &["-T", "host"],
        &["-vT", "host"],
        &["-N", "-L", "8080:localhost:80", "host"],
        &["-O", "check", "host"],
        &["-vOcheck", "host"],
        &["-G", "host"],
        &["-V"],
        &["-f", "host", "sleep", "10"],
        &["-s", "host", "sftp"],
        &["-Q", "cipher"],
        &["-W", "host:22", "jump"],
        &["-o", "RequestTTY=no", "host"],
        &["--", "host", "uname"],
    ] {
        assert!(
            !is_interactive_ssh(&svec(args)),
            "expected non-interactive: {args:?}"
        );
    }
}

#[test]
fn kitty_auto_detection() {
    let s = parse("", None, true).unwrap();
    assert!(s.kitty_auto);
    assert_eq!(s.ssh, vec!["ssh"]);

    assert!(!parse("", None, false).unwrap().kitty_auto);
    assert!(!parse(r#"ssh = "x""#, None, true).unwrap().kitty_auto);

    let k = parse(r#"kitty_ssh = "k""#, None, true).unwrap();
    assert!(!k.kitty_auto);
    assert_eq!(k.ssh, vec!["k"]);

    let off = parse("kitty_ssh = false", None, true).unwrap();
    assert!(!off.kitty_auto);
    assert_eq!(off.ssh, vec!["ssh"]);

    let off_with_ssh = parse("ssh = \"x\"\nkitty_ssh = false", None, true).unwrap();
    assert!(!off_with_ssh.kitty_auto);
    assert_eq!(off_with_ssh.ssh, vec!["x"]);
}

#[test]
fn reconnect_settings() {
    let d = parse("", None, false).unwrap();
    assert!(!d.reconnect);
    assert_eq!(d.reconnect_gate_secs, 30);

    let s = parse("reconnect = true\nreconnect_gate_secs = 5", None, false).unwrap();
    assert!(s.reconnect);
    assert_eq!(s.reconnect_gate_secs, 5);

    assert!(parse(r#"reconnect = "yes""#, None, false)
        .unwrap_err()
        .contains("`reconnect` must be a boolean"));
    assert!(parse("reconnect_gate_secs = -1", None, false)
        .unwrap_err()
        .contains("`reconnect_gate_secs` must be a non-negative integer"));
}
