//! Win32 windows on SDL3: classes, `HWND`s, window procedures and their
//! messages, as Sunset uses them (its own windows in `sunset_gpu::host` and
//! `apps/sunset`'s preload window; the title's window, made through
//! `sunset_hle`'s lifecycle module, which hooks its procedure with
//! `SetWindowLongPtrW(GWLP_WNDPROC)` and calls the title's with
//! `CallWindowProcW`).
//!
//! The model is Win32's: a window belongs to the thread that made it, and
//! its procedure runs on that thread, from `DispatchMessageW` (posted
//! messages, input among them) or inside `GetMessageW`/`SendMessageW`
//! (messages sent from other threads; `crate::window::queue`). Each
//! top-level window has an SDL window behind it (made on SDL's thread,
//! `crate::sdl`), the one a swap chain presents to; child and message-only
//! windows have none. SDL's events become the messages Sunset handles
//! (`crate::window::events`): keys, mouse, raw mouse (`WM_INPUT`), size,
//! move, focus, close.
//!
//! A window has no frame here: under Wayland the compositor draws any
//! decoration outside the surface, so the window rectangle is the client
//! area (`AdjustWindowRect` adds nothing) and its position is what SDL
//! reports (0,0 for a toplevel under Wayland, which does not tell clients
//! where they are; mouse positions stay consistent with it).
//!
//! Window procedures have an ABI: Sunset's own are `extern "system"`
//! (SysV here), the title's are `win64`. Each class and each window keeps its
//! procedure with its ABI ([`Proc`]); a procedure the title registers
//! (through the title-facing exports, [`guest_proc`]) is recorded by address
//! too, so that it is called as `win64` wherever its pointer ends up:
//! `sunset_hle`'s lifecycle module reads it back with `GetWindowLongPtrW`,
//! puts its own SysV procedure in front, and calls it with
//! `CallWindowProcW` through a SysV-typed pointer. Every other is SysV.

#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]
#![allow(clippy::too_many_arguments)]

pub mod events;
pub mod guest;
pub mod input;
pub mod keys;
pub mod queue;

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU16, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};

use windows_sys::Win32::Foundation::{HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{HDC, PAINTSTRUCT};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    self as wm, CREATESTRUCTA, CREATESTRUCTW, HMENU, MSG, TIMERPROC, WINDOW_EX_STYLE, WINDOW_LONG_PTR_INDEX, WINDOW_STYLE, WNDCLASSEXW, WNDENUMPROC,
    WNDPROC,
};
use windows_sys::core::{BOOL, PCSTR, PCWSTR, PWSTR};

use crate::sdl;

/// Which calling convention a window procedure (or timer or enumeration
/// callback) uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Abi {
    /// Sunset's own: `extern "system"`, SysV on Linux.
    System,
    /// The title's: Windows x64.
    Win64,
}

#[derive(Clone, Copy, Debug)]
pub struct Proc {
    pub addr: usize,
    pub abi: Abi,
}

static GUEST_PROCS: RwLock<Option<HashSet<usize>>> = RwLock::new(None);

/// Marks `addr` as one of the title's procedures (`win64`).
pub fn guest_proc(addr: usize) {
    if addr != 0 {
        GUEST_PROCS.write().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashSet::new).insert(addr);
    }
}

/// The ABI of the procedure at `addr`.
pub fn abi_of(addr: usize) -> Abi {
    let guests = GUEST_PROCS.read().unwrap_or_else(|e| e.into_inner());
    if guests.as_ref().is_some_and(|g| g.contains(&addr)) { Abi::Win64 } else { Abi::System }
}

impl Proc {
    pub fn of(addr: usize) -> Proc {
        Proc { addr, abi: abi_of(addr) }
    }

    pub fn call(self, hwnd: usize, message: u32, wparam: usize, lparam: isize) -> isize {
        if self.addr == 0 {
            return 0;
        }
        // SAFETY: `addr` is a window procedure of the given ABI, registered
        // as one by whoever set it.
        unsafe {
            match self.abi {
                Abi::System => {
                    let f: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT = std::mem::transmute(self.addr);
                    f(hwnd as HWND, message, wparam, lparam)
                }
                Abi::Win64 => {
                    let f: unsafe extern "win64" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT = std::mem::transmute(self.addr);
                    f(hwnd as HWND, message, wparam, lparam)
                }
            }
        }
    }
}

/// `DefWindowProcW` itself, as a class's procedure.
fn default_proc() -> Proc {
    Proc { addr: DefWindowProcW as *const () as usize, abi: Abi::System }
}

pub struct Class {
    pub name: Vec<u16>,
    pub atom: u16,
    pub proc_: Proc,
    pub style: u32,
    pub wnd_extra: usize,
    pub cursor: usize,
    pub icon: usize,
    pub background: usize,
    pub instance: usize,
}

static CLASSES: RwLock<Vec<Arc<Class>>> = RwLock::new(Vec::new());
static NEXT_ATOM: AtomicU16 = AtomicU16::new(0xc000);

fn upper(text: &[u16]) -> Vec<u16> {
    text.iter().map(|&c| if (u16::from(b'a')..=u16::from(b'z')).contains(&c) { c - 32 } else { c }).collect()
}

/// A NUL-terminated UTF-16 string at `p` (none for null).
pub fn wide(p: PCWSTR) -> Vec<u16> {
    if p.is_null() {
        return Vec::new();
    }
    // SAFETY: the caller passes a NUL-terminated string.
    unsafe {
        let mut len = 0;
        while *p.add(len) != 0 {
            len += 1;
        }
        std::slice::from_raw_parts(p, len).to_vec()
    }
}

fn narrow_to_wide(p: PCSTR) -> Vec<u16> {
    if p.is_null() {
        return Vec::new();
    }
    // SAFETY: the caller passes a NUL-terminated string.
    let bytes = unsafe { std::ffi::CStr::from_ptr(p.cast()) }.to_bytes();
    String::from_utf8_lossy(bytes).encode_utf16().collect()
}

/// An atom (`MAKEINTATOM`) or a name.
enum ClassKey {
    Atom(u16),
    Name(Vec<u16>),
}

fn class_key(p: PCWSTR) -> ClassKey {
    if (p as usize) < 0x1_0000 { ClassKey::Atom(p as usize as u16) } else { ClassKey::Name(wide(p)) }
}

fn find_class(key: &ClassKey) -> Option<Arc<Class>> {
    let classes = CLASSES.read().unwrap_or_else(|e| e.into_inner());
    match key {
        ClassKey::Atom(atom) => classes.iter().find(|c| c.atom == *atom).cloned(),
        ClassKey::Name(name) => {
            let name = upper(name);
            classes.iter().find(|c| upper(&c.name) == name).cloned()
        }
    }
}

/// Registers a class; returns its atom (0 if the name is taken).
pub fn register_class(class: &WNDCLASSEXW, abi: Abi) -> u16 {
    let key = class_key(class.lpszClassName);
    let ClassKey::Name(name) = key else { return 0 };
    if find_class(&ClassKey::Name(name.clone())).is_some() {
        sunset_linux_core::set_last_error(1410); // ERROR_CLASS_ALREADY_EXISTS
        return 0;
    }
    let addr = class.lpfnWndProc.map_or(0, |f| f as usize);
    if abi == Abi::Win64 {
        guest_proc(addr);
    }
    let atom = NEXT_ATOM.fetch_add(1, Ordering::Relaxed);
    CLASSES.write().unwrap_or_else(|e| e.into_inner()).push(Arc::new(Class {
        name,
        atom,
        proc_: if addr == 0 { default_proc() } else { Proc { addr, abi } },
        style: class.style,
        wnd_extra: class.cbWndExtra.max(0) as usize,
        cursor: class.hCursor as usize,
        icon: class.hIcon as usize,
        background: class.hbrBackground as usize,
        instance: class.hInstance as usize,
    }));
    atom
}

pub struct State {
    pub proc_: Proc,
    pub style: u32,
    pub ex_style: u32,
    pub parent: usize,
    pub id: isize,
    pub user_data: isize,
    pub instance: isize,
    pub extra: Vec<u8>,
    /// Screen coordinates; the client area (no frame).
    pub rect: RECT,
    pub text: Vec<u16>,
    pub props: Vec<(Vec<u16>, usize)>,
    pub sdl: usize,
    pub sdl_id: u32,
    pub minimized: bool,
    pub maximized: bool,
    pub fullscreen: bool,
    pub raw_mouse: bool,
    pub destroyed: bool,
}

pub struct Window {
    pub hwnd: usize,
    pub tid: u32,
    pub class: Arc<Class>,
    state: Mutex<State>,
}

