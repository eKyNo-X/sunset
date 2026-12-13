#!/usr/bin/env python3
"""Sunset's title-facing functions take the Windows x64 calling convention.

Sunset declares the functions the title calls (the `hle_export!` lists of
sunset-hle, the sunset-gpu console object tables, the callbacks Sunset hands
to title code and the title pointers it calls) as `extern "system"`. On
Windows x64 that is the Windows convention; on Linux it is System V, which the
title's code does not speak. This script switches exactly those declarations
to `extern "win64"` (`extern "win64-unwind"` for `system-unwind`), which is the
same convention on Windows x64, so Sunset's Windows build is unchanged.

What stays `extern "system"` (System V on Linux, as sunset_linux's Win32 functions
are): extern blocks (Win32 imports), callbacks Sunset hands to Win32 (window,
dialog and enumeration procedures, vectored handlers, wait callbacks, filters),
host COM objects Sunset implements for D3D12, and pointers to host library
functions (d3d12, dxcompiler, vulkan, dbghelp, XInput, user32), listed in DENY.

`extern "C"` too, for one seed: a sunset-hle function listed in an
`hle_export!` list and defined `extern "C"` (the C runtime's exports: `exit`,
`fopen`, `__p___argc`, xcurl's): the title calls it with its convention.

Rules:
- sunset-hle, sunset-gpu and apps/sunset (post-merge: the app holds the hooks put in the
  title's code): every `extern "system"` outside an extern block and a comment is
  title-facing, except the lines DENY lists (an anchor is a substring of the line;
  `fn name(` names a function definition).
- sunset-loader: only the lines ALLOW lists (its title-facing sites: the
  unimplemented-import handler, and the title's entry point, TLS callback and `DllMain`
  types).
- `extern "C"`: only the functions sunset-hle gives the title by name (hle_exports).
  NVAPI's, NGX's, FidelityFX's, Aftermath's and SDL's functions and callbacks are
  `extern "C"` and stay so: host libraries (none of them exists on Linux).
- The routines `global_asm!` thunks call, and the assembly routines Rust calls, are
  widen-cfg.py's (patch_asm_abi): run it first.

It also writes crates/sunset-loader/tests/guest_abi.rs: for each converted
function-pointer type, a call of a win64 function through that type's shape
(integer and floating-point arguments in their places), and a check that the
converted declarations still say win64 (pointer casts hide a missed one from
the compiler).

Idempotent: run it after each rebase on Sunset, then
`tools/linux/dcargo check --offline --workspace --all-targets`.

Usage: tools/linux/guest-abi.py [--check]   (--check: change nothing, exit 1 if a file would change)
"""

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]

# crates/sunset-game: larp main's key prompts hook the title there (prompts/hook.rs).
DEFAULT_CRATES = ["crates/sunset-hle/src", "crates/sunset-gpu/src", "apps/sunset/src", "crates/sunset-game/src"]
OPT_IN_CRATES = ["crates/sunset-loader/src"]

# The tables below are post-merge's (the CNF engine, 28a9b42): c8258f9's named files that
# engine does not have (the timeline, the frame recorder, titlewrite, heap_hooks, xaudio2,
# native_dstorage...), and its app had no title-facing declaration. They were rebuilt from a
# listing of every `extern "system"`/`extern "C"` site of the four crates and of every
# callback the engine hands to Win32 (AddVectoredExceptionHandler, SetUnhandledExceptionFilter,
# lpfnWndProc, GWLP_WNDPROC, EnumWindows, DialogBoxIndirectParamW).

