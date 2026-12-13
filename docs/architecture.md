# Contributor architecture

This is a source-tree map for contributors to the compatibility layer. For installation and user-facing options, see [the documentation hub](../README.md#documentation-hub). Start with [CONTRIBUTING.md](../CONTRIBUTING.md) and AGENTS.md before changing code or opening a PR.

## Workspace map

The root [Cargo.toml](../Cargo.toml) defines a Rust workspace containing `apps/*` and `crates/*`. The following entry points are useful when tracing a bug to its owning subsystem.

| Component | Responsibility |
| --- | --- |
| [`apps/sunset`](../apps/sunset/src/main.rs) | Command-line front end: dispatch, inspection, translation, runtime startup and diagnostic reports. |
| [`sunset-core`](../crates/sunset-core/src/lib.rs) | Shared configuration, filesystem policy, logging, localization and switches. |
| [`sunset-pe`](../crates/sunset-pe/src/lib.rs) | Read-only PE32+ analysis in [`image.rs`](../crates/sunset-pe/src/image.rs) and COFF import-library analysis in [`implib.rs`](../crates/sunset-pe/src/implib.rs); not the place for executable patching. |
| [`sunset-loader`](../crates/sunset-loader/src/lib.rs) | Image preparation, native module loading, import resolution and TLS/thread lifecycle. |
| [`sunset-hle`](../crates/sunset-hle/src/lib.rs) | Console system API implementations, import registry and host pass-through policy. |
| [`sunset-gpu`](../crates/sunset-gpu/src/lib.rs) | Console graphics API implementation on host D3D12: resources, descriptors, queues, pipeline states and frame pacing. |
| [`sunset-shader`](../crates/sunset-shader/src/lib.rs) | Shader container parsing, GFX10 translation and host shader emission. |
| [`sunset-formats`](../crates/sunset-formats/src/lib.rs) | Pure platform data-format transformations: texture layouts in [`texture.rs`](../crates/sunset-formats/src/texture.rs), BCPack in [`bcpack.rs`](../crates/sunset-formats/src/bcpack.rs), and XMA in [`xma.rs`](../crates/sunset-formats/src/xma.rs). |
| [`sunset-pipeline`](../crates/sunset-pipeline/src/lib.rs) | Deterministic offline converters and content-addressed caching of their outputs. |
| [`sunset-game`](../crates/sunset-game/src/lib.rs) | Title-specific build identification, container formats, settings and hook definitions. |
| [`sunset-tracy`](../crates/sunset-tracy/src/lib.rs) | Optional profiling instrumentation shared across subsystems. |

## How the pieces fit together

- The CLI coordinates commands and runtime startup. Shared configuration and logging live in `sunset-core`, rather than in individual commands.
- `sunset-pe` reads image metadata. `sunset-loader` handles native loading and import binding; `sunset-hle` supplies console API implementations and decides which host imports are allowed. Keep parsing separate from runtime side effects.
- Graphics calls cross into `sunset-gpu`. Shader translation is a separate concern in `sunset-shader`; pure format transformations belong in `sunset-formats`. Do not assume the offline conversion cache in `sunset-pipeline` is the same as the GPU's runtime pipeline or shader caches.
- The `sunset-hle` DirectStorage submit-capacity benchmark and the limits of its measurements are described in the benchmark guide.
- For offline `sunset translate`, `SUNSET_HOST_MAX_WAVE=32` selects the 32-lane host path and `SUNSET_HOST_NVIDIA=1` enables NVIDIA-specific shader emission. These are translation overrides; they do not replace runtime GPU detection in `sunset-gpu` (`apps/sunset/src/translate.rs:180-190`).
- Title-specific behavior belongs in `sunset-game` where appropriate. Profiling instrumentation is exposed through `sunset-tracy` and the corresponding build feature.

## Choosing a first change

1. Locate the report in the grouped issue backlog and look for overlapping pull requests using the catalogs linked in AGENTS.md.
2. Follow the relevant entry point above to the owning module. Reproduce the problem on current `main` and add a focused regression test for code fixes. Prefer synthetic test inputs when practical.
3. Keep platform-specific work gated or on the correct track. Preserve adapter/driver/PIX scoping of Windows pipeline blobs and follow the shader-cache rules in `AGENTS.md`.
4. Keep user-supplied files and generated data outside the repository. Never commit game data, binaries, proprietary assets, dumps or keys.

## Verification

The contribution guide specifies these workspace checks:

```text
cargo test --workspace
cargo check --workspace --features diagnostics
cargo build --release -p sunset
```

Report which checks actually ran and distinguish unit tests from in-game and hardware verification. Performance changes need measured before/after evidence; shader changes need the cache-impact classification described in [CONTRIBUTING.md](../CONTRIBUTING.md) and AGENTS.md. Keep the PR limited to one change.
