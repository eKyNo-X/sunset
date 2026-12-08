//! The network, offline: `ws2_32`, `winhttp` and `iphlpapi` answer as a PC
//! with no network would, and never touch the real one.
//!
//! Winsock starts (`WSAStartup` succeeds, version 2.2) and sockets can be
//! made, bound, configured and closed (a table object each); anything that
//! would leave the machine fails as with no route: `connect` and `sendto`
//! with `WSAENETUNREACH`, name lookups with `WSAHOST_NOT_FOUND`, `accept` and
//! `recv` with `WSAEWOULDBLOCK` on a non-blocking socket, and `select` waits
//! out its timeout with nothing ready. `sunset-hle`'s `net` module refuses
//! off-machine traffic before it calls these, so for it they are the
//! host's answers to what it lets through. The byte order and address
//! helpers (`htons`, `inet_addr`, ...) are pure and exact.
//!
//! WinHTTP sessions, connections and requests open (no traffic happens
//! there on Windows either), and sending a request fails with
//! `ERROR_WINHTTP_NAME_NOT_RESOLVED`, which `libHttpClient` and `XCurl`
//! report as a failed call. `WinHttpCrackUrl` parses URLs exactly, since
//! callers use it before connecting. `iphlpapi` has no adapters.

use std::ffi::c_void;
use std::sync::{Arc, Mutex};

use windows_sys::Win32::Foundation::*;

use crate::{exports, fail, put};

const WSAEWOULDBLOCK: u32 = 10035;
const WSAENOTSOCK: u32 = 10038;
const WSAEFAULT: u32 = 10014;
const WSAEINVAL: u32 = 10022;
const WSAEAFNOSUPPORT: u32 = 10047;
const WSAENETDOWN: u32 = 10050;
const WSAENETUNREACH: u32 = 10051;
const WSAENOTCONN: u32 = 10057;
const WSANOTINITIALISED: u32 = 10093;
const WSAHOST_NOT_FOUND: u32 = 11001;
const SOCKET_ERROR: i32 = -1;
const INVALID_SOCKET: usize = usize::MAX;

/// A socket: what was asked of it, nothing on the wire.
#[derive(Default)]
struct Socket {
    /// The address `bind` gave it (a `sockaddr` copied whole).
    bound: Mutex<Option<Vec<u8>>>,
    nonblocking: Mutex<bool>,
}

fn socket_of(s: usize) -> Option<Arc<Socket>> {
    sunset_linux_core::get_as::<Socket>(s)
}

static STARTED: Mutex<u32> = Mutex::new(0);

fn started() -> bool {
    *STARTED.lock().unwrap_or_else(|e| e.into_inner()) > 0
}

/// `WSADATA` on 64-bit Windows: versions, socket limits, vendor pointer, then the texts.
#[repr(C)]
struct WsaData {
    version: u16,
    high_version: u16,
    max_sockets: u16,
    max_udp: u16,
    vendor: *mut u8,
    description: [u8; 257],
    status: [u8; 129],
}

pub(crate) extern "win64" fn WSAStartup(version: u16, data: *mut c_void) -> i32 {
    if data.is_null() {
        return WSAEFAULT as i32;
    }
    *STARTED.lock().unwrap_or_else(|e| e.into_inner()) += 1;
    let mut d = WsaData { version: version.min(0x0202), high_version: 0x0202, max_sockets: 0, max_udp: 0, vendor: std::ptr::null_mut(), description: [0; 257], status: [0; 129] };
    d.description[..11].copy_from_slice(b"WinSock 2.0");
    d.status[..7].copy_from_slice(b"Running");
    // SAFETY: the caller's WSADATA.
    unsafe { data.cast::<WsaData>().write_unaligned(d) };
    0
}

pub(crate) extern "win64" fn WSACleanup() -> i32 {
    let mut n = STARTED.lock().unwrap_or_else(|e| e.into_inner());
    if *n == 0 {
        return fail(WSANOTINITIALISED, SOCKET_ERROR);
    }
    *n -= 1;
    0
}

pub(crate) extern "win64" fn WSAGetLastError() -> i32 {
    sunset_linux_core::last_error() as i32
}

pub(crate) extern "win64" fn WSASetLastError(code: i32) {
    sunset_linux_core::set_last_error(code as u32)
}

pub(crate) extern "win64" fn socket(family: i32, _kind: i32, _protocol: i32) -> usize {
    if !started() {
        return fail(WSANOTINITIALISED, INVALID_SOCKET);
    }
    if family != 2 && family != 23 && family != 0 {
        return fail(WSAEAFNOSUPPORT, INVALID_SOCKET);
    }
    sunset_linux_core::insert(Arc::new(Socket::default()), "socket")
}

pub(crate) extern "win64" fn WSASocketW(family: i32, kind: i32, protocol: i32, _info: *const c_void, _group: u32, _flags: u32) -> usize {
    socket(family, kind, protocol)
}

pub(crate) extern "win64" fn closesocket(s: usize) -> i32 {
    if sunset_linux_core::kind(s) != Some("socket") {
        return fail(WSAENOTSOCK, SOCKET_ERROR);
    }
    sunset_linux_core::remove(s);
    0
}

pub(crate) extern "win64" fn bind(s: usize, addr: *const u8, len: i32) -> i32 {
    let Some(sock) = socket_of(s) else { return fail(WSAENOTSOCK, SOCKET_ERROR) };
    if addr.is_null() || len < 16 {
        return fail(WSAEFAULT, SOCKET_ERROR);
    }
    // SAFETY: the caller's sockaddr of `len` bytes.
    let bytes = unsafe { std::slice::from_raw_parts(addr, len as usize) }.to_vec();
    *sock.bound.lock().unwrap_or_else(|e| e.into_inner()) = Some(bytes);
    0
}

pub(crate) extern "win64" fn listen(s: usize, _backlog: i32) -> i32 {
    if socket_of(s).is_none() {
        return fail(WSAENOTSOCK, SOCKET_ERROR);
    }
    0
}