impl Window {
    pub fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn visible(&self) -> bool {
        self.lock().style & wm::WS_VISIBLE != 0
    }
}

#[derive(Default)]
struct Table {
    windows: HashMap<usize, Arc<Window>>,
    /// Creation order (top-level enumeration goes newest first).
    order: Vec<usize>,
    by_sdl: HashMap<u32, usize>,
}

static TABLE: RwLock<Option<Table>> = RwLock::new(None);
static NEXT_HWND: AtomicUsize = AtomicUsize::new(0x1_0010);

/// The window behind `hwnd`.
pub fn find(hwnd: usize) -> Option<Arc<Window>> {
    TABLE.read().unwrap_or_else(|e| e.into_inner()).as_ref()?.windows.get(&hwnd).cloned()
}

/// The window an SDL window id belongs to.
pub fn by_sdl(id: u32) -> Option<Arc<Window>> {
    let table = TABLE.read().unwrap_or_else(|e| e.into_inner());
    let table = table.as_ref()?;
    table.by_sdl.get(&id).and_then(|h| table.windows.get(h)).cloned()
}

fn top_levels() -> Vec<Arc<Window>> {
    let table = TABLE.read().unwrap_or_else(|e| e.into_inner());
    let Some(table) = table.as_ref() else { return Vec::new() };
    table.order.iter().rev().filter_map(|h| table.windows.get(h)).filter(|w| w.lock().parent == 0).cloned().collect()
}

/// Whether `hwnd` is a descendant of `ancestor`.
pub fn is_child_of(hwnd: usize, ancestor: usize) -> bool {
    let mut at = hwnd;
    for _ in 0..64 {
        let Some(w) = find(at) else { return false };
        let parent = w.lock().parent;
        if parent == 0 {
            return false;
        }
        if parent == ancestor {
            return true;
        }
        at = parent;
    }
    false
}

/// The SDL window of `hwnd`'s top-level window.
pub fn sdl_window(hwnd: usize) -> Option<usize> {
    let mut at = hwnd;
    for _ in 0..64 {
        let w = find(at)?;
        let state = w.lock();
        if state.sdl != 0 {
            return Some(state.sdl);
        }
        if state.parent == 0 {
            return None;
        }
        at = state.parent;
    }
    None
}

/// Runs `hwnd`'s procedure on this thread (0 for no window).
pub fn deliver(hwnd: usize, message: u32, wparam: usize, lparam: isize) -> isize {
    match find(hwnd) {
        Some(w) => {
            let proc_ = w.lock().proc_;
            proc_.call(hwnd, message, wparam, lparam)
        }
        None => 0,
    }
}

/// `SendMessageW`: on the window's thread directly, else through its queue
/// (waiting for the result).
pub fn send(hwnd: usize, message: u32, wparam: usize, lparam: isize) -> isize {
    let Some(w) = find(hwnd) else { return 0 };
    if w.tid == queue::current_tid() {
        return deliver(hwnd, message, wparam, lparam);
    }
    queue::of(w.tid).send(hwnd, message, wparam, lparam, true)
}

/// A message the window's procedure gets on its own thread, without the
/// caller waiting for it (`SendNotifyMessage`): Win32's sent notifications
/// (size, move, focus) come from other threads here (SDL's).
pub fn tell(hwnd: usize, message: u32, wparam: usize, lparam: isize) {
    let Some(w) = find(hwnd) else { return };
    if w.tid == queue::current_tid() {
        deliver(hwnd, message, wparam, lparam);
    } else {
        queue::of(w.tid).send(hwnd, message, wparam, lparam, false);
    }
}

/// Posts a message to the queue of `hwnd`'s thread.
pub fn post(hwnd: usize, message: u32, wparam: usize, lparam: isize) -> bool {
    let Some(w) = find(hwnd) else { return false };
    queue::of(w.tid).post(queue::message(hwnd, message, wparam, lparam));
    true
}

static CURSOR: Mutex<(i32, i32)> = Mutex::new((0, 0));

