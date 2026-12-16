#!/bin/sh
# Try pssh against a local zsh behind simulated lag.
# Usage: tools/demo.sh [lag in ms, default 200]
set -eu

LAG_MS="${1:-200}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

# pssh finds its config through XDG_CONFIG_HOME, so point that at a temporary directory, and
# have the demo shell start with the caller's own value again.
if [ -n "${XDG_CONFIG_HOME-}" ]; then
  restore="\"XDG_CONFIG_HOME=$XDG_CONFIG_HOME\""
else
  restore='"-u", "XDG_CONFIG_HOME"'
fi

mkdir -p "$TMP/pssh"
cat > "$TMP/pssh/pssh.toml" <<EOF
predict = "always"
ssh = ["env", $restore, "python3", "$ROOT/tools/lag.py", "$LAG_MS", "--", "zsh"]
EOF

# Not `exec`: the trap above has to run when pssh exits.
XDG_CONFIG_HOME="$TMP" pssh
