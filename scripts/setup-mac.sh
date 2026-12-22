#!/bin/bash
# Instala o que falta pelo Homebrew e compila o servidor.
set -euo pipefail
cd "$(dirname "$0")/.."

if ! command -v brew >/dev/null; then
  echo "Instale antes o Homebrew: https://brew.sh" >&2
  exit 1
fi
command -v cargo >/dev/null || brew install rust
command -v ffmpeg >/dev/null || brew install ffmpeg
command -v node >/dev/null || brew install node

(cd html-host && npm run setup)
cargo build --release

cat <<'FIM'

Pronto. Para conferir a instalação:   node scripts/smoke-test.mjs
Para rodar:                           ./target/release/casparcg-rs

Para a saída NDI, instale também o runtime: brew install --cask libndi
FIM
