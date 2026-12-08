//! Sunset: the title's folder name in a data folder (its id in hex), read from the running title's
//! manifest instead of written in the code. Before a title runs (the logs zip from the launcher),
//! the first folder of `data` that holds saves, settings or controls. Declared by lib.rs (tools/sunset/hooks.py).

use std::path::Path;

pub fn title_folder(data: &Path) -> String {
    let id = crate::runtime::title().id;
    if id != 0 {
        return format!("{id:08X}");
    }
    std::fs::read_dir(data)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.join("saves").is_dir() || p.join("settings.ini").is_file() || p.join("controls.ini").is_file())
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "00000000".to_owned())
}
