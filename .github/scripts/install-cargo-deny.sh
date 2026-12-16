#!/usr/bin/env bash
set -euo pipefail

version=0.22.2
release="cargo-deny-${version}-x86_64-unknown-linux-musl"
checksum=9f831cfb5d03a5093c0810091a7bd3b5e4724a1288cbe5718d8ce8cef2590adf
bash "$(dirname "$0")/install-pinned-tool.sh" \
  "https://github.com/EmbarkStudios/cargo-deny/releases/download/$version/$release.tar.gz" \
  "$checksum" "$release/cargo-deny"
