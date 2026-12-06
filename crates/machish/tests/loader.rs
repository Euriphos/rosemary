#![cfg(all(feature = "std", feature = "arch-x86_64"))]

mod common;

use std::path::PathBuf;
use std::process::Command;

use machish::loader::{LoadPolicy, Loader};
use machish::memory::{AddressSpace, BufferSpace};
use machish::namespace::FsDylibSource;
use machish::resolve::{NativeDylibProvider, SymbolProvider, SyntheticDylib, eager_binding_shims};
use machish::spec::arch::X86_64;

const MAIN_SRC: &str = r#"
#include <stdio.h>
extern int mathish_add(int, int);
extern int mathish_scale;
int main(void) {
    printf("%d\n", mathish_add(2, 3) * mathish_scale);
    return 0;
}
"#;

const LIB_SRC: &str = r#"
int mathish_scale = 7;
int mathish_add(int a, int b) { return a + b; }
"#;

/// Build `main` + `@rpath/libmath.dylib` in a private directory, returning
/// `(main path, main bytes)`. `None` if the toolchain cannot do it.
fn build_program(name: &str) -> Option<(PathBuf, Vec<u8>)> {
    if !common::can_build_x86_64() {
        return None;
    }
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    std::fs::create_dir_all(&dir).ok()?;

    let lib_src = dir.join("math.c");
    let lib_out = dir.join("libmath.dylib");
    std::fs::write(&lib_src, LIB_SRC).ok()?;
    let ok = Command::new("cc")
        .args([
            "-arch",
            "x86_64",
            "-dynamiclib",
            "-install_name",
            "@rpath/libmath.dylib",
            "-o",
        ])
        .arg(&lib_out)
        .arg(&lib_src)
        .status()
        .ok()?
        .success();
    if !ok {
        return None;
    }

    let main_src = dir.join("main.c");
    let main_out = dir.join("main");
    std::fs::write(&main_src, MAIN_SRC).ok()?;
    let ok = Command::new("cc")
        .args(["-arch", "x86_64", "-Wl,-rpath,@loader_path", "-o"])
        .arg(&main_out)
        .arg(&main_src)
        .arg(&lib_out)
        .status()
        .ok()?
        .success();
    if !ok {
        return None;
    }

    let bytes = std::fs::read(&main_out).ok()?;
    Some((main_out, bytes))
}

#[test]
fn a_bundled_dylib_satisfies_the_executables_import() {
    let Some((path, bytes)) = build_program("loader_rpath") else {
        skip!("cc -arch x86_64 unavailable")
    };

    let mut mem = BufferSpace::new(0x1_0000_0000);
    let mut source = FsDylibSource::new();
    let shims = eager_binding_shims();
    let native = NativeDylibProvider::system();
    let providers: [&dyn SymbolProvider; 2] = [&shims, &native];

    let report = Loader::new(X86_64)
        .link_with(
            &bytes,
            path.to_str().unwrap(),
            &mut mem,
            &mut source,
            &providers,
        )
        .unwrap();

    // Two images: the executable and the dylib `@rpath` found next to it.
    assert_eq!(
        report.images.len(),
        2,
        "expected main + libmath, got {:?}",
        report
            .images
            .iter()
            .map(|i| i.name.as_str())
            .collect::<Vec<_>>()
    );
    assert!(report.images[1].name.contains("libmath"));

    // `mathish_add` must be bound, and bound to an address *inside libmath*,
    // not to anything the host provider dredged up.
    let add = report
        .bindings()
        .find(|b| b.symbol == "_mathish_add")
        .expect("_mathish_add was never bound");
    let lib = &report.images[1];
    let lib_end = lib
        .segments
        .iter()
        .map(|s| s.vmaddr + s.vmsize)
        .max()
        .unwrap();
    assert!(
        (lib.base..lib_end).contains(&add.resolved),
        "_mathish_add resolved to {:#x}, outside libmath [{:#x}, {:#x})",
        add.resolved,
        lib.base,
        lib_end
    );

    // And the data export too, which goes through a different slot kind.
    let scale = report
        .bindings()
        .find(|b| b.symbol == "_mathish_scale")
        .expect("_mathish_scale was never bound");
    assert!((lib.base..lib_end).contains(&scale.resolved));

    // Nothing left unresolved anywhere.
    report
        .require_all_resolved()
        .unwrap_or_else(|e| panic!("{e}"));
}