pub(crate) extern "win64" fn accept(s: usize, _addr: *mut u8, _len: *mut i32) -> usize {
    match socket_of(s) {
        // Nothing ever connects.
        Some(_) => fail(WSAEWOULDBLOCK, INVALID_SOCKET),
        None => fail(WSAENOTSOCK, INVALID_SOCKET),
    }
}

pub(crate) extern "win64" fn connect(s: usize, _addr: *const u8, _len: i32) -> i32 {
    if socket_of(s).is_none() {
        return fail(WSAENOTSOCK, SOCKET_ERROR);
    }
    fail(WSAENETUNREACH, SOCKET_ERROR)
}

pub(crate) extern "win64" fn send(s: usize, _buf: *const u8, _len: i32, _flags: i32) -> i32 {
    if socket_of(s).is_none() {
        return fail(WSAENOTSOCK, SOCKET_ERROR);
    }
    fail(WSAENOTCONN, SOCKET_ERROR)
}

pub(crate) extern "win64" fn sendto(s: usize, _buf: *const u8, _len: i32, _flags: i32, _to: *const u8, _to_len: i32) -> i32 {
    if socket_of(s).is_none() {
        return fail(WSAENOTSOCK, SOCKET_ERROR);
    }
    fail(WSAENETUNREACH, SOCKET_ERROR)
}

pub(crate) extern "win64" fn recv(s: usize, _buf: *mut u8, _len: i32, _flags: i32) -> i32 {
    match socket_of(s) {
        Some(sock) if *sock.nonblocking.lock().unwrap_or_else(|e| e.into_inner()) => fail(WSAEWOULDBLOCK, SOCKET_ERROR),
        Some(_) => fail(WSAENOTCONN, SOCKET_ERROR),
        None => fail(WSAENOTSOCK, SOCKET_ERROR),
    }
}

pub(crate) extern "win64" fn recvfrom(s: usize, buf: *mut u8, len: i32, flags: i32, _from: *mut u8, _from_len: *mut i32) -> i32 {
    match socket_of(s) {
        Some(sock) if sock.bound.lock().unwrap_or_else(|e| e.into_inner()).is_some() => fail(WSAEWOULDBLOCK, SOCKET_ERROR),
        _ => recv(s, buf, len, flags),
    }
}

pub(crate) extern "win64" fn shutdown(s: usize, _how: i32) -> i32 {
    if socket_of(s).is_none() {
        return fail(WSAENOTSOCK, SOCKET_ERROR);
    }
    fail(WSAENOTCONN, SOCKET_ERROR)
}

pub(crate) extern "win64" fn ioctlsocket(s: usize, cmd: i32, arg: *mut u32) -> i32 {
    const FIONBIO: i32 = 0x8004_667Eu32 as i32;
    const FIONREAD: i32 = 0x4004_667F;
    let Some(sock) = socket_of(s) else { return fail(WSAENOTSOCK, SOCKET_ERROR) };
    match cmd {
        FIONBIO if !arg.is_null() => {
            // SAFETY: the caller's argument word.
            *sock.nonblocking.lock().unwrap_or_else(|e| e.into_inner()) = unsafe { arg.read() } != 0;
            0
        }
        FIONREAD => {
            // SAFETY: the caller's out pointer.
            unsafe { put(arg, 0) };
            0
        }
        _ => fail(WSAEINVAL, SOCKET_ERROR),
    }
}

pub(crate) extern "win64" fn setsockopt(s: usize, _level: i32, _name: i32, _value: *const u8, _len: i32) -> i32 {
    if socket_of(s).is_none() {
        return fail(WSAENOTSOCK, SOCKET_ERROR);
    }
    0
}

pub(crate) extern "win64" fn getsockopt(s: usize, _level: i32, _name: i32, value: *mut u8, len: *mut i32) -> i32 {
    if socket_of(s).is_none() {
        return fail(WSAENOTSOCK, SOCKET_ERROR);
    }
    if value.is_null() || len.is_null() {
        return fail(WSAEFAULT, SOCKET_ERROR);
    }
    // SAFETY: the caller's value buffer of `*len` bytes: every option reads 0.
    unsafe {
        let n = len.read().clamp(0, 8) as usize;
        value.write_bytes(0, n);
        len.write(n as i32);
    }
    0
}

pub(crate) extern "win64" fn getsockname(s: usize, addr: *mut u8, len: *mut i32) -> i32 {
    let Some(sock) = socket_of(s) else { return fail(WSAENOTSOCK, SOCKET_ERROR) };
    if addr.is_null() || len.is_null() {
        return fail(WSAEFAULT, SOCKET_ERROR);
    }
    let bound = sock.bound.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let Some(bytes) = bound else { return fail(WSAEINVAL, SOCKET_ERROR) };
    // SAFETY: the caller's buffer of `*len` bytes.
    unsafe {
        let n = bytes.len().min(len.read().max(0) as usize);
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), addr, n);
        len.write(n as i32);
    }
    0
}

pub(crate) extern "win64" fn getpeername(s: usize, _addr: *mut u8, _len: *mut i32) -> i32 {
    if socket_of(s).is_none() {
        return fail(WSAENOTSOCK, SOCKET_ERROR);
    }
    fail(WSAENOTCONN, SOCKET_ERROR)
}

/// `fd_set`: a count and up to 64 sockets.
#[repr(C)]
pub(crate) struct FdSet {
    count: u32,
    sockets: [usize; 64],
}

/// Nothing is ever ready: the sets come back empty after the timeout.
pub(crate) extern "win64" fn select(_n: i32, read: *mut FdSet, write: *mut FdSet, except: *mut FdSet, timeout: *const [i32; 2]) -> i32 {
    // SAFETY: the caller's sets and timeout.
    unsafe {
        for set in [read, write, except] {
            if !set.is_null() {
                (*set).count = 0;
            }
        }
        if timeout.is_null() {
            return fail(WSAENETDOWN, SOCKET_ERROR);
        }
        let [sec, usec] = timeout.read_unaligned();
        let wait = std::time::Duration::from_secs(sec.max(0) as u64) + std::time::Duration::from_micros(usec.max(0) as u64);
        std::thread::sleep(wait.min(std::time::Duration::from_secs(5)));
    }
    0
}

