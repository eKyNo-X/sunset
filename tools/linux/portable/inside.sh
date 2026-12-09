#!/usr/bin/env bash
# Runs inside the build image (tools/linux/portable-build.sh starts it): native dependencies from their
# upstream sources at pinned versions, then sunset and the launcher, then the package folder.
# Mounts: /build/src (tree to build), /build/shaders (tree whose shaders/replace is compiled),
# /build/patches (vkd3d-proton patches), /build/cache (sources and builds, kept between runs), /build/out.
set -euo pipefail
J="${JOBS:-8}"; PROFILE="${PROFILE:-fast}"; NAME="${NAME:?}"
C=/build/cache; P=$C/prefix; mkdir -p "$P/bin" "$P/lib" "$C/log"
VKD3D_COMMIT=16ff748bd71a8662ac993fdf66f79370357608c4   # vkd3d-proton 3.2.0+ (the runs' base)
VULKAN_TAG=v1.4.363; SDL_TAG=release-3.4.18; DXC_TAG=v1.10.2605.37
step() { echo "== $(date +%H:%M:%S) $*"; }
done_() { [ -f "$C/$1.done" ]; }
mark() { touch "$C/$1.done"; }
clone_tag() { [ -d "$3/.git" ] || git -c advice.detachedHead=false clone -q --depth 1 --branch "$2" --recurse-submodules --shallow-submodules "$1" "$3"; }

if ! done_ vulkan; then step "Vulkan-Headers + Vulkan-Loader $VULKAN_TAG"
  clone_tag https://github.com/KhronosGroup/Vulkan-Headers "$VULKAN_TAG" "$C/Vulkan-Headers"
  clone_tag https://github.com/KhronosGroup/Vulkan-Loader "$VULKAN_TAG" "$C/Vulkan-Loader"
  cmake -S "$C/Vulkan-Headers" -B "$C/b-vkh" -G Ninja -DCMAKE_INSTALL_PREFIX="$P" >"$C/log/vkh.log"
  cmake --build "$C/b-vkh" --target install >>"$C/log/vkh.log"
  cmake -S "$C/Vulkan-Loader" -B "$C/b-vkl" -G Ninja -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX="$P" \
    -DVULKAN_HEADERS_INSTALL_DIR="$P" -DBUILD_TESTS=OFF >"$C/log/vkl.log"
  cmake --build "$C/b-vkl" -j "$J" --target install >>"$C/log/vkl.log"; mark vulkan; fi

if ! done_ sdl3; then step "SDL3 $SDL_TAG"
  clone_tag https://github.com/libsdl-org/SDL "$SDL_TAG" "$C/SDL"
  cmake -S "$C/SDL" -B "$C/b-sdl" -G Ninja -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX="$P" \
    -DSDL_SHARED=ON -DSDL_STATIC=OFF -DSDL_TESTS=OFF -DSDL_EXAMPLES=OFF -DSDL_INSTALL_TESTS=OFF >"$C/log/sdl.log"
  cmake --build "$C/b-sdl" -j "$J" --target install >>"$C/log/sdl.log"; mark sdl3; fi
# the backends SDL found (each opened at run time when the system has it)
echo "SDL3 backends: $(grep -o 'dynamic lib[A-Za-z0-9.-]*' "$C/log/sdl.log" | cut -d' ' -f2 | sort -u | tr '\n' ' ')"

