// Sunset Linux: D3D12MemAlloc.cpp compares against IID_IUnknown, which vkd3d-proton's native headers
// declare and no library the program is linked with defines.
extern "C" const GUID IID_IUnknown = {0x00000000, 0x0000, 0x0000, {0xc0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46}};
