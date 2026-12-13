//! Exports the two data symbols the D3D12 loader reads to pick the Agility
//! SDK's runtime (`src/agility.rs`), and compiles the replacement shaders.
//!
//! The replacement shaders (`shaders/replace/`, its `README.md`) are loaded
//! by the layer from `target/shader-replace/`, compiled. They are compiled
//! here so that no build of the program leaves them out or behind their
//! sources: each `<16 hex>.<stage>.hlsl` into `<16 hex>.<stage>.dxil` when
//! that is missing or older than the source, any include (`*.hlsli`, `*.h`
//! under `shaders/`), or the compiler; and a `.views` or `.interface` file
//! beside a source of the same name is copied beside the output. A source
//! that uses `SUNSET_RT_COUNTS` (itself or through an include) is compiled
//! once more with it defined, into `rt-counts/`: the diagnostic counters,
//! which only a diagnostics build of the layer loads. A source in
//! `shaders/replace/amd/` is the AMD hosts' build of the folder's source of
//! the same name, compiled into `amd/`. A file that fails, is misnamed, or
//! names no source, and another subdirectory under `shaders/replace`, fails
//! the build.
//!
//! The compiler is dxc: the one `DXC` names, else on a Windows host the
//! newest of the Windows Kits, else `dxc` on the path: the file `PATH` (with
//! `PATHEXT` on Windows) gives for it, as for a bare name in `DXC`
//! (`build_support/dxc_path.rs`). Flags: `-O3` (dxc's
//! default, stated); validation on, which also writes the container's hash
//! (native D3D12 refuses a container without one outside developer mode);
//! `-Qstrip_reflect` drops the reflection part, which no runtime reads;
//! `-Qstrip_debug` defensively ensures no debug container section is emitted
//! (without `-Zi`/`-Zs`, current SDK 10.0.26100 emits none, keeping `.dxil`
//! outputs byte-for-byte identical).
//!
//! The script runs again when anything under `shaders/` changes, when the
//! resolved dxc.exe does (with `DXC`, and `PATH` and `PATHEXT` when the
//! compiler is found by them; one that is no file cannot be watched, and the
//! build warns), and when the output folder does: a compiled file
//! taken out of it (to see a fault go with a replacement) is put back by the
//! next build. A build that wrote into that folder is therefore followed by
//! one more run of the script, which writes nothing.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::SystemTime;

/// The commit the program is built from, for the first line of its log
/// (`src/header.rs`): `SUNSET_COMMIT` where the build sets it (a source
/// archive has no repository), else what git says of the checkout, with
/// `-dirty` when tracked files differ from it. "unknown" without either.
fn source_commit() {
    println!("cargo:rerun-if-env-changed=SUNSET_COMMIT");
    println!("cargo:rerun-if-env-changed=SUNSET_BUILD");
    let git = |args: &[&str]| -> Option<String> {
        let out = Command::new("git").args(args).output().ok()?;
        let text = String::from_utf8(out.stdout).ok()?;
        (out.status.success() && !text.trim().is_empty()).then(|| text.trim().to_owned())
    };
    // A commit or a checkout moves HEAD's log (a linked worktree has its own).
    for file in ["HEAD", "logs/HEAD"] {
        if let Some(path) = git(&["rev-parse", "--git-path", file]) {
            println!("cargo:rerun-if-changed={path}");
        }
    }
    let commit = std::env::var("SUNSET_COMMIT").ok().filter(|c| !c.trim().is_empty()).or_else(|| {
        let commit = git(&["rev-parse", "--short=12", "HEAD"])?;
        let dirty = Command::new("git").args(["diff", "--quiet", "HEAD"]).status().is_ok_and(|s| !s.success());
        Some(if dirty { format!("{commit}-dirty") } else { commit })
    });
    let commit = commit.unwrap_or_else(|| "unknown".to_owned());
    let commit: String = commit.trim().chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_')).collect();
    println!("cargo:rustc-env=SUNSET_COMMIT_BUILT={commit}");
}