#[test]
fn system_libraries_are_declined_by_the_filesystem_source_and_answered_natively() {
    let Some((path, bytes)) = build_program("loader_system") else {
        skip!("cc -arch x86_64 unavailable")
    };

    let mut mem = BufferSpace::new(0x1_0000_0000);
    let mut source = FsDylibSource::new();
    let shims = eager_binding_shims();
    let native = NativeDylibProvider::system();
    let providers: [&dyn SymbolProvider; 2] = [&shims, &native];

    let report = Loader::new(X86_64)
        .link_with(
            &bytes,
            path.to_str().unwrap(),
            &mut mem,
            &mut source,
            &providers,
        )
        .unwrap();

    // libSystem is a dependency, and it is *not* among the loaded images -
    // it was declined, exactly as intended, and satisfied symbol by symbol.
    assert!(
        !report.images.iter().any(|i| i.name.contains("libSystem")),
        "/usr/lib should never be mapped from disk"
    );
    let printf = report
        .bindings()
        .find(|b| b.symbol == "_printf")
        .expect("no _printf binding");
    assert_eq!(
        printf.library.as_deref(),
        Some("/usr/lib/libSystem.B.dylib")
    );
    assert!(
        printf.resolved != 0,
        "_printf should have resolved natively"
    );

    // A host address, not a guest one: the point of the whole design.
    let main = &report.images[0];
    let main_end = main
        .segments
        .iter()
        .map(|s| s.vmaddr + s.vmsize)
        .max()
        .unwrap();
    assert!(
        !(main.base..main_end).contains(&printf.resolved),
        "_printf resolved inside the guest image"
    );
}

#[test]
fn the_dylib_is_actually_mapped_and_its_code_readable() {
    let Some((path, bytes)) = build_program("loader_mapped") else {
        skip!("cc -arch x86_64 unavailable")
    };

    let mut mem = BufferSpace::new(0x1_0000_0000);
    let mut source = FsDylibSource::new();
    let native = NativeDylibProvider::system();
    let shims = eager_binding_shims();
    let providers: [&dyn SymbolProvider; 2] = [&shims, &native];

    let report = Loader::new(X86_64)
        .link_with(
            &bytes,
            path.to_str().unwrap(),
            &mut mem,
            &mut source,
            &providers,
        )
        .unwrap();

    // The binding says `_mathish_add` lives at this address; the mapped bytes
    // there must be the function the compiler emitted, not zeroes. Reading a
    // nonzero first instruction is enough to distinguish "mapped" from
    // "reserved and never written".
    let add = report
        .bindings()
        .find(|b| b.symbol == "_mathish_add")
        .unwrap();
    let mut code = [0u8; 8];
    mem.read(add.resolved, &mut code).unwrap();
    assert_ne!(code, [0u8; 8], "libmath's __TEXT was never copied in");

    // The two images must not overlap.
    let a = &report.images[0];
    let b = &report.images[1];
    let a_end = a
        .segments
        .iter()
        .map(|s| s.vmaddr + s.vmsize)
        .max()
        .unwrap();
    let b_end = b
        .segments
        .iter()
        .map(|s| s.vmaddr + s.vmsize)
        .max()
        .unwrap();
    assert!(
        a_end <= b.base || b_end <= a.base,
        "the two images overlap in the address space"
    );
}