pub(crate) extern "win64" fn __WSAFDIsSet(s: usize, set: *const FdSet) -> i32 {
    if set.is_null() {
        return 0;
    }
    // SAFETY: the caller's fd_set.
    let set = unsafe { &*set };
    i32::from(set.sockets[..(set.count as usize).min(64)].contains(&s))
}

pub(crate) extern "win64" fn getaddrinfo(_node: *const u8, _service: *const u8, _hints: *const c_void, result: *mut *mut c_void) -> i32 {
    // SAFETY: the caller's out pointer.
    unsafe { put(result, std::ptr::null_mut()) };
    sunset_linux_core::set_last_error(WSAHOST_NOT_FOUND);
    WSAHOST_NOT_FOUND as i32
}

pub(crate) extern "win64" fn GetAddrInfoW(node: *const u16, service: *const u16, hints: *const c_void, result: *mut *mut c_void) -> i32 {
    let _ = (node, service);
    getaddrinfo(std::ptr::null(), std::ptr::null(), hints, result)
}

pub(crate) extern "win64" fn freeaddrinfo(_info: *mut c_void) {}

pub(crate) extern "win64" fn FreeAddrInfoW(_info: *mut c_void) {}

pub(crate) extern "win64" fn gethostbyname(_name: *const u8) -> *mut c_void {
    fail(WSAHOST_NOT_FOUND, std::ptr::null_mut())
}

pub(crate) extern "win64" fn gethostbyaddr(_addr: *const u8, _len: i32, _kind: i32) -> *mut c_void {
    fail(WSAHOST_NOT_FOUND, std::ptr::null_mut())
}

pub(crate) extern "win64" fn getnameinfo(_addr: *const u8, _len: i32, _host: *mut u8, _host_len: u32, _serv: *mut u8, _serv_len: u32, _flags: i32) -> i32 {
    sunset_linux_core::set_last_error(WSAHOST_NOT_FOUND);
    WSAHOST_NOT_FOUND as i32
}

pub(crate) extern "win64" fn GetNameInfoW(_addr: *const u8, _len: i32, _host: *mut u16, _host_len: u32, _serv: *mut u16, _serv_len: u32, _flags: i32) -> i32 {
    sunset_linux_core::set_last_error(WSAHOST_NOT_FOUND);
    WSAHOST_NOT_FOUND as i32
}

/// The machine's own name is not network traffic.
pub(crate) extern "win64" fn gethostname(out: *mut u8, len: i32) -> i32 {
    let name = std::fs::read_to_string("/proc/sys/kernel/hostname").map(|s| s.trim().to_owned()).unwrap_or_else(|_| "localhost".to_owned());
    if out.is_null() || len <= name.len() as i32 {
        return fail(WSAEFAULT, SOCKET_ERROR);
    }
    // SAFETY: the caller's buffer of `len` bytes.
    unsafe {
        std::ptr::copy_nonoverlapping(name.as_ptr(), out, name.len());
        out.add(name.len()).write(0);
    }
    0
}

pub(crate) extern "win64" fn htons(v: u16) -> u16 {
    v.to_be()
}

pub(crate) extern "win64" fn ntohs(v: u16) -> u16 {
    u16::from_be(v)
}

pub(crate) extern "win64" fn htonl(v: u32) -> u32 {
    v.to_be()
}

pub(crate) extern "win64" fn ntohl(v: u32) -> u32 {
    u32::from_be(v)
}

/// A dotted IPv4 address in network order (Windows' parser: 1 to 4 parts,
/// each decimal, octal or hexadecimal); `INADDR_NONE` when it is not one.
pub(crate) fn parse_inet(text: &str) -> Option<u32> {
    let parts: Vec<&str> = text.split('.').collect();
    if parts.is_empty() || parts.len() > 4 {
        return None;
    }
    let num = |p: &str| -> Option<u32> {
        if let Some(h) = p.strip_prefix("0x").or_else(|| p.strip_prefix("0X")) {
            u32::from_str_radix(h, 16).ok()
        } else if p.len() > 1 && p.starts_with('0') {
            u32::from_str_radix(&p[1..], 8).ok()
        } else {
            p.parse().ok()
        }
    };
    let v: Vec<u32> = parts.iter().map(|p| num(p)).collect::<Option<_>>()?;
    let host = match v.as_slice() {
        [a] => *a,
        [a, b] if *a < 256 && *b < 1 << 24 => a << 24 | b,
        [a, b, c] if *a < 256 && *b < 256 && *c < 1 << 16 => a << 24 | b << 16 | c,
        [a, b, c, d] if v.iter().all(|x| *x < 256) => a << 24 | b << 16 | c << 8 | d,
        _ => return None,
    };
    Some(host.to_be())
}

pub(crate) extern "win64" fn inet_addr(text: *const u8) -> u32 {
    // SAFETY: the caller's NUL-terminated string.
    unsafe { crate::narrow(text) }.and_then(|b| std::str::from_utf8(b).ok()).and_then(|s| parse_inet(s.trim())).unwrap_or(u32::MAX)
}

pub(crate) extern "win64" fn inet_ntoa(addr: u32) -> *const u8 {
    thread_local! {
        static TEXT: std::cell::RefCell<[u8; 16]> = const { std::cell::RefCell::new([0; 16]) };
    }
    let b = addr.to_ne_bytes();
    let s = format!("{}.{}.{}.{}\0", b[0], b[1], b[2], b[3]);
    TEXT.with_borrow_mut(|t| {
        t[..s.len()].copy_from_slice(s.as_bytes());
        t.as_ptr()
    })
}