/// The cursor in screen coordinates (the last position SDL reported).
pub fn cursor_position() -> (i32, i32) {
    *CURSOR.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn set_cursor_position(x: i32, y: i32) {
    *CURSOR.lock().unwrap_or_else(|e| e.into_inner()) = (x, y);
}

/// The window with the keyboard (SDL's focus), 0 if none of ours.
pub static FOREGROUND: AtomicUsize = AtomicUsize::new(0);
static FOCUS: AtomicUsize = AtomicUsize::new(0);

fn makelong(low: i32, high: i32) -> isize {
    ((low as u16 as u32) | ((high as u16 as u32) << 16)) as i32 as isize
}

const CW_USEDEFAULT: i32 = i32::MIN;
const HWND_MESSAGE: usize = usize::MAX - 2;

/// What `CreateWindowEx{A,W}` share (`ansi`: the A form, whose procedure
/// reads narrow strings in its creation structure).
fn create(
    ansi: bool,
    ex_style: u32,
    class: ClassKey,
    class_ptr: PCWSTR,
    name: Vec<u16>,
    style: u32,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    parent: usize,
    menu: usize,
    instance: usize,
    param: *const c_void,
) -> usize {
    let Some(class) = find_class(&class) else {
        tracing::warn!(class = %String::from_utf16_lossy(&match class { ClassKey::Name(n) => n, ClassKey::Atom(a) => format!("#{a}").encode_utf16().collect() }), "CreateWindowEx: no such class");
        sunset_linux_core::set_last_error(1407); // ERROR_CANNOT_FIND_WND_CLASS
        return 0;
    };
    let message_only = parent == HWND_MESSAGE;
    let parent = if message_only { 0 } else { parent };
    let child = style & wm::WS_CHILD != 0 && parent != 0;
    let hwnd = NEXT_HWND.fetch_add(4, Ordering::Relaxed);
    // Only a top-level window placed by default asks SDL where (a
    // message-only window never starts SDL).
    let placed = x == CW_USEDEFAULT || width == CW_USEDEFAULT || width <= 0;
    let display = if !child && !message_only && placed { crate::display::primary() } else { None };
    let (dx, dy, dw, dh) = display.as_ref().map_or((0, 0, 1280, 720), |d| (d.usable.x, d.usable.y, d.usable.w, d.usable.h));
    let (width, height) = if width == CW_USEDEFAULT || width <= 0 {
        (dw * 3 / 4, dh * 3 / 4)
    } else {
        (width, height.max(1))
    };
    let (x, y) = if x == CW_USEDEFAULT { (dx + (dw - width).max(0) / 2, dy + (dh - height).max(0) / 2) } else { (x, y) };
    let (x, y) = if child {
        let origin = find(parent).map_or((0, 0), |p| {
            let r = p.lock().rect;
            (r.left, r.top)
        });
        (origin.0 + x, origin.1 + y)
    } else {
        (x, y)
    };
    let window = Arc::new(Window {
        hwnd,
        tid: queue::current_tid(),
        class: class.clone(),
        state: Mutex::new(State {
            proc_: class.proc_,
            style,
            ex_style,
            parent: if child { parent } else { 0 },
            id: if child { menu as isize } else { 0 },
            user_data: 0,
            instance: instance as isize,
            extra: vec![0; class.wnd_extra],
            rect: RECT { left: x, top: y, right: x + width, bottom: y + height },
            text: name.clone(),
            props: Vec::new(),
            sdl: 0,
            sdl_id: 0,
            minimized: false,
            maximized: false,
            fullscreen: false,
            raw_mouse: false,
            destroyed: false,
        }),
    });
    {
        let mut table = TABLE.write().unwrap_or_else(|e| e.into_inner());
        let table = table.get_or_insert_with(Table::default);
        table.windows.insert(hwnd, window.clone());
        table.order.push(hwnd);
    }
    // Top-level windows the user can see get an SDL window. shortcut:
    // disabled ones (the black backdrop `SUNSET_FULLSCREEN` puts behind a
    // fitted window) get none: under Wayland it would be a window of its own.
    if !child && !message_only && style & wm::WS_DISABLED == 0 {
        make_sdl_window(&window, &name, style, ex_style, width, height, x, y);
    }
    let create = CREATESTRUCTW {
        lpCreateParams: param as *mut c_void,
        hInstance: instance as HINSTANCE,
        hMenu: menu as HMENU,
        hwndParent: parent as HWND,
        cy: height,
        cx: width,
        y,
        x,
        style: style as i32,
        lpszName: std::ptr::null(),
        lpszClass: class_ptr,
        dwExStyle: ex_style,
    };
    let name_z: Vec<u16> = name.iter().copied().chain([0]).collect();
    let create = CREATESTRUCTW { lpszName: name_z.as_ptr(), ..create };
    let narrow_name = std::ffi::CString::new(String::from_utf16_lossy(&name).replace('\0', "")).unwrap_or_default();
    let narrow_class = std::ffi::CString::new(String::from_utf16_lossy(&class.name).replace('\0', "")).unwrap_or_default();
    let create_a = CREATESTRUCTA {
        lpCreateParams: create.lpCreateParams,
        hInstance: create.hInstance,
        hMenu: create.hMenu,
        hwndParent: create.hwndParent,
        cy: create.cy,
        cx: create.cx,
        y: create.y,
        x: create.x,
        style: create.style,
        lpszName: narrow_name.as_ptr().cast(),
        lpszClass: narrow_class.as_ptr().cast(),
        dwExStyle: create.dwExStyle,
    };
    let structure = if ansi { (&raw const create_a) as isize } else { (&raw const create) as isize };
    if deliver(hwnd, wm::WM_NCCREATE, 0, structure) == 0 {
        tracing::warn!(hwnd = format_args!("{hwnd:#x}"), "WM_NCCREATE refused the window");
        destroy(hwnd);
        return 0;
    }
    if deliver(hwnd, wm::WM_CREATE, 0, structure) == -1 {
        destroy(hwnd);
        return 0;
    }
    let rect = window.lock().rect;
    deliver(hwnd, wm::WM_SIZE, 0, makelong(rect.right - rect.left, rect.bottom - rect.top));
    deliver(hwnd, wm::WM_MOVE, 0, makelong(rect.left, rect.top));
    if style & wm::WS_VISIBLE != 0 {
        deliver(hwnd, wm::WM_SHOWWINDOW, 1, 0);
    }
    tracing::debug!(hwnd = format_args!("{hwnd:#x}"), class = %String::from_utf16_lossy(&class.name), title = %String::from_utf16_lossy(&name), width, height, "window made");
    hwnd
}

fn make_sdl_window(window: &Arc<Window>, name: &[u16], style: u32, ex_style: u32, width: i32, height: i32, x: i32, y: i32) {
    let Some(sdl) = sdl::get() else { return };
    let mut flags = sdl::WINDOW_VULKAN;
    if style & wm::WS_VISIBLE == 0 {
        flags |= sdl::WINDOW_HIDDEN;
    }
    if style & wm::WS_THICKFRAME != 0 {
        flags |= sdl::WINDOW_RESIZABLE;
    }
    if style & wm::WS_CAPTION != wm::WS_CAPTION {
        flags |= sdl::WINDOW_BORDERLESS;
    }
    if ex_style & wm::WS_EX_NOACTIVATE != 0 {
        flags |= sdl::WINDOW_NOT_FOCUSABLE;
    }
    if style & wm::WS_MAXIMIZE != 0 {
        flags |= sdl::WINDOW_MAXIMIZED;
    }
    let title = sdl::c_string(name);
    let made = sdl.call(move |api| {
        // SAFETY: SDL's thread; a NUL-terminated title.
        unsafe {
            let w = (api.SDL_CreateWindow)(title.as_ptr(), width, height, flags);
            if w.is_null() {
                return Err(api.error());
            }
            (api.SDL_SetWindowPosition)(w, x, y);
            let (mut px, mut py) = (0, 0);
            (api.SDL_GetWindowSizeInPixels)(w, &mut px, &mut py);
            Ok((w as usize, (api.SDL_GetWindowID)(w), px, py))
        }
    });
    match made {
        Ok((w, id, px, py)) => {
            {
                let mut state = window.lock();
                state.sdl = w;
                state.sdl_id = id;
                if px > 0 && py > 0 {
                    state.rect.right = state.rect.left + px;
                    state.rect.bottom = state.rect.top + py;
                }
            }
            let mut table = TABLE.write().unwrap_or_else(|e| e.into_inner());
            table.get_or_insert_with(Table::default).by_sdl.insert(id, window.hwnd);
            tracing::info!(hwnd = format_args!("{:#x}", window.hwnd), sdl_window = id, width = px, height = py, "SDL window made");
        }
        Err(e) => tracing::error!("SDL_CreateWindow failed: {e}"),
    }
}

fn destroy(hwnd: usize) -> bool {
    let Some(window) = find(hwnd) else { return false };
    {
        let mut state = window.lock();
        if state.destroyed {
            return true;
        }
        state.destroyed = true;
    }
    // Children first, as Win32 destroys them.
    let children: Vec<usize> = {
        let table = TABLE.read().unwrap_or_else(|e| e.into_inner());
        table.as_ref().map_or(Vec::new(), |t| t.windows.values().filter(|w| w.lock().parent == hwnd).map(|w| w.hwnd).collect())
    };
    for child in children {
        destroy(child);
    }
    tell(hwnd, wm::WM_DESTROY, 0, 0);
    tell(hwnd, wm::WM_NCDESTROY, 0, 0);
    let (sdl_window, sdl_id) = {
        let state = window.lock();
        (state.sdl, state.sdl_id)
    };
    {
        let mut table = TABLE.write().unwrap_or_else(|e| e.into_inner());
        if let Some(table) = table.as_mut() {
            table.windows.remove(&hwnd);
            table.order.retain(|&h| h != hwnd);
            table.by_sdl.remove(&sdl_id);
        }
    }
    queue::of(window.tid).forget(hwnd);
    let _ = FOREGROUND.compare_exchange(hwnd, 0, Ordering::Relaxed, Ordering::Relaxed);
    let _ = FOCUS.compare_exchange(hwnd, 0, Ordering::Relaxed, Ordering::Relaxed);
    input::window_gone(hwnd);
    if sdl_window != 0
        && let Some(sdl) = sdl::get()
    {
        sdl.post(move |api| {
            // SAFETY: SDL's thread; the window is ours and destroyed once.
            unsafe { (api.SDL_DestroyWindow)(sdl_window as sdl::Window) }
        });
    }
    true
}

/// Applies a new rectangle (and style) to the SDL window: borderless over a
/// whole display is SDL's full screen (the compositor's); anything else is
/// a window of that size.
fn apply_rect(window: &Window) {
    let (sdl_window, rect, style, was_fullscreen) = {
        let state = window.lock();
        (state.sdl, state.rect, state.style, state.fullscreen)
    };
    if sdl_window == 0 {
        return;
    }
    let Some(sdl) = sdl::get() else { return };
    let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
    let covers = sdl::displays().iter().any(|d| {
        let b = d.bounds;
        rect.left <= b.x && rect.top <= b.y && rect.right >= b.x + b.w && rect.bottom >= b.y + b.h
    });
    let fullscreen = covers && style & wm::WS_CAPTION != wm::WS_CAPTION;
    window.lock().fullscreen = fullscreen;
    let bordered = style & wm::WS_CAPTION == wm::WS_CAPTION;
    sdl.post(move |api| {
        let w_ptr = sdl_window as sdl::Window;
        // SAFETY: SDL's thread; the window lives until DestroyWindow posts
        // its destruction after this.
        unsafe {
            if fullscreen {
                (api.SDL_SetWindowFullscreen)(w_ptr, true);
            } else {
                if was_fullscreen {
                    (api.SDL_SetWindowFullscreen)(w_ptr, false);
                }
                (api.SDL_SetWindowBordered)(w_ptr, bordered);
                (api.SDL_SetWindowSize)(w_ptr, w.max(1), h.max(1));
                (api.SDL_SetWindowPosition)(w_ptr, rect.left, rect.top);
            }
        }
    });
    tracing::debug!(hwnd = format_args!("{:#x}", window.hwnd), ?fullscreen, width = w, height = h, "window rectangle applied");
}

fn show(window: &Window, visible: bool) {
    let sdl_window = window.lock().sdl;
    if sdl_window == 0 {
        return;
    }
    if let Some(sdl) = sdl::get() {
        sdl.post(move |api| {
            // SAFETY: SDL's thread; our live window.
            unsafe {
                if visible {
                    (api.SDL_ShowWindow)(sdl_window as sdl::Window);
                } else {
                    (api.SDL_HideWindow)(sdl_window as sdl::Window);
                }
            }
        });
    }
}

fn copy_text(text: &[u16], out: PWSTR, max: i32) -> i32 {
    if out.is_null() || max <= 0 {
        return 0;
    }
    let n = text.len().min(max as usize - 1);
    // SAFETY: the caller's buffer holds `max` characters.
    unsafe {
        std::ptr::copy_nonoverlapping(text.as_ptr(), out, n);
        *out.add(n) = 0;
    }
    n as i32
}

// ---------------------------------------------------------------------------
// Win32 functions (Sunset's declarations: windows-sys 0.61 / windows 0.62).
// ---------------------------------------------------------------------------

#[unsafe(no_mangle)]
pub extern "system" fn RegisterClassExW(class: *const WNDCLASSEXW) -> u16 {
    // SAFETY: the caller's class description.
    match unsafe { class.as_ref() } {
        Some(class) => register_class(class, Abi::System),
        None => 0,
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn CreateWindowExW(
    ex_style: WINDOW_EX_STYLE,
    class: PCWSTR,
    name: PCWSTR,
    style: WINDOW_STYLE,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    parent: HWND,
    menu: HMENU,
    instance: HINSTANCE,
    param: *const c_void,
) -> HWND {
    create(false, ex_style, class_key(class), class, wide(name), style, x, y, width, height, parent as usize, menu as usize, instance as usize, param) as HWND
}

#[unsafe(no_mangle)]
pub extern "system" fn CreateWindowExA(
    ex_style: WINDOW_EX_STYLE,
    class: PCSTR,
    name: PCSTR,
    style: WINDOW_STYLE,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    parent: HWND,
    menu: HMENU,
    instance: HINSTANCE,
    param: *const c_void,
) -> HWND {
    let key = if (class as usize) < 0x1_0000 { ClassKey::Atom(class as usize as u16) } else { ClassKey::Name(narrow_to_wide(class)) };
    create(true, ex_style, key, std::ptr::null(), narrow_to_wide(name), style, x, y, width, height, parent as usize, menu as usize, instance as usize, param) as HWND
}

#[unsafe(no_mangle)]
pub extern "system" fn DestroyWindow(hwnd: HWND) -> BOOL {
    BOOL::from(destroy(hwnd as usize))
}

#[unsafe(no_mangle)]
pub extern "system" fn DefWindowProcW(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let h = hwnd as usize;
    match message {
        wm::WM_NCCREATE => {
            // SAFETY: WM_NCCREATE carries the creation structure.
            if let (Some(w), Some(cs)) = (find(h), unsafe { (lparam as *const CREATESTRUCTW).as_ref() }) {
                w.lock().text = wide(cs.lpszName);
            }
            1
        }
        wm::WM_CLOSE => {
            destroy(h);
            0
        }
        wm::WM_SYSCOMMAND => {
            match (wparam & 0xfff0) as u32 {
                wm::SC_CLOSE => {
                    send(h, wm::WM_CLOSE, 0, 0);
                }
                wm::SC_MINIMIZE => {
                    ShowWindow(hwnd, wm::SW_MINIMIZE);
                }
                wm::SC_MAXIMIZE => {
                    ShowWindow(hwnd, wm::SW_MAXIMIZE);
                }
                wm::SC_RESTORE => {
                    ShowWindow(hwnd, wm::SW_RESTORE);
                }
                _ => {}
            }
            0
        }
        wm::WM_SYSKEYDOWN => {
            // Alt+F4.
            if wparam == 0x73 && lparam & (1 << 29) != 0 {
                post(h, wm::WM_SYSCOMMAND, wm::SC_CLOSE as usize, 0);
            }
            0
        }
        wm::WM_SETTEXT => {
            if let Some(w) = find(h) {
                let text = wide(lparam as PCWSTR);
                set_title(&w, &text);
                w.lock().text = text;
            }
            1
        }
        wm::WM_GETTEXT => find(h).map_or(0, |w| copy_text(&w.lock().text, lparam as PWSTR, wparam as i32) as isize),
        wm::WM_GETTEXTLENGTH => find(h).map_or(0, |w| w.lock().text.len() as isize),
        wm::WM_PAINT => {
            if let Some(w) = find(h) {
                queue::of(w.tid).validate(h);
            }
            0
        }
        wm::WM_ERASEBKGND => 1,
        wm::WM_NCHITTEST => wm::HTCLIENT as isize,
        wm::WM_MOUSEACTIVATE => wm::MA_ACTIVATE as isize,
        wm::WM_ACTIVATE => {
            if wparam & 0xffff != 0 {
                FOCUS.store(h, Ordering::Relaxed);
            }
            0
        }
        wm::WM_QUERYENDSESSION => 1,
        _ => 0,
    }
}

/// `DefWindowProcA`'s text messages: narrow strings in and out.
pub fn def_window_proc_a(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let h = hwnd as usize;
    let narrow = |p: PCSTR| narrow_to_wide(p);
    match message {
        wm::WM_NCCREATE => {
            // SAFETY: WM_NCCREATE of an A window carries CREATESTRUCTA.
            if let (Some(w), Some(cs)) = (find(h), unsafe { (lparam as *const CREATESTRUCTA).as_ref() }) {
                w.lock().text = narrow(cs.lpszName);
            }
            1
        }
        wm::WM_SETTEXT => {
            if let Some(w) = find(h) {
                let text = narrow(lparam as PCSTR);
                set_title(&w, &text);
                w.lock().text = text;
            }
            1
        }
        wm::WM_GETTEXT => {
            let Some(w) = find(h) else { return 0 };
            let bytes = String::from_utf16_lossy(&w.lock().text).into_bytes();
            let out = lparam as *mut u8;
            if out.is_null() || wparam == 0 {
                return 0;
            }
            let n = bytes.len().min(wparam - 1);
            // SAFETY: the caller's buffer of `wparam` bytes.
            unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), out, n);
                *out.add(n) = 0;
            }
            n as isize
        }
        wm::WM_GETTEXTLENGTH => find(h).map_or(0, |w| String::from_utf16_lossy(&w.lock().text).len() as isize),
        _ => DefWindowProcW(hwnd, message, wparam, lparam),
    }
}

