// Sunset Linux: the Direct3D 12 and DXGI declarations D3D12 Memory Allocator and the layer's shim are
// compiled against on Linux (`build.rs` includes this file before each source, with
// D3D12MA_D3D12_HEADERS_ALREADY_INCLUDED): vkd3d-proton's native headers, whose objects are
// the ones the layer calls there. Their C++ interfaces are the C tables vkd3d-proton fills
// (declaration order, `this` first, results larger than a register through a pointer:
// the headers define WIDL_EXPLICIT_AGGREGATE_RETURNS themselves).
//
// The allocator takes WCHAR for wchar_t (L"" literals, `wchar_t* m_Name`), and vkd3d-proton's
// headers say `unsigned short`. Built with -fshort-wchar, wchar_t is 16 bits here as well, so
// for these sources WCHAR is wchar_t: the same size and layout, another C++ type. The C
// library's wide functions count 32-bit units and are not used: the one the allocator calls
// (wcslen) is replaced below.
#pragma once

#include <algorithm>
#include <atomic>
#include <bit>
#include <cassert>
#include <climits>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <cwchar>
#include <malloc.h>
#include <mutex>
#include <shared_mutex>
#include <utility>

static_assert(sizeof(wchar_t) == 2, "build with -fshort-wchar (see sunset_linux_d3d12.h)");

#define WCHAR sunset_linux_vkd3d_WCHAR
#define LPCWSTR sunset_linux_vkd3d_LPCWSTR
#include <vkd3d_windows.h>
#undef WCHAR
#undef LPCWSTR
typedef wchar_t WCHAR;
typedef const WCHAR *LPCWSTR;
typedef WCHAR *LPWSTR;

#include <vkd3d_d3d12.h>
#include <vkd3d_dxgi1_4.h>

static inline size_t sunset_linux_wcslen16(const wchar_t *text)
{
    size_t n = 0;
    while (text[n])
        ++n;
    return n;
}
#define wcslen sunset_linux_wcslen16

// What the Windows headers have and vkd3d-proton's do not.
inline bool operator==(const GUID &a, const GUID &b)
{
    return !memcmp(&a, &b, sizeof(GUID));
}
inline bool operator!=(const GUID &a, const GUID &b)
{
    return !(a == b);
}
#ifndef IID_PPV_ARGS
#define IID_PPV_ARGS(out) __uuidof(**(out)), reinterpret_cast<void **>(out)
#endif
#ifndef ZeroMemory
#define ZeroMemory(at, bytes) memset((at), 0, (bytes))
#endif
#ifndef MAKE_HRESULT
#define MAKE_HRESULT(severity, facility, code) \
    ((HRESULT)(((unsigned int)(severity) << 31) | ((unsigned int)(facility) << 16) | ((unsigned int)(code))))
#endif
#ifndef SEVERITY_ERROR
#define SEVERITY_ERROR 1
#endif
#ifndef UINT64_MAX
#define UINT64_MAX 0xffffffffffffffffull
#endif
