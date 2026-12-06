"""Measure compatibility API cases on macOS and save the exact Intel Mach-O probes."""
import hashlib
import json
from pathlib import Path
import plistlib
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
CASES = (
    ("bundle", "control"),
    ("bundle", "guarded"),
    ("bundle", "direct"),
    ("ports", "construction"),
    ("ports", "moved-context"),
    ("ports", "empty-set"), ("events", "all"), ("other", "touch"), ("extra", "all"),
    ("colors", "light"), ("colors", "dark"), ("colors","catalog-light"), ("colors","catalog-dark"), ("icc","profile"),
    *(("appkit", mode) for mode in ("colors-light", "colors-dark", "workspace", "uti", "order", "nested", "reentrant1", "reentrant2", "implicit-flush", "implicit-commit", "implicit-runloop", "setting-flush", "setting-commit", "setting-runloop","pending","accepted-past","rejected-past","nested-completion","worker-completion","getter","set-twice","set-nil","inner-drain","setter-in-phase1","setter-in-phase5","phase5-values")),
    *(("display",name) for name in ("gray","notifications","proxy","layer","views")),
    ("keyview","directions"), ("keyview","responders"), ("errorlog","lifecycle"), ("keychain","registration"), ("globals","address"),
    *(("looprefs",mode) for mode in ("worker","worker-ns","main","main-ns","main-get","main-both","main-prime","data")),
    *(("review",case) for case in ("mask","links","implicit-worker","observer-worker")),
    ("loops","identity"), ("loops","ordered"), ("loops","thread-perform"),
    *(("loops",case) for case in ("timer-manual","timer-scheduled","timer-manual-repeat","empty-mode","exit-pending","cf-autorelease","exit-retained")),
    ("media","extension-types"), ("media","rational"), ("media","aliases"), ("media","constructor"), ("media","aperture"), ("media","key"),
    *(("media", case) for case in ("encode-unknown","encode-required","encode-optional","encode-default","encode-zero","encode-negative")),
    *(("bitmap", case) for case in ("raw","theme-light","theme-dark","theme-large-dark","theme-large-light","padded","outside","odd")),
)


def make_bundle(path):
    resources = path / "Contents" / "Resources"
    resources.mkdir(parents=True)
    metadata = {
        "CFBundleIdentifier": "org.example.RosemaryParityProbe",
        "CFBundleName": "Probe",
        "CFBundlePackageType": "BNDL",
        "CFBundleInfoDictionaryVersion": "6.0",
        "CFBundleVersion": "1",
        "CFBundleDevelopmentRegion": "en",
        "CFBundleLocalizations": ["en", "de"],
    }
    (path / "Contents" / "Info.plist").write_bytes(plistlib.dumps(metadata))
    for kind in ("Probe.framework","Flat.bundle"):
        sibling=path.parent/kind
        resource_root=sibling/'Resources'
        localized=resource_root/'de.lproj'
        localized.mkdir(parents=True)
        (resource_root/'Info.plist').write_bytes(plistlib.dumps({**metadata,"CFBundleIdentifier": "org.example."+("Frame" if kind.endswith("framework") else "Flat"),"CFBundlePackageType":"FMWK" if kind.endswith("framework") else "BNDL"}))
        (localized/'collide.txt').write_text('localized')
        (sibling/'collide.txt').write_text('flat')

    for relative in (
        "Docs/shared.txt", "Docs/collision.txt", "de.lproj/Docs/collision.txt",
        "de.lproj/Docs/title.txt", "en.lproj/Docs/title.txt", "en.lproj/Docs/only-en.txt",
        "de.lproj/Single/one.txt", "de.lproj/Docs/Nested/key.txt", "Base.lproj/Docs/base.txt",
        "de.lproj/Docs/variant.txt", "de.lproj/Docs/variant-macos.txt",
    ):
        item = resources / relative
        item.parent.mkdir(parents=True, exist_ok=True)
        item.write_text(relative + "\n")


