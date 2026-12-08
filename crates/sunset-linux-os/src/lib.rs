//! Sunset Linux: the parts of `std::os::windows` that Sunset uses, for Linux.
//!
//! Sunset's crate roots alias `std::os::windows` (Windows) or
//! `sunset_linux_os::windows` (Linux) as `crate::os_windows` (see
//! `tools/linux/widen-cfg.py`), so the code reads the same on both.
//! Handles follow `sunset_linux_core`: a file is an fd handle, so
//! `File::from_raw_handle` takes the descriptor over, as on Windows.
//!
//! Every item `rg "crate::os_windows" crates apps` finds is here, with the
//! Windows meaning that Linux can carry:
//! - `OpenOptionsExt`: access rights become read/write/append;
//!   `FILE_FLAG_WRITE_THROUGH` is `O_DSYNC`; `FILE_ATTRIBUTE_READONLY` on a
//!   new file is mode 0444. shortcut: share modes are accepted and not
//!   enforced (Linux has no sharing violations: the tests of
//!   `sunset-core/src/folders.rs` and `sunset-gpu/src/save_share.rs` that hold
//!   a file "locked" with `share_mode(0)` cannot hold it here);
//!   `FILE_FLAG_NO_BUFFERING` and `FILE_FLAG_OVERLAPPED` keep the page cache
//!   and plain descriptors (correct, if not as fast), and
//!   `FILE_FLAG_DELETE_ON_CLOSE` cannot be asked of `open(2)` through std
//!   (`sunset-linux-host`'s `CreateFileW` does it).
//! - `FileExt::seek_read`/`seek_write` are `pread`/`pwrite`. shortcut: the
//!   file position does not move, where Windows' moves it; Sunset reads at
//!   offsets only, from several threads.
//! - `OsStrExt::encode_wide` encodes UTF-8 paths as UTF-16 (bytes that are
//!   not UTF-8 become U+FFFD); `OsStringExt::from_wide` decodes back.
//! - `CommandExt`: `raw_arg` splits its text with Windows' command line rules
//!   (what the child's CRT would do on Windows); creation flags with a
//!   priority class run the child at that nice value, and
//!   `CREATE_NEW_PROCESS_GROUP` / `DETACHED_PROCESS` start it in a process
//!   group of its own (no Ctrl+C from this terminal).
//! - A handle that is no descriptor, given to `File::from_raw_handle`, makes
//!   a `File` every I/O call fails on (`EBADF`), as Windows' does with an
//!   invalid handle, instead of std's abort on descriptor -1.

/// A descriptor that fails every read and write (`O_PATH` on `/dev/null`),
/// for a handle that is no descriptor.
fn dead_fd() -> std::os::fd::RawFd {
    use std::os::fd::IntoRawFd;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags_path()
        .open("/dev/null")
        .map(IntoRawFd::into_raw_fd)
        .unwrap_or(-1)
}

trait PathOnly {
    fn custom_flags_path(&mut self) -> &mut Self;
}

impl PathOnly for std::fs::OpenOptions {
    fn custom_flags_path(&mut self) -> &mut Self {
        use std::os::unix::fs::OpenOptionsExt;
        // O_PATH | O_CLOEXEC: no I/O through it.
        self.custom_flags(0o10_000_000 | 0o2_000_000)
    }
}

/// The descriptor of an fd handle, or a dead one ([`dead_fd`]).
fn fd_or_dead(handle: usize) -> std::os::fd::RawFd {
    sunset_linux_core::handle_fd(handle).unwrap_or_else(dead_fd)
}

pub mod windows {
    pub mod ffi {
        use std::ffi::{OsStr, OsString};

        /// `encode_wide` as UTF-16 of the (lossy) UTF-8 string.
        pub trait OsStrExt {
            fn encode_wide(&self) -> std::vec::IntoIter<u16>;
        }

        impl OsStrExt for OsStr {
            fn encode_wide(&self) -> std::vec::IntoIter<u16> {
                self.to_string_lossy().encode_utf16().collect::<Vec<_>>().into_iter()
            }
        }

        pub trait OsStringExt {
            fn from_wide(wide: &[u16]) -> Self;
        }

        impl OsStringExt for OsString {
            fn from_wide(wide: &[u16]) -> Self {
                OsString::from(String::from_utf16_lossy(wide))
            }
        }
    }