pub(crate) extern "win64" fn inet_pton(family: i32, text: *const u8, out: *mut u8) -> i32 {
    // SAFETY: the caller's string and buffer (4 or 16 bytes).
    unsafe {
        let Some(s) = crate::narrow(text).and_then(|b| std::str::from_utf8(b).ok()) else { return fail(WSAEFAULT, -1) };
        match family {
            2 => match s.parse::<std::net::Ipv4Addr>() {
                Ok(a) => {
                    std::ptr::copy_nonoverlapping(a.octets().as_ptr(), out, 4);
                    1
                }
                Err(_) => 0,
            },
            23 => match s.parse::<std::net::Ipv6Addr>() {
                Ok(a) => {
                    std::ptr::copy_nonoverlapping(a.octets().as_ptr(), out, 16);
                    1
                }
                Err(_) => 0,
            },
            _ => fail(WSAEAFNOSUPPORT, -1),
        }
    }
}

pub(crate) extern "win64" fn inet_ntop(family: i32, addr: *const u8, out: *mut u8, size: usize) -> *const u8 {
    // SAFETY: the caller's address (4 or 16 bytes) and buffer.
    unsafe {
        let text = match family {
            2 => std::net::Ipv4Addr::from(std::ptr::read_unaligned(addr.cast::<[u8; 4]>())).to_string(),
            23 => std::net::Ipv6Addr::from(std::ptr::read_unaligned(addr.cast::<[u8; 16]>())).to_string(),
            _ => return fail(WSAEAFNOSUPPORT, std::ptr::null()),
        };
        if out.is_null() || size <= text.len() {
            return fail(ERROR_INVALID_PARAMETER, std::ptr::null());
        }
        std::ptr::copy_nonoverlapping(text.as_ptr(), out, text.len());
        out.add(text.len()).write(0);
        out
    }
}

pub(crate) extern "win64" fn WSAConnect(s: usize, _name: *const u8, _len: i32, _caller: *const c_void, _callee: *mut c_void, _sqos: *const c_void, _gqos: *const c_void) -> i32 {
    connect(s, std::ptr::null(), 0)
}

pub(crate) extern "win64" fn WSAConnectByNameW(
    s: usize,
    _node: *const u16,
    _service: *const u16,
    _local_len: *mut u32,
    _local: *mut u8,
    _remote_len: *mut u32,
    _remote: *mut u8,
    _timeout: *const c_void,
    _reserved: *const c_void,
) -> i32 {
    if socket_of(s).is_none() {
        return fail(WSAENOTSOCK, 0);
    }
    fail(WSAHOST_NOT_FOUND, 0)
}

pub(crate) extern "win64" fn WSAConnectByNameA(
    s: usize,
    _node: *const u8,
    _service: *const u8,
    local_len: *mut u32,
    local: *mut u8,
    remote_len: *mut u32,
    remote: *mut u8,
    timeout: *const c_void,
    reserved: *const c_void,
) -> i32 {
    WSAConnectByNameW(s, std::ptr::null(), std::ptr::null(), local_len, local, remote_len, remote, timeout, reserved)
}

pub(crate) extern "win64" fn WSAConnectByList(
    s: usize,
    _list: *const c_void,
    _local_len: *mut u32,
    _local: *mut u8,
    _remote_len: *mut u32,
    _remote: *mut u8,
    _timeout: *const c_void,
    _reserved: *const c_void,
) -> i32 {
    if socket_of(s).is_none() {
        return fail(WSAENOTSOCK, 0);
    }
    fail(WSAENETUNREACH, 0)
}

pub(crate) extern "win64" fn WSAJoinLeaf(
    s: usize,
    _name: *const u8,
    _len: i32,
    _caller: *const c_void,
    _callee: *mut c_void,
    _sqos: *const c_void,
    _gqos: *const c_void,
    _flags: u32,
) -> usize {
    if socket_of(s).is_none() {
        return fail(WSAENOTSOCK, INVALID_SOCKET);
    }
    fail(WSAENETUNREACH, INVALID_SOCKET)
}

pub(crate) extern "win64" fn WSASendTo(
    s: usize,
    _buffers: *const c_void,
    _count: u32,
    sent: *mut u32,
    _flags: u32,
    _to: *const u8,
    _to_len: i32,
    _overlapped: *mut c_void,
    _routine: *const c_void,
) -> i32 {
    // SAFETY: the caller's out pointer.
    unsafe { put(sent, 0) };
    sendto(s, std::ptr::null(), 0, 0, std::ptr::null(), 0)
}

pub(crate) extern "win64" fn WSASendMsg(s: usize, _msg: *const c_void, _flags: u32, sent: *mut u32, _overlapped: *mut c_void, _routine: *const c_void) -> i32 {
    // SAFETY: the caller's out pointer.
    unsafe { put(sent, 0) };
    sendto(s, std::ptr::null(), 0, 0, std::ptr::null(), 0)
}

/// Asynchronous lookups fail at once: no request handle, no message later.
pub(crate) extern "win64" fn WSAAsyncGetHostByName(_window: *mut c_void, _message: u32, _name: *const u8, _buf: *mut u8, _len: i32) -> *mut c_void {
    fail(WSAHOST_NOT_FOUND, std::ptr::null_mut())
}

pub(crate) extern "win64" fn WSAAsyncGetHostByAddr(_window: *mut c_void, _message: u32, _addr: *const u8, _len: i32, _kind: i32, _buf: *mut u8, _buf_len: i32) -> *mut c_void {
    fail(WSAHOST_NOT_FOUND, std::ptr::null_mut())
}

pub(crate) extern "win64" fn GetAddrInfoExW(
    _name: *const u16,
    _service: *const u16,
    _namespace: u32,
    _provider: *const c_void,
    _hints: *const c_void,
    result: *mut *mut c_void,
    _timeout: *const c_void,
    _overlapped: *mut c_void,
    _routine: *const c_void,
    handle: *mut *mut c_void,
) -> i32 {
    // SAFETY: the caller's out pointers.
    unsafe {
        put(result, std::ptr::null_mut());
        put(handle, std::ptr::null_mut());
    }
    sunset_linux_core::set_last_error(WSAHOST_NOT_FOUND);
    WSAHOST_NOT_FOUND as i32
}

