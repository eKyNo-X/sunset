Sunset Linux, portable package (x86_64)

Start: ./sunset-start (the launcher), or ./sunset directly.
Needs: a 64-bit distribution with glibc 2.35 or newer (Ubuntu 22.04+, Debian 12+, Fedora 36+...),
a Vulkan 1.3 GPU driver (NVIDIA proprietary recommended), Wayland or X11, PipeWire/PulseAudio/ALSA.
Your own copy of the game is required; none is included.

Contents: sunset, sunset-launcher, shader-replace/ (compiled replacement shaders),
lib/ (vkd3d-proton with Sunset's patches, SDL3, Vulkan loader, DirectXShaderCompiler).
DLSS is not included (NVIDIA licence terms): pick FSR in the launcher, or put NVIDIA's
libnvidia-ngx-dlss*.so (DLSS SDK) in a dlss/ folder beside sunset.
NixOS: prefer building from source (nix provides the libraries). To try this package there, enable
programs.nix-ld with libstdc++ among its libraries and point Vulkan at NVIDIA's driver:
VK_DRIVER_FILES=/run/opengl-driver/share/vulkan/icd.d/nvidia_icd.json ./sunset-start
Licenses: licenses/. Build details: BUILD-INFO.txt. Sources: see the project's page.