#[path = "build_support/shader_sources.rs"]
mod shader_sources;
#[path = "build_support/dxc_path.rs"]
mod dxc_path;
use shader_sources::source_files;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    source_commit();
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/EXPORT:D3D12SDKVersion,DATA");
        println!("cargo:rustc-link-arg-bins=/EXPORT:D3D12SDKPath,DATA");
        icon();
        // A `winmm.dll` proxy beside the program is loaded by `mods::load_all`,
        // not while Windows starts the process: mods that read the host's
        // name then see `SUNSET_HOST_NAME` (`src/host_name.rs`).
        println!("cargo:rustc-link-arg-bins=/DELAYLOAD:winmm.dll");
        // Windows reads `D3D12SDKVersion` when `d3d12.dll` is loaded: on
        // its first use, after `agility::choose` set it in `main`.
        println!("cargo:rustc-link-arg-bins=/DELAYLOAD:d3d12.dll");
        println!("cargo:rustc-link-arg-bins=delayimp.lib");
    }
    build_name();
    let built = replacements();
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"));
    std::fs::write(out.join("shader-replacements.txt"), built.join("\n")).expect("write replacement filenames");
}

/// The program's icon (`sunset.ico` beside this file) as a compiled resource
/// file written here, so no resource compiler is needed: the icon of the file
/// in Explorer and of shortcuts to it. Ported from Sunset's `apps/sunset/build.rs`.
fn icon() {
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("sunset.ico");
    println!("cargo:rerun-if-changed={}", file.display());
    let Ok(ico) = std::fs::read(&file) else { return };
    let word = |at: usize| u16::from_le_bytes([ico[at], ico[at + 1]]) as usize;
    let long = |at: usize| u32::from_le_bytes([ico[at], ico[at + 1], ico[at + 2], ico[at + 3]]) as usize;
    if ico.len() < 6 || word(0) != 0 || word(2) != 1 || ico.len() < 6 + 16 * word(4) {
        println!("cargo:warning=sunset.ico is not an icon file: no icon");
        return;
    }
    fn entry(out: &mut Vec<u8>, kind: u16, id: u16, data: &[u8]) {
        out.extend((data.len() as u32).to_le_bytes());
        out.extend(32u32.to_le_bytes());
        for n in [0xFFFF, kind, 0xFFFF, id] {
            out.extend(n.to_le_bytes());
        }
        out.extend(0u32.to_le_bytes()); // data version
        out.extend(0x1030u16.to_le_bytes()); // moveable, pure, discardable
        out.extend(0x0409u16.to_le_bytes()); // language
        out.extend([0u8; 8]); // version, characteristics
        out.extend(data);
        while !out.len().is_multiple_of(4) {
            out.push(0);
        }
    }
    let mut res = Vec::new();
    entry(&mut res, 0, 0, &[]);
    let count = word(4);
    let mut group = ico[..6].to_vec();
    for i in 0..count {
        let at = 6 + 16 * i;
        let (size, offset) = (long(at + 8), long(at + 12));
        let Some(picture) = ico.get(offset..offset + size) else {
            println!("cargo:warning=sunset.ico is cut short: no icon");
            return;
        };
        entry(&mut res, 3, i as u16 + 1, picture);
        group.extend(&ico[at..at + 12]);
        group.extend((i as u16 + 1).to_le_bytes());
    }
    entry(&mut res, 14, 1, &group);
    let out = Path::new(&std::env::var("OUT_DIR").expect("cargo sets OUT_DIR")).join("sunset-icon.res");
    std::fs::write(&out, res).expect("the .res is written into OUT_DIR");
    println!("cargo:rustc-link-arg-bins={}", out.display());
}

/// The name of a build of this repository with no release tag: Sunset's
/// releases went up to v2026.12.04.01, and this one continues from there as
/// a test build (`sunset_gpu::build`, shown as a TEST BUILD).
const DEFAULT_BUILD_NAME: &str = "v2026.12.05.01-test";

