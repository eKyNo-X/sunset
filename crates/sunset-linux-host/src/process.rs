//! Processes and the environment: the current process, `CreateProcessW` for
//! Sunset's restarts (`sunset-gpu/src/host/menu.rs`, `new_console`), exit and
//! termination, environment variables, the startup information.
//!
//! A process handle is the pseudo handle `-1` or a `sunset_linux_core` table object
//! of kind `"process"` holding the child as a std type, a
//! `Mutex<std::process::Child>` ([`ChildProcess`]), so that `sunset-linux-rt` can
//! wait on it (`try_wait`, or a pidfd of its `id()`) without depending on
//! this crate. `CreateProcessW` parses the
//! command line with the C runtime's rules (quotes, and backslashes only
//! special before a quote), finds the program on `PATH` (a
//! name ending in `.exe` is also tried without it, and `powershell.exe` is
//! PowerShell 7's `pwsh`, which runs the restart's command line unchanged),
//! and starts it with the given folder, environment block and standard
//! handles. A new console (`CREATE_NEW_CONSOLE`) or none (`DETACHED_PROCESS`)
//! is a child of its own process group with this terminal's output and no
//! input, so it outlives this process and reads nothing from the old
//! launcher. shortcut: `CREATE_SUSPENDED` is refused (no thread to resume);
//! the handles in `PROCESS_INFORMATION` are not waitable here (`sunset-linux-rt`
//! waits on its own objects; none of Sunset's callers waits on a child).
//!
//! Environment variable names ignore case, as on Windows: a lookup finds
//! `Path` for `PATH`, and setting one replaces the variable of either case.
//!
//! `CommandLineToArgvW` (shell32, which Sunset calls) splits with shell32's
//! rules, not the C runtime's: the program name runs to the first blank or
//! the closing quote whatever it holds, and inside quotes `""` is a quote
//! that also closes them (three quotes in a row are one quote). Its list is
//! one `malloc`'d block, pointers then strings, as `LocalFree` is `free`.

use std::ffi::{OsString, c_void};
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::process::CommandExt as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::Threading::*;

use crate::path::{self, Target};
use crate::{Handle, KERNEL, exports, fail, put, set_error, win32};

/// What a `"process"` table object holds: the child `CreateProcessW` started.
pub type ChildProcess = Mutex<std::process::Child>;

/// The process id behind a process handle: ours for the pseudo handle.
pub(crate) fn pid_of(h: Handle) -> Option<u32> {
    if h as usize == sunset_linux_core::CURRENT_PROCESS {
        return Some(std::process::id());
    }
    sunset_linux_core::get_as::<ChildProcess>(h as usize).map(|c| c.lock().unwrap_or_else(|e| e.into_inner()).id())
}

/// The arguments of a Windows command line, as the C runtime of the program
/// started splits it (`""` inside quotes is a quote; [`shell_split`] is
/// shell32's).
pub(crate) fn split_command_line(line: &str) -> Vec<String> {
    let chars: Vec<char> = line.chars().collect();
    let mut args = Vec::new();
    let mut i = 0;
    // The program: up to the next quote when quoted, else to white space; no escapes.
    while i < chars.len() && (chars[i] == ' ' || chars[i] == '\t') {
        i += 1;
    }
    if i < chars.len() {
        let mut program = String::new();
        if chars[i] == '"' {
            i += 1;
            while i < chars.len() && chars[i] != '"' {
                program.push(chars[i]);
                i += 1;
            }
            i += 1;
        } else {
            while i < chars.len() && chars[i] != ' ' && chars[i] != '\t' {
                program.push(chars[i]);
                i += 1;
            }
        }
        args.push(program);
    }
    loop {
        while i < chars.len() && (chars[i] == ' ' || chars[i] == '\t') {
            i += 1;
        }
        if i >= chars.len() {
            break;
        }
        let mut arg = String::new();
        let mut quoted = false;
        while i < chars.len() {
            let c = chars[i];
            if !quoted && (c == ' ' || c == '\t') {
                break;
            }
            if c == '\\' {
                let n = chars[i..].iter().take_while(|&&x| x == '\\').count();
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
                continue;
            }
            if c == '"' {
                if quoted && chars.get(i + 1) == Some(&'"') {
                    // `""` inside quotes is a quote.
                    arg.push('"');
                    i += 2;
                    continue;
                }
                quoted = !quoted;
                i += 1;
                continue;
            }
            arg.push(c);
            i += 1;
        }
        args.push(arg);
    }
    args
}