# Host-facing in the title-facing crates (stay System V on Linux).
DENY = {
    # Pointers to host library functions (looked up with GetProcAddress).
    "crates/sunset-gpu/src/root.rs": [
        "unsafe extern \"system\" fn(*const Desc, u32, *mut *mut c_void, *mut *mut c_void) -> HRESULT;",
        "unsafe extern \"system\" fn(*const VersionedDesc, *mut *mut c_void, *mut *mut c_void) -> HRESULT;",
        "unsafe extern \"system\" fn(*const u8, usize, *const Iid, *mut *mut c_void) -> HRESULT;",
    ],
    # SDL's exports as GetProcAddress hands them out (SDL3.dll: not there on Linux).
    "crates/sunset-hle/src/modules/gameinput/sdl.rs": ["type Export = unsafe extern \"system\""],
    # A method of the host device (ID3D12Device15::TryCreateShaderResourceView).
    "crates/sunset-gpu/src/byteviews.rs": [
        "unsafe extern \"system\" fn(*mut c_void, *mut c_void, *const Desc, D3D12_CPU_DESCRIPTOR_HANDLE) -> HRESULT;",
    ],
    # Host COM objects Sunset implements (private data of host D3D12 objects) and host COM calls.
    "crates/sunset-gpu/src/host.rs": [
        "type Method = unsafe extern \"system\" fn(*mut std::ffi::c_void) -> u32;",
        "query: unsafe extern \"system\"",
        "add_ref: unsafe extern \"system\"",
        "release: unsafe extern \"system\"",
        "fn query(",
        "fn add_ref(",
        "fn release(",
        # EnumWindows' callback and the layer's own window procedure.
        "fn visit(",
        "fn window_proc(",
    ],
    "crates/sunset-gpu/src/heaps.rs": [
        "query: unsafe extern \"system\"",
        "add_ref: unsafe extern \"system\"",
        "release: unsafe extern \"system\"",
        "fn query(",
        "fn add_ref(",
        "fn release(",
    ],
    "crates/sunset-gpu/src/hostmem.rs": [
        "query: unsafe extern \"system\"",
        "add_ref: unsafe extern \"system\"",
        "release: unsafe extern \"system\"",
        "fn query(",
        "fn add_ref(",
        "fn release(",
    ],
    # The pass recorder's replaced methods of the host's command list (`counted!`).
    "crates/sunset-gpu/src/passes.rs": ["unsafe extern \"system\" fn $name("],
    # Callbacks handed to Win32: vectored handlers, filters, window and dialog procedures.
    "crates/sunset-gpu/src/fullscreen.rs": ["fn backdrop_proc("],
    "crates/sunset-gpu/src/safecopy.rs": ["fn on_fault("],
    "crates/sunset-gpu/src/pipeline/make.rs": ["fn compiler_crashed("],
    # WaitOnAddress / WakeByAddressAll as the host's GetProcAddress hands them out (larp's fence
    # waits): converted, the title fence wait was never woken and slept its whole 25 ms (12/12).
    "crates/sunset-gpu/src/fence.rs": ["type WakeAddress = unsafe extern", "type WaitAddress = unsafe extern"],
    # vkd3d-proton's interop interface and the Vulkan loader: host libraries (System V on Linux).
    "crates/sunset-gpu/src/vkqueue.rs": ["unsafe extern \"system\" fn() -> isize, GetInstanceProcAddr", "release: unsafe extern", "get_vulkan_handles: unsafe extern", "get_vulkan_queue_info: unsafe extern", "unsafe extern \"system\" fn(instance: *mut c_void, name: *const u8)", "type GetQueueFamilyProperties = unsafe extern"],
    "crates/sunset-gpu/src/watch.rs": ["fn on_gap(", "fn on_write("],
    "crates/sunset-gpu/src/wcdemand.rs": ["fn outside("],
    "crates/sunset-hle/src/modules/xmem.rs": ["fn touched("],
    "crates/sunset-hle/src/memcheck.rs": ["fn on_fault("],
    "crates/sunset-hle/src/modules/kernel.rs": [
        "fn report_unhandled(",
        "fn set_unhandled_exception_filter(filter: extern \"system\" fn",
        "extern \"system\" fn(*const c_void) -> i32,",
    ],
    # The window procedure: SetWindowLongPtrW's (a cast hides it).
    "crates/sunset-hle/src/modules/lifecycle.rs": ["fn window_proc("],
    # larp main: the console control handler (SetConsoleCtrlHandler's).
    "crates/sunset-hle/src/modules/gameinput.rs": ["fn on_ctrl(", "handler: Option<unsafe extern \"system\" fn(u32) -> i32>"],
    # The dialog procedure (DialogBoxIndirectParamW, sunset-linux-gfx's dialogs).
    "crates/sunset-hle/src/modules/xgameui.rs": ["fn procedure("],
    # The preload window's procedure.
    "apps/sunset/src/preload.rs": ["fn proc("],
}