/// The build `play`'s update check compares with the newest release
/// (`SUNSET_BUILD`): `SUNSET_BUILD_NAME` when set, else the release tag it was
/// built at (v2026.12.05.01), with the commits since when it was built later
/// (v2026.12.05.01-3), else [`DEFAULT_BUILD_NAME`]. Ported from Sunset's
/// sunset-gpu `build.rs`.
fn build_name() {
    println!("cargo:rerun-if-env-changed=SUNSET_BUILD_NAME");
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let git = |args: &[&str]| {
        Command::new("git")
            .args(args)
            .current_dir(here)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
            .filter(|s| !s.is_empty())
    };
    for path in ["HEAD", "logs/HEAD", "packed-refs", "refs/tags"] {
        if let Some(p) = git(&["rev-parse", "--path-format=absolute", "--git-path", path]) {
            println!("cargo:rerun-if-changed={p}");
        }
    }
    let build = std::env::var("SUNSET_BUILD_NAME").ok().filter(|v| !v.trim().is_empty()).unwrap_or_else(|| {
        match git(&["describe", "--tags", "--match", "v20*", "--long", "HEAD"]) {
            // tag-commits-gHASH
            Some(d) => {
                let mut parts = d.rsplitn(3, '-');
                let (_, since, tag) = (parts.next(), parts.next().unwrap_or("0"), parts.next().unwrap_or(&d));
                if since == "0" { tag.to_owned() } else { format!("{tag}-{since}") }
            }
            // No release tag in this repository.
            None => DEFAULT_BUILD_NAME.to_owned(),
        }
    });
    println!("cargo:rustc-env=SUNSET_BUILD={build}");
}

/// A replacement's stage names and dxc's target profiles.
/// The subfolder of `shaders/replace` (and of the output) holding the AMD hosts'
/// builds of replacements of the folder: `crates/sunset-gpu/src/shader_replace.rs`
/// uses one in place of the folder's file only on an AMD adapter.
const AMD_DIR: &str = "amd";

const STAGES: [(&str, &str); 4] = [("compute", "cs_6_6"), ("pixel", "ps_6_6"), ("vertex", "vs_6_6"), ("mesh", "ms_6_6")];

/// The target profile of a file named `<16 hex>.<stage>` (without its
/// extension); `None` for any other name.
fn profile(name: &str) -> Option<&'static str> {
    let (hash, stage) = name.split_once('.')?;
    if hash.len() != 16 || !hash.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return None;
    }
    STAGES.iter().find(|(s, _)| *s == stage).map(|(_, p)| *p)
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// Walks `dir` for the shaders' inputs: a rerun line for every file the
/// compile reads (sources, includes, and the `.views`/`.interface` copies),
/// and the newest include's modification time, since every `.hlsl` output
/// depends on any include.
fn shader_inputs(dir: &Path, newest: &mut Option<SystemTime>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            shader_inputs(&path, newest);
            continue;
        }
        let Some(kind) = path.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        if !matches!(kind, "hlsl" | "hlsli" | "h" | "views" | "interface") {
            continue;
        }
        println!("cargo:rerun-if-changed={}", path.display());
        if matches!(kind, "hlsli" | "h") {
            *newest = (*newest).max(modified(&path));
        }
    }
}

/// The compiler: a file's path wherever one can be told, so that it is
/// watched (`replacements`) and the file watched is the file run.
fn dxc() -> PathBuf {
    let named = std::env::var_os("DXC").filter(|d| !d.is_empty());
    if let Some(named) = &named
        && !dxc_path::is_bare(named)
    {
        return named.into();
    }
    if cfg!(any(windows, sunset_linux)) && named.is_none() {
        let kits = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
        let mut found: Vec<PathBuf> = std::fs::read_dir(kits)
            .into_iter()
            .flatten()
            .flatten()
            .map(|version| version.path().join("x64").join("dxc.exe"))
            .filter(|exe| exe.is_file())
            .collect();
        found.sort();
        if let Some(newest) = found.pop() {
            return newest;
        }
    }
    // A bare name (`DXC=dxc`, or no `DXC` and no Windows Kits) is looked for
    // on the path here, not left to the system when dxc is started: cargo
    // watches files, so only a file found now can be watched, and a path
    // that changes gives another one.
    println!("cargo:rerun-if-env-changed=PATH");
    println!("cargo:rerun-if-env-changed=PATHEXT");
    let name = named.unwrap_or_else(|| "dxc".into());
    let path = std::env::var_os("PATH").unwrap_or_default();
    let pathext = cfg!(any(windows, sunset_linux)).then(|| std::env::var("PATHEXT").unwrap_or_default());
    dxc_path::on_path(&name, &path, pathext.as_deref(), Path::is_file).unwrap_or_else(|| name.into())
}

/// Whether the ray-tracing replacements keep their counters (`rt_count`, `SUNSET_RT_COUNTS`):
/// in diagnostics builds, the only ones that read them (`sunset_gpu::rt::report`).
fn counts() -> bool {
    std::env::var_os("CARGO_FEATURE_DIAGNOSTICS").is_some()
}

