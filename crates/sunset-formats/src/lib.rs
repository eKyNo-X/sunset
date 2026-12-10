//! Platform-level data formats, shared by every Xbox Series title.
//!
//! Each module is pure (bytes in, bytes out, no I/O): [`texture`] (the
//! GPU's tiled texture layouts and copies to and from linear rows). Planned:
//! BCPack textures, audio codecs (XMA2, Opus), and the zlib streams used by
//! hardware decompression.

// Sunset Linux: on Linux the Win32 implementations are linked in, and
// `crate::os_windows` stands for `std::os::windows` (tools/linux/widen-cfg.py).
#[cfg(sunset_linux)]
extern crate sunset_linux as _;
#[cfg(all(windows, not(sunset_linux)))]
#[allow(unused_imports)]
pub(crate) use std::os::windows as os_windows;
#[cfg(all(sunset_linux, not(windows)))]
#[allow(unused_imports)]
pub(crate) use sunset_linux_os::windows as os_windows;

pub mod abc;
pub mod bcpack;
pub mod gfx;
pub mod texture;
pub mod xma;