/// `CommandLineToArgvW`'s split (see the module's notes), as Wine documents
/// Windows' shell32 doing it.
fn shell_split(line: &[u16]) -> Vec<Vec<u16>> {
    const QUOTE: u16 = b'"' as u16;
    const BACKSLASH: u16 = b'\\' as u16;
    let blank = |c: u16| c == u16::from(b' ') || c == u16::from(b'\t');
    let mut i = 0;
    // The program: to the closing quote, or to the first blank; no escapes.
    let mut program = Vec::new();
    if line.first() == Some(&QUOTE) {
        i = 1;
        while i < line.len() {
            i += 1;
            if line[i - 1] == QUOTE {
                break;
            }
            program.push(line[i - 1]);
        }
    } else {
        while i < line.len() && !blank(line[i]) {
            program.push(line[i]);
            i += 1;
        }
    }
    let mut args = vec![program];
    while i < line.len() && blank(line[i]) {
        i += 1;
    }
    let mut more = i < line.len();
    let (mut arg, mut quotes, mut backslashes) = (Vec::new(), 0u32, 0usize);
    while i < line.len() {
        let c = line[i];
        i += 1;
        if blank(c) && quotes == 0 {
            args.push(std::mem::take(&mut arg));
            while i < line.len() && blank(line[i]) {
                i += 1;
            }
            more = i < line.len();
            backslashes = 0;
        } else if c == BACKSLASH {
            arg.push(c);
            backslashes += 1;
        } else if c == QUOTE {
            if backslashes % 2 == 0 {
                // Half the backslashes, and a quote that opens or closes.
                arg.truncate(arg.len() - backslashes / 2);
                quotes += 1;
            } else {
                // Half the backslashes, and a quote.
                arg.truncate(arg.len() - backslashes / 2 - 1);
                arg.push(QUOTE);
            }
            backslashes = 0;
            // Quotes in a row: every third is a quote.
            while i < line.len() && line[i] == QUOTE {
                i += 1;
                quotes += 1;
                if quotes == 3 {
                    arg.push(QUOTE);
                    quotes = 0;
                }
            }
            if quotes == 2 {
                quotes = 0;
            }
        } else {
            arg.push(c);
            backslashes = 0;
        }
    }
    if more {
        args.push(arg);
    }
    args
}