if ! done_ dxc; then step "DirectXShaderCompiler $DXC_TAG (long)"
  clone_tag https://github.com/microsoft/DirectXShaderCompiler "$DXC_TAG" "$C/DXC"
  cmake -S "$C/DXC" -B "$C/b-dxc" -G Ninja -C "$C/DXC/cmake/caches/PredefinedParams.cmake" -DCMAKE_BUILD_TYPE=Release \
    -DLLVM_ENABLE_ASSERTIONS=OFF -DHLSL_INCLUDE_TESTS=OFF -DLLVM_INCLUDE_TESTS=OFF -DCLANG_INCLUDE_TESTS=OFF \
    -DSPIRV_BUILD_TESTS=OFF >"$C/log/dxc.log"
  nice -n 15 cmake --build "$C/b-dxc" -j "$J" --target dxc dxcompiler >>"$C/log/dxc.log" 2>&1 || { tail -30 "$C/log/dxc.log"; exit 1; }
  # libdxil (the validator that signs the containers) is open source since 1.8: target dxildll
  nice -n 15 cmake --build "$C/b-dxc" -j "$J" --target dxildll >>"$C/log/dxc.log" 2>&1 || echo "no dxildll target"
  cp -L "$C/b-dxc/bin/dxc" "$P/bin/"; cp -L "$C/b-dxc"/lib/libdxcompiler.so* "$P/lib/"; cp -L "$C/b-dxc"/lib/libdxil.so* "$P/lib/" 2>/dev/null || true
  mark dxc; fi

if ! done_ vkd3d-interop; then step "vkd3d-proton ${VKD3D_COMMIT:0:7} + patches"
  if [ ! -d "$C/vkd3d-proton/.git" ]; then
    git init -q "$C/vkd3d-proton"; git -C "$C/vkd3d-proton" remote add origin https://github.com/HansKristian-Work/vkd3d-proton
    git -C "$C/vkd3d-proton" fetch -q --depth 1 origin "$VKD3D_COMMIT"; git -C "$C/vkd3d-proton" checkout -q FETCH_HEAD
    git -C "$C/vkd3d-proton" submodule update -q --init --recursive
  fi
  git -C "$C/vkd3d-proton" checkout -q -- . && git -C "$C/vkd3d-proton" apply /build/patches/events.patch /build/patches/window-extent.patch /build/patches/interop-sequence.patch
  rm -rf "$C/b-vkd3d"
  meson setup "$C/b-vkd3d" "$C/vkd3d-proton" --buildtype release -Denable_tests=false -Denable_trace=false >"$C/log/vkd3d.log"
  nice -n 15 ninja -C "$C/b-vkd3d" -j "$J" >>"$C/log/vkd3d.log" 2>&1 || { tail -30 "$C/log/vkd3d.log"; exit 1; }
  cp -L "$C/b-vkd3d/libs/d3d12/libvkd3d-proton-d3d12.so" "$C/b-vkd3d/libs/d3d12core/libvkd3d-proton-d3d12core.so" "$P/lib/"
  mark vkd3d-interop; fi

export CARGO_HOME=/cargo RUSTUP_TOOLCHAIN=1.98.1 DXC="$P/bin/dxc" LD_LIBRARY_PATH="$P/lib"
# gcc 11 refuses D3D12MemAlloc.h's member named like its type ("changes meaning"), which newer gcc accepts
export CXXFLAGS_x86_64_unknown_linux_gnu=-fpermissive
export SUNSET_VKD3D_INCLUDE="$C/b-vkd3d/include:$C/vkd3d-proton/include"
# the executable finds the bundled libraries beside it (lib/) without a wrapper
export SUNSET_RUSTFLAGS='-C link-arg=-Wl,-rpath,$ORIGIN/lib -C link-arg=-Wl,--enable-new-dtags'
for t in /build/src /build/shaders; do [ -d "$t/vendor/windows" ] || (cd "$t" && python3 tools/linux/vendor.py >/dev/null); done

step "replacement shaders of /build/shaders (cargo check runs build.rs)"
nice -n 15 /build/shaders/tools/linux/dcargo check --offline -j "$J" -p sunset >"$C/log/shaders.log" 2>&1 || { grep -E '^error' -A8 "$C/log/shaders.log" | head -60; exit 1; }
[ -d /build/shaders/target/shader-replace ] || { echo "no shader-replace from /build/shaders"; exit 1; }

step "sunset ($PROFILE) from /build/src"
nice -n 15 /build/src/tools/linux/dcargo build --offline -j "$J" -p sunset --profile "$PROFILE" >"$C/log/sunset.log" 2>&1 || { grep -E '^error' -A8 "$C/log/sunset.log" | head -60; exit 1; }
BIN=/build/src/target/x86_64-unknown-linux-gnu/$PROFILE/sunset; [ -x "$BIN" ]

