# Sunset

**Sunset is an Xbox Series X|S compatibility layer.** It runs an Xbox Series game you own on a PC,
natively on **Linux** (no Wine, no Proton) and on **Windows**: it runs the game's own x86-64 code on
your processor and stands in for the console's system and graphics. It is meant for any game; for
now one game is tested. Early development.

> **Legally obtained games only.** This repository holds no game files, code or assets, and no
> console firmware or keys. You need a game you own, dumped by you from your own console. We do not
> help with games obtained otherwise and do not say where to get games. Sunset is not affiliated
> with or endorsed by Microsoft, any game's developer or publisher, NVIDIA or AMD.

## How it works

```mermaid
flowchart TB
    G["<b>The game</b>: the dump's files, unchanged<br/>x86-64 code (PE, win64), packaged DLLs,<br/>archives, shaders for the console's GPU (RDNA2)"]
    S["<b>Sunset</b> (Rust), one code base<br/>loader · console APIs (HLE)<br/>console D3D12 → PC D3D12 · RDNA2 shaders → DXIL"]
    W["<b>On Windows</b><br/>Windows itself (kernel32, ntdll)<br/>D3D12 runtime and GPU driver"]
    L["<b>On Linux</b>: Sunset's native layer (crates/sunset_linux-*)<br/>memory, threads, exceptions, files, sound, window<br/><b>vkd3d-proton</b>: D3D12 → Vulkan, DXIL → SPIR-V<br/>Vulkan driver"]
    G -->|console and Windows APIs| S
    S -->|Win32, D3D12, DXIL| W
    S -->|Win32, D3D12, DXIL| L
```

Sunset's GPU code produces Direct3D 12 and DXIL on both systems; on Linux, vkd3d-proton turns them
into Vulkan and SPIR-V. Wine and Proton used to imitate the whole Windows system on Linux, which was
the slow part; Sunset answers the Windows calls itself, natively, and keeps only vkd3d-proton for the
graphics.

## What Sunset adds

Sunset follows its upstream engine closely (see [Credits](#credits)) and adds:

- the native Linux layer (`crates/sunset_linux-*`);
- the launcher (`launcher/`): picture, screen, controls, keyboard and save before each start;
- the F1 menu in a single style and Sunset's colours, with keyboard layouts (ZQSD on AZERTY, WASD
  on QWERTY) and every option classified (checked, unchecked, hidden where the platform cannot do it);
- one F3 key for the overlays: a small FPS box, the full stats (frame lows, memory by pool), nothing;
- DLSS frame generation natively (2x on RTX 40), fixes for 21:9 and 32:9 pictures.

## Requirements

- An x86-64 processor, 16 GB of memory or more (32 GB advised), a GPU with Direct3D 12 / Vulkan 1.3,
  ray tracing, mesh shaders and barycentrics: NVIDIA RTX 40 or 50 tested; AMD is kept in mind.
- **Linux**: a recent kernel (userfaultfd with write protection), the NVIDIA driver 620 or later,
  Wayland or X11, PipeWire.
- **Windows**: Windows 10 or 11, the current GPU driver.
- Your own dump of the game.

## Building

The Rust toolchain is pinned by `rust-toolchain.toml`.

### Linux

```bash
python3 tools/linux/vendor.py      # once: the windows crates, ungated for Linux (into vendor/)
tools/linux/dcargo build --profile fast -p sunset
```

`dcargo` sets `--cfg sunset_linux` and the native paths (cargo only reads `.cargo/config.toml` from the
current directory). Building needs **DXC** (`dxc` on the `PATH`, or `DXC`) and the headers of a
**vkd3d-proton** build. At run time Sunset loads native builds of vkd3d-proton, **SDL3**, the Vulkan
loader and DXC's `libdxcompiler.so` from one folder, named by `SUNSET_LIB`.

vkd3d-proton (tested at commit `16ff748`) is built with the patches in `tools/linux/vkd3d-proton/`:
`events.patch` and `window-extent.patch` always, `interop-sequence.patch` for native DLSS. By default
`dcargo` looks for the dependencies in `../sunset-deps` (`build/vkd3d-proton-events/include`,
`vkd3d-proton-src/include`); `SUNSET_DEPS` names another folder, and machine-specific settings can go
in `tools/linux/dcargo.local`.

The launcher is its own crate:

```bash
cd launcher && cargo build --release
```

### Windows

```bash
python tools/linux/vendor.py
cargo build --profile fast -p sunset
```

`vendor.py` makes `vendor/`, which the workspace's `[patch.crates-io]` names on every system; its changes keep
the Windows code paths as they are.

This is upstream's Windows build, renamed (Visual Studio Build Tools, the D3D12 Agility runtime,
NVIDIA's and AMD's upscaler files). Sunset's own
changes are checked on Linux first; reports from Windows are welcome.

## Running

- **Linux**: `launcher/sunset` (a script that sets the library paths, NixOS included), then **Play**.
  Without the launcher: `sunset play <the game's executable>` with `SUNSET_*` switches.
- **Windows**: `sunset.exe play <the game's executable>`.

The first start translates and compiles the game's shaders (several minutes); later starts reuse
the caches.

| Key | In the game |
| --- | --- |
| F1 | The settings menu (arrows, ZQSD or WASD; A/E or Q/E for the tabs) |
| F2 | The advisor: what limits the frame rate |
| F3 | Small FPS box, full stats, nothing |
| F8 | Vehicle camera centring |
| F9 or F6 | Let the mouse go, hold it again |

## Known issues

- **GPU crash with frame generation on** (NVIDIA Xid 13 / 109, the game closes) in some scenes, often a few
  minutes after loading: a read of a texture freed seconds before. Frame generation makes it much more
  frequent; keep it off (the default) for now. Being worked on.
- The first start translates and compiles the shaders for several minutes; the window may look frozen.

## Community

News, builds, help and bug reports: the Sunset community on Fluxer, https://fluxer.gg/0dq55C1l

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md).

## Credits

Sunset stands on, in order: **VIctory** and its forks; **CNF**,
whose sources name it `larp`; **Darner**, which brought its player features onto CNF. **XCL** was
a reference for how a game behaves under another layer; fixes inspired by it were written anew.
See [CREDITS.md](CREDITS.md). Thank you to all of these projects.

## License

GPL-3.0-or-later, as the projects it is built from: see [LICENSE](LICENSE).
