//! The few libc calls the core needs, declared here to keep the crate free of
//! dependencies. Implementation crates may use the `libc` crate instead.

use std::os::fd::RawFd;

unsafe extern "C" {
    pub fn dup(fd: RawFd) -> RawFd;
    pub fn close(fd: RawFd) -> i32;
}