    pub mod fs {
        use std::fs::{File, OpenOptions};
        use std::io;
        use std::path::Path;

        const GENERIC_READ: u32 = 0x8000_0000;
        const GENERIC_WRITE: u32 = 0x4000_0000;
        const GENERIC_EXECUTE: u32 = 0x2000_0000;
        const GENERIC_ALL: u32 = 0x1000_0000;
        const MAXIMUM_ALLOWED: u32 = 0x0200_0000;
        const FILE_READ_DATA: u32 = 1;
        const FILE_WRITE_DATA: u32 = 2;
        const FILE_APPEND_DATA: u32 = 4;
        const FILE_FLAG_WRITE_THROUGH: u32 = 0x8000_0000;
        const FILE_ATTRIBUTE_READONLY: u32 = 1;

        /// Windows open options (see the crate's notes for what is kept).
        pub trait OpenOptionsExt {
            fn access_mode(&mut self, access: u32) -> &mut Self;
            fn share_mode(&mut self, share: u32) -> &mut Self;
            fn custom_flags(&mut self, flags: u32) -> &mut Self;
            fn attributes(&mut self, attributes: u32) -> &mut Self;
            fn security_qos_flags(&mut self, flags: u32) -> &mut Self;
        }

        impl OpenOptionsExt for OpenOptions {
            /// As std on Windows, the rights replace what `read`/`write`/`append` asked.
            fn access_mode(&mut self, access: u32) -> &mut Self {
                let all = access & (GENERIC_ALL | MAXIMUM_ALLOWED) != 0;
                let read = all || access & (GENERIC_READ | GENERIC_EXECUTE | FILE_READ_DATA) != 0;
                let write = all || access & (GENERIC_WRITE | FILE_WRITE_DATA) != 0;
                let append = !write && access & FILE_APPEND_DATA != 0;
                // Rights to attributes, delete or synchronise alone: open for reading,
                // which every file Sunset opens so allows.
                self.read(read || (!write && !append)).write(write).append(append)
            }

            fn share_mode(&mut self, _share: u32) -> &mut Self {
                self
            }

            fn custom_flags(&mut self, flags: u32) -> &mut Self {
                if flags & FILE_FLAG_WRITE_THROUGH != 0 {
                    std::os::unix::fs::OpenOptionsExt::custom_flags(self, libc_o_dsync());
                }
                self
            }

            fn attributes(&mut self, attributes: u32) -> &mut Self {
                if attributes & FILE_ATTRIBUTE_READONLY != 0 {
                    std::os::unix::fs::OpenOptionsExt::mode(self, 0o444);
                }
                self
            }

            fn security_qos_flags(&mut self, _flags: u32) -> &mut Self {
                self
            }
        }

        /// `O_DSYNC` on Linux (x86-64).
        const fn libc_o_dsync() -> i32 {
            0o10_000
        }

        pub trait FileExt {
            fn seek_read(&self, buf: &mut [u8], offset: u64) -> io::Result<usize>;
            fn seek_write(&self, buf: &[u8], offset: u64) -> io::Result<usize>;
        }

        impl FileExt for File {
            fn seek_read(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
                std::os::unix::fs::FileExt::read_at(self, buf, offset)
            }
            fn seek_write(&self, buf: &[u8], offset: u64) -> io::Result<usize> {
                std::os::unix::fs::FileExt::write_at(self, buf, offset)
            }
        }

        /// What std's Windows `MetadataExt` answers, from the Linux file's own figures
        /// (post-merge's DirectStorage store keys a file by its size and write time).
        pub trait MetadataExt {
            fn file_attributes(&self) -> u32;
            fn creation_time(&self) -> u64;
            fn last_access_time(&self) -> u64;
            fn last_write_time(&self) -> u64;
            fn file_size(&self) -> u64;
        }

        /// A Unix time (seconds, nanoseconds) as a `FILETIME`: 100 ns units since 1601.
        fn filetime(seconds: i64, nanoseconds: i64) -> u64 {
            const UNIX_EPOCH_AS_FILETIME: i64 = 116_444_736_000_000_000;
            (seconds * 10_000_000 + nanoseconds / 100 + UNIX_EPOCH_AS_FILETIME).max(0) as u64
        }

