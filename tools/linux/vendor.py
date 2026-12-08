#!/usr/bin/env python3
"""Copy the `windows` crates Sunset Linux patches into vendor/ and un-gate them for Linux.

`windows`, `windows-core`, `windows-strings` and `windows-threading` compile
to nothing outside Windows (`#![cfg(windows)]`). Un-gated, their types,
interfaces and COM method calls work on Linux unchanged (vkd3d-proton native
uses the SysV ABI for COM, like `extern "system"` here), and their free
functions become plain `extern "system"` declarations that the sunset-linux crates
define at link time. The workspace `[patch.crates-io]` points at vendor/.

Idempotent: re-run after a `windows*` version bump (then update VERSIONS).
Usage: python3 tools/linux/vendor.py   (reads $CARGO_HOME, default ~/.cargo)
"""

import os
import re
import shutil
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
VERSIONS = {
    "windows": "0.62.2",
    "windows-core": "0.62.2",
    "windows-strings": "0.5.1",
    "windows-threading": "0.2.1",
}
MARK = "// Sunset Linux: built on every target"


def registry_src(name: str, version: str) -> Path:
    home = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo"))
    for index in sorted((home / "registry" / "src").glob("*")):
        candidate = index / f"{name}-{version}"
        if candidate.is_dir():
            return candidate
    # a fresh clone: cargo cannot fetch them (its manifest's patch names this vendor/ folder), so the
    # crate is downloaded from crates.io itself and unpacked beside vendor/
    import tarfile, urllib.request
    cache = ROOT / "target" / "vendor-src"
    cache.mkdir(parents=True, exist_ok=True)
    out = cache / f"{name}-{version}"
    if not out.is_dir():
        url = f"https://static.crates.io/crates/{name}/{name}-{version}.crate"
        print(f"vendor.py: {name}-{version} not in {home}/registry/src: downloading {url}")
        archive = cache / f"{name}-{version}.crate"
        urllib.request.urlretrieve(url, archive)
        with tarfile.open(archive) as t:
            t.extractall(cache, filter="data")
    return out


def ungate(path: Path, line: str) -> None:
    text = path.read_text()
    if MARK in text:
        return
    if line not in text:
        sys.exit(f"{path}: expected `{line}` (crate changed? check the patch)")
    path.write_text(text.replace(line, MARK, 1))


def patch_hstring(path: Path) -> None:
    """Three OsStr conversions use std::os::windows; give them a portable path."""
    text = path.read_text()
    if "Sunset Linux" in text:
        return
    subs = [
        (
            "std::os::windows::ffi::OsStringExt::from_wide(self)",
            "{ // Sunset Linux\n        #[cfg(windows)] { std::os::windows::ffi::OsStringExt::from_wide(self) }\n"
            "        #[cfg(not(windows))] { std::ffi::OsString::from(String::from_utf16_lossy(self)) } }",
        ),
        (
            "            Self::from_wide_iter(\n"
            "                std::os::windows::ffi::OsStrExt::encode_wide(value),\n"
            "                value.len(),\n"
            "            )",
            "            // Sunset Linux\n"
            "            #[cfg(windows)]\n"
            "            return Self::from_wide_iter(std::os::windows::ffi::OsStrExt::encode_wide(value), value.len());\n"
            "            #[cfg(not(windows))]\n"
            "            {\n"
            "                let wide: Vec<u16> = value.to_string_lossy().encode_utf16().collect();\n"
            "                Self::from_wide_iter(wide.iter().copied(), wide.len())\n"
            "            }",
        ),
        (
            "            .eq(std::os::windows::ffi::OsStrExt::encode_wide(other))",
            "            .eq({ // Sunset Linux\n"
            "                #[cfg(windows)]\n"
            "                let wide: Vec<u16> = std::os::windows::ffi::OsStrExt::encode_wide(other).collect();\n"
            "                #[cfg(not(windows))]\n"
            "                let wide: Vec<u16> = other.to_string_lossy().encode_utf16().collect();\n"
            "                wide\n"
            "            })",
        ),
    ]
    for old, new in subs:
        if old not in text:
            sys.exit(f"{path}: expected text not found (windows-strings changed?)")
        text = text.replace(old, new, 1)
    path.write_text(text)


def patch_pcwstr(path: Path) -> None:
    """`PCWSTR::len` calls `wcslen`: glibc's counts 32-bit wchar_t, so on Linux
    every UTF-16 length came out wrong. Scan the u16 units instead."""
    text = path.read_text()
    if "Sunset Linux" in text:
        return
    old = "        unsafe extern \"C\" {\n            fn wcslen(s: *const u16) -> usize;\n        }\n        unsafe { wcslen(self.0) }"
    new = ("        // Sunset Linux: glibc's wcslen counts 32-bit wchar_t; UTF-16 is scanned here\n"
           "        #[cfg(not(windows))]\n        {\n            let mut n = 0;\n"
           "            while unsafe { *self.0.add(n) } != 0 {\n                n += 1;\n            }\n            n\n        }\n"
           "        #[cfg(windows)]\n        {\n            unsafe extern \"C\" {\n                fn wcslen(s: *const u16) -> usize;\n            }\n"
           "            unsafe { wcslen(self.0) }\n        }")
    if old not in text:
        sys.exit(f"{path}: expected wcslen body not found (windows-strings changed?)")
    path.write_text(text.replace(old, new, 1))


def main() -> None:
    vendor = ROOT / "vendor"
    vendor.mkdir(exist_ok=True)
    for name, version in VERSIONS.items():
        dst = vendor / name
        src = registry_src(name, version)
        if dst.exists():
            shutil.rmtree(dst)
        shutil.copytree(src, dst, symlinks=True)
    ungate(vendor / "windows/src/lib.rs", "#![cfg(windows)]")
    ungate(vendor / "windows-strings/src/lib.rs", "#![cfg(windows)]")
    ungate(vendor / "windows-threading/src/lib.rs", "#![cfg(windows)]")
    core_lib = vendor / "windows-core/src/lib.rs"
    text = core_lib.read_text()
    if MARK not in text:
        core_lib.write_text(re.sub(r'#\[cfg\(windows\)\]\ninclude!\("windows.rs"\);',
                                   MARK + '\ninclude!("windows.rs");', text, count=1))
    imp = vendor / "windows-core/src/imp/mod.rs"
    text = imp.read_text()
    if MARK not in text:
        imp.write_text(re.sub(r'#\[cfg\(windows\)\]\ninclude!\("windows.rs"\);',
                              MARK + '\ninclude!("windows.rs");', text, count=1))
    patch_hstring(vendor / "windows-strings/src/hstring.rs")
    patch_pcwstr(vendor / "windows-strings/src/pcwstr.rs")
    for p in (core_lib, imp):
        if MARK not in p.read_text():
            sys.exit(f"{p}: the windows.rs include was not found (windows-core changed?)")
    print("vendor/: " + ", ".join(f"{n} {v}" for n, v in VERSIONS.items()) + " un-gated")


if __name__ == "__main__":
    main()