pub(crate) extern "win64" fn GetAddrInfoExA(
    _name: *const u8,
    _service: *const u8,
    namespace: u32,
    provider: *const c_void,
    hints: *const c_void,
    result: *mut *mut c_void,
    timeout: *const c_void,
    overlapped: *mut c_void,
    routine: *const c_void,
    handle: *mut *mut c_void,
) -> i32 {
    GetAddrInfoExW(std::ptr::null(), std::ptr::null(), namespace, provider, hints, result, timeout, overlapped, routine, handle)
}

pub(crate) extern "win64" fn FreeAddrInfoExW(_info: *mut c_void) {}

/// `WSAIoctl`: no extension functions, no interfaces.
pub(crate) extern "win64" fn WSAIoctl(
    s: usize,
    _code: u32,
    _in: *const c_void,
    _in_len: u32,
    _out: *mut c_void,
    _out_len: u32,
    returned: *mut u32,
    _overlapped: *mut c_void,
    _routine: *const c_void,
) -> i32 {
    // SAFETY: the caller's out pointer.
    unsafe { put(returned, 0) };
    if socket_of(s).is_none() {
        return fail(WSAENOTSOCK, SOCKET_ERROR);
    }
    fail(WSAEINVAL, SOCKET_ERROR)
}

// WinHTTP.

const ERROR_WINHTTP_INVALID_URL: u32 = 12005;
const ERROR_WINHTTP_UNRECOGNIZED_SCHEME: u32 = 12006;
const ERROR_WINHTTP_NAME_NOT_RESOLVED: u32 = 12007;
const ERROR_WINHTTP_INCORRECT_HANDLE_TYPE: u32 = 12018;
const ERROR_WINHTTP_INCORRECT_HANDLE_STATE: u32 = 12019;

/// A WinHTTP handle: what it is, for the calls that check.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Http {
    Session,
    Connection,
    Request,
}

fn http(h: *mut c_void) -> Option<Http> {
    sunset_linux_core::get_as::<Http>(h as usize).map(|k| *k)
}

fn new_http(kind: Http) -> *mut c_void {
    sunset_linux_core::insert(Arc::new(kind), "winhttp") as *mut c_void
}

pub(crate) extern "win64" fn WinHttpOpen(_agent: *const u16, _access: u32, _proxy: *const u16, _bypass: *const u16, _flags: u32) -> *mut c_void {
    new_http(Http::Session)
}

pub(crate) extern "win64" fn WinHttpConnect(session: *mut c_void, _server: *const u16, _port: u16, _reserved: u32) -> *mut c_void {
    if http(session) != Some(Http::Session) {
        return fail(ERROR_WINHTTP_INCORRECT_HANDLE_TYPE, std::ptr::null_mut());
    }
    new_http(Http::Connection)
}

pub(crate) extern "win64" fn WinHttpOpenRequest(
    connection: *mut c_void,
    _verb: *const u16,
    _object: *const u16,
    _version: *const u16,
    _referrer: *const u16,
    _accept: *const *const u16,
    _flags: u32,
) -> *mut c_void {
    if http(connection) != Some(Http::Connection) {
        return fail(ERROR_WINHTTP_INCORRECT_HANDLE_TYPE, std::ptr::null_mut());
    }
    new_http(Http::Request)
}

pub(crate) extern "win64" fn WinHttpCloseHandle(h: *mut c_void) -> i32 {
    if http(h).is_none() {
        return fail(ERROR_INVALID_HANDLE, 0);
    }
    sunset_linux_core::remove(h as usize);
    1
}

pub(crate) extern "win64" fn WinHttpSendRequest(request: *mut c_void, _headers: *const u16, _headers_len: u32, _optional: *const c_void, _optional_len: u32, _total: u32, _context: usize) -> i32 {
    if http(request) != Some(Http::Request) {
        return fail(ERROR_WINHTTP_INCORRECT_HANDLE_TYPE, 0);
    }
    fail(ERROR_WINHTTP_NAME_NOT_RESOLVED, 0)
}

pub(crate) extern "win64" fn WinHttpReceiveResponse(request: *mut c_void, _reserved: *mut c_void) -> i32 {
    if http(request) != Some(Http::Request) {
        return fail(ERROR_WINHTTP_INCORRECT_HANDLE_TYPE, 0);
    }
    fail(ERROR_WINHTTP_INCORRECT_HANDLE_STATE, 0)
}

pub(crate) extern "win64" fn WinHttpQueryDataAvailable(request: *mut c_void, available: *mut u32) -> i32 {
    // SAFETY: the caller's out pointer.
    unsafe { put(available, 0) };
    WinHttpReceiveResponse(request, std::ptr::null_mut())
}

pub(crate) extern "win64" fn WinHttpReadData(request: *mut c_void, _buffer: *mut c_void, _len: u32, read: *mut u32) -> i32 {
    // SAFETY: the caller's out pointer.
    unsafe { put(read, 0) };
    WinHttpReceiveResponse(request, std::ptr::null_mut())
}

pub(crate) extern "win64" fn WinHttpWriteData(request: *mut c_void, _buffer: *const c_void, _len: u32, written: *mut u32) -> i32 {
    // SAFETY: the caller's out pointer.
    unsafe { put(written, 0) };
    WinHttpReceiveResponse(request, std::ptr::null_mut())
}

pub(crate) extern "win64" fn WinHttpQueryHeaders(request: *mut c_void, _level: u32, _name: *const u16, _buffer: *mut c_void, len: *mut u32, _index: *mut u32) -> i32 {
    // SAFETY: the caller's out pointer.
    unsafe { put(len, 0) };
    WinHttpReceiveResponse(request, std::ptr::null_mut())
}