        impl MetadataExt for std::fs::Metadata {
            fn file_attributes(&self) -> u32 {
                const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
                const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;
                let read_only = if self.permissions().readonly() { FILE_ATTRIBUTE_READONLY } else { 0 };
                if self.is_dir() {
                    FILE_ATTRIBUTE_DIRECTORY | read_only
                } else if read_only != 0 {
                    read_only
                } else {
                    FILE_ATTRIBUTE_NORMAL
                }
            }
            /// Linux keeps no creation time std reads portably: the change time stands in.
            fn creation_time(&self) -> u64 {
                use std::os::unix::fs::MetadataExt as _;
                filetime(self.ctime(), self.ctime_nsec())
            }
            fn last_access_time(&self) -> u64 {
                use std::os::unix::fs::MetadataExt as _;
                filetime(self.atime(), self.atime_nsec())
            }
            fn last_write_time(&self) -> u64 {
                use std::os::unix::fs::MetadataExt as _;
                filetime(self.mtime(), self.mtime_nsec())
            }
            fn file_size(&self) -> u64 {
                self.len()
            }
        }

        pub fn symlink_dir<P: AsRef<Path>, Q: AsRef<Path>>(original: P, link: Q) -> io::Result<()> {
            std::os::unix::fs::symlink(original, link)
        }

        pub fn symlink_file<P: AsRef<Path>, Q: AsRef<Path>>(original: P, link: Q) -> io::Result<()> {
            std::os::unix::fs::symlink(original, link)
        }
    }

    pub mod io {
        use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd};

        pub type RawHandle = *mut core::ffi::c_void;

        pub trait AsRawHandle {
            fn as_raw_handle(&self) -> RawHandle;
        }

        pub trait FromRawHandle {
            /// # Safety
            /// `handle` must be an open handle the caller owns.
            unsafe fn from_raw_handle(handle: RawHandle) -> Self;
        }

        pub trait IntoRawHandle {
            fn into_raw_handle(self) -> RawHandle;
        }

        macro_rules! fd_backed {
            ($($t:ty),*) => {$(
                impl AsRawHandle for $t {
                    fn as_raw_handle(&self) -> RawHandle {
                        sunset_linux_core::fd_handle(self.as_raw_fd()) as RawHandle
                    }
                }
            )*};
        }
        fd_backed!(
            std::fs::File,
            std::io::Stdin,
            std::io::Stdout,
            std::io::Stderr,
            std::process::ChildStdin,
            std::process::ChildStdout,
            std::process::ChildStderr
        );

        impl<T> AsRawHandle for std::thread::JoinHandle<T> {
            fn as_raw_handle(&self) -> RawHandle {
                use std::os::unix::thread::JoinHandleExt;
                sunset_linux_core::pthread_handle(self.as_pthread_t() as usize) as RawHandle
            }
        }

        impl FromRawHandle for std::fs::File {
            unsafe fn from_raw_handle(handle: RawHandle) -> Self {
                let fd = crate::fd_or_dead(handle as usize);
                // SAFETY: the caller hands over an open fd handle it owns (or a
                // dead descriptor of ours stands in).
                unsafe { std::fs::File::from_raw_fd(fd) }
            }
        }

        impl IntoRawHandle for std::fs::File {
            fn into_raw_handle(self) -> RawHandle {
                sunset_linux_core::fd_handle(self.into_raw_fd()) as RawHandle
            }
        }

        /// An owned handle: closed through `sunset_linux_core::close` when dropped.
        #[derive(Debug)]
        pub struct OwnedHandle(usize);

        impl OwnedHandle {
            pub fn try_clone(&self) -> std::io::Result<Self> {
                sunset_linux_core::duplicate(self.0).map(OwnedHandle).ok_or_else(std::io::Error::last_os_error)
            }
        }

        impl Drop for OwnedHandle {
            fn drop(&mut self) {
                sunset_linux_core::close(self.0);
            }
        }

        impl AsRawHandle for OwnedHandle {
            fn as_raw_handle(&self) -> RawHandle {
                self.0 as RawHandle
            }
        }

        impl FromRawHandle for OwnedHandle {
            unsafe fn from_raw_handle(handle: RawHandle) -> Self {
                OwnedHandle(handle as usize)
            }
        }

