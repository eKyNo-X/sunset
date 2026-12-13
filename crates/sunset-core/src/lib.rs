//! Shared plumbing for every sunset crate and tool.
//!
//! * [`config`]: where the user's files live (never inside the repository).
//! * [`policy`]: the runtime half of rule #1, refusing to write
//!   game-derived data into the source tree.
//! * [`logging`]: one tracing setup for all binaries.
//! * [`out`]: console lines that do not panic when they cannot be written.
//! * [`runinfo`]: facts about the run that the log's summaries repeat.
//! * [`wine`]: whether the process runs under Wine.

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

pub mod config;
pub mod i18n;
pub mod logging;
pub mod out;
pub mod pad;
pub mod policy;
pub mod runinfo;
pub mod switch;
pub mod wine;

pub use config::Config;
pub use policy::{PolicyError, ensure_outside_repo};

/// Native ultrawide output selected and verified by the runner before GPU startup.
pub static NATIVE_OUTPUT: std::sync::OnceLock<(u32, u32)> = std::sync::OnceLock::new();