/// The program to run for a Windows program name.
fn find_program(name: &str) -> Option<PathBuf> {
    let candidates: Vec<String> = {
        let mut v = vec![name.to_owned()];
        let lower = name.to_ascii_lowercase();
        if let Some(stem) = lower.strip_suffix(".exe") {
            v.push(name[..stem.len()].to_owned());
        }
        if lower.trim_end_matches(".exe").rsplit(['/', '\\']).next() == Some("powershell") {
            v.push("pwsh".to_owned());
        }
        v
    };
    for c in candidates {
        if c.contains('/') || c.contains('\\') {
            if let Some(p) = path::windows_to_unix(&c).map(|p| path::resolve(&p))
                && p.is_file()
            {
                return Some(p);
            }
            continue;
        }
        for dir in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
            let p = dir.join(&c);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

/// An environment block (`K=V\0K=V\0\0`), wide or narrow.
unsafe fn environment_block(block: *const c_void, unicode: bool) -> Vec<(OsString, OsString)> {
    let mut out = Vec::new();
    // SAFETY: the caller's double-NUL-terminated block.
    unsafe {
        if unicode {
            let mut p = block.cast::<u16>();
            while *p != 0 {
                let s = crate::wide_string(p).unwrap_or_default();
                p = p.add(s.encode_utf16().count() + 1);
                if let Some((k, v)) = s.split_once('=').filter(|(k, _)| !k.is_empty()) {
                    out.push((k.into(), v.into()));
                }
            }
        } else {
            let mut p = block.cast::<u8>();
            while *p != 0 {
                let s = crate::narrow(p).unwrap_or_default().to_vec();
                p = p.add(s.len() + 1);
                if let Some(i) = s.iter().position(|&b| b == b'=').filter(|&i| i > 0) {
                    out.push((OsString::from_vec(s[..i].to_vec()), OsString::from_vec(s[i + 1..].to_vec())));
                }
            }
        }
    }
    out
}

fn stdio_of(h: Handle) -> Option<std::process::Stdio> {
    let fd = sunset_linux_core::handle_fd(h as usize)?;
    // SAFETY: duplicating a descriptor the caller holds; the duplicate is given to the child.
    let new = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
    // SAFETY: a fresh descriptor we own.
    (new >= 0).then(|| std::process::Stdio::from(unsafe { OwnedFd::from_raw_fd(new) }))
}

fn terminal_or_null() -> std::process::Stdio {
    std::fs::OpenOptions::new().write(true).open("/dev/tty").map_or_else(|_| std::process::Stdio::null(), std::process::Stdio::from)
}

win32! {
    /// shell32's. An empty (or null) line is this program's path alone.
    fn CommandLineToArgvW(line: *const u16, count: *mut i32) -> *mut *mut u16 {
        if count.is_null() {
            return fail(ERROR_INVALID_PARAMETER, std::ptr::null_mut());
        }
        // SAFETY: the caller's NUL-terminated line.
        let text = if line.is_null() { &[][..] } else { unsafe { std::slice::from_raw_parts(line, (0..).take_while(|&i| *line.add(i) != 0).count()) } };
        let args = if text.is_empty() {
            let me = std::env::current_exe().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
            vec![me.encode_utf16().collect()]
        } else {
            shell_split(text)
        };
        // One block: the pointers, a null, then each string and its NUL.
        let table = (args.len() + 1) * size_of::<usize>();
        let chars: usize = args.iter().map(|a| a.len() + 1).sum();
        // SAFETY: a fresh block of that size, filled in place; `LocalFree` frees it.
        unsafe {
            let block = libc::malloc(table + chars * 2).cast::<*mut u16>();
            if block.is_null() {
                return fail(ERROR_NOT_ENOUGH_MEMORY, std::ptr::null_mut());
            }
            let mut text = block.cast::<u8>().add(table).cast::<u16>();
            for (n, arg) in args.iter().enumerate() {
                *block.add(n) = text;
                std::ptr::copy_nonoverlapping(arg.as_ptr(), text, arg.len());
                *text.add(arg.len()) = 0;
                text = text.add(arg.len() + 1);
            }
            *block.add(args.len()) = std::ptr::null_mut();
            count.write(args.len() as i32);
            block
        }
    }

    fn GetCurrentProcess() -> Handle {
        sunset_linux_core::CURRENT_PROCESS as Handle
    }

    fn GetCurrentProcessId() -> u32 {
        std::process::id()
    }

    fn ExitProcess(code: u32) -> ! {
        std::process::exit(code as i32)
    }

    fn TerminateProcess(process: Handle, code: u32) -> i32 {
        if process as usize == sunset_linux_core::CURRENT_PROCESS {
            // SAFETY: ends this process at once, as TerminateProcess on itself does.
            unsafe { libc::_exit(code as i32) }
        }
        let Some(p) = sunset_linux_core::get_as::<ChildProcess>(process as usize) else {
            return fail(ERROR_INVALID_HANDLE, 0);
        };
        let mut child = p.lock().unwrap_or_else(|e| e.into_inner());
        match child.kill() {
            Ok(()) => {
                let _ = child.wait();
                1
            }
            // Already ended: Windows refuses with access denied.
            Err(_) => fail(ERROR_ACCESS_DENIED, 0),
        }
    }

    fn CreateProcessW(
        application: *const u16,
        command_line: *mut u16,
        _process_security: *const c_void,
        _thread_security: *const c_void,
        inherit: i32,
        flags: u32,
        environment: *const c_void,
        directory: *const u16,
        startup: *const STARTUPINFOW,
        info: *mut PROCESS_INFORMATION,
    ) -> i32 {
        // SAFETY: the caller's strings and structures, as CreateProcessW takes them.
        unsafe { create_process(application, command_line, inherit != 0, flags, environment, directory, startup, info) }
    }
}

unsafe fn create_process(
    application: *const u16,
    command_line: *mut u16,
    inherit: bool,
    flags: u32,
    environment: *const c_void,
    directory: *const u16,
    startup: *const STARTUPINFOW,
    info: *mut PROCESS_INFORMATION,
) -> i32 {
    if flags & CREATE_SUSPENDED != 0 {
        tracing::warn!("CreateProcessW: CREATE_SUSPENDED is not supported");
        return fail(ERROR_NOT_SUPPORTED, 0);
    }
    // SAFETY: the caller's strings.
    let (app, line) = unsafe { (crate::wide_string(application), crate::wide_string(command_line)) };
    let args = line.as_deref().map(split_command_line).unwrap_or_default();
    let Some(name) = app.clone().or_else(|| args.first().cloned()) else {
        return fail(ERROR_INVALID_PARAMETER, 0);
    };
    let Some(program) = find_program(&name) else {
        tracing::warn!(program = %name, "CreateProcessW: no such program");
        return fail(ERROR_FILE_NOT_FOUND, 0);
    };
    let mut command = std::process::Command::new(&program);
    command.args(args.iter().skip(1));
    if !environment.is_null() {
        command.env_clear();
        // SAFETY: the caller's environment block.
        command.envs(unsafe { environment_block(environment, flags & CREATE_UNICODE_ENVIRONMENT != 0) });
    }
    // SAFETY: the caller's folder.
    if let Some(dir) = unsafe { crate::wide(directory) } {
        match path::from_wide(dir) {
            Ok(Target::File(p)) => {
                command.current_dir(path::resolve(&p));
            }
            _ => return fail(ERROR_DIRECTORY, 0),
        }
    }
    let detached = flags & (CREATE_NEW_CONSOLE | DETACHED_PROCESS) != 0;
    if detached {
        command.stdin(std::process::Stdio::null()).stdout(terminal_or_null()).stderr(terminal_or_null()).process_group(0);
    }
    if !startup.is_null() && inherit {
        // SAFETY: the caller's STARTUPINFOW.
        let s = unsafe { &*startup };
        if s.dwFlags & STARTF_USESTDHANDLES != 0 {
            if let Some(i) = stdio_of(s.hStdInput) {
                command.stdin(i);
            }
            if let Some(o) = stdio_of(s.hStdOutput) {
                command.stdout(o);
            }
            if let Some(e) = stdio_of(s.hStdError) {
                command.stderr(e);
            }
        }
    }
    match command.spawn() {
        Ok(child) => {
            let pid = child.id();
            tracing::info!(program = %program.display(), pid, "CreateProcessW: started");
            let process = sunset_linux_core::insert(Arc::new(Mutex::new(child)), "process");
            let thread = sunset_linux_core::insert(Arc::new(()), "thread of a child process");
            // SAFETY: the caller's out structure.
            unsafe {
                put(info, PROCESS_INFORMATION { hProcess: process as Handle, hThread: thread as Handle, dwProcessId: pid, dwThreadId: pid });
            }
            set_error(ERROR_SUCCESS);
            1
        }
        Err(e) => fail(crate::win32_from_io(&e), 0),
    }
}

pub(crate) extern "win64" fn GetProcessId(process: Handle) -> u32 {
    pid_of(process).unwrap_or_else(|| fail(ERROR_INVALID_HANDLE, 0))
}

pub(crate) extern "win64" fn GetExitCodeProcess(process: Handle, code: *mut u32) -> i32 {
    if process as usize == sunset_linux_core::CURRENT_PROCESS {
        // SAFETY: the caller's out pointer.
        unsafe { put(code, STILL_ACTIVE as u32) };
        return 1;
    }
    let Some(p) = sunset_linux_core::get_as::<ChildProcess>(process as usize) else {
        return fail(ERROR_INVALID_HANDLE, 0);
    };
    let value = match p.lock().unwrap_or_else(|e| e.into_inner()).try_wait() {
        Ok(Some(status)) => status.code().map_or(1, |c| c as u32),
        _ => STILL_ACTIVE as u32,
    };
    // SAFETY: the caller's out pointer.
    unsafe { put(code, value) };
    1
}

pub(crate) extern "win64" fn GetStartupInfoW(info: *mut STARTUPINFOW) {
    // SAFETY: a zeroed structure, then the caller's out pointer.
    unsafe {
        let mut s: STARTUPINFOW = std::mem::zeroed();
        s.cb = size_of::<STARTUPINFOW>() as u32;
        s.dwFlags = STARTF_USESTDHANDLES;
        s.hStdInput = sunset_linux_core::fd_handle(0) as Handle;
        s.hStdOutput = sunset_linux_core::fd_handle(1) as Handle;
        s.hStdError = sunset_linux_core::fd_handle(2) as Handle;
        put(info, s);
    }
}

// Environment variables.

/// The variable whose name matches `name` without regard to case (the exact one first).
fn env_entry(name: &str) -> Option<(OsString, OsString)> {
    if name.is_empty() || name.contains('=') {
        return None;
    }
    if let Some(v) = std::env::var_os(name) {
        return Some((name.into(), v));
    }
    std::env::vars_os().find(|(k, _)| k.to_str().is_some_and(|k| k.eq_ignore_ascii_case(name)))
}

fn set_env(name: &str, value: Option<&std::ffi::OsStr>) -> i32 {
    if name.is_empty() || name.contains('=') || name.contains('\0') {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    let existing: Vec<OsString> = std::env::vars_os().map(|(k, _)| k).filter(|k| k.to_str().is_some_and(|k| k.eq_ignore_ascii_case(name))).collect();
    // SAFETY: the process environment, changed as SetEnvironmentVariable does
    // (libc's getenv in other threads is the usual caveat of a running process).
    unsafe {
        for k in &existing {
            std::env::remove_var(k);
        }
        if let Some(v) = value {
            std::env::set_var(existing.first().map_or_else(|| OsString::from(name), Clone::clone), v);
        }
    }
    set_error(ERROR_SUCCESS);
    1
}

pub(crate) extern "win64" fn GetEnvironmentVariableW(name: *const u16, out: *mut u16, size: u32) -> u32 {
    // SAFETY: the caller's name and buffer.
    unsafe {
        let Some(name) = crate::wide_string(name) else { return fail(ERROR_INVALID_PARAMETER, 0) };
        match env_entry(&name) {
            Some((_, v)) => {
                set_error(ERROR_SUCCESS);
                crate::copy_wide_out(&v.to_string_lossy().encode_utf16().collect::<Vec<_>>(), out, size)
            }
            None => fail(ERROR_ENVVAR_NOT_FOUND, 0),
        }
    }
}

pub(crate) extern "win64" fn GetEnvironmentVariableA(name: *const u8, out: *mut u8, size: u32) -> u32 {
    // SAFETY: the caller's name and buffer.
    unsafe {
        let Some(name) = crate::narrow(name) else { return fail(ERROR_INVALID_PARAMETER, 0) };
        match env_entry(&String::from_utf8_lossy(name)) {
            Some((_, v)) => {
                set_error(ERROR_SUCCESS);
                crate::copy_narrow_out(v.as_bytes(), out, size)
            }
            None => fail(ERROR_ENVVAR_NOT_FOUND, 0),
        }
    }
}

pub(crate) extern "win64" fn SetEnvironmentVariableW(name: *const u16, value: *const u16) -> i32 {
    // SAFETY: the caller's strings.
    unsafe {
        let Some(name) = crate::wide_string(name) else { return fail(ERROR_INVALID_PARAMETER, 0) };
        let value = crate::wide_string(value).map(OsString::from);
        set_env(&name, value.as_deref())
    }
}

pub(crate) extern "win64" fn SetEnvironmentVariableA(name: *const u8, value: *const u8) -> i32 {
    // SAFETY: the caller's strings.
    unsafe {
        let Some(name) = crate::narrow(name) else { return fail(ERROR_INVALID_PARAMETER, 0) };
        let value = crate::narrow(value).map(|v| OsString::from_vec(v.to_vec()));
        set_env(&String::from_utf8_lossy(name), value.as_deref())
    }
}

/// The environment as a block, `malloc`'d (freed by `FreeEnvironmentStrings*`).
pub(crate) extern "win64" fn GetEnvironmentStringsW() -> *mut u16 {
    let mut units: Vec<u16> = Vec::new();
    for (k, v) in std::env::vars_os() {
        units.extend(format!("{}={}", k.to_string_lossy(), v.to_string_lossy()).encode_utf16());
        units.push(0);
    }
    units.push(0);
    // SAFETY: a fresh block of the size copied.
    unsafe {
        let block = libc::malloc(units.len() * 2).cast::<u16>();
        if !block.is_null() {
            std::ptr::copy_nonoverlapping(units.as_ptr(), block, units.len());
        }
        block
    }
}

pub(crate) extern "win64" fn GetEnvironmentStringsA() -> *mut u8 {
    let mut bytes: Vec<u8> = Vec::new();
    for (k, v) in std::env::vars_os() {
        bytes.extend_from_slice(k.as_bytes());
        bytes.push(b'=');
        bytes.extend_from_slice(v.as_bytes());
        bytes.push(0);
    }
    bytes.push(0);
    // SAFETY: a fresh block of the size copied.
    unsafe {
        let block = libc::malloc(bytes.len()).cast::<u8>();
        if !block.is_null() {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), block, bytes.len());
        }
        block
    }
}

pub(crate) extern "win64" fn FreeEnvironmentStringsW(block: *mut u16) -> i32 {
    // SAFETY: a block from GetEnvironmentStringsW.
    unsafe { libc::free(block.cast()) };
    1
}

pub(crate) extern "win64" fn FreeEnvironmentStringsA(block: *mut u8) -> i32 {
    // SAFETY: a block from GetEnvironmentStringsA.
    unsafe { libc::free(block.cast()) };
    1
}

/// `%NAME%` replaced by the variable's value (names ignore case); a name
/// that is not set is left as written, as Windows does.
pub(crate) fn expand_environment(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('%') {
            Some(end) => {
                let name = &after[..end];
                match env_entry(name) {
                    Some((_, v)) if !name.is_empty() => {
                        out.push_str(&v.to_string_lossy());
                        rest = &after[end + 1..];
                    }
                    _ => {
                        out.push('%');
                        rest = after;
                    }
                }
            }
            None => {
                out.push_str(&rest[start..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

pub(crate) extern "win64" fn ExpandEnvironmentStringsW(src: *const u16, out: *mut u16, size: u32) -> u32 {
    // SAFETY: the caller's string and buffer.
    unsafe {
        let Some(text) = crate::wide_string(src) else { return fail(ERROR_INVALID_PARAMETER, 0) };
        let units: Vec<u16> = expand_environment(&text).encode_utf16().collect();
        let needed = units.len() as u32 + 1;
        if !out.is_null() && size >= needed {
            std::ptr::copy_nonoverlapping(units.as_ptr(), out, units.len());
            out.add(units.len()).write(0);
        }
        needed
    }
}

pub(crate) extern "win64" fn ExpandEnvironmentStringsA(src: *const u8, out: *mut u8, size: u32) -> u32 {
    // SAFETY: the caller's string and buffer.
    unsafe {
        let Some(text) = crate::narrow(src) else { return fail(ERROR_INVALID_PARAMETER, 0) };
        let bytes = expand_environment(&String::from_utf8_lossy(text)).into_bytes();
        let needed = bytes.len() as u32 + 1;
        if !out.is_null() && size >= needed {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), out, bytes.len());
            out.add(bytes.len()).write(0);
        }
        needed
    }
}

/// `RegisterAppConstrainedChangeNotification(routine, context, registration)`: the console
/// tells a title when it loses the foreground's share of the machine. Nothing constrains
/// the process here, so the routine is kept nowhere and never called; the registration is a
/// token for the unregistering. `ERROR_SUCCESS`.
extern "win64" fn RegisterAppConstrainedChangeNotification(routine: usize, _context: usize, registration: *mut usize) -> u32 {
    if routine == 0 || registration.is_null() {
        return sunset_linux_core::error::INVALID_PARAMETER;
    }
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);
    // SAFETY: the title's out pointer, checked non-null.
    unsafe { registration.write(NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) };
    0
}

/// `UnregisterAppConstrainedChangeNotification(registration)`.
extern "win64" fn UnregisterAppConstrainedChangeNotification(_registration: usize) {}

pub(crate) fn exports(out: &mut Vec<crate::GuestExport>) {
    use crate::ucrt::{GetCommandLineA, GetCommandLineW};
    // What post-merge's sunset-hle leaves to the host and c8258f9's answered itself.
    exports!(out, KERNEL;
        GetCommandLineA, GetCommandLineW, RegisterAppConstrainedChangeNotification, UnregisterAppConstrainedChangeNotification,
    );
    exports!(out, KERNEL;
        GetCurrentProcess::win64, GetCurrentProcessId::win64, ExitProcess::win64, TerminateProcess::win64,
        CreateProcessW::win64, GetProcessId, GetExitCodeProcess, GetStartupInfoW,
        GetEnvironmentVariableW, GetEnvironmentVariableA, SetEnvironmentVariableW, SetEnvironmentVariableA,
        GetEnvironmentStringsW, GetEnvironmentStringsA, FreeEnvironmentStringsW, FreeEnvironmentStringsA,
        ExpandEnvironmentStringsW, ExpandEnvironmentStringsA,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_lines_split_as_windows_does() {
        assert_eq!(split_command_line(r#""C:\Program Files\x.exe" a "b c" d\"e f\\"g h""#), [r"C:\Program Files\x.exe", "a", "b c", r#"d"e"#, r"f\g h"]);
        assert_eq!(split_command_line(r"prog a\\b c\d"), ["prog", r"a\\b", r"c\d"]);
        assert_eq!(split_command_line(r#"p "a ""quoted"" word""#), ["p", r#"a "quoted" word"#]);
        assert_eq!(split_command_line("  spaced   out  "), ["spaced", "out"]);
    }

    /// shell32's split, through the block it hands back: a round trip of
    /// sunset-hle's quoting (`quote_arg` in its kernel module, the same
    /// arguments as its test), then where shell32 parts from the C runtime.
    #[test]
    fn command_lines_split_as_shell32_does() {
        let split = |line: &str| -> Vec<String> {
            let wide: Vec<u16> = line.encode_utf16().chain(Some(0)).collect();
            let mut n = -1;
            // SAFETY: a NUL-terminated line; the block is ours to free.
            unsafe {
                let list = CommandLineToArgvW(wide.as_ptr(), &mut n);
                assert!(!list.is_null() && (*list.add(n as usize)).is_null());
                let args = (0..n as usize)
                    .map(|i| {
                        let p = *list.add(i);
                        String::from_utf16_lossy(std::slice::from_raw_parts(p, (0..).take_while(|&k| *p.add(k) != 0).count()))
                    })
                    .collect();
                libc::free(list.cast());
                args
            }
        };
        let quote = |arg: &str| -> String {
            if !arg.is_empty() && !arg.contains([' ', '\t', '\n', '\x0b', '"']) {
                return arg.to_owned();
            }
            let (mut out, mut slashes) = (String::from('"'), 0);
            for c in arg.chars() {
                match c {
                    '\\' => slashes += 1,
                    '"' => {
                        out.extend(std::iter::repeat_n('\\', slashes * 2 + 1));
                        slashes = 0;
                    }
                    _ => {
                        out.extend(std::iter::repeat_n('\\', slashes));
                        slashes = 0;
                    }
                }
                if c != '\\' {
                    out.push(c);
                }
            }
            out.extend(std::iter::repeat_n('\\', slashes * 2));
            out + "\""
        };
        let program = r"C:\Program Files\sunset\sunset.exe";
        let args = ["-skipToIIS", "", "a b", "say \"hi\"", r"C:\dir\", r"C:\dir with space\", r"back\\slash", r#"x\"y"#, "tab\there", r"trailing\\"];
        let line = format!("\"{program}\" {}", args.map(quote).join(" "));
        let mut expected = vec![program];
        expected.extend(args);
        assert_eq!(split(&line), expected, "{line}");
        // Where shell32 differs: the program name takes no escapes and may be
        // empty; `""` inside quotes is a quote that closes them.
        assert_eq!(split(r#""C:\x\" y"#), [r"C:\x\", "y"]);
        assert_eq!(split(" a b"), ["", "a", "b"]);
        assert_eq!(split(r#"p "a ""b c""#), ["p", r#"a "b"#, "c"]);
        assert_eq!(split(r#"p """ q"#), ["p", "\"", "q"]);
        assert_eq!(split("p  "), ["p"]);
        // No line: this program alone. No count: refused.
        assert_eq!(split("").len(), 1);
        // SAFETY: a null count, refused before anything is read.
        assert!(unsafe { CommandLineToArgvW([0u16].as_ptr(), std::ptr::null_mut()) }.is_null());
    }

    #[test]
    fn a_child_runs_with_the_folder_and_environment_given() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out.txt");
        let line = format!("sh.exe -c \"pwd > '{}'; echo $SUNSET_X >> '{}'\"", out.display(), out.display());
        let mut line: Vec<u16> = line.encode_utf16().chain([0]).collect();
        let env: Vec<u16> = "SUNSET_X=hello\0PATH=/usr/bin:/bin:/run/current-system/sw/bin\0\0".encode_utf16().collect();
        let cwd: Vec<u16> = format!("{}\0", dir.path().display()).encode_utf16().collect();
        // SAFETY: zeroed structures, our strings.
        unsafe {
            let mut startup: STARTUPINFOW = std::mem::zeroed();
            startup.cb = size_of::<STARTUPINFOW>() as u32;
            let mut info: PROCESS_INFORMATION = std::mem::zeroed();
            let ok = CreateProcessW(std::ptr::null(), line.as_mut_ptr(), std::ptr::null(), std::ptr::null(), 0, CREATE_UNICODE_ENVIRONMENT, env.as_ptr().cast(), cwd.as_ptr(), &startup, &mut info);
            assert_eq!(ok, 1, "error {}", sunset_linux_core::last_error());
            assert!(info.dwProcessId > 0);
            assert_eq!(sunset_linux_core::kind(info.hProcess as usize), Some("process"));
            let p = sunset_linux_core::get_as::<ChildProcess>(info.hProcess as usize).unwrap();
            p.lock().unwrap().wait().unwrap();
            let mut code = 0;
            assert_eq!(GetExitCodeProcess(info.hProcess, &mut code), 1);
            assert_eq!(code, 0);
            assert!(sunset_linux_core::close(info.hProcess as usize) && sunset_linux_core::close(info.hThread as usize));
        }
        let text = std::fs::read_to_string(&out).unwrap();
        let mut lines = text.lines();
        assert_eq!(std::fs::canonicalize(lines.next().unwrap()).unwrap(), std::fs::canonicalize(dir.path()).unwrap());
        assert_eq!(lines.next(), Some("hello"));
        let mut missing: Vec<u16> = "no-such-program-sunset_linux.exe\0".encode_utf16().collect();
        // SAFETY: as above.
        unsafe {
            let mut info: PROCESS_INFORMATION = std::mem::zeroed();
            assert_eq!(CreateProcessW(std::ptr::null(), missing.as_mut_ptr(), std::ptr::null(), std::ptr::null(), 0, 0, std::ptr::null(), std::ptr::null(), std::ptr::null(), &mut info), 0);
            assert_eq!(sunset_linux_core::last_error(), ERROR_FILE_NOT_FOUND);
        }
    }

    #[test]
    fn environment_variables_ignore_case() {
        let name: Vec<u16> = "Sunset_Linux_Case_Test\0".encode_utf16().collect();
        let upper: Vec<u16> = "SUNSET_LINUX_CASE_TEST\0".encode_utf16().collect();
        let value: Vec<u16> = "one\0".encode_utf16().collect();
        assert_eq!(SetEnvironmentVariableW(name.as_ptr(), value.as_ptr()), 1);
        let mut out = [0u16; 16];
        assert_eq!(GetEnvironmentVariableW(upper.as_ptr(), out.as_mut_ptr(), 16), 3);
        assert_eq!(&out[..3], &value[..3]);
        assert_eq!(GetEnvironmentVariableW(upper.as_ptr(), out.as_mut_ptr(), 2), 4, "the size with the NUL");
        assert_eq!(expand_environment("x%sunset_linux_case_test%y%NOPE_NOT_SET%"), "xoney%NOPE_NOT_SET%");
        assert_eq!(SetEnvironmentVariableW(upper.as_ptr(), std::ptr::null()), 1);
        assert_eq!(GetEnvironmentVariableW(name.as_ptr(), out.as_mut_ptr(), 16), 0);
        assert_eq!(sunset_linux_core::last_error(), ERROR_ENVVAR_NOT_FOUND);
    }

    #[test]
    fn programs_are_found_without_exe() {
        assert!(find_program("sh.exe").is_some());
        assert!(find_program("no-such-program-sunset_linux.exe").is_none());
    }
}
