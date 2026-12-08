#!/usr/bin/env python3
"""Mechanical Sunset Linux pass over Sunset's sources: re-run after every rebase.

1. cfg predicates: `windows` -> `any(windows, sunset_linux)`, `target_os = "windows"`
   -> `any(target_os = "windows", sunset_linux)` (same for target_family), inside
   `#[cfg(..)]`, `#![cfg(..)]`, the predicate of `#[cfg_attr(..)]`, and `cfg!(..)`.
   So the Windows code path is the one built on Linux (`--cfg sunset_linux`, set in
   .cargo/config.toml), and `cfg(not(windows))` stubs drop out.
2. `std::os::windows::` -> `crate::os_windows::`, with a crate-root alias to
   `std::os::windows` (Windows) or `sunset_linux_os::windows` (Linux).
3. Crate roots get `#[cfg(sunset_linux)] extern crate sunset_linux as _;` (links the Win32
   implementations).
4. `#[link(.., kind = "raw-dylib")]` becomes `#[cfg_attr(not(sunset_linux), link(..))]`.
5. `host!` calls into msvcp140/vcruntime140 use `extern "win64"` (the title's PE on Linux).
6. `fn on_wine()` answers true first (Proton-proven paths, see patch_on_wine).
6. Cargo.toml: the `cfg(windows)` dependency tables become `cfg(any(windows, unix))`
   and a `cfg(unix)` table adds `sunset_linux` and `sunset-linux-os`.
7. post-merge (CNF engine): the COFF-only directives of `global_asm!` (`.def ..; .endef`,
   `.seh_*`, `.section .text,"xr"`) are wrapped in `sunset_linux_asm!(coff, elf)`, defined at the
   crate root (wrap_coff_asm); the routines such assembly calls (`sym` operands) and the
   ones it defines for Rust to call are `extern "win64"` (patch_asm_abi).

Idempotent: a predicate that already names `sunset_linux` is left alone.
Usage: python3 tools/linux/widen-cfg.py [--check]
"""

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
CRATES = sorted(p for p in (ROOT / "crates").glob("sunset-*") if p.is_dir() and not p.name.startswith("sunset-linux")) + [ROOT / "apps" / "sunset"]
CFG_START = re.compile(r"\b(cfg_attr|cfg)(!?)\s*\(")
BARE = re.compile(r'(?<![\w"])windows(?![\w"])')
KEYED = re.compile(r'\b(target_os|target_family)\s*=\s*"windows"')
# `#[link(name = "kernel32")]` and `raw-dylib` name Windows libraries: on Linux the
# block becomes plain declarations, resolved by the sunset_linux crates.
RAW_DYLIB = re.compile(r'#\[link\((name\s*=\s*"[^"]+"[^)]*)\)\]')
USE_STD_GROUP = re.compile(r"use std::\{")
# `host!("msvcp140.dll", "name": extern "C" fn(..))`: on Windows the system's VC++ runtime,
# on Linux the title's own PE copy; both are MSVC x64 code, so the call is win64 everywhere.
VC_HOST_CALL = re.compile(r'(host(?:_or_return)?!\(\s*"(?:msvcp140|vcruntime140)[^"]*",\s*"[^"]+":\s*(?:unsafe\s+)?)extern "(?:C|system)"')
ROOT_BLOCK = """\
// Sunset Linux: on Linux the Win32 implementations are linked in, and
// `crate::os_windows` stands for `std::os::windows` (tools/linux/widen-cfg.py).
#[cfg(sunset_linux)]
extern crate sunset_linux as _;
#[cfg(all(windows, not(sunset_linux)))]
#[allow(unused_imports)]
pub(crate) use std::os::windows as os_windows;
#[cfg(all(sunset_linux, not(windows)))]
#[allow(unused_imports)]
pub(crate) use sunset_linux_os::windows as os_windows;
"""
DEPS_BLOCK = """
# Sunset Linux: the Linux implementations of the Win32 functions Sunset calls.
[target.'cfg(unix)'.dependencies]
sunset-linux = { workspace = true }
sunset-linux-os = { workspace = true }
"""