#[test]
fn dependency_loading_can_be_turned_off() {
    let Some((path, bytes)) = build_program("loader_nodeps") else {
        skip!("cc -arch x86_64 unavailable")
    };

    let mut mem = BufferSpace::new(0x1_0000_0000);
    let policy = LoadPolicy {
        load_dependencies: false,
        ..LoadPolicy::default()
    };
    let native = NativeDylibProvider::system();
    let shims = eager_binding_shims();
    let providers: [&dyn SymbolProvider; 2] = [&shims, &native];

    let report = Loader::with_policy(X86_64, policy)
        .link(&bytes, path.to_str().unwrap(), &mut mem, &providers)
        .unwrap();

    assert_eq!(report.images.len(), 1);
    // `_mathish_add` has nowhere to come from now, and must be reported as
    // missing rather than quietly bound to something.
    assert!(
        report.images[0]
            .hard_missing()
            .any(|m| m.symbol == "_mathish_add"),
        "_mathish_add should be unresolvable without libmath"
    );
    assert!(report.require_all_resolved().is_err());
}

#[test]
fn a_strict_policy_fails_the_link_on_a_missing_symbol() {
    let Some((path, bytes)) = build_program("loader_strict") else {
        skip!("cc -arch x86_64 unavailable")
    };

    let mut mem = BufferSpace::new(0x1_0000_0000);
    let policy = LoadPolicy {
        load_dependencies: false,
        require_all_symbols: true,
        ..LoadPolicy::default()
    };
    let providers: [&dyn SymbolProvider; 0] = [];

    let err = Loader::with_policy(X86_64, policy)
        .link(&bytes, path.to_str().unwrap(), &mut mem, &providers)
        .unwrap_err();
    // The message names one symbol and counts the rest, rather than stopping at
    // the first one decoded.
    let machish::Error::UnresolvedSymbol(msg) = err else {
        panic!("expected UnresolvedSymbol, got {err}")
    };
    assert!(
        msg.contains("more"),
        "expected a summary of several missing symbols, got {msg:?}"
    );
}

#[test]
fn a_shim_can_take_priority_over_a_bundled_dylib() {
    // Provider order is the mechanism, and the loaded-image namespace comes
    // first by design - so overriding a bundled export needs the *namespace*
    // not to contain it. This checks the complementary case: a symbol the
    // bundled dylib does not export still reaches the caller's shims.
    let Some((path, bytes)) = build_program("loader_shim") else {
        skip!("cc -arch x86_64 unavailable")
    };

    let mut mem = BufferSpace::new(0x1_0000_0000);
    let mut source = FsDylibSource::new();
    let mut shim = SyntheticDylib::new("shims");
    shim.flat(true)
        .define_fn("_printf", 0x1234_5678 as *const ());
    let shims = eager_binding_shims();
    let native = NativeDylibProvider::system();
    let providers: [&dyn SymbolProvider; 3] = [&shim, &shims, &native];

    let report = Loader::new(X86_64)
        .link_with(
            &bytes,
            path.to_str().unwrap(),
            &mut mem,
            &mut source,
            &providers,
        )
        .unwrap();

    let printf = report.bindings().find(|b| b.symbol == "_printf").unwrap();
    assert_eq!(
        printf.resolved, 0x1234_5678,
        "the shim should have won over the host"
    );
}

