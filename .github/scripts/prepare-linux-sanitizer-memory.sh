#!/usr/bin/env bash
#
# Unified Query Algebra
#
# Copyright (c) 2023-2026 Cognica, Inc.
#

set -euo pipefail

# An instrumented SQL build has exceeded 18 GiB. Reserve room for the compiler and the hosted runner.
required_mib=$((24 * 1024))
capacity_mib=$(awk '/^(MemTotal|SwapTotal):/ { kib += $2 } END { printf "%d", kib / 1024 }' /proc/meminfo)
if (( capacity_mib < required_mib )); then
  swapfile=$(sudo mktemp "${RUNNER_TEMP}/uqa-sanitizer-swap.XXXXXXXX")
  # The kernel uses the first page for the swap header.
  sudo fallocate -l "$((required_mib - capacity_mib + 1))M" "$swapfile"
  sudo mkswap "$swapfile"
  sudo swapon "$swapfile"
fi
free --mebi