fn set_title(window: &Window, text: &[u16]) {
    let sdl_window = window.lock().sdl;
    if sdl_window != 0
        && let Some(sdl) = sdl::get()
    {
        let title = sdl::c_string(text);
        sdl.post(move |api| {
            // SAFETY: SDL's thread; our live window; a NUL-terminated title.
            unsafe { (api.SDL_SetWindowTitle)(sdl_window as sdl::Window, title.as_ptr()) };
        });
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn CallWindowProcW(previous: WNDPROC, hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let addr = previous.map_or(0, |f| f as usize);
    Proc::of(addr).call(hwnd as usize, message, wparam, lparam)
}

#[unsafe(no_mangle)]
pub extern "system" fn GetMessageW(msg: *mut MSG, hwnd: HWND, min: u32, max: u32) -> BOOL {
    let filter = queue::Filter { hwnd: hwnd as usize, min, max };
    if filter.hwnd != 0 && filter.hwnd != usize::MAX && find(filter.hwnd).is_none() {
        sunset_linux_core::set_last_error(1400); // ERROR_INVALID_WINDOW_HANDLE
        return -1;
    }
    let got = queue::current().get(filter, true, true);
    // SAFETY: the caller's message structure.
    let Some(out) = (unsafe { msg.as_mut() }) else { return -1 };
    match got {
        queue::Got::Message(m) => {
            *out = m;
            1
        }
        queue::Got::Quit(code) => {
            *out = queue::message(0, wm::WM_QUIT, code as usize, 0);
            0
        }
        queue::Got::Nothing => -1,
    }
}

/// `PeekMessageW` for Sunset's own pumps (post-merge: `sunset_hle`'s SDL pad thread); the
/// title's is the win64 one of `guest`.
#[unsafe(no_mangle)]
pub extern "system" fn PeekMessageW(msg: *mut MSG, hwnd: HWND, min: u32, max: u32, remove: u32) -> BOOL {
    peek_message(msg, hwnd, min, max, remove)
}

/// The names `RegisterWindowMessageW` was given; a name's message is 0xC000 plus its place.
static REGISTERED_MESSAGES: Mutex<Vec<Vec<u16>>> = Mutex::new(Vec::new());

/// A message number of its own for `name` (0xC000 to 0xFFFF), the same for the same name
/// (any case) while the process lives; 0 for no name or when the range is used up.
#[unsafe(no_mangle)]
pub extern "system" fn RegisterWindowMessageW(name: PCWSTR) -> u32 {
    let name = upper(&wide(name));
    if name.is_empty() {
        sunset_linux_core::set_last_error(sunset_linux_core::error::INVALID_PARAMETER);
        return 0;
    }
    let mut names = REGISTERED_MESSAGES.lock().unwrap_or_else(|e| e.into_inner());
    let at = match names.iter().position(|known| *known == name) {
        Some(at) => at,
        None if names.len() < 0x4000 => {
            names.push(name);
            names.len() - 1
        }
        None => return 0,
    };
    0xC000 + at as u32
}

/// `GetWindowPlacement`: the window's rectangle as its restored place (a window has no
/// frame here, and no place of its own while minimized or maximized is kept).
#[unsafe(no_mangle)]
pub extern "system" fn GetWindowPlacement(hwnd: HWND, placement: *mut wm::WINDOWPLACEMENT) -> BOOL {
    let Some(w) = find(hwnd as usize) else {
        sunset_linux_core::set_last_error(1400);
        return 0;
    };
    // SAFETY: the caller's structure.
    let Some(out) = (unsafe { placement.as_mut() }) else { return 0 };
    let state = w.lock();
    out.length = size_of::<wm::WINDOWPLACEMENT>() as u32;
    out.flags = 0;
    out.showCmd = if state.minimized {
        wm::SW_SHOWMINIMIZED as u32
    } else if state.maximized {
        wm::SW_SHOWMAXIMIZED as u32
    } else {
        wm::SW_SHOWNORMAL as u32
    };
    out.ptMinPosition = POINT { x: -1, y: -1 };
    out.ptMaxPosition = POINT { x: -1, y: -1 };
    out.rcNormalPosition = state.rect;
    1
}

/// `SetWindowPlacement`: the restored place becomes the window's rectangle, and the show
/// command is applied as `ShowWindow` would (a window not visible stays so).
#[unsafe(no_mangle)]
pub extern "system" fn SetWindowPlacement(hwnd: HWND, placement: *const wm::WINDOWPLACEMENT) -> BOOL {
    let Some(w) = find(hwnd as usize) else {
        sunset_linux_core::set_last_error(1400);
        return 0;
    };
    // SAFETY: the caller's structure.
    let Some(wanted) = (unsafe { placement.as_ref() }) else { return 0 };
    let r = wanted.rcNormalPosition;
    SetWindowPos(hwnd, std::ptr::null_mut(), r.left, r.top, r.right - r.left, r.bottom - r.top, wm::SWP_NOZORDER | wm::SWP_NOACTIVATE);
    if w.visible() {
        ShowWindow(hwnd, wanted.showCmd as wm::SHOW_WINDOW_CMD);
    }
    1
}

/// `PeekMessageW`, for the title-facing exports.
pub fn peek_message(msg: *mut MSG, hwnd: HWND, min: u32, max: u32, remove: u32) -> BOOL {
    let filter = queue::Filter { hwnd: hwnd as usize, min, max };
    let got = queue::current().get(filter, remove & wm::PM_REMOVE != 0, false);
    // SAFETY: the caller's message structure.
    let Some(out) = (unsafe { msg.as_mut() }) else { return 0 };
    match got {
        queue::Got::Message(m) => {
            *out = m;
            1
        }
        queue::Got::Quit(code) => {
            *out = queue::message(0, wm::WM_QUIT, code as usize, 0);
            1
        }
        queue::Got::Nothing => 0,
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn DispatchMessageW(msg: *const MSG) -> LRESULT {
    // SAFETY: the caller's message.
    let Some(m) = (unsafe { msg.as_ref() }) else { return 0 };
    if m.message == wm::WM_TIMER && m.lParam != 0 {
        let callback = m.lParam as usize;
        // SAFETY: a TIMERPROC given to SetTimer, of the ABI it was given with.
        unsafe {
            match abi_of(callback) {
                Abi::System => {
                    let f: unsafe extern "system" fn(HWND, u32, usize, u32) = std::mem::transmute(callback);
                    f(m.hwnd, wm::WM_TIMER, m.wParam, m.time);
                }
                Abi::Win64 => {
                    let f: unsafe extern "win64" fn(HWND, u32, usize, u32) = std::mem::transmute(callback);
                    f(m.hwnd, wm::WM_TIMER, m.wParam, m.time);
                }
            }
        }
        return 0;
    }
    if m.hwnd.is_null() {
        return 0;
    }
    deliver(m.hwnd as usize, m.message, m.wParam, m.lParam)
}

#[unsafe(no_mangle)]
pub extern "system" fn TranslateMessage(msg: *const MSG) -> BOOL {
    // SAFETY: the caller's message.
    let Some(m) = (unsafe { msg.as_ref() }) else { return 0 };
    let char_message = match m.message {
        wm::WM_KEYDOWN => wm::WM_CHAR,
        wm::WM_SYSKEYDOWN => wm::WM_SYSCHAR,
        _ => return 0,
    };
    if keys::is_down(keys::VK_CONTROL) && char_message == wm::WM_CHAR {
        return 0;
    }
    let Some(c) = keys::character(m.wParam as u8, keys::is_down(keys::VK_SHIFT)) else { return 0 };
    queue::current().post(queue::message(m.hwnd as usize, char_message, usize::from(c), m.lParam));
    1
}

#[unsafe(no_mangle)]
pub extern "system" fn PostMessageW(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> BOOL {
    if hwnd.is_null() {
        queue::current().post(queue::message(0, message, wparam, lparam));
        return 1;
    }
    if hwnd as usize == 0xffff {
        for w in top_levels() {
            post(w.hwnd, message, wparam, lparam);
        }
        return 1;
    }
    BOOL::from(post(hwnd as usize, message, wparam, lparam))
}

#[unsafe(no_mangle)]
pub extern "system" fn PostQuitMessage(code: i32) {
    queue::current().post_quit(code);
}

#[unsafe(no_mangle)]
pub extern "system" fn SendMessageW(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    send(hwnd as usize, message, wparam, lparam)
}

static NEXT_TIMER: AtomicUsize = AtomicUsize::new(0x7000);

#[unsafe(no_mangle)]
pub extern "system" fn SetTimer(hwnd: HWND, id: usize, elapse: u32, callback: TIMERPROC) -> usize {
    let callback = callback.map_or(0, |f| f as usize);
    if hwnd.is_null() {
        let id = if id == 0 { NEXT_TIMER.fetch_add(1, Ordering::Relaxed) } else { id };
        queue::current().set_timer(0, id, elapse, callback);
        return id;
    }
    let Some(w) = find(hwnd as usize) else { return 0 };
    queue::of(w.tid).set_timer(hwnd as usize, id, elapse, callback);
    id.max(1)
}

#[unsafe(no_mangle)]
pub extern "system" fn KillTimer(hwnd: HWND, id: usize) -> BOOL {
    let queue = if hwnd.is_null() { queue::current() } else {
        match find(hwnd as usize) {
            Some(w) => queue::of(w.tid),
            None => return 0,
        }
    };
    BOOL::from(queue.kill_timer(hwnd as usize, id))
}

fn get_long(hwnd: HWND, index: i32, wide_value: bool) -> isize {
    let Some(w) = find(hwnd as usize) else {
        sunset_linux_core::set_last_error(1400);
        return 0;
    };
    let state = w.lock();
    match index {
        wm::GWLP_WNDPROC => state.proc_.addr as isize,
        wm::GWLP_HINSTANCE => state.instance,
        wm::GWLP_HWNDPARENT => state.parent as isize,
        wm::GWLP_ID => state.id,
        wm::GWL_STYLE => state.style as i32 as isize,
        wm::GWL_EXSTYLE => state.ex_style as i32 as isize,
        wm::GWLP_USERDATA => state.user_data,
        at if at >= 0 => {
            let at = at as usize;
            let size = if wide_value { 8 } else { 4 };
            if at + size > state.extra.len() {
                sunset_linux_core::set_last_error(1413); // ERROR_INVALID_INDEX
                return 0;
            }
            let mut bytes = [0u8; 8];
            bytes[..size].copy_from_slice(&state.extra[at..at + size]);
            if wide_value { isize::from_le_bytes(bytes) } else { i32::from_le_bytes(bytes[..4].try_into().unwrap_or([0; 4])) as isize }
        }
        _ => {
            sunset_linux_core::set_last_error(1413);
            0
        }
    }
}

fn set_long(hwnd: HWND, index: i32, value: isize, wide_value: bool) -> isize {
    let Some(w) = find(hwnd as usize) else {
        sunset_linux_core::set_last_error(1400);
        return 0;
    };
    let mut state = w.lock();
    match index {
        wm::GWLP_WNDPROC => {
            let old = state.proc_.addr as isize;
            state.proc_ = Proc::of(value as usize);
            old
        }
        wm::GWLP_HINSTANCE => std::mem::replace(&mut state.instance, value),
        wm::GWLP_ID => std::mem::replace(&mut state.id, value),
        wm::GWLP_USERDATA => std::mem::replace(&mut state.user_data, value),
        wm::GWL_STYLE => {
            let old = state.style;
            state.style = value as u32;
            let visible_changed = (old ^ state.style) & wm::WS_VISIBLE != 0;
            let now_visible = state.style & wm::WS_VISIBLE != 0;
            drop(state);
            if visible_changed {
                show(&w, now_visible);
            }
            old as i32 as isize
        }
        wm::GWL_EXSTYLE => std::mem::replace(&mut state.ex_style, value as u32) as i32 as isize,
        wm::GWLP_HWNDPARENT => std::mem::replace(&mut state.parent, value as usize) as isize,
        at if at >= 0 => {
            let at = at as usize;
            let size = if wide_value { 8 } else { 4 };
            if at + size > state.extra.len() {
                sunset_linux_core::set_last_error(1413);
                return 0;
            }
            let mut old = [0u8; 8];
            old[..size].copy_from_slice(&state.extra[at..at + size]);
            state.extra[at..at + size].copy_from_slice(&value.to_le_bytes()[..size]);
            if wide_value { isize::from_le_bytes(old) } else { i32::from_le_bytes(old[..4].try_into().unwrap_or([0; 4])) as isize }
        }
        _ => {
            sunset_linux_core::set_last_error(1413);
            0
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn GetWindowLongPtrW(hwnd: HWND, index: WINDOW_LONG_PTR_INDEX) -> isize {
    get_long(hwnd, index, true)
}

#[unsafe(no_mangle)]
pub extern "system" fn SetWindowLongPtrW(hwnd: HWND, index: WINDOW_LONG_PTR_INDEX, value: isize) -> isize {
    set_long(hwnd, index, value, true)
}

#[unsafe(no_mangle)]
pub extern "system" fn GetWindowLongW(hwnd: HWND, index: WINDOW_LONG_PTR_INDEX) -> i32 {
    get_long(hwnd, index, false) as i32
}

#[unsafe(no_mangle)]
pub extern "system" fn SetWindowLongW(hwnd: HWND, index: WINDOW_LONG_PTR_INDEX, value: i32) -> i32 {
    set_long(hwnd, index, value as isize, false) as i32
}

/// A property name: a string (upper-cased: Win32 compares them without
/// case), or an atom as `#n`.
fn prop_key(name: PCWSTR) -> Vec<u16> {
    if (name as usize) < 0x1_0000 {
        format!("#{}", name as usize).encode_utf16().collect()
    } else {
        upper(&wide(name))
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn GetPropW(hwnd: HWND, name: PCWSTR) -> HANDLE {
    let Some(w) = find(hwnd as usize) else { return std::ptr::null_mut() };
    let key = prop_key(name);
    w.lock().props.iter().find(|(k, _)| *k == key).map_or(std::ptr::null_mut(), |(_, v)| *v as HANDLE)
}

#[unsafe(no_mangle)]
pub extern "system" fn SetPropW(hwnd: HWND, name: PCWSTR, data: HANDLE) -> BOOL {
    let Some(w) = find(hwnd as usize) else { return 0 };
    let key = prop_key(name);
    let mut state = w.lock();
    match state.props.iter_mut().find(|(k, _)| *k == key) {
        Some(entry) => entry.1 = data as usize,
        None => state.props.push((key, data as usize)),
    }
    1
}

#[unsafe(no_mangle)]
pub extern "system" fn RemovePropW(hwnd: HWND, name: PCWSTR) -> HANDLE {
    let Some(w) = find(hwnd as usize) else { return std::ptr::null_mut() };
    let key = prop_key(name);
    let mut state = w.lock();
    match state.props.iter().position(|(k, _)| *k == key) {
        Some(at) => state.props.remove(at).1 as HANDLE,
        None => std::ptr::null_mut(),
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn GetClientRect(hwnd: HWND, rect: *mut RECT) -> BOOL {
    let Some(w) = find(hwnd as usize) else {
        sunset_linux_core::set_last_error(1400);
        return 0;
    };
    let r = w.lock().rect;
    // SAFETY: the caller's rectangle.
    match unsafe { rect.as_mut() } {
        Some(out) => {
            *out = RECT { left: 0, top: 0, right: r.right - r.left, bottom: r.bottom - r.top };
            1
        }
        None => 0,
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn GetWindowRect(hwnd: HWND, rect: *mut RECT) -> BOOL {
    let Some(w) = find(hwnd as usize) else {
        sunset_linux_core::set_last_error(1400);
        return 0;
    };
    let r = w.lock().rect;
    // SAFETY: the caller's rectangle.
    match unsafe { rect.as_mut() } {
        Some(out) => {
            *out = r;
            1
        }
        None => 0,
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn AdjustWindowRect(rect: *mut RECT, _style: WINDOW_STYLE, _menu: BOOL) -> BOOL {
    // No frame here (see the module's notes): the window is its client area.
    BOOL::from(!rect.is_null())
}

#[unsafe(no_mangle)]
pub extern "system" fn ClientToScreen(hwnd: HWND, point: *mut POINT) -> BOOL {
    let Some(w) = find(hwnd as usize) else { return 0 };
    let r = w.lock().rect;
    // SAFETY: the caller's point.
    match unsafe { point.as_mut() } {
        Some(p) => {
            p.x += r.left;
            p.y += r.top;
            1
        }
        None => 0,
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn ScreenToClient(hwnd: HWND, point: *mut POINT) -> BOOL {
    let Some(w) = find(hwnd as usize) else { return 0 };
    let r = w.lock().rect;
    // SAFETY: the caller's point.
    match unsafe { point.as_mut() } {
        Some(p) => {
            p.x -= r.left;
            p.y -= r.top;
            1
        }
        None => 0,
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn ShowWindow(hwnd: HWND, command: wm::SHOW_WINDOW_CMD) -> BOOL {
    let h = hwnd as usize;
    let Some(w) = find(h) else { return 0 };
    let was_visible = w.visible();
    let (visible, minimize, maximize, restore) = match command {
        wm::SW_HIDE => (false, false, false, false),
        wm::SW_SHOWMINIMIZED | wm::SW_MINIMIZE | wm::SW_SHOWMINNOACTIVE | wm::SW_FORCEMINIMIZE => (true, true, false, false),
        wm::SW_SHOWMAXIMIZED => (true, false, true, false),
        wm::SW_RESTORE | wm::SW_SHOWNORMAL => (true, false, false, true),
        _ => (true, false, false, false),
    };
    {
        let mut state = w.lock();
        if visible {
            state.style |= wm::WS_VISIBLE;
        } else {
            state.style &= !wm::WS_VISIBLE;
        }
        if minimize {
            state.minimized = true;
        }
        if maximize {
            state.maximized = true;
        }
        if restore {
            state.minimized = false;
            state.maximized = false;
        }
    }
    if visible != was_visible {
        tell(h, wm::WM_SHOWWINDOW, usize::from(visible), 0);
    }
    show(&w, visible);
    let sdl_window = w.lock().sdl;
    if sdl_window != 0
        && (minimize || maximize || restore)
        && let Some(sdl) = sdl::get()
    {
        sdl.post(move |api| {
            let p = sdl_window as sdl::Window;
            // SAFETY: SDL's thread; our live window.
            unsafe {
                if minimize {
                    (api.SDL_MinimizeWindow)(p);
                } else if maximize {
                    (api.SDL_MaximizeWindow)(p);
                } else {
                    (api.SDL_RestoreWindow)(p);
                }
            }
        });
    }
    BOOL::from(was_visible)
}

#[unsafe(no_mangle)]
pub extern "system" fn SetWindowPos(hwnd: HWND, _after: HWND, x: i32, y: i32, cx: i32, cy: i32, flags: wm::SET_WINDOW_POS_FLAGS) -> BOOL {
    let h = hwnd as usize;
    let Some(w) = find(h) else {
        sunset_linux_core::set_last_error(1400);
        return 0;
    };
    let (moved, sized, rect) = {
        let mut state = w.lock();
        let old = state.rect;
        let (mut left, mut top) = (old.left, old.top);
        let (mut width, mut height) = (old.right - old.left, old.bottom - old.top);
        if flags & wm::SWP_NOMOVE == 0 {
            (left, top) = (x, y);
        }
        if flags & wm::SWP_NOSIZE == 0 {
            (width, height) = (cx.max(0), cy.max(0));
        }
        state.rect = RECT { left, top, right: left + width, bottom: top + height };
        if flags & wm::SWP_SHOWWINDOW != 0 {
            state.style |= wm::WS_VISIBLE;
        }
        if flags & wm::SWP_HIDEWINDOW != 0 {
            state.style &= !wm::WS_VISIBLE;
        }
        ((left, top) != (old.left, old.top), (width, height) != (old.right - old.left, old.bottom - old.top), state.rect)
    };
    if moved || sized || flags & wm::SWP_FRAMECHANGED != 0 {
        apply_rect(&w);
    }
    if flags & (wm::SWP_SHOWWINDOW | wm::SWP_HIDEWINDOW) != 0 {
        show(&w, flags & wm::SWP_SHOWWINDOW != 0);
    }
    if sized {
        tell(h, wm::WM_SIZE, wm::SIZE_RESTORED as usize, makelong(rect.right - rect.left, rect.bottom - rect.top));
    }
    if moved {
        tell(h, wm::WM_MOVE, 0, makelong(rect.left, rect.top));
    }
    1
}

/// Whether `hwnd` is a window of ours (larp main asks before it posts to one).
#[unsafe(no_mangle)]
pub extern "system" fn IsWindow(hwnd: HWND) -> BOOL {
    BOOL::from(find(hwnd as usize).is_some())
}

#[unsafe(no_mangle)]
pub extern "system" fn IsIconic(hwnd: HWND) -> BOOL {
    BOOL::from(find(hwnd as usize).is_some_and(|w| w.lock().minimized))
}

#[unsafe(no_mangle)]
pub extern "system" fn IsZoomed(hwnd: HWND) -> BOOL {
    BOOL::from(find(hwnd as usize).is_some_and(|w| w.lock().maximized))
}

#[unsafe(no_mangle)]
pub extern "system" fn IsWindowVisible(hwnd: HWND) -> BOOL {
    BOOL::from(find(hwnd as usize).is_some_and(|w| w.visible()))
}

#[unsafe(no_mangle)]
pub extern "system" fn GetParent(hwnd: HWND) -> HWND {
    find(hwnd as usize).map_or(0, |w| w.lock().parent) as HWND
}

#[unsafe(no_mangle)]
pub extern "system" fn GetAncestor(hwnd: HWND, flags: wm::GET_ANCESTOR_FLAGS) -> HWND {
    let Some(w) = find(hwnd as usize) else { return std::ptr::null_mut() };
    match flags {
        wm::GA_PARENT => w.lock().parent as HWND,
        _ => {
            let mut at = w.hwnd;
            for _ in 0..64 {
                match find(at).map(|w| w.lock().parent) {
                    Some(0) | None => break,
                    Some(parent) => at = parent,
                }
            }
            at as HWND
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn EnumWindows(callback: WNDENUMPROC, lparam: LPARAM) -> BOOL {
    let Some(callback) = callback else { return 0 };
    let foreground = FOREGROUND.load(Ordering::Relaxed);
    let mut windows = top_levels();
    windows.sort_by_key(|w| w.hwnd != foreground);
    for w in windows {
        // SAFETY: the caller's enumeration callback (Sunset's own: SysV).
        if unsafe { callback(w.hwnd as HWND, lparam) } == 0 {
            break;
        }
    }
    1
}

#[unsafe(no_mangle)]
pub extern "system" fn GetClassNameW(hwnd: HWND, out: PWSTR, max: i32) -> i32 {
    find(hwnd as usize).map_or(0, |w| copy_text(&w.class.name, out, max))
}

#[unsafe(no_mangle)]
pub extern "system" fn GetWindowTextW(hwnd: HWND, out: PWSTR, max: i32) -> i32 {
    let Some(w) = find(hwnd as usize) else { return 0 };
    if w.tid != queue::current_tid() {
        // Another thread's window: its text, without a message (as Win32 does).
        return copy_text(&w.lock().text, out, max);
    }
    send(w.hwnd, wm::WM_GETTEXT, max.max(0) as usize, out as isize) as i32
}

#[unsafe(no_mangle)]
pub extern "system" fn InternalGetWindowText(hwnd: HWND, out: PWSTR, max: i32) -> i32 {
    find(hwnd as usize).map_or(0, |w| copy_text(&w.lock().text, out, max))
}

#[unsafe(no_mangle)]
pub extern "system" fn GetWindowTextLengthW(hwnd: HWND) -> i32 {
    find(hwnd as usize).map_or(0, |w| w.lock().text.len() as i32)
}

#[unsafe(no_mangle)]
pub extern "system" fn SetWindowTextW(hwnd: HWND, text: PCWSTR) -> BOOL {
    let Some(w) = find(hwnd as usize) else { return 0 };
    let text = wide(text);
    set_title(&w, &text);
    w.lock().text = text;
    1
}

unsafe extern "C" {
    fn getpid() -> i32;
}

#[unsafe(no_mangle)]
pub extern "system" fn GetWindowThreadProcessId(hwnd: HWND, process: *mut u32) -> u32 {
    let Some(w) = find(hwnd as usize) else { return 0 };
    if !process.is_null() {
        // SAFETY: the caller's out-parameter; getpid has no preconditions.
        unsafe { *process = getpid() as u32 };
    }
    w.tid
}

/// The window under a screen point: ours when the point is inside its place, else none (other
/// programs' windows are not known here). Larp main's pad-cursor hiding asks it (mouse/pad_cursor.rs).
#[unsafe(no_mangle)]
pub extern "system" fn WindowFromPoint(point: POINT) -> HWND {
    let h = FOREGROUND.load(Ordering::Relaxed);
    let Some(w) = find(h) else { return std::ptr::null_mut() };
    let r = w.lock().rect;
    if point.x >= r.left && point.x < r.right && point.y >= r.top && point.y < r.bottom { h as HWND } else { std::ptr::null_mut() }
}

/// No child windows here: our windows are top-level.
#[unsafe(no_mangle)]
pub extern "system" fn IsChild(_parent: HWND, _child: HWND) -> BOOL {
    0
}

/// Whether `point` is inside `rect` (right and bottom edges excluded, as Win32).
#[unsafe(no_mangle)]
pub extern "system" fn PtInRect(rect: *const RECT, point: POINT) -> BOOL {
    // SAFETY: the caller's rectangle.
    match unsafe { rect.as_ref() } {
        Some(r) => BOOL::from(point.x >= r.left && point.x < r.right && point.y >= r.top && point.y < r.bottom),
        None => 0,
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn GetForegroundWindow() -> HWND {
    FOREGROUND.load(Ordering::Relaxed) as HWND
}

#[unsafe(no_mangle)]
pub extern "system" fn SetForegroundWindow(hwnd: HWND) -> BOOL {
    let Some(sdl_window) = sdl_window(hwnd as usize) else { return 0 };
    if let Some(sdl) = sdl::get() {
        sdl.post(move |api| {
            // SAFETY: SDL's thread; our live window.
            unsafe { (api.SDL_RaiseWindow)(sdl_window as sdl::Window) };
        });
    }
    1
}

#[unsafe(no_mangle)]
pub extern "system" fn SetFocus(hwnd: HWND) -> HWND {
    let old = FOCUS.swap(hwnd as usize, Ordering::Relaxed);
    if old != hwnd as usize {
        if old != 0 {
            tell(old, wm::WM_KILLFOCUS, hwnd as usize, 0);
        }
        if !hwnd.is_null() {
            tell(hwnd as usize, wm::WM_SETFOCUS, old, 0);
        }
    }
    old as HWND
}

#[unsafe(no_mangle)]
pub extern "system" fn InvalidateRect(hwnd: HWND, _rect: *const RECT, _erase: BOOL) -> BOOL {
    if hwnd.is_null() {
        for w in top_levels() {
            queue::of(w.tid).invalidate(w.hwnd);
        }
        return 1;
    }
    let Some(w) = find(hwnd as usize) else { return 0 };
    queue::of(w.tid).invalidate(w.hwnd);
    1
}

#[unsafe(no_mangle)]
pub extern "system" fn BeginPaint(hwnd: HWND, paint: *mut PAINTSTRUCT) -> HDC {
    let Some(w) = find(hwnd as usize) else { return std::ptr::null_mut() };
    queue::of(w.tid).validate(w.hwnd);
    let r = w.lock().rect;
    let dc = crate::gdi::window_dc(w.hwnd);
    // SAFETY: the caller's paint structure.
    if let Some(p) = unsafe { paint.as_mut() } {
        *p = PAINTSTRUCT {
            hdc: dc,
            fErase: 0,
            rcPaint: RECT { left: 0, top: 0, right: r.right - r.left, bottom: r.bottom - r.top },
            fRestore: 0,
            fIncUpdate: 0,
            rgbReserved: [0; 32],
        };
    }
    dc
}

#[unsafe(no_mangle)]
pub extern "system" fn EndPaint(_hwnd: HWND, paint: *const PAINTSTRUCT) -> BOOL {
    // SAFETY: the structure BeginPaint filled.
    if let Some(p) = unsafe { paint.as_ref() } {
        crate::gdi::release_dc(p.hdc);
    }
    1
}

/// Used by `DwmSetWindowAttribute` callers (dark title bar, rounded corners):
/// the compositor decides those here.
#[unsafe(no_mangle)]
pub extern "system" fn DwmSetWindowAttribute(hwnd: HWND, _attribute: u32, _value: *const c_void, _size: u32) -> windows_sys::core::HRESULT {
    if find(hwnd as usize).is_some() { 0 } else { 0x8007_0578_u32 as i32 } // ERROR_INVALID_WINDOW_HANDLE
}

/// Every window made on this thread (for tests and the dialog code).
pub fn windows_of_thread(tid: u32) -> Vec<usize> {
    let table = TABLE.read().unwrap_or_else(|e| e.into_inner());
    table.as_ref().map_or(Vec::new(), |t| t.order.iter().filter(|h| t.windows.get(h).is_some_and(|w| w.tid == tid)).copied().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    static SEEN: Mutex<Vec<u32>> = Mutex::new(Vec::new());
    static CLOSED: AtomicU32 = AtomicU32::new(0);

    extern "system" fn probe(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        SEEN.lock().unwrap().push(message);
        if message == wm::WM_DESTROY {
            CLOSED.fetch_add(1, Ordering::Relaxed);
        }
        DefWindowProcW(hwnd, message, wparam, lparam)
    }

    fn class(name: &str) -> Vec<u16> {
        name.encode_utf16().chain([0]).collect()
    }

    /// A message-only window (no SDL needed): creation messages, posted
    /// and dispatched messages, properties, long values, and destruction.
    #[test]
    fn a_message_only_window_gets_its_messages_on_its_thread() {
        let name = class("SunsetLinuxProbe");
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(probe),
            cbWndExtra: 16,
            lpszClassName: name.as_ptr(),
            // SAFETY: an all-zero WNDCLASSEXW is valid for the other fields.
            ..unsafe { std::mem::zeroed() }
        };
        assert_ne!(RegisterClassExW(&wc), 0);
        assert_eq!(RegisterClassExW(&wc), 0, "a class name is registered once");
        let title = class("probe");
        let hwnd = CreateWindowExW(0, name.as_ptr(), title.as_ptr(), 0, 0, 0, 100, 50, HWND_MESSAGE as HWND, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null());
        assert!(!hwnd.is_null());
        assert_eq!(&SEEN.lock().unwrap()[..2], &[wm::WM_NCCREATE, wm::WM_CREATE]);
        let mut text = [0u16; 16];
        assert_eq!(GetWindowTextW(hwnd, text.as_mut_ptr(), 16), 5);
        assert_eq!(String::from_utf16_lossy(&text[..5]), "probe");
        assert_eq!(SetWindowLongPtrW(hwnd, 8, 0x1234), 0);
        assert_eq!(GetWindowLongPtrW(hwnd, 8), 0x1234);
        assert_eq!(GetWindowLongPtrW(hwnd, 9), 0, "past the extra bytes");
        let prop = class("Sunset.Prop");
        assert_eq!(SetPropW(hwnd, prop.as_ptr(), 0x55 as HANDLE), 1);
        assert_eq!(GetPropW(hwnd, class("sunset.prop").as_ptr()) as usize, 0x55, "names without case");
        assert_eq!(PostMessageW(hwnd, wm::WM_USER + 1, 7, 8), 1);
        let mut msg = MSG { hwnd: std::ptr::null_mut(), message: 0, wParam: 0, lParam: 0, time: 0, pt: POINT { x: 0, y: 0 } };
        assert_eq!(GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0), 1);
        assert_eq!((msg.message, msg.wParam, msg.lParam), (wm::WM_USER + 1, 7, 8));
        DispatchMessageW(&msg);
        assert_eq!(*SEEN.lock().unwrap().last().unwrap(), wm::WM_USER + 1);
        assert_eq!(SendMessageW(hwnd, wm::WM_GETTEXTLENGTH, 0, 0), 5);
        assert_eq!(DestroyWindow(hwnd), 1);
        assert_eq!(CLOSED.load(Ordering::Relaxed), 1);
        assert!(find(hwnd as usize).is_none());
        PostQuitMessage(3);
        assert_eq!(GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0), 0);
        assert_eq!(msg.wParam, 3);
    }

    #[test]
    fn the_title_s_procedures_are_called_as_win64() {
        extern "win64" fn guest(_: HWND, message: u32, wparam: WPARAM, _: LPARAM) -> LRESULT {
            (message as usize + wparam) as LRESULT
        }
        let addr = guest as *const () as usize;
        guest_proc(addr);
        assert_eq!(Proc::of(addr).abi, Abi::Win64);
        assert_eq!(Proc::of(addr).call(0, 40, 2, 0), 42);
        assert_eq!(abi_of(DefWindowProcW as *const () as usize), Abi::System);
    }

    /// What `sunset_hle`'s lifecycle module does with the title's window: the
    /// title's class (win64 procedure, registered through the ntuser exports),
    /// Sunset's SysV procedure put in front of it, and the title's called back
    /// through `CallWindowProcW` with the pointer read from `GWLP_WNDPROC`.
    /// Messages dispatched with `DispatchMessageW` (posted) and sent with
    /// `SendMessageW` reach both, each called with its own convention: every
    /// argument arrives where it was put (a SysV call would scramble them).
    #[test]
    fn the_title_s_procedure_behind_sunset_s_hook_is_called_as_win64() {
        static SEEN: Mutex<Vec<(&str, u32, usize, isize)>> = Mutex::new(Vec::new());
        static TITLE: AtomicUsize = AtomicUsize::new(0);
        extern "win64" fn title(_: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
            SEEN.lock().unwrap().push(("title", message, wparam, lparam));
            (message as isize) + (wparam as isize) * 10 + lparam * 100
        }
        extern "system" fn hook(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
            SEEN.lock().unwrap().push(("hook", message, wparam, lparam));
            // SAFETY: the title's procedure as Sunset keeps it: a pointer typed SysV.
            let previous: WNDPROC = unsafe { std::mem::transmute::<usize, WNDPROC>(TITLE.load(Ordering::Relaxed)) };
            CallWindowProcW(previous, hwnd, message, wparam, lparam)
        }
        let name = class("SunsetLinuxTitleHooked");
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            // SAFETY: the title's win64 procedure, held in the class's field.
            lpfnWndProc: unsafe { std::mem::transmute::<extern "win64" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT, WNDPROC>(title) },
            lpszClassName: name.as_ptr(),
            // SAFETY: an all-zero WNDCLASSEXW is valid for the other fields.
            ..unsafe { std::mem::zeroed() }
        };
        // The title registers it (ntuser exports: win64).
        assert_ne!(register_class(&wc, Abi::Win64), 0);
        let hwnd = CreateWindowExW(0, name.as_ptr(), std::ptr::null(), 0, 0, 0, 8, 8, HWND_MESSAGE as HWND, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null());
        assert!(!hwnd.is_null());
        // The title's procedure called directly through CallWindowProcW.
        let direct = CallWindowProcW(wc.lpfnWndProc, hwnd, wm::WM_USER + 1, 2, 3);
        assert_eq!(direct, (wm::WM_USER + 1) as isize + 20 + 300);
        // Sunset's hook in front of it (lifecycle's `hook`).
        TITLE.store(GetWindowLongPtrW(hwnd, wm::GWLP_WNDPROC) as usize, Ordering::Relaxed);
        assert_eq!(TITLE.load(Ordering::Relaxed), title as *const () as usize);
        SetWindowLongPtrW(hwnd, wm::GWLP_WNDPROC, hook as *const () as isize);
        SEEN.lock().unwrap().clear();
        assert_eq!(PostMessageW(hwnd, wm::WM_USER + 2, 4, 5), 1);
        let mut msg = MSG { hwnd: std::ptr::null_mut(), message: 0, wParam: 0, lParam: 0, time: 0, pt: POINT { x: 0, y: 0 } };
        assert_eq!(GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0), 1);
        assert_eq!(DispatchMessageW(&msg), (wm::WM_USER + 2) as isize + 40 + 500);
        assert_eq!(SendMessageW(hwnd, wm::WM_USER + 3, 6, 7), (wm::WM_USER + 3) as isize + 60 + 700);
        assert_eq!(
            *SEEN.lock().unwrap(),
            [("hook", wm::WM_USER + 2, 4, 5), ("title", wm::WM_USER + 2, 4, 5), ("hook", wm::WM_USER + 3, 6, 7), ("title", wm::WM_USER + 3, 6, 7)]
        );
        assert_eq!(DestroyWindow(hwnd), 1);
    }
}