/// A bundle whose only load command is `LC_LOAD_DYLIB install_name`.
fn bundle_depending_on(install_name: &str) -> Vec<u8> {
    use machish::spec::constants::{
        CPU_TYPE_X86_64, LC_LOAD_DYLIB, MACH_HEADER_64_SIZE, MH_BUNDLE, MH_MAGIC_64,
    };
    // `dylib_command`: cmd, cmdsize, name offset, timestamp, two versions.
    let mut cmd = Vec::new();
    cmd.extend_from_slice(&LC_LOAD_DYLIB.to_le_bytes());
    cmd.extend_from_slice(&0u32.to_le_bytes());
    cmd.extend_from_slice(&24u32.to_le_bytes());
    cmd.resize(24, 0);
    cmd.extend_from_slice(install_name.as_bytes());
    cmd.push(0);
    cmd.resize(cmd.len().next_multiple_of(8), 0);
    let size = cmd.len() as u32;
    cmd[4..8].copy_from_slice(&size.to_le_bytes());

    let mut v = Vec::new();
    for word in [
        MH_MAGIC_64,
        CPU_TYPE_X86_64 as u32,
        3,
        MH_BUNDLE,
        1,
        size,
        0,
        0,
    ] {
        v.extend_from_slice(&word.to_le_bytes());
    }
    assert_eq!(v.len(), MACH_HEADER_64_SIZE);
    v.extend_from_slice(&cmd);
    v
}

/// Remembers every candidate it was asked for, and supplies nothing.
#[derive(Default)]
struct Recording(Vec<String>);

impl machish::namespace::DylibSource for Recording {
    fn fetch(
        &mut self,
        request: &machish::namespace::DylibRequest<'_>,
    ) -> machish::Result<Option<machish::namespace::FetchedDylib>> {
        self.0.extend(request.candidates.iter().cloned());
        Ok(None)
    }
}

/// A plugin loaded after startup names the program's directory with
/// `@executable_path`, not its own: Python extension modules in a subdirectory
/// find the program's bundled SDL that way.
#[test]
fn a_loaded_bundle_expands_executable_path_against_the_program() {
    let bytes = bundle_depending_on("@executable_path/libSDL2.dylib");
    let mut mem = BufferSpace::new(0x1_0000_0000);
    let mut source = Recording::default();
    let mut loader = Loader::new(X86_64);
    loader.executable_path("/app/MacOS/game".to_string());
    // The link itself may refuse a bundle with no segments; the request it
    // made on the way is what is under test.
    let _ = loader.link_with(&bytes, "/app/MacOS/Lib/mod.so", &mut mem, &mut source, &[]);
    assert_eq!(source.0, ["/app/MacOS/libSDL2.dylib"]);
}

/// A stand-in for libSystem is not fetched, but the real image it re-exports
/// is - and only once, however many images depend on the umbrella.
#[test]
fn a_stand_ins_reexport_is_fetched_in_its_place() {
    let bytes = bundle_depending_on("/usr/lib/libSystem.B.dylib");
    let mut mem = BufferSpace::new(0x1_0000_0000);
    let mut source = Recording::default();
    let mut system = SyntheticDylib::new("/usr/lib/libSystem.B.dylib");
    system.reexport("/usr/lib/libcopyfile.dylib");
    let providers: [&dyn SymbolProvider; 1] = [&system];
    let _ = Loader::new(X86_64).link_with(
        &bytes,
        "/app/plugin.bundle",
        &mut mem,
        &mut source,
        &providers,
    );
    assert_eq!(source.0, ["/usr/lib/libcopyfile.dylib"]);
}