# Spans that call host functions (Sunset's `GetProcAddress`, sunset-hle's
# `host::function`, answer System V entry points on Linux): these macro
# invocations, and the `let`/`type` statements of a file that match a pattern
# (pointers to host functions and to host COM methods).
HOST_MACROS = ["host!(", "host_or_return!("]
HOST_STATEMENTS = {
    # Media Foundation's source resolver behind the title's proxy.
    "crates/sunset-hle/src/modules/media.rs": ["Host::method(", "transmute(create)"],
    # The provider's own `ConnectEx` (WSAIoctl's answer).
    "crates/sunset-hle/src/modules/net.rs": ["transmute"],
}

# Whole files that are host-facing: NVIDIA's NVAPI (larp main), pointers got from the library.
DENY_FILES = ["crates/sunset-gpu/src/nvapi.rs"]

# Title-facing in sunset-loader (everything else there is host-facing; the routines its
# thunks call are switched by widen-cfg.py, with the assembly that calls them).
ALLOW = {
    "crates/sunset-loader/src/thunks.rs": [
        "fn unimplemented_import(",
        "let handler = unimplemented_import as extern \"system\" fn(",
    ],
    # larp main: hooks in the title's code and the title's functions they call (the whole files).
    "crates/sunset-loader/src/ps5_rumble.rs": ['extern "system"'],
    "crates/sunset-loader/src/vehicle_notch.rs": ['extern "system"'],
    # The title's own entry points: TLS callbacks, `DllMain`, the entry point.
    "crates/sunset-loader/src/windows.rs": [
        "type TlsCallback = unsafe extern \"system\"",
        "type DllMain = unsafe extern \"system\"",
        "type Entry = unsafe extern \"system\"",
    ],
}

ABI = re.compile(r'extern "(system|system-unwind)"(?=\s*(fn\b|[^{\s]|$))')


def hle_exports() -> set[str]:
    """The functions sunset-hle gives the title by name: those of its `hle_export!` lists,
    and those an `HleExport { name: .., address: f as .. }` names by hand (the C++
    library's `_Fiopen`, exported under its decorated names)."""
    names = set()
    for path in rust_files("crates/sunset-hle/src"):
        text = path.read_text()
        for m in re.finditer(r"hle_export!\(\s*([A-Za-z0-9_:]+)", text):
            names.add(m.group(1).split("::")[-1])
        for m in re.finditer(r"\baddress:\s*([A-Za-z0-9_:]+)\s+as\s+\*const\s+\(\)", text):
            names.add(m.group(1).split("::")[-1])
    return names


C_EXPORT = re.compile(r'extern "(C|C-unwind)" fn ([A-Za-z0-9_]+)\b')


def anchored(line: str, anchors: list[str]) -> bool:
    for a in anchors:
        if a.startswith("fn ") and a.endswith("("):
            if re.search(r'extern "system(?:-unwind)?" fn ' + re.escape(a[3:]), line):
                return True
        elif a in line:
            return True
    return False


def balanced_end(text: str, start: int, closer: str) -> int:
    """Index after the matching `closer` for the bracket at `start`, or
    after the first `;` at depth 0 when `closer` is `;`."""
    depth, i = 0, start
    while i < len(text):
        ch = text[i]
        if ch in "([{":
            depth += 1
        elif ch in ")]}":
            depth -= 1
            if depth == 0 and closer != ";":
                return i + 1
            if depth < 0:
                return i
        elif ch == ";" and depth == 0 and closer == ";":
            return i + 1
        i += 1
    return len(text)


