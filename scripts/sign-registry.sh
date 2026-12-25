#!/usr/bin/env bash
# Sign registry/harnesses.toml. Run after every edit; `agents registry update` rejects it otherwise.
# The private key never belongs in this repository or in CI.
set -euo pipefail

cd "$(dirname "$0")/.."
KEY="${AGENTS_SIGNING_KEY:-$HOME/.local/share/agents-signing/registry-ed25519.pem}"
OPENSSL="${OPENSSL:-openssl}" # macOS ships LibreSSL as /usr/bin/openssl, which cannot do this

"$OPENSSL" pkeyutl -sign -rawin -inkey "$KEY" -in registry/harnesses.toml \
  | "$OPENSSL" base64 -A > registry/harnesses.toml.sig
echo "Signed registry/harnesses.toml"