/// A complete, statically linked image with only a text segment and dependency
/// commands. These graph tests do not need an Apple toolchain.
fn bare_image(base: u64, deps: &[(u32, &str)]) -> Vec<u8> {
    use machish::spec::constants::*;
    let mut commands = vec![0; SEGMENT_COMMAND_64_SIZE];
    commands[..4].copy_from_slice(&LC_SEGMENT_64.to_le_bytes());
    commands[4..8].copy_from_slice(&(SEGMENT_COMMAND_64_SIZE as u32).to_le_bytes());
    commands[8..14].copy_from_slice(b"__TEXT");
    commands[24..32].copy_from_slice(&base.to_le_bytes());
    commands[32..40].copy_from_slice(&4096u64.to_le_bytes());
    commands[48..56].copy_from_slice(&4096u64.to_le_bytes());
    commands[56..60].copy_from_slice(&5u32.to_le_bytes());
    commands[60..64].copy_from_slice(&5u32.to_le_bytes());
    for (kind, name) in deps {
        let mut cmd = vec![0; 24];
        cmd[..4].copy_from_slice(&kind.to_le_bytes());
        cmd[8..12].copy_from_slice(&24u32.to_le_bytes());
        cmd.extend_from_slice(name.as_bytes());
        cmd.push(0);
        cmd.resize(cmd.len().next_multiple_of(8), 0);
        let len = cmd.len() as u32;
        cmd[4..8].copy_from_slice(&len.to_le_bytes());
        commands.extend(cmd);
    }
    let mut image = Vec::new();
    for word in [
        MH_MAGIC_64,
        CPU_TYPE_X86_64 as u32,
        3,
        MH_BUNDLE,
        1 + deps.len() as u32,
        commands.len() as u32,
        0,
        0,
    ] {
        image.extend_from_slice(&word.to_le_bytes());
    }
    image.extend(commands);
    image.resize(4096, 0);
    image
}

struct GraphSource;
impl machish::namespace::DylibSource for GraphSource {
    fn fetch(
        &mut self,
        request: &machish::namespace::DylibRequest<'_>,
    ) -> machish::Result<Option<machish::namespace::FetchedDylib>> {
        use machish::spec::constants::*;
        let (path, bytes) = match (request.loader_path, request.install_name) {
            (_, "middle") => (
                "/middledir/middle",
                bare_image(0x2000, &[(LC_LOAD_DYLIB, "leaf")]),
            ),
            (_, "other") => (
                "/otherdir/other",
                bare_image(0x3000, &[(LC_REEXPORT_DYLIB, "leaf")]),
            ),
            (Some("/middledir/middle"), "leaf") => ("/middledir/leaf", bare_image(0x4000, &[])),
            (Some("/otherdir/other"), "leaf") => ("/otherdir/leaf", bare_image(0x5000, &[])),
            (_, "loaded") => ("/existing/loaded", bare_image(0x6000, &[])),
            _ => return Ok(None),
        };
        Ok(Some(machish::namespace::FetchedDylib {
            path: path.to_string(),
            bytes: bytes.into(),
            implied: Vec::new(),
        }))
    }
}
struct Existing;
impl SymbolProvider for Existing {
    fn provides(&self, _: &str) -> bool {
        false
    }
    fn resolve(&self, _: &machish::fixups::SymbolRef<'_>) -> Option<machish::resolve::Resolved> {
        None
    }
    fn loaded_image(
        &self,
        _: &machish::namespace::DylibRequest<'_>,
        selected_path: Option<&str>,
    ) -> Option<u64> {
        (selected_path == Some("/existing/loaded")).then_some(0x600000)
    }
}

