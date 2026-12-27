#!/usr/bin/env bash
set -euo pipefail

source=$1
checksum=$2
member=$3
export_archive=${4:-}
tool="${member##*/}"
cache="$RUNNER_TOOL_CACHE/$tool"
mkdir -p "$cache"
staging=$(mktemp -d "$cache/.install.XXXXXX")
archive="$staging/download.tar.gz"
cached="$cache/$checksum.tar.gz"
trap 'rm -f "$archive"; rmdir "$staging"' EXIT

verified() {
  printf '%s  %s\n' "$checksum" "$archive" | shasum -a 256 --check --status
}

download() {
  local attempt status remaining deadline=$((SECONDS + 540))
  : > "$archive"
  for attempt in 1 2 3; do
    remaining=$((deadline - SECONDS))
    if ((remaining <= 0)); then
      echo "$tool download exceeded the nine-minute transfer budget" >&2
      return 28
    fi
    status=0
    curl --fail --silent --show-error --location --continue-at - \
      --connect-timeout 30 --speed-limit 1024 --speed-time 60 --max-time "$remaining" \
      --output "$archive" "$source" || status=$?
    if verified; then return 0; fi
    if [[ "$status" == 0 ]]; then
      echo "Downloaded $tool archive failed SHA-256 verification" >&2
      return 1
    fi
    if [[ "$attempt" == 3 ]]; then return "$status"; fi
    # A server that does not support the requested range needs a fresh transfer.
    case "$status" in 33|36) : > "$archive" ;; esac
    sleep "$attempt"
  done
}

publish=false
if [[ "$source" == /* ]]; then
  cp "$source" "$archive"
  if ! verified; then
    echo "Supplied $tool archive failed SHA-256 verification" >&2
    exit 1
  fi
elif [[ -f "$cached" ]] && cp "$cached" "$archive" && verified; then
  echo "Using the verified $tool archive from the runner tool cache"
else
  download
  publish=true
fi

directory=$(mktemp -d "$RUNNER_TEMP/$tool.XXXXXX")
tar -xzf "$archive" -C "$directory" "$member"
executable="$directory/$member"
test -f "$executable" && test -x "$executable" || {
  echo "Missing executable $member in verified release" >&2
  exit 1
}
if [[ -n "$export_archive" ]]; then
  cp "$archive" "$export_archive"
fi
if [[ "$publish" == true ]]; then
  # Readers see only a complete archive, even when jobs share the tool cache.
  mv -f "$archive" "$cached"
fi
printf '%s\n' "$(dirname "$executable")" >> "$GITHUB_PATH"