/// One file compiled; written beside the output and renamed, so a reader
/// never sees half a file, and on failure the old output stays.
fn compile(
    dxc: &Path,
    from: &Path,
    to: &Path,
    profile: &str,
    heap_size: Option<u32>,
    opt_flag: &str,
    rt_counts: bool,
) -> Result<(), String> {
    let part = to.with_extension("dxil.part");
    let mut command = Command::new(dxc);
    command.args([
        "-nologo",
        "-T",
        profile,
        "-E",
        "main",
        "-HV",
        "2021",
        "-enable-16bit-types",
        opt_flag,
        "-Qstrip_reflect",
        "-Qstrip_debug",
    ]);
    // Sunset: diagnostics builds compile every output with the counters too (their own
    // folder, `shader-replace-counts`, embedded in the executable); the same value as
    // the `rt-counts/` define below, so the two never disagree.
    if counts() {
        command.arg("-DSUNSET_RT_COUNTS");
    }
    if let Some(size) = heap_size {
        // No -validator-version pin: dxc 1.8 (the current Windows SDK) rejects
        // 1.9, and the DXIL it emits is what every existing replacement uses.
        command.arg(format!("-DSUNSET_VIEW_HEAP_SIZE={size}u"));
    }
    if rt_counts {
        command.arg("-DSUNSET_RT_COUNTS=1");
    }
    let run = command
        .arg(from)
        .arg("-Fo")
        .arg(&part)
        .output()
        .map_err(|e| format!("dxc ({}) did not start: {e}; name the compiler in DXC", dxc.display()))?;
    if !run.status.success() {
        return Err(format!("{}:\n{}", from.display(), String::from_utf8_lossy(&run.stderr)));
    }
    std::fs::rename(&part, to).map_err(|e| format!("{}: {e}", to.display()))
}

/// How many dxc runs go at once. Large sources need no serial pass: dxc peaks
/// near 260 MB on the largest (3 MiB) source and near 110 MB on
/// `191ecaed66eea3b1`, so the default four workers stay near 1 GB. (#249 is the
/// driver's compiler at runtime, not dxc.)
fn parallel_jobs() -> usize {
    if let Ok(val) = std::env::var("SUNSET_DXC_JOBS")
        && let Ok(n) = val.trim().parse::<usize>()
    {
        return n.clamp(1, 16);
    }
    std::thread::available_parallelism().map_or(2, |n| n.get().min(4))
}

