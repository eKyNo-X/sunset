//! The build's name, as `apps/sunset`'s build script made it
//! (`SUNSET_BUILD`: `SUNSET_BUILD_NAME`, the release tag, or this repository's
//! default `v2026.12.05.01-test`), for every place that shows it: the F1
//! menu, the F3 panel, the console's start line, crash reports and logs.
//! Given by the program at its start ([`set`]); the crates below it read it
//! here. A name with `-test` is a test build, marked as one wherever the
//! name shows ([`label`]). Ported from Sunset's version label.

use std::sync::OnceLock;

static NAME: OnceLock<String> = OnceLock::new();

/// Gives the build's name; the first one given stays.
pub fn set(name: &str) {
    let _ = NAME.set(name.trim().to_owned());
}

/// The build's name (`v2026.12.05.01-test`); the crate's version before
/// [`set`].
pub fn name() -> &'static str {
    NAME.get().map_or(env!("CARGO_PKG_VERSION"), String::as_str)
}

/// Whether `name` is a test build's: a `-test` part after the tag.
pub fn is_test_name(name: &str) -> bool {
    name.split('-').skip(1).any(|part| part.eq_ignore_ascii_case("test"))
}

/// Whether this is a test build.
pub fn is_test() -> bool {
    is_test_name(name())
}

/// The name as shown: `v2026.12.05.01-test (TEST BUILD)` for a test build,
/// else the name.
pub fn label() -> String {
    if is_test() { format!("{} (TEST BUILD)", name()) } else { name().to_owned() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_names() {
        assert!(is_test_name("v2026.12.05.01-test"));
        assert!(is_test_name("v2026.12.05.01-test-3"));
        assert!(!is_test_name("v2026.12.05.01-3"));
        assert!(!is_test_name("v2026.12.05.01"));
    }
}