pub(crate) extern "win64" fn WinHttpAddRequestHeaders(request: *mut c_void, _headers: *const u16, _len: u32, _modifiers: u32) -> i32 {
    if http(request) != Some(Http::Request) {
        return fail(ERROR_WINHTTP_INCORRECT_HANDLE_TYPE, 0);
    }
    1
}

pub(crate) extern "win64" fn WinHttpSetOption(h: *mut c_void, _option: u32, _buffer: *const c_void, _len: u32) -> i32 {
    // Options set on a null handle are global defaults; accepted.
    if !h.is_null() && http(h).is_none() {
        return fail(ERROR_INVALID_HANDLE, 0);
    }
    1
}

pub(crate) extern "win64" fn WinHttpQueryOption(h: *mut c_void, _option: u32, _buffer: *mut c_void, len: *mut u32) -> i32 {
    if http(h).is_none() {
        return fail(ERROR_INVALID_HANDLE, 0);
    }
    // SAFETY: the caller's out pointer.
    unsafe { put(len, 0) };
    fail(ERROR_INVALID_PARAMETER, 0)
}

pub(crate) extern "win64" fn WinHttpSetTimeouts(h: *mut c_void, _resolve: i32, _connect: i32, _send: i32, _receive: i32) -> i32 {
    if http(h).is_none() {
        return fail(ERROR_INVALID_HANDLE, 0);
    }
    1
}

/// No callback is ever called (no request gets that far); the previous one
/// (none) is returned.
pub(crate) extern "win64" fn WinHttpSetStatusCallback(h: *mut c_void, _callback: *const c_void, _flags: u32, _reserved: usize) -> *const c_void {
    if http(h).is_none() {
        // WINHTTP_INVALID_STATUS_CALLBACK
        return fail(ERROR_INVALID_HANDLE, usize::MAX as *const c_void);
    }
    std::ptr::null()
}

/// `URL_COMPONENTS` (64-bit layout).
#[repr(C)]
pub(crate) struct UrlComponents {
    size: u32,
    scheme: *mut u16,
    scheme_len: u32,
    n_scheme: i32,
    host: *mut u16,
    host_len: u32,
    port: u16,
    user: *mut u16,
    user_len: u32,
    password: *mut u16,
    password_len: u32,
    path: *mut u16,
    path_len: u32,
    extra: *mut u16,
    extra_len: u32,
}

/// The parts of a URL as offsets into it: scheme, user, password, host,
/// port, path, extra (query and fragment).
fn crack(url: &[u16]) -> Option<(std::ops::Range<usize>, i32, Option<std::ops::Range<usize>>, Option<std::ops::Range<usize>>, std::ops::Range<usize>, u16, std::ops::Range<usize>, std::ops::Range<usize>)> {
    let text = String::from_utf16(url).ok()?;
    let colon = text.find("://")?;
    let scheme = 0..colon;
    let (kind, default_port) = match text[..colon].to_ascii_lowercase().as_str() {
        "http" => (1, 80),
        "https" => (2, 443),
        _ => return None,
    };
    let rest_start = colon + 3;
    let rest = &text[rest_start..];
    let authority_end = rest.find(['/', '?', '#']).map_or(text.len(), |i| rest_start + i);
    let authority = &text[rest_start..authority_end];
    let (userinfo, hostport, host_start) = match authority.rfind('@') {
        Some(at) => (Some(rest_start..rest_start + at), &authority[at + 1..], rest_start + at + 1),
        None => (None, authority, rest_start),
    };
    let (user, password) = match userinfo {
        Some(r) => match text[r.clone()].find(':') {
            Some(c) => (Some(r.start..r.start + c), Some(r.start + c + 1..r.end)),
            None => (Some(r), None),
        },
        None => (None, None),
    };
    let (host, port) = match hostport.rfind(':').filter(|_| !hostport.ends_with(']')) {
        Some(c) => (host_start..host_start + c, hostport[c + 1..].parse::<u16>().ok()?),
        None => (host_start..host_start + hostport.len(), default_port),
    };
    let extra_start = text[authority_end..].find(['?', '#']).map_or(text.len(), |i| authority_end + i);
    // Offsets are in UTF-16 units: the URL is ASCII here, or this does not apply.
    if !text.is_ascii() {
        return None;
    }
    Some((scheme, kind, user, password, host, port, authority_end..extra_start, extra_start..text.len()))
}