fn replacements() -> Vec<String> {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
    let shaders = repo.join("shaders");
    let sources = shaders.join("replace");
    // A folder of its own for the builds with counters: outputs are kept by date, not by flags.
    let out = repo.join("target").join(if counts() { "shader-replace-counts" } else { "shader-replace" });
    println!("cargo:rerun-if-changed={}", shaders.display());
    println!("cargo:rerun-if-changed={}", out.display());
    println!("cargo:rerun-if-env-changed=DXC");
    println!("cargo:rerun-if-env-changed=SUNSET_DXC_JOBS");
    // The compiler is an input too: a newer dxc can emit different DXIL, and
    // an output kept from the old one would never be rebuilt. The compiler's
    // file is watched (`dxc` finds the one a bare name has on the path, and
    // watches `PATH` then); `DXC` itself is watched above. One that is no
    // file cannot be watched: say so, since its outputs are not rebuilt when
    // it is replaced.
    let compiler = dxc();
    if compiler.is_file() {
        println!("cargo:rerun-if-changed={}", compiler.display());
    } else {
        println!(
            "cargo:warning=dxc ({}) is not a file found by DXC, the Windows Kits or PATH: the compiler is not \
             cache-tracked, so replacing it does not rebuild target/shader-replace; name its file in DXC",
            compiler.display()
        );
    }
    let mut files = source_files(&sources).unwrap_or_else(|e| {
        panic!(
            "{e}; include `shaders/replace` (also in sparse checkouts); refusing incomplete build"
        )
    });
    // `source_files` lists one directory: a subdirectory under it would be
    // skipped without a word, so refuse it instead of building a smaller set.
    // `amd/` (AMD hosts' builds of replacements of the folder) is compiled below.
    let amd_sources = sources.join(AMD_DIR);
    files.retain(|path| *path != amd_sources);
    for path in &files {
        if path.is_dir() {
            panic!(
                "{}: subdirectories under shaders/replace are not compiled; move its files up",
                path.display()
            );
        }
    }
    files.sort();
    let mut amd_files = if amd_sources.is_dir() {
        source_files(&amd_sources).unwrap_or_else(|e| panic!("{e}; refusing incomplete build"))
    } else {
        Vec::new()
    };
    amd_files.sort();
    std::fs::create_dir_all(&out).unwrap_or_else(|e| panic!("{}: {e}", out.display()));
    let mut include = None;
    shader_inputs(&shaders, &mut include);
    // The compiler and build script are inputs like an include: an output older
    // than either is rebuilt, so a dxc or compile-flag update does not keep stale DXIL.
    if compiler.is_file() {
        include = include.max(modified(&compiler));
    }
    include = include.max(modified(&Path::new(env!("CARGO_MANIFEST_DIR")).join("build.rs")));
    let mut failed: Vec<String> = Vec::new();
    let mut built = Vec::new();
    let mut jobs: Vec<(&Path, PathBuf, &'static str, Option<u32>, &'static str, bool)> = Vec::new();
    for path in &files {
        let (Some(name), Some(kind)) =
            (path.file_stem().and_then(|s| s.to_str()), path.extension().and_then(|e| e.to_str()))
        else {
            continue;
        };
        if !matches!(kind, "hlsl" | "views" | "interface") {
            continue;
        }
        let Some(profile) = profile(name) else {
            failed.push(format!("{}: not named <16 hex digits>.<compute|pixel|vertex|mesh>.{kind}", path.display()));
            continue;
        };
        let from = modified(path);
        if kind != "hlsl" {
            // A `.views`/`.interface` is data for the `.hlsl` of the same
            // name (the stem): one without it would be copied for nothing.
            let source = sources.join(format!("{name}.hlsl"));
            if !source.is_file() {
                failed.push(format!(
                    "{}: no source named {}",
                    path.display(),
                    source.display()
                ));
                continue;
            }
            let to = out.join(format!("{name}.{kind}"));
            if modified(&to) < from
                && let Err(e) = std::fs::copy(path, &to)
            {
                failed.push(format!("{}: {e}", to.display()));
            }
            continue;
        }
        built.push(format!("{name}.dxil"));
        let source = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let uses_layout = uses_heap_layout(&source);
        // The diagnostic RT position counters (u252 atomics) are compiled only
        // with `-DSUNSET_RT_COUNTS=1`. Every build compiles a source that uses
        // the define (itself or through an include) both ways: without it into
        // the folder, and with it into `rt-counts/`, which only a diagnostics
        // build of the layer reads (`shader_replace`). So neither flavour of
        // the program reads the other's, whichever was built last; the
        // counters are added in diagnostics runs only.
        let uses_rt_counts = shader_sources::mentions(&source, &sources, "SUNSET_RT_COUNTS", &mut |include| {
            std::fs::read_to_string(include).ok()
        });
        let needs_nvidia_od = name == "191ecaed66eea3b1.compute";
        let counted = out.join("rt-counts");
        let variants: Vec<(PathBuf, Option<u32>, &str, bool)> = [
            (out.clone(), uses_layout.then_some(1_000_000), "-O3", false),
        ]
        .into_iter()
        .chain(uses_layout.then(|| (out.join("heap-2097152"), Some(2_097_152), "-O3", false)))
        .chain(needs_nvidia_od.then(|| (out.join("nvidia-od"), uses_layout.then_some(1_000_000), "-Od", false)))
        .chain((needs_nvidia_od && uses_layout).then(|| {
            (out.join("nvidia-od").join("heap-2097152"), Some(2_097_152), "-Od", false)
        }))
        .chain(uses_rt_counts.then(|| (counted.clone(), uses_layout.then_some(1_000_000), "-O3", true)))
        .chain((uses_rt_counts && uses_layout).then(|| (counted.join("heap-2097152"), Some(2_097_152), "-O3", true)))
        .collect();
        for (dir, heap_size, opt_flag, rt_counts) in variants {
            std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
            let to = dir.join(format!("{name}.dxil"));
            if modified(&to).is_some_and(|made| Some(made) >= from && Some(made) >= include) {
                continue;
            }
            jobs.push((path.as_path(), to, profile, heap_size, opt_flag, rt_counts));
        }
    }
    // `amd/<name>.hlsl`: the AMD hosts' build of the folder's `<name>.hlsl`, into
    // `amd/` (and `amd/heap-2097152/` for a source on the heap layout). Its `.views`
    // and `.interface` are the folder's file's (the layer reads them from there), so
    // the subfolder holds sources only; anything else in it fails the build.
    for path in &amd_files {
        let name = path.file_stem().and_then(|s| s.to_str());
        let kind = path.extension().and_then(|e| e.to_str());
        let (Some(name), Some("hlsl")) = (name, kind) else {
            failed.push(format!("{}: only `<16 hex digits>.<stage>.hlsl` sources go in {AMD_DIR}/", path.display()));
            continue;
        };
        let Some(profile) = profile(name) else {
            failed.push(format!("{}: not named <16 hex digits>.<compute|pixel|vertex|mesh>.hlsl", path.display()));
            continue;
        };
        let portable = sources.join(format!("{name}.hlsl"));
        if !portable.is_file() {
            failed.push(format!("{}: an AMD build of no replacement ({} is missing)", path.display(), portable.display()));
            continue;
        }
        let source = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let uses_layout = uses_heap_layout(&source);
        let from = modified(path);
        let amd = out.join(AMD_DIR);
        let variants = [(amd.clone(), uses_layout.then_some(1_000_000))]
            .into_iter()
            .chain(uses_layout.then(|| (amd.join("heap-2097152"), Some(2_097_152))));
        for (dir, heap_size) in variants {
            std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
            let to = dir.join(format!("{name}.dxil"));
            if modified(&to).is_some_and(|made| Some(made) >= from && Some(made) >= include) {
                continue;
            }
            jobs.push((path.as_path(), to, profile, heap_size, "-O3", false));
        }
    }
    if !jobs.is_empty() {
        // Every job runs in the pool (see `parallel_jobs`), largest first, so
        // the longest compiles never start last and run alone.
        jobs.sort_by_cached_key(|(from, ..)| std::cmp::Reverse(std::fs::metadata(from).map_or(0, |m| m.len())));
        let workers = parallel_jobs().min(jobs.len());
        let next = AtomicUsize::new(0);
        let compile_failed = Mutex::new(Vec::new());
        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| {
                    loop {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        let Some(&(from, ref to, profile, heap_size, opt_flag, rt_counts)) = jobs.get(index) else {
                            break;
                        };
                        if let Err(e) = compile(&compiler, from, to, profile, heap_size, opt_flag, rt_counts) {
                            compile_failed.lock().unwrap().push((index, e));
                        }
                    }
                });
            }
        });
        let mut compile_failed = compile_failed.into_inner().unwrap();
        compile_failed.sort_by_key(|(index, _)| *index);
        failed.extend(compile_failed.into_iter().map(|(_, e)| e));
    }
    assert!(failed.is_empty(), "replacement shaders:\n{}", failed.join("\n"));
    embed(&out);
    built
}

