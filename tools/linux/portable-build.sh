#!/usr/bin/env bash
# The portable Linux package of Sunset: a tar.zst that runs on glibc 2.35+ (Ubuntu 22.04+, Fedora...),
# built in a podman container (tools/linux/portable/Containerfile) from upstream sources at pinned
# versions: vkd3d-proton with tools/linux/vkd3d-proton's patches, SDL3, the Vulkan loader, DXC.
# Usage: tools/linux/portable-build.sh [--src REF] [--publish] [--shaders REF] [--profile P] [--jobs N]
#   --src      tree the binaries are built from (default public: the published sources)
#   --publish  that tree made by tools/sunset/publish.sh from REF (a public tree of a branch not yet published)
#   --shaders  tree whose shaders/replace is compiled into shader-replace/ (default dev: the public
#              tree leaves out the shaders derived from the title's own; their compiled forms ship here)
# Output: target/portable/sunset-linux-<src commit>-x86_64.tar.zst, audited (tools/linux/portable/audit.sh).
# Cache (sources, DXC build, cargo targets; ~15 GB): SUNSET_PORTABLE_CACHE, default target/portable-cache.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
SRC=public SHADERS=dev PROFILE=fast JOBS=8 PUBLISH=
while [ $# -gt 0 ]; do case "$1" in
  --src) SRC="$2"; shift 2;; --publish) PUBLISH=1; shift;; --shaders) SHADERS="$2"; shift 2;;
  --profile) PROFILE="$2"; shift 2;; --jobs) JOBS="$2"; shift 2;;
  *) sed -n '2,11p' "$0"; exit 2;; esac; done
[ -f "$ROOT/tools/linux/dcargo.local" ] && . "$ROOT/tools/linux/dcargo.local"
CACHE="${SUNSET_PORTABLE_CACHE:-$ROOT/target/portable-cache}"; OUT="$ROOT/target/portable"
REG="${CARGO_HOME:-$HOME/.cargo}"; mkdir -p "$CACHE" "$OUT"
NAME="sunset-linux-$(git -C "$ROOT" rev-parse --short=8 "$SRC")-x86_64"

# a tree per ref, its cargo target kept between runs
export_tree() { local ref="$1" d="$CACHE/tree-$2"
  [ -d "$d/target" ] && mv "$d/target" "$CACHE/target-$2"; rm -rf "$d"
  if [ "$2" = src ] && [ -n "$PUBLISH" ]; then (cd "$ROOT" && bash tools/sunset/publish.sh "$d" "$ref" >/dev/null)
  else mkdir -p "$d"; git -C "$ROOT" archive "$ref" | tar -x -C "$d"; fi
  [ -d "$CACHE/target-$2" ] && mv "$CACHE/target-$2" "$d/target"
  echo "$ref $(git -C "$ROOT" rev-parse --short=8 "$ref")" > "$d/.portable-ref"; }
export_tree "$SRC" src
if [ -z "$PUBLISH" ] && [ "$(git -C "$ROOT" rev-parse "$SRC")" = "$(git -C "$ROOT" rev-parse "$SHADERS")" ]; then SH="$CACHE/tree-src"
else export_tree "$SHADERS" shaders; SH="$CACHE/tree-shaders"; fi
# this branch's packaging files over the source tree until they are merged into it
cp -r "$ROOT/tools/linux/portable" "$CACHE/tree-src/tools/linux/"

podman build -q -t sunset-portable:22.04 -f "$ROOT/tools/linux/portable/Containerfile" "$ROOT/tools/linux/portable" >/dev/null
# no GPU and no device passed in; low priority (game runs may be on the machine)
DLSS="${SUNSET_PORTABLE_DLSS:-${SUNSET_DEPS:-}/dlss/310.9.16}"; DLSS_MOUNT=(); [ -f "$DLSS/LICENSE.txt" ] && DLSS_MOUNT=(-v "$DLSS:/build/dlss:ro")
nice -n 19 podman run --rm --cpus "$JOBS" -e JOBS="$JOBS" -e PROFILE="$PROFILE" -e NAME="$NAME" \
  -v "$CACHE/tree-src:/build/src" -v "$SH:/build/shaders" -v "$CACHE/tree-src/tools/linux/vkd3d-proton:/build/patches:ro" \
  -v "$CACHE:/build/cache" -v "$OUT:/build/out" -v "$REG:/cargo:O" "${DLSS_MOUNT[@]}" \
  sunset-portable:22.04 bash /build/src/tools/linux/portable/inside.sh
tar -C "$OUT" -cf - "$NAME" | zstd -q -19 -T"$JOBS" -f -o "$OUT/$NAME.tar.zst"
bash "$ROOT/tools/linux/portable/audit.sh" "$OUT/$NAME"
echo "$OUT/$NAME.tar.zst ($(du -h "$OUT/$NAME.tar.zst" | cut -f1))"
