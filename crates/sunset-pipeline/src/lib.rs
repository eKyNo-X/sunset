//! Offline conversion of the user's game data into host formats.
//!
//! Everything here runs on the user's machine, reads the user's files and
//! writes into the user's cache. Nothing produced here is ever committed:
//! derived data is still game data.
//!
//! The unit of work is a [`Converter`]: bytes in, bytes out, deterministic.
//! Results are stored in a content-addressed [`Cache`] keyed by converter
//! id, converter version and input bytes, so re-running the pipeline after
//! a game update or a converter fix only redoes what changed.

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

mod cache;

pub use cache::{Cache, CacheKey};

/// A deterministic transformation of one input into one output.
pub trait Converter: Send + Sync {
    /// Stable identifier, e.g. `"texture.detile"`. Part of the cache key.
    fn id(&self) -> &'static str;
    /// Bump whenever the output for a given input changes.
    fn version(&self) -> u32;
    fn convert(&self, input: &[u8]) -> anyhow::Result<Vec<u8>>;
}