def host_spans(text: str, rel: str) -> list[tuple[int, int]]:
    """Character ranges whose `extern "system"` call host functions."""
    spans = []
    for macro in HOST_MACROS:
        for m in re.finditer(re.escape(macro), text):
            spans.append((m.start(), balanced_end(text, m.end() - 1, ")")))
    patterns = HOST_STATEMENTS.get(rel, [])
    if patterns:
        for m in re.finditer(r"\b(let|type)\b", text):
            end = balanced_end(text, m.start(), ";")
            body = text[m.start():end]
            if 'extern "system' in body and any(p in body for p in patterns):
                spans.append((m.start(), end))
        for pattern in patterns:
            if pattern.startswith("fn "):
                for m in re.finditer(r'extern "system(?:-unwind)?" ' + re.escape(pattern), text):
                    spans.append((m.start(), m.end()))
    return spans


def convert(path: Path, rel: str, default: bool) -> tuple[str, int, int]:
    """The file's new text, how many declarations were switched, how many kept."""
    text = path.read_text()
    switched, kept = 0, 0
    if rel in DENY_FILES:
        return text, 0, len(ABI.findall(text))
    anchors = (DENY if default else ALLOW).get(rel, [])
    spans = host_spans(text, rel) if default else []
    out, pos = [], 0
    line_start = 0
    for m in ABI.finditer(text):
        line_start = text.rfind("\n", 0, m.start()) + 1
        line_end = text.find("\n", m.start())
        line = text[line_start:line_end if line_end >= 0 else len(text)]
        # Comments, and extern blocks (Win32 functions sunset_linux implements).
        comment = line.lstrip().startswith("//") or "//" in text[line_start:m.start()]
        block = re.match(r'extern "system(?:-unwind)?"\s*\{', text[m.start():])
        in_host = any(a <= m.start() < b for a, b in spans)
        title = anchored(line, anchors) != default and not in_host
        out.append(text[pos:m.start()])
        if not comment and not block and title:
            out.append('extern "win64"' if m.group(1) == "system" else 'extern "win64-unwind"')
            switched += 1
        else:
            out.append(m.group(0))
            kept += 0 if comment or block else 1
        pos = m.end()
    out.append(text[pos:])
    text = "".join(out)
    # The C runtime's exports sunset-hle gives the title.
    if rel.startswith("crates/sunset-hle/src/"):
        seed = hle_exports()
        def c_export(m):
            nonlocal switched
            if m.group(2) not in seed:
                return m.group(0)
            switched += 1
            abi = "win64" if m.group(1) == "C" else "win64-unwind"
            return f'extern "{abi}" fn {m.group(2)}'
        text = C_EXPORT.sub(c_export, text)
    return text, switched, kept


def rust_files(crate: str):
    return sorted((ROOT / crate).rglob("*.rs"))


# ---- The runtime test of converted types -------------------------------------------------

def signatures(text: str):
    """Function-pointer types (`extern "win64" fn(...) -> R`) in a file."""
    for m in re.finditer(r'extern "win64(?:-unwind)?" fn\(', text):
        i, depth = m.end(), 1
        while i < len(text) and depth:
            depth += {"(": 1, ")": -1}.get(text[i], 0)
            i += 1
        params = text[m.end():i - 1]
        rest = text[i:]
        r = re.match(r"\s*->\s*([^;,={}]+?)(?=\s*[;,={}>]|\s*\)|\s*$)", rest)
        ret = r.group(1).strip() if r else ""
        yield text.count("\n", 0, m.start()) + 1, params, ret


def split_top(params: str):
    out, depth, cur = [], 0, ""
    for ch in params:
        if ch in "([<":
            depth += 1
        elif ch in ")]>":
            depth -= 1
        if ch == "," and depth == 0:
            out.append(cur)
            cur = ""
        else:
            cur += ch
    if cur.strip():
        out.append(cur)
    return [p.split(":")[-1].strip() for p in out if p.strip()]


