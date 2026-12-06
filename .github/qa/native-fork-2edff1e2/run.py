import os
from pathlib import Path
import signal
import subprocess
import sys
import time


def signal_group(pgid, sig):
    try:
        os.killpg(pgid, sig)
    except ProcessLookupError:
        pass


def run_case(mode, build, log):
    command = [build / "guest", mode, build / "libhold.dylib", build / "libindependent.dylib"]
    started = time.monotonic()
    with log.open("wb") as output:
        child = subprocess.Popen(
            command, cwd=build, stdout=output, stderr=subprocess.STDOUT, start_new_session=True,
        )
        try:
            exit_code = child.wait(timeout=8)
            outcome = "passed" if exit_code == 0 else "failed"
        except subprocess.TimeoutExpired:
            outcome = "timeout"
        finally:
            signal_group(child.pid, signal.SIGTERM)
            try:
                child.wait(timeout=1)
            except subprocess.TimeoutExpired:
                pass
            signal_group(child.pid, signal.SIGKILL)
            exit_code = child.wait()
    return outcome, exit_code, time.monotonic() - started


results = Path(sys.argv[1]).resolve()
build = results / "build"
failed = False
with (results / "cases.tsv").open("w", buffering=1) as cases:
    header = "mode\ttrial\toutcome\tprocess_exit\telapsed_seconds"
    print(header, file=cases)
    print(header, flush=True)
    for trial in range(1, 7):
        for mode in ("nested", "foreign"):
            outcome, code, elapsed = run_case(mode, build, results / f"{mode}-{trial}.log")
            row = f"{mode}\t{trial}\t{outcome}\t{code}\t{elapsed:.3f}"
            print(row, file=cases)
            print(row, flush=True)
            failed |= outcome != "passed"
sys.exit(failed)