        impl IntoRawHandle for OwnedHandle {
            fn into_raw_handle(self) -> RawHandle {
                let h = self.0;
                std::mem::forget(self);
                h as RawHandle
            }
        }

        impl OwnedHandle {
            /// The descriptor of an fd handle, ownership included (a dead one
            /// otherwise: every use then fails, as with an invalid handle).
            fn into_fd(self) -> std::os::fd::OwnedFd {
                let fd = crate::fd_or_dead(self.0);
                if sunset_linux_core::handle_fd(self.0).is_none() {
                    // Not a descriptor: the handle is closed as the drop would have.
                    sunset_linux_core::close(self.0);
                }
                std::mem::forget(self);
                // SAFETY: an fd handle owns its descriptor (or the dead one is ours); we take it over.
                unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) }
            }
        }

        impl From<OwnedHandle> for std::fs::File {
            fn from(h: OwnedHandle) -> Self {
                std::fs::File::from(h.into_fd())
            }
        }

        impl From<OwnedHandle> for std::process::Stdio {
            fn from(h: OwnedHandle) -> Self {
                std::process::Stdio::from(h.into_fd())
            }
        }
    }

    pub mod process {
        use std::ffi::OsStr;
        use std::process::{Command, ExitStatus};

        const DETACHED_PROCESS: u32 = 0x8;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x200;
        const IDLE_PRIORITY_CLASS: u32 = 0x40;
        const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x4000;
        const ABOVE_NORMAL_PRIORITY_CLASS: u32 = 0x8000;
        const HIGH_PRIORITY_CLASS: u32 = 0x80;

        /// Windows process creation (see the crate's notes).
        pub trait CommandExt {
            fn creation_flags(&mut self, flags: u32) -> &mut Command;
            fn raw_arg<S: AsRef<OsStr>>(&mut self, arg: S) -> &mut Command;
        }

        /// A command line's arguments, as a Windows child's CRT splits them:
        /// white space separates, quotes group, backslashes are literal except
        /// before a quote (2n+1 of them make n and a quote).
        pub(crate) fn split_args(line: &str) -> Vec<String> {
            let chars: Vec<char> = line.chars().collect();
            let (mut args, mut i) = (Vec::new(), 0);
            loop {
                while i < chars.len() && (chars[i] == ' ' || chars[i] == '\t') {
                    i += 1;
                }
                if i >= chars.len() {
                    return args;
                }
                let (mut arg, mut quoted) = (String::new(), false);
                while i < chars.len() && (quoted || (chars[i] != ' ' && chars[i] != '\t')) {
                    match chars[i] {
                        '\\' => {
                            let n = chars[i..].iter().take_while(|&&c| c == '\\').count();
                            i += n;
                            if chars.get(i) == Some(&'"') {
                                arg.extend(std::iter::repeat_n('\\', n / 2));
                                if n % 2 == 1 {
                                    arg.push('"');
                                    i += 1;
                                }
                            } else {
                                arg.extend(std::iter::repeat_n('\\', n));
                            }
                        }
                        '"' if quoted && chars.get(i + 1) == Some(&'"') => {
                            arg.push('"');
                            i += 2;
                        }
                        '"' => {
                            quoted = !quoted;
                            i += 1;
                        }
                        c => {
                            arg.push(c);
                            i += 1;
                        }
                    }
                }
                args.push(arg);
            }
        }

        impl CommandExt for Command {
            fn creation_flags(&mut self, flags: u32) -> &mut Command {
                use std::os::unix::process::CommandExt as _;
                if flags & (DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP) != 0 {
                    self.process_group(0);
                }
                let nice = if flags & IDLE_PRIORITY_CLASS != 0 {
                    Some(19)
                } else if flags & BELOW_NORMAL_PRIORITY_CLASS != 0 {
                    Some(5)
                } else if flags & ABOVE_NORMAL_PRIORITY_CLASS != 0 {
                    Some(-5)
                } else if flags & HIGH_PRIORITY_CLASS != 0 {
                    Some(-10)
                } else {
                    None
                };
                if let Some(nice) = nice {
                    unsafe extern "C" {
                        fn setpriority(which: i32, who: u32, prio: i32) -> i32;
                    }
                    // SAFETY: runs in the child between fork and exec; setpriority is
                    // a plain system call. A raise the child may not make is ignored,
                    // as the class was a wish.
                    unsafe {
                        self.pre_exec(move || {
                            setpriority(0, 0, nice);
                            Ok(())
                        });
                    }
                }
                self
            }

            fn raw_arg<S: AsRef<OsStr>>(&mut self, arg: S) -> &mut Command {
                self.args(split_args(&arg.as_ref().to_string_lossy()))
            }
        }

        pub trait ExitStatusExt {
            fn from_raw(raw: u32) -> Self;
        }

        impl ExitStatusExt for ExitStatus {
            /// A normal exit with this code (wait status layout: code << 8;
            /// codes above 255 keep their low byte, all Linux carries).
            fn from_raw(raw: u32) -> Self {
                std::os::unix::process::ExitStatusExt::from_raw(((raw & 0xff) << 8) as i32)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::windows::ffi::{OsStrExt, OsStringExt};
    use super::windows::fs::OpenOptionsExt;
    use super::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use super::windows::process::{CommandExt, ExitStatusExt};
    use std::ffi::{OsStr, OsString};
    use std::io::{Read, Write};

    #[test]
    fn wide_strings_round_trip() {
        let wide: Vec<u16> = OsStr::new("Lucía/é").encode_wide().collect();
        assert_eq!(OsString::from_wide(&wide), "Lucía/é");
    }

    #[test]
    fn a_file_handle_is_its_fd() {
        let file = std::fs::File::open("/proc/self/stat").unwrap();
        let h = file.as_raw_handle();
        assert_eq!(sunset_linux_core::handle_fd(h as usize), Some(std::os::fd::AsRawFd::as_raw_fd(&file)));
        let raw = std::os::fd::IntoRawFd::into_raw_fd(file);
        // SAFETY: we own the descriptor we just released.
        let back = unsafe { std::fs::File::from_raw_handle(sunset_linux_core::fd_handle(raw) as _) };
        assert!(back.metadata().is_ok());
    }

    #[test]
    fn a_handle_that_is_no_descriptor_fails_its_io_without_aborting() {
        // SAFETY: an invalid handle, as Windows code may pass one.
        let mut f = unsafe { std::fs::File::from_raw_handle(usize::MAX as _) };
        let mut buf = [0u8; 4];
        assert!(f.read(&mut buf).is_err());
        assert!(f.write(b"x").is_err());
        // SAFETY: a table handle value that is not open.
        let owned = unsafe { OwnedHandle::from_raw_handle(0x1000 as _) };
        let mut f = std::fs::File::from(owned);
        assert!(f.write(b"x").is_err());
    }

    #[test]
    fn access_rights_and_attributes_map_to_open_flags() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("ro.txt");
        let mut f = std::fs::OpenOptions::new()
            .access_mode(0x4000_0000)
            .create(true)
            .truncate(false)
            .attributes(1)
            .custom_flags(0x8000_0000)
            .open(&p)
            .unwrap();
        f.write_all(b"data").unwrap();
        drop(f);
        assert!(std::fs::metadata(&p).unwrap().permissions().readonly());
        // FILE_APPEND_DATA alone appends.
        let q = dir.path().join("log.txt");
        std::fs::write(&q, b"a").unwrap();
        let mut f = std::fs::OpenOptions::new().access_mode(4).open(&q).unwrap();
        f.write_all(b"b").unwrap();
        assert_eq!(std::fs::read(&q).unwrap(), b"ab");
    }

    #[test]
    fn raw_args_split_as_a_windows_child_would() {
        assert_eq!(super::windows::process::split_args(r#"/select,"C:\a b\x.zip""#), [r"/select,C:\a b\x.zip"]);
        assert_eq!(super::windows::process::split_args(r#"a "b c" d\"e"#), ["a", "b c", r#"d"e"#]);
        let out = std::process::Command::new("printf").raw_arg(r#""%s|" one "two three""#).output().unwrap();
        assert_eq!(out.stdout, b"one|two three|");
    }

    #[test]
    fn an_idle_child_runs_at_nice_19() {
        let out = std::process::Command::new("sh").args(["-c", "cut -d' ' -f19 /proc/self/stat"]).creation_flags(0x40).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "19");
        assert_eq!(std::process::ExitStatus::from_raw(3).code(), Some(3));
    }
}