def klass(ty: str) -> str:
    """The register class an argument or result of type `ty` travels in."""
    ty = ty.strip()
    if ty in ("f32", "f64"):
        return ty
    if ty in ("", "()"):
        return "void"
    if ty == "!":
        return "never"
    return "u64"


def shapes():
    found = {}
    for crate in DEFAULT_CRATES + OPT_IN_CRATES:
        for path in rust_files(crate):
            text = path.read_text()
            for line, params, ret in signatures(text):
                args = tuple(klass(t) for t in split_top(params))
                r = klass(ret)
                if r == "never" or "void" in args:
                    continue
                key = (args, r)
                found.setdefault(key, []).append(f"{path.relative_to(ROOT)}:{line}")
    return found


def test_file(found) -> str:
    lines = [
        "//! Generated by tools/linux/guest-abi.py: do not edit (run the script).",
        "//!",
        "//! Every function-pointer type the script switched to `extern \"win64\"` is",
        "//! called here through its shape (integer arguments, `f32`/`f64` ones in",
        "//! their places, the result), on a win64 function that checks each",
        "//! argument: Sunset calls title code through these types after pointer",
        "//! casts, which the compiler does not check. The second test reads the",
        "//! converted declarations back and fails on one that says `system` again.",
        "#![cfg(all(target_arch = \"x86_64\", any(windows, sunset_linux)))]",
        "",
    ]
    for n, ((args, ret), places) in enumerate(sorted(found.items())):
        params = ", ".join(f"a{i}: {t}" for i, t in enumerate(args))
        checks = []
        for i, t in enumerate(args):
            want = f"{i + 1}.5" if t != "u64" else f"0x1000_0000_0000_{i + 1:04x}"
            checks.append(f"    assert_eq!(a{i}, {want}{'_' + t if t != 'u64' else ''});")
        result = {"void": "", "u64": " -> u64", "f32": " -> f32", "f64": " -> f64"}[ret]
        value = {"void": "", "u64": "    0x5EED", "f32": "    0.25", "f64": "    0.125"}[ret]
        lines.append(f"// {len(places)} type(s): {', '.join(places[:6])}{' ...' if len(places) > 6 else ''}")
        lines.append(f"extern \"win64\" fn callee_{n}({params}){result} {{")
        lines.extend(checks)
        if value:
            lines.append(value)
        lines.append("}")
        lines.append("")
    lines.append("#[test]")
    lines.append("fn every_converted_shape_takes_its_arguments_as_win64() {")
    for n, ((args, ret), _) in enumerate(sorted(found.items())):
        ty = f"extern \"win64\" fn({', '.join(args)})" + {"void": "", "u64": " -> u64", "f32": " -> f32", "f64": " -> f64"}[ret]
        vals = ", ".join(f"{i + 1}.5" if t != "u64" else f"0x1000_0000_0000_{i + 1:04x}" for i, t in enumerate(args))
        lines.append(f"    // SAFETY: the callee has exactly this signature.")
        lines.append(f"    let f: {ty} = unsafe {{ std::mem::transmute(callee_{n} as *const ()) }};")
        call = f"f({vals})"
        if ret == "void":
            lines.append(f"    {call};")
        else:
            want = {"u64": "0x5EED", "f32": "0.25", "f64": "0.125"}[ret]
            lines.append(f"    assert_eq!({call}, {want});")
    lines.append("}")
    lines.append("")
    lines.append("/// The declarations the script switched, by file: none may say `system` again.")
    lines.append("#[test]")
    lines.append("fn converted_declarations_still_say_win64() {")
    lines.append("    let root = std::path::Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"../..\");")
    lines.append("    let out = std::process::Command::new(\"python3\")")
    lines.append("        .arg(root.join(\"tools/linux/guest-abi.py\"))")
    lines.append("        .arg(\"--check\")")
    lines.append("        .output();")
    lines.append("    // Without python3 there is nothing to check here (the shapes above still are).")
    lines.append("    let Ok(out) = out else { return };")
    lines.append("    assert!(out.status.success(), \"{}\", String::from_utf8_lossy(&out.stdout));")
    lines.append("}")
    lines.append("")
    return "\n".join(lines)