step "sunset-launcher (release, no bench)"
( cd /build/src/launcher && nice -n 15 cargo build --offline --release --no-default-features -j "$J" >"$C/log/launcher.log" 2>&1 ) || { grep -E '^error' -A8 "$C/log/launcher.log" | head -60; exit 1; }
LBIN=/build/src/launcher/target/release/sunset-launcher; [ -x "$LBIN" ]

step "package folder $NAME"
D=/build/out/$NAME; rm -rf "$D"; mkdir -p "$D/lib" "$D/licenses"
cp "$BIN" "$LBIN" "$D/"; strip --strip-debug "$D/sunset-launcher"
[ -f /build/src/launcher/assets/logo.png ] && cp /build/src/launcher/assets/logo.png "$D/logo.png"   # the launcher shows it from beside itself
patchelf --set-rpath '$ORIGIN/lib' "$D/sunset-launcher"
cp -r /build/shaders/target/shader-replace "$D/shader-replace"
cp -L "$P/lib/libvkd3d-proton-d3d12.so" "$P/lib/libvkd3d-proton-d3d12core.so" "$P/lib/libdxcompiler.so" "$D/lib/"
[ -f "$P/lib/libdxil.so" ] && cp -L "$P/lib/libdxil.so" "$D/lib/"
cp -L "$P/lib/libSDL3.so.0" "$P/lib/libvulkan.so.1" "$D/lib/"
for f in "$D"/lib/*.so*; do strip --strip-unneeded "$f"; patchelf --set-rpath '$ORIGIN' "$f"; done
cp /build/src/tools/linux/portable/start.sh "$D/sunset-start"; cp /build/src/tools/linux/portable/README.txt "$D/README.txt"
cp /build/src/LICENSE "$D/licenses/Sunset-GPL-3.0.txt"
# NVIDIA DLSS (upscaler, frame generation and ray reconstruction), redistributed under the DLSS SDK licence as larp's package
# does: in dlss/, which the engine finds beside its executable
if [ -d /build/dlss ]; then
  mkdir -p "$D/dlss"; cp -L /build/dlss/libnvidia-ngx-dlss.so.* /build/dlss/libnvidia-ngx-dlssg.so.* "$D/dlss/"
  cp -L /build/dlss/libnvidia-ngx-dlssd.so.* "$D/dlss/" 2>/dev/null || true   # ray reconstruction, where the SDK copy has it
  cp /build/dlss/LICENSE.txt "$D/licenses/NVIDIA-DLSS-SDK.txt"
fi
cp "$C/vkd3d-proton/LICENSE" "$D/licenses/vkd3d-proton-LGPL-2.1.txt"
cp "$C/SDL/LICENSE.txt" "$D/licenses/SDL3-zlib.txt"
cp "$C/Vulkan-Loader/LICENSE.txt" "$D/licenses/Vulkan-Loader-Apache-2.0.txt"
cp "$C/DXC/LICENSE.TXT" "$D/licenses/DirectXShaderCompiler-LLVM.txt" 2>/dev/null || cp "$C/DXC/LICENSE.txt" "$D/licenses/DirectXShaderCompiler-LLVM.txt"
{ echo "Sunset Linux portable package $NAME"
  echo "source: $(cat /build/src/.portable-ref 2>/dev/null)  shaders: $(cat /build/shaders/.portable-ref 2>/dev/null)  profile: $PROFILE"
  echo "vkd3d-proton $VKD3D_COMMIT + tools/linux/vkd3d-proton/{events,window-extent,interop-sequence}.patch"
  [ -d "$D/dlss" ] && echo "NVIDIA DLSS $(ls "$D/dlss" | tr '\n' ' ')"
  echo "Vulkan-Loader $VULKAN_TAG, SDL $SDL_TAG, DirectXShaderCompiler $DXC_TAG, built on Ubuntu 22.04 (glibc 2.35)"; } > "$D/BUILD-INFO.txt"
step "done"
