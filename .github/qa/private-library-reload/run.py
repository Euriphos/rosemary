#!/usr/bin/env python3
"""Drive the guest at four barriers and sample the host mappings."""
import argparse
import os
from pathlib import Path
import selectors
import shutil
import subprocess
import sys
import tempfile

EXPECTED = {
    "open1": (1, 101, 102, 1, 0, 0, 0, 1, 0, 1),
    "close1": (0, 0, 0, 1, 0, 1, 0, 1, 1, 0),
    "open2": (2, 201, 202, 1, 1, 1, 0, 2, 1, 1),
    "close2": (0, 0, 0, 1, 1, 1, 1, 2, 2, 0),
}
FIELDS = "version first second ctor1 ctor2 dtor1 dtor2 add remove images".split()


def mappings(pid, addresses, inode):
    if sys.platform != "linux":
        return {}
    result = {}
    with open(f"/proc/{pid}/maps") as maps:
        rows = [line.rstrip().split(maxsplit=5) for line in maps]
    for key, address in addresses.items():
        matches = []
        for bounds, perms, offset, device, mapped_inode, *name in rows:
            start, end = (int(value, 16) for value in bounds.split("-"))
            if start <= address < end:
                matches.append(" ".join((bounds, perms, offset, device, mapped_inode, *name)))
        result[key] = matches
    result["file"] = [" ".join(row) for row in rows
                      if int(row[4]) == inode and len(row) == 6 and
                      "reload-current.dylib" in row[5]]
    return result


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--build", type=Path, default=Path("build"))
    parser.add_argument("runner", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    runner = args.runner[1:] if args.runner[:1] == ["--"] else args.runner
    build = args.build.resolve()
    failures = []
    with tempfile.TemporaryDirectory(prefix="library-reload-") as directory:
        current = Path(directory) / "reload-current.dylib"
        replacement = Path(directory) / "replacement.dylib"
        shutil.copy2(build / "reload-1.dylib", current)
        shutil.copy2(build / "reload-2.dylib", replacement)
        guest = subprocess.Popen([*runner, str(build / "guest"), str(current)],
                                 stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        try:
            selector = selectors.DefaultSelector()
            selector.register(guest.stdout, selectors.EVENT_READ)
            active_inode = current.stat().st_ino
            addresses_by_epoch = {}
            pending = b""
            for expected_stage, expected_fields in EXPECTED.items():
                while True:
                    if b"\n" not in pending:
                        if not selector.select(90):
                            raise RuntimeError(f"guest timed out at {expected_stage}")
                        chunk = os.read(guest.stdout.fileno(), 4096)
                        if not chunk:
                            raise RuntimeError(f"guest exited at {expected_stage}: {guest.wait()}")
                        pending += chunk
                        continue
                    line, pending = pending.split(b"\n", 1)
                    line = line.decode(errors="replace")
                    print(line, flush=True)
                    if line.startswith("stage="):
                        break
                values = dict(item.split("=", 1) for item in line.split())
                if values["stage"] != expected_stage:
                    raise RuntimeError(f"unexpected stage {values['stage']}")
                actual = tuple(int(values[key]) for key in FIELDS)
                if actual != expected_fields:
                    failures.append(f"{expected_stage}: {actual} expected {expected_fields}")
                addresses = {key: int(values[key], 16) if values[key] != "(nil)" else 0
                             for key in ("code", "data", "header")}
                logical_present = expected_stage.startswith("open")
                if logical_present:
                    addresses_by_epoch[expected_stage] = addresses
                    if not all(addresses.values()):
                        failures.append(f"{expected_stage}: absent address")
                actual_maps = mappings(int(values["pid"]), addresses, active_inode)
                for key, mapped_rows in actual_maps.items():
                    print(f"maps stage={expected_stage} subject={key} inode={active_inode} "
                          f"value={mapped_rows}", flush=True)
                    if key != "file" and bool(mapped_rows) != logical_present:
                        failures.append(f"{expected_stage}: physical {key} {bool(mapped_rows)}")
                    if key == "file" and mapped_rows and not logical_present:
                        failures.append(f"{expected_stage}: closed inode still mapped")
                if expected_stage == "close1":
                    os.replace(replacement, current)
                    replacement_inode = current.stat().st_ino
                    if replacement_inode == active_inode:
                        raise RuntimeError("replacement inode is unchanged")
                    print(f"replace old_inode={active_inode} new_inode={replacement_inode}", flush=True)
                    active_inode = replacement_inode
                guest.stdin.write(b"x")
                guest.stdin.flush()
            if guest.wait(timeout=15):
                failures.append(f"guest exit={guest.returncode}")
            print("equal_open_addresses=" + ",".join(
                key for key in ("code", "data", "header")
                if addresses_by_epoch["open1"][key] and
                addresses_by_epoch["open1"][key] == addresses_by_epoch["open2"][key]))
        finally:
            if guest.poll() is None:
                guest.kill()
                guest.wait()
    for failure in failures:
        print(f"FAIL {failure}")
    return bool(failures)


if __name__ == "__main__":
    sys.exit(main())
