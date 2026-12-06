# Private x86_64 library lifetime fixture

Build on Intel macOS with the installed Xcode command-line tools.

```sh
./build.sh
./run.sh build | tee apple.log
```

The same sources build on Linux with clang and ld64.lld. The Linux build uses
a linker-only libSystem export table, which the guest's runtime resolves as
`/usr/lib/libSystem.B.dylib`. Use a prepared x86_64 Rosemary prefix.

```sh
./build.sh
./run.sh build env ROSEMARY_PREFIX=/absolute/prefix ROSEMARY_PREFIX_SETUP=fail \
  ROSEMARY_SERVER=off ROSEMARY_AOT_BACKGROUND=0 ROSEMARY_OBJC=builtin \
  ROSEMARY_LIBC=builtin /absolute/rosemary run --native | tee rosemary.log
diff -u apple.log rosemary.log
```

With a pipe, enable `set -o pipefail` to propagate a fixture failure. Each
case starts a new process. The runner executes all eight cases and reports a
failure if any assertion fails. Outputs contain logical masks and callback
counts and stay independent of mapped addresses.

The linear graph is root → middle → leaf. The diamond adds root → side → leaf
and separately opens other → leaf. The diamond also opens the already carried
leaf through a symlink and verifies that the address agrees with the symbol
actually bound inside middle. It closes the root, the other parent, and the
direct alias handle in succession. Constructor and destructor counts come
from executable-owned counters updated by each real library.

Each graph has four modes. The selected image is queried while loaded through
both its canonical name and symlink. The fixture checks its enumerated Mach-O
header, a callable export, exact post-close enumeration, and destructor counts.

| Mode | Linear after closing root | Diamond after closing all three handles |
| --- | --- | --- |
| none | empty | empty |
| root | root, middle, leaf | root, middle, side, leaf |
| middle | middle, leaf | middle, leaf |
| leaf | leaf | leaf |

The diamond temporarily retains other and leaf after closing root, and retains
leaf through the independently opened alias after closing other. The fixture
uses passive image enumeration for post-close visibility and calls only exports
from retained images.

Transfer files for a runner build: `build.sh`, `run.sh`, `guest.c`, `node.c`,
and optionally the Linux-only `system-stub.c`. Build output and the local
smoke prefix are disposable.