# larp main's call hooks (sunset-loader callhook.rs): its emitted code calls the routines given to it
# with the Windows convention (the saved registers in rcx; rax and the slot in rcx and rdx), and larp
# declares them `extern "C"`, the same thing on Windows only. The file itself (its types and its tests'
# probes of emitted code), and every routine of that shape in the title-facing crates.
CALLHOOK_FILE = "crates/sunset-loader/src/callhook.rs"
# The same mistake waiting to happen elsewhere in larp main's code, found by the first native start
# (a crash in the key prompts' hook): functions of the title called by pointer, and routines the
# title's code is made to call, declared `extern "C"`. Whole files, and single lines by an anchor.
C_TITLE_FILES = [CALLHOOK_FILE, "crates/sunset-hle/src/mapmouse.rs", "crates/sunset-hle/src/firstperson.rs"]  # firstperson: larp 3ca241ca, its calls into the title left the loading screen stuck (12/12)
C_TITLE_LINES = {
    "apps/sunset/src/hooks.rs": ['extern "C" fn() -> usize>(FIRST_PERSON_STATE', 'extern "C" fn first_person_select('],
}
CALLHOOK_ROUTINE = re.compile(
    r'extern "C"( fn \w+\((?:_?\w+: \*mut (?:[\w:]+::)?Regs|_?\w+: u64, _?\w+: \*mut u64)\))'
)


def callhooks(check: bool) -> list[str]:
    changed = []
    files = {ROOT / CALLHOOK_FILE}
    for crate in list(DEFAULT_CRATES) + list(OPT_IN_CRATES):
        files.update(rust_files(crate))
    for path in sorted(files):
        if not path.exists():
            continue
        text = path.read_text()
        rel = str(path.relative_to(ROOT))
        if rel in C_TITLE_FILES:
            new = text.replace('extern "C"', 'extern "win64"')
        else:
            new = CALLHOOK_ROUTINE.sub(r'extern "win64"\1', text)
            for anchor in C_TITLE_LINES.get(rel, []):
                new = new.replace(anchor, anchor.replace('extern "C"', 'extern "win64"'))
        if new != text:
            changed.append(str(path.relative_to(ROOT)))
            if not check:
                path.write_text(new)
    return changed


def main() -> int:
    check = "--check" in sys.argv
    changed = callhooks(check)
    total_switched, total_kept, per_crate = 0, 0, {}
    for crate, default in [(c, True) for c in DEFAULT_CRATES] + [(c, False) for c in OPT_IN_CRATES]:
        cs, ck = 0, 0
        for path in rust_files(crate):
            rel = str(path.relative_to(ROOT))
            new, switched, kept = convert(path, rel, default)
            cs, ck = cs + switched, ck + kept
            if switched:
                changed.append(rel)
                if not check:
                    path.write_text(new)
        per_crate[crate] = (cs, ck)
        total_switched, total_kept = total_switched + cs, total_kept + ck
    # Counts of what the tree now holds.
    win64 = {c: sum(len(re.findall(r'extern "win64(?:-unwind)?"', p.read_text())) for p in rust_files(c)) for c in per_crate}
    for crate, (s, k) in per_crate.items():
        print(f"{crate}: switched {s}, kept extern \"system\" {k}, extern \"win64\" now {win64[crate]}")
    test = ROOT / "crates/sunset-loader/tests/guest_abi.rs"
    body = test_file(shapes())
    if check:
        if changed or (test.exists() and test.read_text() != body) or not test.exists():
            print("would change:", ", ".join(changed) or "", "" if test.exists() and test.read_text() == body else "crates/sunset-loader/tests/guest_abi.rs")
            return 1
        return 0
    test.parent.mkdir(exist_ok=True)  # post-merge's sunset-loader has no tests folder
    test.write_text(body)
    print(f"files changed: {len(changed)}; shapes in the runtime test: {len(shapes())}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
