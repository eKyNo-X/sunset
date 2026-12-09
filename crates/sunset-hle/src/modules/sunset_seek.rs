//! Sunset (Linux): whether the drive under a file pays for seeks, from the
//! block device's `queue/rotational` in sysfs (a partition's is its disk's).
//! Stands in for upstream's Windows volume query in `dstorage.rs`
//! (`seek_penalty`), so archives get one reader per worker on SSDs here too.
//! `None` when sysfs can't tell (network or overlay file systems).

use std::os::unix::fs::MetadataExt;

pub(crate) fn seek_penalty(file: &std::fs::File) -> Option<bool> {
    let dev = file.metadata().ok()?.dev();
    let (major, minor) = (libc_major(dev), libc_minor(dev));
    let base = std::path::PathBuf::from(format!("/sys/dev/block/{major}:{minor}"));
    rotational(&base).or_else(|| rotational(&mount_source(file)?))
}

/// `queue/rotational` of the block device at `dir` (a partition's: its disk's).
fn rotational(dir: &std::path::Path) -> Option<bool> {
    [dir.join("queue"), dir.join("../queue")]
        .iter()
        .find_map(|q| std::fs::read_to_string(q.join("rotational")).ok())
        .map(|text| text.trim() == "1")
}

/// btrfs (whose subvolumes each have an anonymous device) and others: the
/// source of the mount holding the file (`/proc/self/mountinfo`, the longest
/// mount point over its path), e.g. `/dev/mapper/vg-home` -> `/dev/dm-1`.
fn mount_source(file: &std::fs::File) -> Option<std::path::PathBuf> {
    use std::os::unix::io::AsRawFd;
    let path = std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd())).ok()?;
    let info = std::fs::read_to_string("/proc/self/mountinfo").ok()?;
    let (_, source) = info
        .lines()
        .filter_map(|l| {
            let point = l.split(' ').nth(4)?;
            let source = l.split(" - ").nth(1)?.split(' ').nth(1)?;
            path.starts_with(point).then_some((point.len(), source))
        })
        .max_by_key(|&(len, _)| len)?;
    let dev = std::fs::canonicalize(source).ok()?;
    Some(std::path::Path::new("/sys/class/block").join(dev.file_name()?))
}

// glibc's gnu_dev_major / gnu_dev_minor.
fn libc_major(dev: u64) -> u64 {
    ((dev >> 32) & 0xffff_f000) | ((dev >> 8) & 0x0000_0fff)
}

fn libc_minor(dev: u64) -> u64 {
    ((dev >> 12) & 0xffff_ff00) | (dev & 0x0000_00ff)
}
