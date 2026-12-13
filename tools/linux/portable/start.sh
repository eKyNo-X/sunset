#!/bin/sh
# Starts the Sunset launcher of this package (the libraries are in lib/ beside it).
here="$(dirname "$(readlink -f "$0")")"
export SUNSET_LIB="${SUNSET_LIB:-$here/lib}" PATH="$here:$PATH"
# NixOS keeps the Vulkan drivers in /run/opengl-driver, where this package's own loader does not look:
# point it there when no driver file is in the usual places and none was given.
if [ -z "${VK_DRIVER_FILES:-}${VK_ICD_FILENAMES:-}" ] && [ -d /run/opengl-driver/share/vulkan/icd.d ] \
   && ! ls /usr/share/vulkan/icd.d/*.json /etc/vulkan/icd.d/*.json >/dev/null 2>&1; then
  icd="$(ls /run/opengl-driver/share/vulkan/icd.d/nvidia_icd*.json 2>/dev/null | head -n 1)"
  [ -n "$icd" ] || icd="$(ls /run/opengl-driver/share/vulkan/icd.d/*.json | tr '\n' ':' | sed 's/:$//')"
  export VK_DRIVER_FILES="$icd"
fi
# NixOS also keeps Wayland and X11 outside the standard library paths the launcher's window needs
# (libxkbcommon too, when it is not in the system profile: give it in LD_LIBRARY_PATH).
if [ -d /run/current-system/sw/lib ] && [ -d /run/opengl-driver ]; then
  export LD_LIBRARY_PATH="/run/opengl-driver/lib:/run/current-system/sw/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
fi
exec "$here/sunset-launcher" "$@"