#[test]
fn dependency_report_preserves_unused_weak_reexport_and_selected_existing_images() {
    use machish::report::DependencyTarget::*;
    use machish::spec::constants::*;
    let bytes = bare_image(
        0x1000,
        &[
            (LC_LOAD_DYLIB, "middle"),
            (LC_LOAD_WEAK_DYLIB, "other"),
            (LC_LOAD_WEAK_DYLIB, "missing"),
            (LC_LOAD_DYLIB, "loaded"),
        ],
    );
    let report = Loader::new(X86_64)
        .link_with(
            bytes,
            "/root",
            &mut BufferSpace::new(0),
            &mut GraphSource,
            &[&Existing],
        )
        .unwrap();
    assert_eq!(report.images.len(), 5);
    assert_eq!(
        report.images[0]
            .dependencies
            .iter()
            .map(|edge| edge.target)
            .collect::<Vec<_>>(),
        [Mapped(1), Mapped(2), Missing, External(Some(0x600000))]
    );
    assert_eq!(report.images[1].dependencies[0].target, Mapped(3));
    assert_eq!(report.images[2].dependencies[0].target, Mapped(4));
    assert_eq!(
        report.images[2].dependencies[0].kind,
        machish::image::DependencyKind::Reexport
    );
    assert!(report.images.iter().all(|image| image.bindings.is_empty()));
    assert_eq!(report.images[3].path, "/middledir/leaf");
    assert_eq!(report.images[4].path, "/otherdir/leaf");
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn the_whole_link_reports_sparse_file_backed_reservations_for_independent_owners() {
    use machish::memory::MmapSpace;
    use machish::spec::constants::*;
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("sparse_owners");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.join("root");
    let leaf = dir.join("leaf.dylib");
    let base = 0x160_0000_0000;
    let root_page = 4096;
    let mut bytes = bare_image(base, &[(LC_LOAD_DYLIB, "@loader_path/leaf.dylib")]);
    let mut data =
        bytes[MACH_HEADER_64_SIZE..MACH_HEADER_64_SIZE + SEGMENT_COMMAND_64_SIZE].to_vec();
    data[8..14].copy_from_slice(b"__DATA");
    data[24..32].copy_from_slice(&(base + 4 * root_page).to_le_bytes());
    data[40..48].copy_from_slice(&root_page.to_le_bytes());
    data[56..60].copy_from_slice(&3u32.to_le_bytes());
    data[60..64].copy_from_slice(&3u32.to_le_bytes());
    let command_size = u32::from_le_bytes(bytes[20..24].try_into().unwrap());
    let commands_end = MACH_HEADER_64_SIZE + command_size as usize;
    bytes[commands_end..commands_end + SEGMENT_COMMAND_64_SIZE].copy_from_slice(&data);
    bytes[16..20].copy_from_slice(&3u32.to_le_bytes());
    bytes[20..24].copy_from_slice(&(command_size + SEGMENT_COMMAND_64_SIZE as u32).to_le_bytes());
    bytes.resize(2 * root_page as usize, 7);
    std::fs::write(&root, bytes).unwrap();
    std::fs::write(&leaf, bare_image(base + 8 * root_page, &[])).unwrap();

    let mut mem = MmapSpace::new().file_backed(true);
    let report = Loader::new(X86_64)
        .link_with(
            machish::Bytes::map(&root).unwrap(),
            root.to_str().unwrap(),
            &mut mem,
            &mut FsDylibSource::new(),
            &[],
        )
        .unwrap();
    assert_eq!(report.images.len(), 2);
    let root_runs = &report.images[0].reservations;
    assert_eq!(
        root_runs,
        &[
            base..base + root_page,
            base + 4 * root_page..base + 5 * root_page
        ]
    );
    assert_eq!(
        report.images[1].reservations,
        vec![base + 8 * root_page..base + 9 * root_page]
    );
    let mut owners = mem
        .partition(report.images.iter().map(|i| i.reservations.as_slice()))
        .unwrap();
    assert_eq!(owners[0].region_count(), 2);
    assert!(mem.is_empty());
    let mut data_byte = [0];
    owners[0]
        .read(base + 4 * root_page, &mut data_byte)
        .unwrap();
    assert_eq!(data_byte, [7]);
    let maps = std::fs::read_to_string("/proc/self/maps").unwrap();
    assert_eq!(
        maps.lines()
            .filter(|line| line.ends_with(root.to_str().unwrap()))
            .count(),
        2
    );
    drop(owners.remove(0));
    let maps = std::fs::read_to_string("/proc/self/maps").unwrap();
    assert!(
        !maps
            .lines()
            .any(|line| line.ends_with(root.to_str().unwrap()))
    );
    assert!(
        maps.lines()
            .any(|line| line.ends_with(leaf.to_str().unwrap()))
    );
    let mut magic = [0; 4];
    owners[0].read(base + 8 * root_page, &mut magic).unwrap();
    assert_eq!(u32::from_le_bytes(magic), MH_MAGIC_64);
    drop(owners);
    std::fs::remove_file(root).unwrap();
    std::fs::remove_file(leaf).unwrap();
}

#[test]
fn a_filesystem_diamond_coalesces_aliases_without_changing_loader_relative_search() {
    use machish::report::DependencyTarget::Mapped;
    use machish::spec::constants::LC_LOAD_DYLIB;
    use std::os::unix::fs::symlink;

    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("alias_diamond_{}", std::process::id()));
    for subdir in ["B", "C", "shared"] {
        std::fs::create_dir_all(dir.join(subdir)).unwrap();
    }
    let write = |name, base, deps: &[(u32, &str)]| {
        std::fs::write(dir.join(name), bare_image(base, deps)).unwrap();
    };
    let load = LC_LOAD_DYLIB;
    write(
        "root",
        0x1000,
        &[
            (load, "@loader_path/B/middle"),
            (load, "@loader_path/C/middle"),
        ],
    );
    write(
        "B/middle",
        0x2000,
        &[(load, "@loader_path/leaf"), (load, "@loader_path/unique")],
    );
    write(
        "C/middle",
        0x3000,
        &[
            (load, "@loader_path/../shared/leaf"),
            (load, "@loader_path/unique"),
        ],
    );
    write("shared/leaf", 0x4000, &[(load, "@loader_path/side")]);
    write("B/unique", 0x5000, &[]);
    write("C/unique", 0x6000, &[]);
    write("B/side", 0x7000, &[]);
    symlink("../shared/leaf", dir.join("B/leaf")).unwrap();
    let root = dir.join("root");
    let report = Loader::new(X86_64)
        .link_with(
            machish::Bytes::map(&root).unwrap(),
            root.to_str().unwrap(),
            &mut BufferSpace::new(0),
            &mut FsDylibSource::new(),
            &[],
        )
        .unwrap();
    assert_eq!(report.images.len(), 7);
    let images = &report.images;
    assert_eq!(images[0].dependencies[0].target, Mapped(1));
    assert_eq!(images[0].dependencies[1].target, Mapped(2));
    assert_eq!(images[1].dependencies[0].target, Mapped(3));
    assert_eq!(images[2].dependencies[0].target, Mapped(3));
    assert_eq!(images[1].dependencies[1].target, Mapped(4));
    assert_eq!(images[2].dependencies[1].target, Mapped(5));
    assert_eq!(images[3].path, dir.join("B/leaf").to_string_lossy());
    assert_eq!(images[3].dependencies[0].target, Mapped(6));
    assert_eq!(images[6].path, dir.join("B/side").to_string_lossy());
}

