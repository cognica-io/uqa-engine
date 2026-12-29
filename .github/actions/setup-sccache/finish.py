#
# Unified Query Algebra
#
# Copyright (c) 2023-2026 Cognica, Inc.
#

"""Report the job's compiler cache and check that only Rust used it."""

import json
import os
from pathlib import Path
import subprocess


# Each local request has its own budget so a stalled report still leaves time to stop the server.
COMMAND_TIMEOUT_SECONDS = 30


def finish():
    # Setup or checkout can fail before Cargo starts the job server.
    if not Path(os.environ["SCCACHE_SERVER_UDS"]).is_socket():
        return
    try:
        report = subprocess.run(
            ["sccache", "--show-stats", "--stats-format", "json"],
            check=True, stdout=subprocess.PIPE, timeout=COMMAND_TIMEOUT_SECONDS,
        )
    finally:
        subprocess.run(["sccache", "--stop-server"], check=True, timeout=COMMAND_TIMEOUT_SECONDS)
    stats = json.loads(report.stdout)["stats"]
    for metric in ("cache_hits", "cache_misses", "cache_errors"):
        for language, count in stats[metric]["counts"].items():
            if count and language != "Rust":
                raise SystemExit(f"Unexpected compiler cache activity for {language} ({metric}={count})")


if __name__ == "__main__":
    finish()