def matching_paren(text: str, open_at: int) -> int:
    depth, i, in_str = 0, open_at, False
    while i < len(text):
        c = text[i]
        if in_str:
            if c == "\\":
                i += 1
            elif c == '"':
                in_str = False
        elif c == '"':
            in_str = True
        elif c == "(":
            depth += 1
        elif c == ")":
            depth -= 1
            if depth == 0:
                return i
        i += 1
    return -1


def first_top_level_comma(text: str) -> int:
    depth, in_str = 0, False
    for i, c in enumerate(text):
        if in_str:
            if c == '"':
                in_str = False
        elif c == '"':
            in_str = True
        elif c == "(":
            depth += 1
        elif c == ")":
            depth -= 1
        elif c == "," and depth == 0:
            return i
    return len(text)


def widen_predicate(pred: str) -> str:
    if "sunset_linux" in pred or "windows" not in pred:
        return pred
    keyed = []

    def stash(m: re.Match) -> str:
        keyed.append(m.group(0))
        return f"\x00{len(keyed) - 1}\x00"

    pred = KEYED.sub(stash, pred)
    pred = BARE.sub("any(windows, sunset_linux)", pred)
    return re.sub(r"\x00(\d+)\x00", lambda m: f"any({keyed[int(m.group(1))]}, sunset_linux)", pred)


def widen_cfgs(text: str) -> tuple[str, int]:
    out, pos, count = [], 0, 0
    for m in CFG_START.finditer(text):
        if m.start() < pos:
            continue
        # skip identifiers like `my_cfg(` and paths like `x.cfg(`
        before = text[m.start() - 1] if m.start() else " "
        if before.isalnum() or before in "_.":
            continue
        open_at = m.end() - 1
        close_at = matching_paren(text, open_at)
        if close_at < 0:
            continue
        inner = text[open_at + 1:close_at]
        if m.group(1) == "cfg_attr":
            cut = first_top_level_comma(inner)
            new_inner = widen_predicate(inner[:cut]) + inner[cut:]
        else:
            new_inner = widen_predicate(inner)
        if new_inner != inner:
            count += 1
        out.append(text[pos:open_at + 1])
        out.append(new_inner)
        pos = close_at
    out.append(text[pos:])
    return "".join(out), count


def split_std_groups(text: str) -> str:
    """`use std::{a, os::windows::{X, Y}, b};` -> `use std::{a, b};` + `use crate::os_windows::{X, Y};`."""
    out, pos = [], 0
    for m in USE_STD_GROUP.finditer(text):
        if m.start() < pos:
            continue
        open_at = m.end() - 1
        depth, i = 0, open_at
        while i < len(text):
            depth += {"{": 1, "}": -1}.get(text[i], 0)
            if depth == 0:
                break
            i += 1
        group = text[open_at + 1:i]
        if "os::windows::" not in group:
            continue
        items, depth, cur = [], 0, ""
        for c in group:
            if c == "," and depth == 0:
                items.append(cur)
                cur = ""
                continue
            depth += {"{": 1, "}": -1}.get(c, 0)
            cur += c
        items.append(cur)
        moved = [it.strip()[len("os::windows::"):] for it in items if it.strip().startswith("os::windows::")]
        kept = [it.strip() for it in items if it.strip() and not it.strip().startswith("os::windows::")]
        end = text.index(";", i) + 1
        out.append(text[pos:m.start()])
        out.append("use std::{" + ", ".join(kept) + "};")
        out.append("".join(f"\nuse crate::os_windows::{mv};" for mv in moved))
        pos = end
    out.append(text[pos:])
    return "".join(out)


def insert_root_block(text: str, asm_macro: bool = False) -> str:
    widened = "#[cfg(any(windows, sunset_linux))]\n#[allow(unused_imports)]\npub(crate) use std::os::windows as os_windows;"
    text = text.replace(widened, widened.replace("any(windows, sunset_linux)", "all(windows, not(sunset_linux))"))
    if "extern crate sunset_linux as _;" in text:
        if asm_macro and "macro_rules! sunset_linux_asm" not in text:
            marker = "pub(crate) use sunset_linux_os::windows as os_windows;\n"
            if marker not in text:
                sys.exit("the crate root's sunset_linux block changed (update widen-cfg.py)")
            text = text.replace(marker, marker + ASM_MACRO_BLOCK, 1)
        return text
    lines = text.splitlines(keepends=True)
    i, in_attr = 0, False
    while i < len(lines):
        s = lines[i].strip()
        if in_attr:
            in_attr = not s.endswith("]")
            i += 1
        elif s.startswith("#![") :
            in_attr = not s.endswith("]")
            i += 1
        elif s.startswith("//") or s == "":
            i += 1
        else:
            break
    return "".join(lines[:i]) + ROOT_BLOCK + (ASM_MACRO_BLOCK if asm_macro else "") + "\n" + "".join(lines[i:])


