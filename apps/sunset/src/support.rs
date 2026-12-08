//! The player's support commands: the logs for a report in one zip, and
//! save sharing (export a save to a zip, import one at the next start).
//! Ported from Sunset's apps/sunset/src/main.rs (`zip_logs`) and the F1
//! menu's EXPORT SAVE / IMPORT SAVE (sunset-gpu/src/host/menu.rs).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use sunset_hle::{log_zip, save_share};

/// `sunset zip-logs`: the logs for a report in one zip (`sunset_hle::log_zip`),
/// in `<data>\reports`, shown in File Explorer.
pub fn zip_logs() -> Result<()> {
    let data = sunset_core::Config::load()?.data_dir;
    let current = log_zip::current_log();
    let (zip, names) = log_zip::make(&data, &log_zip::titles_in(&data), current.as_deref())
        .with_context(|| format!("zipping the logs in {}", data.display()))?;
    for name in &names {
        println!("in the zip: {name}");
    }
    let size = std::fs::metadata(&zip).map_or(0, |m| m.len());
    println!("Logs zipped ({} KB): {}", size.div_ceil(1024), zip.display());
    println!("Attach this zip to your report.");
    log_zip::show(&zip);
    Ok(())
}

/// The title's data folder (`<data>\<title id>`, the id from the manifest
/// beside `exe`) and the folder saves are shared in (`Saves` beside `exe`).
fn folders(exe: &Path) -> Result<(PathBuf, PathBuf)> {
    let game = exe.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let manifest = std::fs::read_to_string(game.join("MicrosoftGame.config"))
        .with_context(|| format!("reading {}", game.join("MicrosoftGame.config").display()))?;
    let title = sunset_hle::runtime::Title::from_manifest(&manifest);
    anyhow::ensure!(title.id != 0, "the manifest beside {} names no title id", exe.display());
    let data = sunset_core::Config::load()?.data_subdir(&format!("{:08X}", title.id))?;
    Ok((data, save_share::share_in(game)))
}

/// `sunset export-save <exe> [--name <name>]`: the title's save (its `saves`
/// and `storage`, not the title's own settings) into `<name>.zip` in `Saves`
/// beside the executable.
pub fn export_save(exe: &Path, name: Option<&str>) -> Result<()> {
    let (data, share) = folders(exe)?;
    let name = name.map_or_else(|| format!("save {}", save_share::stamp()), str::to_owned);
    let zip = save_share::export(&data, &share, &name)
        .with_context(|| format!("exporting the save in {}", data.display()))?;
    println!("Save exported: {}", zip.display());
    println!("Send this zip as it is; the other player puts it into their own Saves folder and runs");
    println!("`sunset import-save <exe> \"{}\"`.", zip.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned()));
    Ok(())
}

/// `sunset import-save <exe> [<name>]`: without a name, lists what `Saves`
/// beside the executable holds to import, newest first; with one, stages it
/// to be put in place at the next start (the save it replaces is zipped into
/// `Saves` first; the player's own game settings are kept).
pub fn import_save(exe: &Path, name: Option<&str>) -> Result<()> {
    let (data, share) = folders(exe)?;
    let Some(name) = name else {
        let found = save_share::exports(&share);
        if found.is_empty() {
            println!("Nothing to import in {}: put a save's zip there.", share.display());
        } else {
            println!("Saves to import in {} (newest first):", share.display());
            for name in found {
                println!("  {name}");
            }
        }
        return Ok(());
    };
    save_share::stage(&data, &share, name).with_context(|| format!("staging {}", share.join(name).display()))?;
    println!("Import staged: {name} is put in place at the next start, before the title runs.");
    println!("The save it replaces is zipped into {} first.", share.display());
    Ok(())
}
