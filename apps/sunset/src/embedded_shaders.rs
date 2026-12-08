//! The replacement shaders built into sunset.exe (`build.rs` `embed`): when
//! neither `SUNSET_SHADER_REPLACE` nor a `shader-replace` folder beside the
//! executable (or `..\..\shader-replace`, the repository's layout) is there,
//! they are unpacked into `%LOCALAPPDATA%\sunset\shader-replace\<build>` and
//! `SUNSET_SHADER_REPLACE` names that folder, so the executable alone runs.

use std::path::{Path, PathBuf};

mod list {
    include!(concat!(env!("OUT_DIR"), "/embedded_shaders.rs"));
}

/// Before anything reads the replacements (at the top of `main`, no other
/// thread yet). Any failure is printed and leaves the old behaviour.
pub fn ensure() {
    if std::env::var_os("SUNSET_SHADER_REPLACE").is_some() || list::FILES.is_empty() {
        return;
    }
    let beside = std::env::current_exe().ok().and_then(|exe| exe.parent().map(Path::to_path_buf));
    if let Some(at) = &beside {
        let found = [Some(at.clone()), at.parent().and_then(Path::parent).map(Path::to_path_buf)]
            .into_iter()
            .flatten()
            .any(|d| d.join("shader-replace").is_dir());
        if found {
            return;
        }
    }
    match unpack() {
        // SAFETY: called first thing in main, before any other thread starts.
        Ok(dir) => unsafe { std::env::set_var("SUNSET_SHADER_REPLACE", &dir) },
        Err(e) => println!("built-in replacement shaders not unpacked: {e}"),
    }
}

fn unpack() -> Result<PathBuf, String> {
    let local = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()).ok_or("no LOCALAPPDATA")?;
    // Sunset Linux: the folder is named after the files' content too. Builds of one name with different
    // replacements (every local build is SUNSET_BUILD's default name) otherwise share a folder, where a
    // file one build adds stays for the others and a changed file of the same size is never rewritten.
    let mut content = 0xcbf2_9ce4_8422_2325u64;
    let mut mix = |bytes: &[u8]| {
        for b in bytes.iter().chain(&[0xff]) {
            content = (content ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    for (name, bytes) in list::FILES {
        mix(name.as_bytes());
        mix(&(bytes.len() as u64).to_le_bytes());
        mix(bytes);
    }
    let dir = PathBuf::from(local)
        .join("sunset")
        .join("shader-replace")
        .join(format!("{}-{content:016x}", env!("SUNSET_BUILD")));
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for (name, bytes) in list::FILES {
        let to = dir.join(name);
        if std::fs::metadata(&to).is_ok_and(|m| m.len() == bytes.len() as u64) {
            continue;
        }
        let part = to.with_extension("part");
        std::fs::write(&part, bytes).map_err(|e| format!("{}: {e}", part.display()))?;
        std::fs::rename(&part, &to).map_err(|e| format!("{}: {e}", to.display()))?;
    }
    Ok(dir)
}