#[test]
fn a_filesystem_cycle_reaching_the_root_via_alias_maps_it_once() {
    use machish::report::DependencyTarget::Mapped;
    use machish::spec::constants::LC_LOAD_DYLIB;
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("alias_cycle_{}", std::process::id()));
    std::fs::create_dir_all(dir.join("lib")).unwrap();
    let root = dir.join("root");
    std::fs::write(
        &root,
        bare_image(0x1000, &[(LC_LOAD_DYLIB, "@loader_path/lib/middle")]),
    )
    .unwrap();
    std::fs::write(
        dir.join("lib/middle"),
        bare_image(0x2000, &[(LC_LOAD_DYLIB, "@loader_path/../alias")]),
    )
    .unwrap();
    // The root is reached through a different path to the same inode.
    std::fs::hard_link(&root, dir.join("alias")).unwrap();
    let report = Loader::new(X86_64)
        .link_with(
            machish::Bytes::map(&root).unwrap(),
            root.to_str().unwrap(),
            &mut BufferSpace::new(0),
            &mut FsDylibSource::new(),
            &[],
        )
        .unwrap();
    assert_eq!(report.images.len(), 2);
    assert_eq!(report.images[0].dependencies[0].target, Mapped(1));
    assert_eq!(report.images[1].dependencies[0].target, Mapped(0));
}