/// Whether a replacement source includes the descriptor heap layout, and so is
/// compiled once for each heap size.
fn uses_heap_layout(source: &str) -> bool {
    source
        .lines()
        .any(|line| line.trim_start().starts_with("#include") && line.contains("view_heap_layout.hlsli"))
}

/// The compiled replacements go into the executable too (`src/embedded_shaders.rs`
/// unpacks them when no folder is found), so sunset.exe alone is enough: a list of
/// `(file name, include_bytes!)` written into OUT_DIR.
fn embed(out: &Path) {
    let mut names: Vec<(String, PathBuf)> = std::fs::read_dir(out)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| matches!(p.extension().and_then(|e| e.to_str()), Some("dxil" | "views" | "interface")))
        .filter_map(|p| Some((p.file_name()?.to_str()?.to_owned(), p)))
        .collect();
    names.sort();
    let mut code = String::from("pub static FILES: &[(&str, &[u8])] = &[\n");
    for (name, path) in &names {
        let full = std::fs::canonicalize(path).unwrap_or_else(|_| path.clone());
        code.push_str(&format!("    ({name:?}, include_bytes!({:?})),\n", full.display().to_string()));
    }
    code.push_str("];\n");
    let file = Path::new(&std::env::var("OUT_DIR").expect("cargo sets OUT_DIR")).join("embedded_shaders.rs");
    std::fs::write(&file, code).expect("the list is written into OUT_DIR");
}
