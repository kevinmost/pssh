#!/bin/sh
set -eu

LAG_MS="${1:-200}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

mkdir -p "$TMP/pssh"
cat > "$TMP/pssh/pssh.toml" <<EOF
predict = "always"
ssh = ["python3", "$ROOT/tools/lag.py", "$LAG_MS", "--", "zsh"]
EOF

XDG_CONFIG_HOME="$TMP" exec pssh
