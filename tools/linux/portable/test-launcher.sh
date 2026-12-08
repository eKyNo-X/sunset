#!/usr/bin/env bash
# test-launcher.sh <package.tar.zst> [screenshot.png]: unpacks the package in a fresh ubuntu:22.04 (no GPU,
# no network) with only a desktop's usual libraries (X server, Mesa software GL, xkbcommon), starts
# ./sunset-start under Xvfb and saves a screenshot of the launcher; also `sunset --help`.
set -euo pipefail
PKG="$(readlink -f "${1:?package .tar.zst}")"; SHOT="$(readlink -f "${2:-${PKG%.tar.zst}-launcher.png}")"
podman build -q -t sunset-portable-test:22.04 - >/dev/null <<'C'
FROM docker.io/library/ubuntu:22.04
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
      xvfb x11-apps imagemagick zstd libgl1 libegl1 libgl1-mesa-dri libxkbcommon-x11-0 libxcursor1 libxrandr2 libxi6 fontconfig \
    && rm -rf /var/lib/apt/lists/*
C
podman run --rm --network none -v "$PKG:/pkg.tar.zst:ro" -v "$(dirname "$SHOT"):/shot" sunset-portable-test:22.04 sh -c '
  useradd -m u && cd /home/u && tar --zstd -xf /pkg.tar.zst && chown -R u . && d=$(ls -d sunset-linux-*)
  su u -c "cd $d && ./sunset --help" > /tmp/help.txt 2>&1; echo "sunset --help: exit $?"; head -5 /tmp/help.txt
  su u -c "Xvfb :9 -screen 0 1600x900x24 >/dev/null 2>&1 &"; sleep 2
  su u -c "cd $d && DISPLAY=:9 WAYLAND_DISPLAY= LIBGL_ALWAYS_SOFTWARE=1 timeout 20 ./sunset-start > /tmp/l.txt 2>&1 &"; sleep 12
  xwd -root -display :9 | convert xwd:- /shot/'"$(basename "$SHOT")"'
  echo "launcher log:"; tail -5 /tmp/l.txt; pgrep -f sunset-launcher >/dev/null && echo "launcher running after 12 s"'
echo "screenshot: $SHOT"