def sha256(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def command_text(command):
    return subprocess.check_output(command, text=True).strip()


def observe(command, timeout=30):
    try:
        proc = subprocess.run(command, capture_output=True, timeout=timeout)
        return {"exit": proc.returncode, "stdout": proc.stdout.decode(errors="replace"),
                "stderr": proc.stderr.decode(errors="replace")}
    except subprocess.TimeoutExpired as exc:
        return {"exit": "timeout", "stdout": (exc.stdout or b"").decode(errors="replace"),
                "stderr": (exc.stderr or b"").decode(errors="replace")}


def main():
    out = Path(sys.argv[1]).resolve()
    out.mkdir()
    host = {key: command_text(cmd) for key, cmd in (
        ("os", ["sw_vers", "-productVersion"]), ("build", ["sw_vers", "-buildVersion"]),
        ("arch", ["uname", "-m"]), ("kernel", ["uname", "-r"]),
        ("sdk", ["xcrun", "--sdk", "macosx", "--show-sdk-version"]),
        ("compiler", ["xcrun", "clang", "--version"]),
    )}
    print(json.dumps(host, indent=2), flush=True)
    for name, file, flags in (("bundle", "bundle.m", ["-framework", "Foundation"]),
                              ("ports", "ports.c", []), ("events", "events.c", []),
                              ("extra", "extra.m", ["-framework", "Foundation"]), ("other","touch.c",[]),
                              ("colors", "colors.m", ["-framework", "AppKit", "-framework", "Foundation"]),
                              ("appkit","appkit.m",["-framework","AppKit","-framework","Foundation","-framework","QuartzCore","-framework","CoreServices","-framework","CoreFoundation","-fblocks"]),
                              ("icc","icc.m",["-framework","CoreGraphics","-framework","CoreFoundation"]),
                              ("display","display.m",["-framework","AppKit","-framework","CoreFoundation","-framework","QuartzCore","-framework","SystemConfiguration"]),
                              ("keyview","keyview.m",["-framework","AppKit"]),
                              ("errorlog","errorlog.c",[]),
                              ("looprefs","looprefs.m",["-framework","Foundation","-framework","CoreFoundation"]),
                              ("review","review.m",["-framework","AppKit","-framework","CoreFoundation","-framework","QuartzCore"]),
                              ("globals","globals.m",["-framework","Foundation","-framework","CoreFoundation","-framework","CoreGraphics"]),
                              ("keychain","keychain.c",["-framework","Security","-framework","CoreFoundation"]),
                              ("loops","loops.m",["-framework","Foundation","-framework","CoreFoundation"]),
                              ("bitmap","bitmap.m",["-framework","AppKit","-framework","Carbon","-framework","CoreGraphics"]),
                              ("media","media.m",["-framework","Foundation","-framework","CoreMedia","-framework","CoreFoundation","-framework","CoreVideo","-framework","VideoToolbox"])):
        command = ["xcrun", "--sdk", "macosx", "clang", "-arch", "x86_64",
                   "-mmacosx-version-min=10.15", "-O1", "-Wall", "-Wextra",
                   str(HERE / file), *flags, "-o", str(out / name)]
        subprocess.run(command, check=True)
    rows = []
    with tempfile.TemporaryDirectory() as working:
        bundle = Path(working).resolve() / "Probe.bundle"
        make_bundle(bundle)
        for name, case in CASES:
            binary = out / name
            extra_args = [str(bundle)] if name in ("extra","bundle") else []
            if name not in ("extra","events"):
                extra_args.append(case)
            command = [str(binary), *extra_args]
            observation = observe(command)
            rows.append({"probe": name, "case": case, "binary_sha256": sha256(binary), **observation})
            print(name, case, "exit", observation["exit"], flush=True)
            print(observation["stdout"], end="", flush=True)
            if observation["stderr"]:
                print(observation["stderr"], file=sys.stderr, end="", flush=True)
    (out / "observations.json").write_text(json.dumps({"host": host, "cases": rows}, indent=2) + "\n")
    # Keep every recorded return value. The comparison itself belongs to the caller.
    if host["arch"] != "x86_64" or any(row["exit"] != 0 for row in rows):
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
