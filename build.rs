// Embeds the short git commit hash as PSSH_GIT_HASH, when it can be found.
use std::path::Path;
use std::process::Command;

fn main() {
    // No rerun-if-changed lines on purpose: cargo then reruns this whenever any package file
    // changes, which keeps the hash fresh after new commits.
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    if let Some(hash) = vcs_info_hash(&dir).or_else(|| git_hash(&dir)) {
        println!("cargo:rustc-env=PSSH_GIT_HASH={hash}");
    }
}

/// crates.io packages carry the commit in .cargo_vcs_info.json: {"git":{"sha1":"<40 hex>"},...}
fn vcs_info_hash(dir: &str) -> Option<String> {
    let text = std::fs::read_to_string(Path::new(dir).join(".cargo_vcs_info.json")).ok()?;
    let rest = &text[text.find("\"sha1\"")? + 6..];
    let rest = &rest[rest.find('"')? + 1..];
    let sha = &rest[..rest.find('"')?];
    short(sha)
}

/// A git checkout (cargo install --git, or a local clone). Ignored if `dir` merely sits inside
/// some unrelated parent repository.
fn git_hash(dir: &str) -> Option<String> {
    let top = git(dir, &["rev-parse", "--show-toplevel"])?;
    let same = std::fs::canonicalize(&top).ok()? == std::fs::canonicalize(dir).ok()?;
    if !same {
        return None;
    }
    short(&git(dir, &["rev-parse", "HEAD"])?)
}

fn git(dir: &str, args: &[&str]) -> Option<String> {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8(out.stdout).ok()?.trim().to_string())
}

fn short(sha: &str) -> Option<String> {
    (sha.len() >= 7 && sha.bytes().all(|b| b.is_ascii_hexdigit())).then(|| sha[..7].to_string())
}