def widen_cargo_toml(path: Path) -> bool:
    text = path.read_text()
    new = re.sub(r"\[target\.'cfg\(windows\)'\.(dependencies|dev-dependencies|build-dependencies)\]",
                 r"[target.'cfg(any(windows, unix))'.\1]", text)
    if "sunset-linux = { workspace = true }" not in new:
        new = new.rstrip("\n") + "\n" + DEPS_BLOCK
    if new != text:
        path.write_text(new)
        return True
    return False


ON_WINE_LINE = "    if cfg!(sunset_linux) {\n        return true; // Sunset Linux: take the Proton-proven paths (vkd3d-proton, a non-Windows host)\n    }\n"


def patch_on_wine(text: str) -> str:
    """Sunset asks `on_wine()` (ntdll exports `wine_get_version`) to pick the
    paths that work on vkd3d-proton and on a non-Windows host. Sunset Linux is both,
    so each definition answers true first; a site can be flipped back to the
    Windows path later, on a measurement."""
    out, pos = [], 0
    for m in re.finditer(r"fn on_wine\(\) -> bool \{\n", text):
        out.append(text[pos:m.end()])
        if not text[m.end():].startswith("    if cfg!(sunset_linux)"):
            out.append(ON_WINE_LINE)
        pos = m.end()
    out.append(text[pos:])
    return "".join(out)


def patch_translator_hash() -> None:
    """sunset-gpu/build.rs hashes sunset-shader's Cargo.lock closure into the shader
    cache key; on Linux that closure reaches the sunset_linux crates (and their
    dependencies), so a dependency change there threw every cached shader away."""
    path = ROOT / "crates" / "sunset-gpu" / "build.rs"
    text = path.read_text()
    if "sunset_linux" in text:
        return
    if "Cargo.lock" not in text:
        # post-merge (CNF engine): build.rs only compiles D3D12MA, and the shader cache key is
        # the BLAKE3 of sunset-shader's sources (sunset-gpu shader_cache.rs `build`), which no
        # Sunset Linux crate is part of: nothing to patch.
        print("widen-cfg: sunset-gpu/build.rs has no lockfile walk (post-merge): translator hash patch skipped")
        return
    old = "        if seen.insert(name.clone()) {\n            todo.extend(deps.get(&name).into_iter().flatten().cloned());\n        }"
    if old not in text:
        sys.exit(f"{path}: the lockfile walk changed (update widen-cfg.py)")
    new = ("        // Sunset Linux: the Linux implementation crates are not the translator\n"
           "        if name.starts_with(\"sunset_linux\") {\n            continue;\n        }\n" + old)
    path.write_text(text.replace(old, new, 1))


ASM_BLOCK = re.compile(r'unsafe extern "(?:system|C)" \{(?P<body>[^}]*)\}')
ASM_MACRO = re.compile(r"\b(?:global_asm|naked_asm)!\s*\(")
ASM_SYM = re.compile(r"=\s*sym\s+([A-Za-z_][A-Za-z0-9_]*)")


def asm_spans(text: str) -> list[tuple[int, int]]:
    """The `global_asm!(..)` and `naked_asm!(..)` invocations: (index of `(`, index of its `)`)."""
    spans = []
    for m in ASM_MACRO.finditer(text):
        close_at = matching_paren(text, m.end() - 1)
        if close_at > 0:
            spans.append((m.end() - 1, close_at))
    return spans