pub(crate) extern "win64" fn WinHttpCrackUrl(url: *const u16, len: u32, _flags: u32, parts: *mut UrlComponents) -> i32 {
    if url.is_null() || parts.is_null() {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    // SAFETY: the caller's URL (NUL-terminated when `len` is 0) and structure.
    unsafe {
        let units = if len == 0 { crate::wide(url).unwrap_or_default() } else { std::slice::from_raw_parts(url, len as usize) };
        let Some((scheme, kind, user, password, host, port, path, extra)) = crack(units) else {
            let lower = String::from_utf16_lossy(units).to_ascii_lowercase();
            return fail(if lower.contains("://") && !lower.starts_with("http") { ERROR_WINHTTP_UNRECOGNIZED_SCHEME } else { ERROR_WINHTTP_INVALID_URL }, 0);
        };
        let p = &mut *parts;
        // A component is returned as a pointer into the URL when its length
        // asks for it (non-zero) and no buffer of the caller's is given.
        let set = |ptr: &mut *mut u16, len: &mut u32, range: Option<std::ops::Range<usize>>| {
            let range = range.unwrap_or(0..0);
            if *len == 0 {
                return true;
            }
            if ptr.is_null() {
                *ptr = url.add(range.start).cast_mut();
                *len = range.len() as u32;
                return true;
            }
            if (*len as usize) <= range.len() {
                *len = range.len() as u32 + 1;
                return false;
            }
            std::ptr::copy_nonoverlapping(url.add(range.start), *ptr, range.len());
            ptr.add(range.len()).write(0);
            *len = range.len() as u32;
            true
        };
        let ok = set(&mut p.scheme, &mut p.scheme_len, Some(scheme))
            & set(&mut p.host, &mut p.host_len, Some(host))
            & set(&mut p.user, &mut p.user_len, user)
            & set(&mut p.password, &mut p.password_len, password)
            & set(&mut p.path, &mut p.path_len, Some(path))
            & set(&mut p.extra, &mut p.extra_len, Some(extra));
        p.n_scheme = kind;
        p.port = port;
        if !ok {
            return fail(ERROR_INSUFFICIENT_BUFFER, 0);
        }
    }
    1
}

pub(crate) extern "win64" fn WinHttpGetIEProxyConfigForCurrentUser(config: *mut [usize; 4]) -> i32 {
    // SAFETY: the caller's structure: auto-detect off, no URL, no proxy, no bypass.
    unsafe { put(config, [0; 4]) };
    1
}

pub(crate) extern "win64" fn WinHttpGetProxyForUrl(_session: *mut c_void, _url: *const u16, _options: *const c_void, _info: *mut c_void) -> i32 {
    fail(ERROR_WINHTTP_AUTODETECTION_FAILED, 0)
}

// IP helper: no adapters.

/// Name-space queries find nothing: there is no network to ask.
pub(crate) extern "win64" fn WSALookupServiceBeginW(_restrictions: *const c_void, _flags: u32, lookup: *mut *mut c_void) -> i32 {
    const WSASERVICE_NOT_FOUND: u32 = 10108;
    // SAFETY: the caller's out pointer.
    unsafe { put(lookup, std::ptr::null_mut()) };
    fail(WSASERVICE_NOT_FOUND, SOCKET_ERROR)
}

pub(crate) extern "win64" fn WSALookupServiceBeginA(restrictions: *const c_void, flags: u32, lookup: *mut *mut c_void) -> i32 {
    WSALookupServiceBeginW(restrictions, flags, lookup)
}

const ERROR_WINHTTP_AUTODETECTION_FAILED: u32 = 12180;

/// No proxy is ever found: nothing to detect it on.
pub(crate) extern "win64" fn WinHttpDetectAutoProxyConfigUrl(_flags: u32, url: *mut *mut u16) -> i32 {
    // SAFETY: the caller's out pointer.
    unsafe { put(url, std::ptr::null_mut()) };
    fail(ERROR_WINHTTP_AUTODETECTION_FAILED, 0)
}

pub(crate) extern "win64" fn WinHttpGetProxyForUrlEx(_resolver: *mut c_void, _url: *const u16, _options: *const c_void, _context: usize) -> u32 {
    ERROR_WINHTTP_AUTODETECTION_FAILED
}

pub(crate) extern "win64" fn WinHttpGetProxyForUrlEx2(
    _resolver: *mut c_void,
    _url: *const u16,
    _options: *const c_void,
    _selection_len: u32,
    _selection: *const u8,
    _context: usize,
) -> u32 {
    ERROR_WINHTTP_AUTODETECTION_FAILED
}

pub(crate) extern "win64" fn GetAdaptersAddresses(_family: u32, _flags: u32, _reserved: *const c_void, _addresses: *mut c_void, size: *mut u32) -> u32 {
    // SAFETY: the caller's size word.
    unsafe { put(size, 0) };
    ERROR_NO_DATA
}

pub(crate) extern "win64" fn GetAdaptersInfo(_info: *mut c_void, size: *mut u32) -> u32 {
    // SAFETY: the caller's size word.
    unsafe { put(size, 0) };
    ERROR_NO_DATA
}

pub(crate) extern "win64" fn GetNetworkParams(_info: *mut c_void, size: *mut u32) -> u32 {
    // SAFETY: the caller's size word.
    unsafe { put(size, 0) };
    ERROR_NOT_SUPPORTED
}

pub(crate) extern "win64" fn GetBestInterface(_address: u32, index: *mut u32) -> u32 {
    // SAFETY: the caller's out pointer.
    unsafe { put(index, 0) };
    ERROR_NETWORK_UNREACHABLE
}

pub(crate) extern "win64" fn NotifyAddrChange(_handle: *mut *mut c_void, _overlapped: *const c_void) -> u32 {
    ERROR_NOT_SUPPORTED
}

pub(crate) fn exports(out: &mut Vec<crate::GuestExport>) {
    exports!(out, &["ws2_32.dll"];
        WSAStartup, WSACleanup, WSAGetLastError, WSASetLastError, socket, WSASocketW, closesocket, bind, listen,
        accept, connect, send, sendto, recv, recvfrom, shutdown, ioctlsocket, setsockopt, getsockopt, getsockname,
        getpeername, select, __WSAFDIsSet, getaddrinfo, GetAddrInfoW, freeaddrinfo, FreeAddrInfoW, gethostbyname,
        gethostbyaddr, getnameinfo, GetNameInfoW, gethostname, htons, ntohs, htonl, ntohl, inet_addr, inet_ntoa,
        inet_pton, inet_ntop, WSAIoctl, WSAConnect, WSAConnectByNameW, WSAConnectByNameA, WSAConnectByList,
        WSAJoinLeaf, WSASendTo, WSASendMsg, WSAAsyncGetHostByName, WSAAsyncGetHostByAddr, GetAddrInfoExW,
        GetAddrInfoExA, FreeAddrInfoExW, WSALookupServiceBeginW, WSALookupServiceBeginA,
    );
    exports!(out, &["winhttp.dll"];
        WinHttpOpen, WinHttpConnect, WinHttpOpenRequest, WinHttpCloseHandle, WinHttpSendRequest,
        WinHttpReceiveResponse, WinHttpQueryDataAvailable, WinHttpReadData, WinHttpWriteData, WinHttpQueryHeaders,
        WinHttpAddRequestHeaders, WinHttpSetOption, WinHttpQueryOption, WinHttpSetTimeouts, WinHttpSetStatusCallback,
        WinHttpCrackUrl, WinHttpGetIEProxyConfigForCurrentUser, WinHttpGetProxyForUrl, WinHttpDetectAutoProxyConfigUrl,
        WinHttpGetProxyForUrlEx, WinHttpGetProxyForUrlEx2,
    );
    exports!(out, &["iphlpapi.dll"]; GetAdaptersAddresses, GetAdaptersInfo, GetNetworkParams, GetBestInterface, NotifyAddrChange);
    // Winsock's classic ordinals, for titles that import by number.
    let ordinals: [(&'static str, usize); 23] = [
        ("#1", accept as *const () as usize),
        ("#2", bind as *const () as usize),
        ("#3", closesocket as *const () as usize),
        ("#4", connect as *const () as usize),
        ("#5", getpeername as *const () as usize),
        ("#6", getsockname as *const () as usize),
        ("#7", getsockopt as *const () as usize),
        ("#8", htonl as *const () as usize),
        ("#9", htons as *const () as usize),
        ("#10", ioctlsocket as *const () as usize),
        ("#11", inet_addr as *const () as usize),
        ("#12", inet_ntoa as *const () as usize),
        ("#13", listen as *const () as usize),
        ("#14", ntohl as *const () as usize),
        ("#15", ntohs as *const () as usize),
        ("#16", recv as *const () as usize),
        ("#17", recvfrom as *const () as usize),
        ("#18", select as *const () as usize),
        ("#19", send as *const () as usize),
        ("#20", sendto as *const () as usize),
        ("#21", setsockopt as *const () as usize),
        ("#22", shutdown as *const () as usize),
        ("#23", socket as *const () as usize),
    ];
    for (name, address) in ordinals {
        out.push(("ws2_32.dll", name, address));
    }
    out.push(("ws2_32.dll", "#111", WSAGetLastError as *const () as usize));
    out.push(("ws2_32.dll", "#115", WSAStartup as *const () as usize));
    out.push(("ws2_32.dll", "#116", WSACleanup as *const () as usize));
    out.push(("ws2_32.dll", "#151", __WSAFDIsSet as *const () as usize));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn winsock_starts_and_nothing_leaves_the_machine() {
        let mut data = [0u8; 408];
        assert_eq!(WSAStartup(0x0202, data.as_mut_ptr().cast()), 0);
        assert_eq!(u16::from_le_bytes([data[0], data[1]]), 0x0202);
        let s = socket(2, 1, 6);
        assert_ne!(s, INVALID_SOCKET);
        let addr = [2u8, 0, 0x1F, 0x90, 127, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(bind(s, addr.as_ptr(), 16), 0);
        let mut back = [0u8; 16];
        let mut len = 16;
        assert_eq!(getsockname(s, back.as_mut_ptr(), &mut len), 0);
        assert_eq!(back, addr);
        assert_eq!(connect(s, addr.as_ptr(), 16), SOCKET_ERROR);
        assert_eq!(WSAGetLastError() as u32, WSAENETUNREACH);
        let mut result = std::ptr::dangling_mut::<c_void>();
        assert_eq!(getaddrinfo(c"example.com".as_ptr().cast(), std::ptr::null(), std::ptr::null(), &mut result), WSAHOST_NOT_FOUND as i32);
        assert!(result.is_null());
        assert_eq!(closesocket(s), 0);
        assert_eq!(closesocket(s), SOCKET_ERROR);
        assert_eq!(WSACleanup(), 0);
    }

    #[test]
    fn addresses_parse_as_windows_does() {
        assert_eq!(htons(0x1234), 0x3412);
        assert_eq!(parse_inet("127.0.0.1"), Some(u32::from_ne_bytes([127, 0, 0, 1])));
        assert_eq!(parse_inet("0x7f.1"), Some(u32::from_ne_bytes([127, 0, 0, 1])));
        assert_eq!(parse_inet("256.1.1.1"), None);
        assert_eq!(inet_addr(c"10.0.0.255".as_ptr().cast()), u32::from_ne_bytes([10, 0, 0, 255]));
        // SAFETY: the thread's text, NUL-terminated.
        assert_eq!(unsafe { crate::narrow(inet_ntoa(u32::from_ne_bytes([192, 168, 1, 2]))) }.unwrap(), b"192.168.1.2");
    }

    #[test]
    fn urls_crack_and_requests_fail_offline() {
        let url: Vec<u16> = "https://user:pw@host.example.com:8443/path/a?q=1#f".encode_utf16().collect();
        let mut parts: UrlComponents = unsafe { std::mem::zeroed() };
        parts.size = size_of::<UrlComponents>() as u32;
        parts.scheme_len = u32::MAX;
        parts.host_len = u32::MAX;
        parts.path_len = u32::MAX;
        parts.extra_len = u32::MAX;
        assert_eq!(WinHttpCrackUrl(url.as_ptr(), url.len() as u32, 0, &mut parts), 1);
        let text = |p: *mut u16, n: u32| String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, n as usize) });
        assert_eq!(text(parts.host, parts.host_len), "host.example.com");
        assert_eq!((parts.port, parts.n_scheme), (8443, 2));
        assert_eq!(text(parts.path, parts.path_len), "/path/a");
        assert_eq!(text(parts.extra, parts.extra_len), "?q=1#f");
        let session = WinHttpOpen(std::ptr::null(), 0, std::ptr::null(), std::ptr::null(), 0);
        let connection = WinHttpConnect(session, std::ptr::null(), 443, 0);
        let request = WinHttpOpenRequest(connection, std::ptr::null(), std::ptr::null(), std::ptr::null(), std::ptr::null(), std::ptr::null(), 0);
        assert!(!request.is_null());
        assert_eq!(WinHttpSendRequest(request, std::ptr::null(), 0, std::ptr::null(), 0, 0, 0), 0);
        assert_eq!(sunset_linux_core::last_error(), ERROR_WINHTTP_NAME_NOT_RESOLVED);
        assert!(WinHttpCloseHandle(request) == 1 && WinHttpCloseHandle(connection) == 1 && WinHttpCloseHandle(session) == 1);
    }
}
