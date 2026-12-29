#!/usr/bin/env python3
"""Runs one test binary and kills it, with everything it started, if it takes too long.

Cargo calls this through `CARGO_TARGET_<triple>_RUNNER`. With `cargo test --no-fail-fast` a hung test then costs a few
minutes and the other test files still run. The test harness has already printed the names of the slow tests.
"""
import os
import signal
import subprocess
import sys

# Seconds. The library's own tests take about 7 minutes on GitHub's Mac, every other file under 3.
LIMIT = 300
LIMIT_UNIT = 900


def main(argv):
    name = os.path.basename(argv[0])
    limit = int(os.environ.get("TEST_TIME_LIMIT") or (LIMIT_UNIT if name.startswith("pelago-") else LIMIT))
    child = subprocess.Popen(argv, start_new_session=True)
    try:
        code = child.wait(timeout=limit)
    except subprocess.TimeoutExpired:
        os.killpg(child.pid, signal.SIGKILL)
        child.wait()
        print(f"error: {name} ran for more than {limit} s and was killed", file=sys.stderr, flush=True)
        return 124
    return code if code >= 0 else 128 - code


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