def patch_asm_abi(text: str) -> str:
    """Assembly written in `global_asm!`/`naked_asm!` is written for the Windows x64
    convention (arguments in rcx, rdx, r8, r9: sunset-gpu's safecopy, the loader's and the
    app's thunks around title code). On Linux `extern "system"` and `extern "C"` are
    System V, so both sides of such assembly become `extern "win64"` (the same convention
    on Windows x64):
    - the extern blocks that declare its routines for Rust to call (every function of the
      block is a `.globl` of the file, and one at least takes or returns something: a block
      of `fn name();` only names thunks entered from title code, whose addresses are all
      Rust uses, as `extern "C" fn()` values);
    - the Rust functions it calls or jumps to, named by its `sym` operands."""
    spans = asm_spans(text)
    if not spans:
        return text
    defined = set(re.findall(r"\.globl\s+([A-Za-z_][A-Za-z0-9_]*)", text))

    def fix(m: re.Match) -> str:
        names = re.findall(r"fn ([A-Za-z_][A-Za-z0-9_]*)\s*\(", m.group("body"))
        called = re.search(r"fn [A-Za-z_][A-Za-z0-9_]*\s*\(\s*[^)\s]|\)\s*->", m.group("body"))
        if names and all(n in defined for n in names) and called:
            return 'unsafe extern "win64" {' + m.group("body") + "}"
        return m.group(0)

    text = ASM_BLOCK.sub(fix, text)
    called = set()
    for open_at, close_at in asm_spans(text):
        called.update(ASM_SYM.findall(text[open_at:close_at]))
    for name in sorted(called):
        text = re.sub(r'extern "(?:system|C)"(\s+fn\s+' + re.escape(name) + r"\s*\()", r'extern "win64"\1', text)
    return text


ASM_MACRO_BLOCK = """\
// Sunset Linux: a line of assembly as COFF wants it (Windows) or as ELF does (Linux):
// tools/linux/widen-cfg.py wraps the COFF-only directives of `global_asm!` in it.
#[cfg(not(sunset_linux))]
#[allow(unused_macros)]
macro_rules! sunset_linux_asm {
    ($coff:literal, $elf:literal) => {
        $coff
    };
}
#[cfg(sunset_linux)]
#[allow(unused_macros)]
macro_rules! sunset_linux_asm {
    ($coff:literal, $elf:literal) => {
        $elf
    };
}
"""
STRING = re.compile(r'"(?:[^"\\]|\\.)*"', re.S)
COFF_DEF = re.compile(r"\.def\s+([A-Za-z_.$][\w.$]*)\s*;\s*\.scl\s+2\s*;\s*\.type\s+32\s*;\s*\.endef")


def elf_line(line: str) -> str | None:
    """The ELF form of a COFF-only line of assembly (as written in a Rust string literal);
    None for a line both assemblers take. The SEH unwind directives have no ELF form here:
    the routine has no unwind data on Linux."""
    s = line.strip()
    m = COFF_DEF.fullmatch(s)
    if m:
        return f".type {m.group(1)}, @function"
    if re.match(r"\.seh_\w+\b", s):
        return ""
    if re.fullmatch(r'\.section\s+\.text\s*,\s*\\"xr\\"', s):
        return '.section .text,\\"ax\\",@progbits'
    return None


def wrap_coff_asm(text: str) -> str:
    """Inside `global_asm!(..)`: each string literal that holds COFF-only lines is cut at
    them, and those lines go through `sunset_linux_asm!(coff, elf)`. A literal of several lines
    keeps its line ends in its pieces (pieces inside `concat!` are joined as they are)."""
    out, pos = [], 0
    for open_at, close_at in asm_spans(text):
        if open_at < pos:
            continue
        body = text[open_at:close_at]
        # literals already inside a `sunset_linux_asm!(..)` stay as they are
        done = []
        for m in re.finditer(r"sunset_linux_asm!\s*\(", body):
            end = matching_paren(body, m.end() - 1)
            done.append((m.start(), end))
        new_body, at = [], 0
        for m in STRING.finditer(body):
            if any(a <= m.start() < b for a, b in done):
                continue
            lines = m.group(0)[1:-1].split("\n")
            if all(elf_line(line) is None for line in lines):
                continue
            if len(lines) == 1:
                pieces = [f'sunset_linux_asm!("{lines[0]}", "{elf_line(lines[0])}")']
            else:
                pieces, plain = [], []
                for i, line in enumerate(lines):
                    end = "\\n" if i + 1 < len(lines) else ""
                    elf = elf_line(line)
                    if elf is None:
                        plain.append(line + ("\n" if i + 1 < len(lines) else ""))
                        continue
                    if plain:
                        pieces.append('"' + "".join(plain) + '"')
                        plain = []
                    pieces.append(f'sunset_linux_asm!("{line.strip()}{end}", "{elf}{end}")')
                if plain:
                    pieces.append('"' + "".join(plain) + '"')
            new_body.append(body[at:m.start()])
            new_body.append(",\n".join(pieces))
            at = m.end()
        new_body.append(body[at:])
        out.append(text[pos:open_at])
        out.append("".join(new_body))
        pos = close_at
    out.append(text[pos:])
    return "".join(out)


