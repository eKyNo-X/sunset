//! The native libraries this crate forwards to, opened with `dlopen` when
//! first needed: vkd3d-proton (`SUNSET_VKD3D`), SDL3 (`SUNSET_SDL3`), DXC
//! (`SUNSET_DXC`, the switch Sunset already reads) and Vulkan. Nothing is
//! linked at build time, so Sunset builds, and its tests run, on a machine
//! without any of them; the first call that needs one says what is missing.
//!
//! Search order for each: its environment variable (a file, or a folder
//! holding the library), `SUNSET_LIB` (one folder for all of them, as
//! the native dependencies' `lib` folder is), the executable's folder, then the
//! bare name (the dynamic loader's own search: `LD_LIBRARY_PATH`, the
//! system). On NixOS nothing is in a system folder, so a variable or
//! `LD_LIBRARY_PATH` is the way.

use std::ffi::{CStr, CString, c_char, c_void};
use std::path::{Path, PathBuf};

const RTLD_NOW: i32 = 2;
const RTLD_NOLOAD: i32 = 4;

unsafe extern "C" {
    fn dlopen(filename: *const c_char, flags: i32) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn dlerror() -> *const c_char;
}

/// An opened shared library, never closed (its functions stay callable for
/// the life of the process, as a Windows DLL loaded by the runtime does).
pub struct Library {
    handle: *mut c_void,
    pub path: PathBuf,
}

// SAFETY: a dlopen handle is process-wide and dlsym is thread-safe.
unsafe impl Send for Library {}
// SAFETY: as above; the handle is never closed.
unsafe impl Sync for Library {}

fn last_error() -> String {
    // SAFETY: dlerror returns a NUL-terminated string or null.
    let text = unsafe { dlerror() };
    if text.is_null() {
        "unknown dlopen error".to_owned()
    } else {
        // SAFETY: checked non-null; valid until the next dl call on this thread.
        unsafe { CStr::from_ptr(text) }.to_string_lossy().into_owned()
    }
}

impl Library {
    /// Opens `path` (a path, or a bare name searched by the dynamic loader).
    pub fn open(path: &Path) -> Result<Library, String> {
        let name = CString::new(path.as_os_str().as_encoded_bytes()).map_err(|e| e.to_string())?;
        // SAFETY: a NUL-terminated name; the library's constructors run here.
        let handle = unsafe { dlopen(name.as_ptr(), RTLD_NOW) };
        if handle.is_null() {
            return Err(format!("{}: {}", path.display(), last_error()));
        }
        Ok(Library { handle, path: path.to_path_buf() })
    }

    /// The library of soname `name` if the process has it already (another
    /// copy of the same library would be a second instance of it).
    pub fn loaded(name: &CStr) -> Option<Library> {
        // SAFETY: a NUL-terminated name; RTLD_NOLOAD loads nothing.
        let handle = unsafe { dlopen(name.as_ptr(), RTLD_NOW | RTLD_NOLOAD) };
        (!handle.is_null()).then(|| Library { handle, path: PathBuf::from(name.to_string_lossy().into_owned()) })
    }

    /// The address of `name`, if the library exports it.
    pub fn sym(&self, name: &CStr) -> Option<*mut c_void> {
        // SAFETY: a live handle and a NUL-terminated name.
        let address = unsafe { dlsym(self.handle, name.as_ptr()) };
        (!address.is_null()).then_some(address)
    }

    /// [`Library::sym`], as a function pointer of type `F`.
    ///
    /// # Safety
    /// `F` must be a function pointer type matching the export's signature.
    pub unsafe fn func<F: Copy>(&self, name: &CStr) -> Option<F> {
        debug_assert_eq!(size_of::<F>(), size_of::<*mut c_void>());
        // SAFETY: the caller names the export's type; pointers and function
        // pointers have the same size here.
        self.sym(name).map(|p| unsafe { std::mem::transmute_copy::<*mut c_void, F>(&p) })
    }
}

/// The folder the running executable is in.
pub fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe().ok()?.parent().map(Path::to_path_buf)
}

/// The places `files` are looked for, in order: `env` (a file, or a folder
/// holding one of `files`), the executable's folder, then each bare name.
pub fn candidates(env: &str, files: &[&str]) -> Vec<PathBuf> {
    candidates_from(std::env::var_os(env), shared_dir(), exe_dir(), files)
}

/// `SUNSET_LIB`, the folder all the native libraries may be in.
pub fn shared_dir() -> Option<PathBuf> {
    std::env::var_os("SUNSET_LIB").filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// [`candidates`] with the variable's value, `SUNSET_LIB` and the
/// executable's folder given.
fn candidates_from(value: Option<std::ffi::OsString>, shared: Option<PathBuf>, exe: Option<PathBuf>, files: &[&str]) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(value) = value.filter(|v| !v.is_empty()) {
        let value = PathBuf::from(value);
        if value.is_dir() {
            paths.extend(files.iter().map(|f| value.join(f)));
        } else {
            paths.push(value);
        }
    }
    if let Some(dir) = shared {
        paths.extend(files.iter().map(|f| dir.join(f)).filter(|p| p.is_file()));
    }
    if let Some(dir) = exe {
        paths.extend(files.iter().map(|f| dir.join(f)).filter(|p| p.is_file()));
    }
    paths.extend(files.iter().map(PathBuf::from));
    paths
}

/// Opens the first of [`candidates`] that loads; the error lists each try.
pub fn find(env: &str, files: &[&str]) -> Result<Library, String> {
    let mut tried = Vec::new();
    for path in candidates(env, files) {
        match Library::open(&path) {
            Ok(library) => return Ok(library),
            Err(e) => tried.push(e),
        }
    }
    Err(tried.join("; "))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder in the variable yields each file in it first; the bare names
    /// (the loader's own search) come last.
    #[test]
    fn a_folder_in_the_variable_comes_first_and_bare_names_last() {
        let dir = std::env::temp_dir();
        let found = candidates_from(Some(dir.clone().into_os_string()), None, None, &["liba.so", "libb.so"]);
        assert_eq!(found[0], dir.join("liba.so"));
        assert_eq!(found[1], dir.join("libb.so"));
        assert_eq!(found[found.len() - 1], PathBuf::from("libb.so"));
        assert_eq!(found[found.len() - 2], PathBuf::from("liba.so"));
    }

    /// The C library is always there: dlopen and dlsym work, and a missing
    /// library is an error naming it.
    #[test]
    fn opens_the_c_library_and_names_a_missing_one() {
        let libc = Library::open(Path::new("libc.so.6")).expect("libc");
        assert!(libc.sym(c"getpid").is_some());
        assert!(libc.sym(c"no_such_function_here").is_none());
        let missing = Library::open(Path::new("libsunset-no-such-library.so")).err().unwrap();
        assert!(missing.contains("libsunset-no-such-library.so"));
    }
}