def patch_build_scripts() -> None:
    """apps/sunset/build.rs writes a Windows .def for every non-MSVC target, Linux included."""
    path = ROOT / "apps" / "sunset" / "build.rs"
    text = path.read_text()
    old = "        _ => {\n            let out = std::env::var(\"OUT_DIR\")"
    new = ("        // Sunset Linux: the .def is for windows-gnu only, not for the Linux build\n"
           "        _ if std::env::var(\"CARGO_CFG_TARGET_OS\").as_deref() == Ok(\"windows\") => {\n"
           "            let out = std::env::var(\"OUT_DIR\")")
    if "sunset_linux" in text:
        return
    if ".def" not in text:
        # post-merge (CNF engine): the build script writes no .def (its exports are MSVC
        # link arguments under CARGO_CFG_TARGET_ENV == "msvc"): nothing to patch.
        print("widen-cfg: apps/sunset/build.rs writes no .def (post-merge): build script patch skipped")
        return
    if old not in text:
        sys.exit(f"{path}: expected text not found (build script changed? update widen-cfg.py)")
    text = text.replace(old, new, 1)
    # close the match with an arm for other targets (Linux): nothing to export
    marker = "            println!(\"cargo:rustc-link-arg-bins={}\", def.display());\n        }\n    }\n}"
    if marker not in text:
        sys.exit(f"{path}: end of the match not found")
    text = text.replace(marker, "            println!(\"cargo:rustc-link-arg-bins={}\", def.display());\n        }\n        _ => {}\n    }\n}", 1)
    path.write_text(text)


def main() -> None:
    check = "--check" in sys.argv
    total_cfg, files = 0, 0
    for crate in CRATES:
        uses_os_windows = False
        uses_asm_macro = False
        for rs in sorted(crate.rglob("*.rs")):
            if "target" in rs.relative_to(ROOT).parts:
                continue
            text = rs.read_text()
            new, n = widen_cfgs(text)
            new = RAW_DYLIB.sub(r"#[cfg_attr(not(sunset_linux), link(\1))]", new)
            new = VC_HOST_CALL.sub(r'\1extern "win64"', new)
            new = patch_asm_abi(new)
            new = wrap_coff_asm(new)
            if "sunset_linux_asm!(" in new and "macro_rules! sunset_linux_asm" not in new:
                uses_asm_macro = True
            if "fn on_wine() -> bool {" in new:
                new = patch_on_wine(new)
            if "os::windows::" in new and "/src/" in str(rs):
                new = split_std_groups(new)
            if "std::os::windows::" in new and "/src/" in str(rs):
                new = new.replace("std::os::windows::", "crate::os_windows::")
                uses_os_windows = True
            if new != text:
                total_cfg += n
                files += 1
                if not check:
                    rs.write_text(new)
        roots = [crate / "src" / "lib.rs", crate / "src" / "main.rs"]
        for root in roots:
            if root.exists():
                text = root.read_text()
                new = insert_root_block(text, uses_asm_macro)
                if new != text and not check:
                    root.write_text(new)
        if not check:
            widen_cargo_toml(crate / "Cargo.toml")
        _ = uses_os_windows
    if not check:
        patch_build_scripts()
        patch_translator_hash()
    verb = "would change" if check else "changed"
    print(f"widen-cfg: {verb} {total_cfg} cfg predicates in {files} files over {len(CRATES)} crates")


if __name__ == "__main__":
    main()
