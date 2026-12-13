//! Threads: `CreateThread` and the rest of thread control, thread objects,
//! and the start and end of every thread title code may run on.
//!
//! On Windows the loader tells each attached image of every thread start and
//! end, whoever made the thread (`DLL_THREAD_ATTACH`/`DETACH`, through
//! `sunset-loader`'s own TLS callback). Here the threads that can run title
//! code start in two places, and both send those notices to the hook
//! `sunset-loader` sets ([`set_thread_notice`]):
//! - `CreateThread` (Sunset's and the title's), on a pthread of ours;
//! - `pthread_create`, which this crate defines: Rust's std (Sunset's
//!   workers, `title-main`) and every crate linked into the binary call it
//!   through the static link, and it calls glibc's (`dlsym(RTLD_NEXT)`)
//!   with a start routine that gives the thread its TEB and sends the
//!   notices first. Libraries loaded at run time keep glibc's (the binary
//!   exports nothing), so a driver's threads are not ours, as on Windows a
//!   thread pool's are not the title's.
//!
//! A thread's id is its kernel id (`gettid`), the same in the TEB, in
//! `GetCurrentThreadId` and in the toolhelp snapshot.
//!
//! `CreateThread` from Sunset takes a SysV start routine (windows-sys's
//! type); one inside a title image is the title's own and is called as
//! win64 (the `hle-probe` test starts a thread on a title export that way).
//!
//! `ExitThread` jumps back to the start of a thread we made (callee-saved
//! registers and stack saved there), so the title's frames are dropped as
//! Windows drops them; `TerminateThread` parks the thread for good with a
//! signal (Linux cannot end one thread of a process from outside), and
//! marks it ended: Sunset uses it only on its way out (`threads.rs`,
//! `end_other_threads`).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use sunset_linux_core::HandleKind;
use sunset_linux_core::error::{INVALID_HANDLE, INVALID_PARAMETER};

use crate::sync::{KObject, Kind};
use crate::sys::{self, Deadline};
use crate::teb::{self, set_last_error};
use crate::{CORE, Export, NT, win64};

pub const DLL_THREAD_ATTACH: u32 = 2;
pub const DLL_THREAD_DETACH: u32 = 3;
const STILL_ACTIVE: u32 = 259;
const CREATE_SUSPENDED: u32 = 0x4;
const STACK_SIZE_PARAM_IS_A_RESERVATION: u32 = 0x1_0000;
const THREAD_PRIORITY_ERROR_RETURN: i32 = 0x7FFF_FFFF;
const ERROR_NO_MORE_FILES: u32 = 18;

/// A thread, as handles name it.
pub struct ThreadObj {
    tid: AtomicU32,
    pthread: AtomicUsize,
    teb: AtomicUsize,
    /// The Win32 start address (`ThreadQuerySetWin32StartAddress`).
    start: usize,
    object: Arc<KObject>,
    exit_code: AtomicU32,
    name: Mutex<Option<String>>,
    priority: AtomicI32,
    /// `FILETIME`s.
    created: u64,
    exited: AtomicU64,
    /// `SuspendThread` count; a thread made suspended waits at its start
    /// until it reaches 0.
    suspended: AtomicU32,
    /// 1 while it waits in the suspend handler, its registers in `context`.
    parked: AtomicU32,
    context: std::cell::UnsafeCell<crate::seh::Context>,
}

// SAFETY: `context` is written by the thread itself while it parks and read
// only while `parked` says it is parked (see `on_control`, `GetThreadContext`).
unsafe impl Sync for ThreadObj {}

impl ThreadObj {
    fn new(start: usize) -> ThreadObj {
        ThreadObj {
            tid: AtomicU32::new(0),
            pthread: AtomicUsize::new(0),
            teb: AtomicUsize::new(0),
            start,
            object: KObject::new(Kind::Thread, false, 0),
            exit_code: AtomicU32::new(STILL_ACTIVE),
            name: Mutex::new(None),
            priority: AtomicI32::new(0),
            created: crate::time::filetime_now(),
            exited: AtomicU64::new(0),
            suspended: AtomicU32::new(0),
            parked: AtomicU32::new(0),
            context: std::cell::UnsafeCell::new(crate::seh::Context::zeroed()),
        }
    }

    /// Its waitable part, signalled when it ends.
    pub fn object(&self) -> Arc<KObject> {
        self.object.clone()
    }

    pub fn tid(&self) -> u32 {
        self.tid.load(Ordering::Acquire)
    }

    pub fn start_address(&self) -> usize {
        self.start
    }
}

/// Live threads by id, and pthreads to ids.
static THREADS: LazyLock<Mutex<HashMap<u32, Arc<ThreadObj>>>> = LazyLock::new(Default::default);
static BY_PTHREAD: LazyLock<Mutex<HashMap<usize, u32>>> = LazyLock::new(Default::default);

thread_local! {
    static CURRENT: RefCell<Option<Arc<ThreadObj>>> = const { RefCell::new(None) };
    /// The same, raw, for the signal handler.
    static CURRENT_RAW: Cell<usize> = const { Cell::new(0) };
}

fn registry() -> std::sync::MutexGuard<'static, HashMap<u32, Arc<ThreadObj>>> {
    THREADS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Registers the calling thread as `obj`.
fn register_current(obj: &Arc<ThreadObj>) {
    let tid = sys::gettid();
    // SAFETY: no preconditions.
    let pthread = unsafe { libc::pthread_self() } as usize;
    obj.pthread.store(pthread, Ordering::Release);
    obj.teb.store(teb::current_if_any().unwrap_or(0), Ordering::Release);
    registry().insert(tid, obj.clone());
    BY_PTHREAD.lock().unwrap_or_else(|e| e.into_inner()).insert(pthread, tid);
    CURRENT.with(|c| *c.borrow_mut() = Some(obj.clone()));
    CURRENT_RAW.with(|c| c.set(Arc::as_ptr(obj) as usize));
    obj.tid.store(tid, Ordering::Release);
    sys::futex_wake(&obj.tid, i32::MAX);
}

/// The calling thread's object (made for a thread we did not start).
pub fn current_obj() -> Arc<ThreadObj> {
    if let Some(obj) = CURRENT.with(|c| c.borrow().clone()) {
        return obj;
    }
    let obj = Arc::new(ThreadObj::new(crate::module::system_start_address()));
    register_current(&obj);
    obj
}

/// The thread a pthread handle (`sunset_linux_core::PTHREAD_TAG`) names.
pub fn by_pthread(pthread: usize) -> Option<Arc<ThreadObj>> {
    let tid = *BY_PTHREAD.lock().unwrap_or_else(|e| e.into_inner()).get(&pthread)?;
    registry().get(&tid).cloned()
}

fn by_tid(tid: u32) -> Option<Arc<ThreadObj>> {
    registry().get(&tid).cloned()
}

/// The thread behind a handle.
pub fn thread_of(h: usize) -> Option<Arc<ThreadObj>> {
    match sunset_linux_core::classify(h) {
        HandleKind::CurrentThread => Some(current_obj()),
        HandleKind::Table(_) => sunset_linux_core::get_as::<ThreadObj>(h),
        HandleKind::Pthread(p) => by_pthread(p),
        _ => None,
    }
}

fn thread_or_error(h: usize) -> Option<Arc<ThreadObj>> {
    let t = thread_of(h);
    if t.is_none() {
        set_last_error(INVALID_HANDLE);
    }
    t
}

// ---- Thread notices ------------------------------------------------------------

/// `sunset-loader`'s notice function: a TLS callback's shape (`hinstance`,
/// reason, reserved), SysV (it is Sunset's).
pub type Notice = unsafe extern "system" fn(*mut c_void, u32, *mut c_void);

static NOTICE: AtomicUsize = AtomicUsize::new(0);

/// Sets the function told of each thread start and end (`DLL_THREAD_ATTACH`
/// before the thread's own code, `DLL_THREAD_DETACH` after it), on the thread.
pub fn set_thread_notice(notice: Notice) {
    NOTICE.store(notice as usize, Ordering::Release);
}

fn notify(reason: u32) {
    let f = NOTICE.load(Ordering::Acquire);
    if f != 0 {
        // SAFETY: the function `set_thread_notice` was given.
        unsafe { std::mem::transmute::<usize, Notice>(f)(std::ptr::null_mut(), reason, std::ptr::null_mut()) };
    }
}

/// A thread of ours ends with `code`: fiber-local callbacks, the images'
/// detach notices, its mutexes abandoned, its object signalled, its TEB back.
fn thread_ends(obj: &ThreadObj, code: u32) {
    teb::fls_thread_ends();
    notify(DLL_THREAD_DETACH);
    obj.exit_code.store(code, Ordering::Release);
    obj.exited.store(crate::time::filetime_now(), Ordering::Release);
    let tid = obj.tid();
    crate::sync::abandon_mutexes(tid);
    registry().remove(&tid);
    BY_PTHREAD.lock().unwrap_or_else(|e| e.into_inner()).remove(&obj.pthread.load(Ordering::Acquire));
    obj.object.set();
    CURRENT_RAW.with(|c| c.set(0));
    teb::release();
}

// ---- pthread_create, interposed --------------------------------------------------

type StartRoutine = extern "C" fn(*mut c_void) -> *mut c_void;
type PthreadCreate =
    unsafe extern "C" fn(*mut libc::pthread_t, *const libc::pthread_attr_t, StartRoutine, *mut c_void) -> i32;

/// glibc's `pthread_create`.
fn real_pthread_create() -> PthreadCreate {
    static REAL: AtomicUsize = AtomicUsize::new(0);
    let mut f = REAL.load(Ordering::Acquire);
    if f == 0 {
        // SAFETY: looks up the next definition after ours, glibc's.
        f = unsafe { libc::dlsym(libc::RTLD_NEXT, c"pthread_create".as_ptr()) } as usize;
        if f == 0 {
            // SAFETY: a static string.
            unsafe { libc::abort() };
        }
        REAL.store(f, Ordering::Release);
    }
    // SAFETY: glibc's pthread_create.
    unsafe { std::mem::transmute::<usize, PthreadCreate>(f) }
}

struct Interposed {
    start: StartRoutine,
    arg: *mut c_void,
}

/// Every thread Rust's std (or any crate of the binary) starts begins here:
/// its TEB, its object, the images' notices; then std's own start.
///
/// # Safety
/// As glibc's `pthread_create`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pthread_create(
    thread: *mut libc::pthread_t,
    attr: *const libc::pthread_attr_t,
    start: StartRoutine,
    arg: *mut c_void,
) -> i32 {
    // SAFETY: reading our own static keeps the start routine's object linked.
    unsafe { std::ptr::read_volatile(&raw const KEEP) };
    crate::init();
    let boxed = Box::into_raw(Box::new(Interposed { start, arg }));
    // SAFETY: forwarded to glibc with our start routine and its argument.
    let r = unsafe { real_pthread_create()(thread, attr, interposed_start, boxed.cast()) };
    if r != 0 {
        // SAFETY: never handed to a thread.
        drop(unsafe { Box::from_raw(boxed) });
    }
    r
}

#[used]
static KEEP: u8 = 0;

extern "C" fn interposed_start(p: *mut c_void) -> *mut c_void {
    // SAFETY: the box `pthread_create` made for this thread.
    let Interposed { start, arg } = *unsafe { Box::from_raw(p.cast::<Interposed>()) };
    let (low, high) = sys::stack_bounds();
    teb::install(low, high);
    let obj = Arc::new(ThreadObj::new(start as usize));
    register_current(&obj);
    notify(DLL_THREAD_ATTACH);
    let result = start(arg);
    thread_ends(&obj, 0);
    result
}

// ---- CreateThread ---------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Abi {
    SysV,
    Win64,
}

struct Start {
    routine: usize,
    param: usize,
    abi: Abi,
    obj: Arc<ThreadObj>,
}

core::arch::global_asm!(
    // sunset_linux_exit_enter(buf: rdi, f: rsi, arg: rdx) -> rax: saves the
    // callee-saved registers, the stack and the return address in `buf`, then
    // tail-calls f(arg), which returns to our caller.
    ".p2align 4",
    ".globl sunset_linux_exit_enter",
    "sunset_linux_exit_enter:",
    "mov [rdi], rbx",
    "mov [rdi + 8], rbp",
    "mov [rdi + 16], r12",
    "mov [rdi + 24], r13",
    "mov [rdi + 32], r14",
    "mov [rdi + 40], r15",
    "lea rax, [rsp + 8]",
    "mov [rdi + 48], rax",
    "mov rax, [rsp]",
    "mov [rdi + 56], rax",
    "mov rdi, rdx",
    "jmp rsi",
    // sunset_linux_exit_leave(buf: rdi, value: rsi) -> !: returns `value` from the
    // sunset_linux_exit_enter that filled `buf`.
    ".p2align 4",
    ".globl sunset_linux_exit_leave",
    "sunset_linux_exit_leave:",
    "mov rbx, [rdi]",
    "mov rbp, [rdi + 8]",
    "mov r12, [rdi + 16]",
    "mov r13, [rdi + 24]",
    "mov r14, [rdi + 32]",
    "mov r15, [rdi + 40]",
    "mov rsp, [rdi + 48]",
    "mov rax, rsi",
    "jmp qword ptr [rdi + 56]",
);

unsafe extern "C" {
    fn sunset_linux_exit_enter(buf: *mut [u64; 8], f: extern "C" fn(usize) -> u64, arg: usize) -> u64;
    fn sunset_linux_exit_leave(buf: *const [u64; 8], value: u64) -> !;
}

/// Runs the start routine; nothing here needs dropping (`ExitThread` jumps
/// over this frame).
extern "C" fn run_start(p: usize) -> u64 {
    // SAFETY: the `Start` of this thread, alive until it ends.
    let s = unsafe { &*(p as *const Start) };
    // SAFETY: the routine and its parameter, as the creator passed them.
    let code = unsafe {
        match s.abi {
            Abi::SysV => std::mem::transmute::<usize, unsafe extern "C" fn(usize) -> u32>(s.routine)(s.param),
            Abi::Win64 => std::mem::transmute::<usize, unsafe extern "win64" fn(usize) -> u32>(s.routine)(s.param),
        }
    };
    u64::from(code)
}

/// The signal stack of a thread we start: its fault frames need room even
/// when the thread's own stack is full.
const SIGNAL_STACK: usize = 64 * 1024;

extern "C" fn trampoline(p: *mut c_void) -> *mut c_void {
    // SAFETY: the box `create_thread` made for this thread.
    let start = unsafe { Box::from_raw(p.cast::<Start>()) };
    let (low, high) = sys::stack_bounds();
    let teb = teb::install(low, high);
    let alt = sys::map(SIGNAL_STACK);
    if !alt.is_null() {
        let ss = libc::stack_t { ss_sp: alt.cast(), ss_flags: 0, ss_size: SIGNAL_STACK };
        // SAFETY: a fresh mapping for this thread's handlers.
        unsafe { libc::sigaltstack(&ss, std::ptr::null_mut()) };
    }
    register_current(&start.obj);
    while start.obj.suspended.load(Ordering::Acquire) > 0 {
        sys::futex_wait(&start.obj.suspended, start.obj.suspended.load(Ordering::Acquire), Deadline::NEVER);
    }
    notify(DLL_THREAD_ATTACH);
    let buf = (teb + teb::EXIT_POINT) as *mut [u64; 8];
    // SAFETY: inside this thread's TEB.
    unsafe { *((teb + teb::HAS_EXIT_POINT) as *mut usize) = 1 };
    // SAFETY: `buf` is this thread's; `run_start` gets the `Start` it reads.
    let code = unsafe { sunset_linux_exit_enter(buf, run_start, &*start as *const Start as usize) } as u32;
    thread_ends(&start.obj, code);
    if !alt.is_null() {
        let ss = libc::stack_t { ss_sp: std::ptr::null_mut(), ss_flags: libc::SS_DISABLE, ss_size: 0 };
        // SAFETY: back to no signal stack before unmapping ours.
        unsafe {
            libc::sigaltstack(&ss, std::ptr::null_mut());
            sys::unmap(alt, SIGNAL_STACK);
        }
    }
    std::ptr::null_mut()
}

/// The default stack reservation (Windows takes the executable's, usually
/// 1 MiB), and room for what glibc keeps at the top of a thread's stack.
const DEFAULT_STACK: usize = 1 << 20;
const STACK_SLACK: usize = 256 * 1024;

fn create_thread(stack: usize, routine: usize, param: usize, flags: u32, abi: Abi, id: *mut u32) -> usize {
    if routine == 0 {
        set_last_error(INVALID_PARAMETER);
        return 0;
    }
    crate::init();
    let obj = Arc::new(ThreadObj::new(routine));
    if flags & CREATE_SUSPENDED != 0 {
        obj.suspended.store(1, Ordering::Release);
    }
    let reserve = if flags & STACK_SIZE_PARAM_IS_A_RESERVATION != 0 { stack } else { stack.max(DEFAULT_STACK) };
    let size = (reserve.max(64 * 1024) + STACK_SLACK).next_multiple_of(sys::PAGE);
    let start = Box::into_raw(Box::new(Start { routine, param, abi, obj: obj.clone() }));
    // SAFETY: attributes made, used and destroyed here; glibc's create.
    let r = unsafe {
        let mut attr: libc::pthread_attr_t = std::mem::zeroed();
        libc::pthread_attr_init(&mut attr);
        libc::pthread_attr_setstacksize(&mut attr, size);
        let mut pt: libc::pthread_t = 0;
        let r = real_pthread_create()(&mut pt, &attr, trampoline, start.cast());
        libc::pthread_attr_destroy(&mut attr);
        if r == 0 {
            libc::pthread_detach(pt);
        }
        r
    };
    if r != 0 {
        // SAFETY: never handed to a thread.
        drop(unsafe { Box::from_raw(start) });
        set_last_error(sunset_linux_core::error::NOT_ENOUGH_MEMORY);
        return 0;
    }
    // Windows returns the id at once: wait for the thread to have one.
    while obj.tid() == 0 {
        sys::futex_wait(&obj.tid, 0, Deadline::NEVER);
    }
    if !id.is_null() {
        // SAFETY: the caller's out pointer.
        unsafe { id.write(obj.tid()) };
    }
    sunset_linux_core::insert(obj, "thread")
}

/// Sunset's `CreateThread`: a SysV start routine, or the title's (win64)
/// when it lies in a title image.
///
/// # Safety
/// As Windows' `CreateThread`.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn CreateThread(
    _attributes: *const c_void,
    stack: usize,
    routine: usize,
    param: *const c_void,
    flags: u32,
    id: *mut u32,
) -> *mut c_void {
    let abi = if crate::module::in_title_image(routine) { Abi::Win64 } else { Abi::SysV };
    create_thread(stack, routine, param as usize, flags, abi, id) as *mut c_void
}

/// The title's `CreateThread`: its start routine is win64.
extern "system" fn create_thread_guest(
    _attributes: *const c_void,
    stack: usize,
    routine: usize,
    param: usize,
    flags: u32,
    id: *mut u32,
) -> usize {
    create_thread(stack, routine, param, flags, Abi::Win64, id)
}

extern "system" fn create_remote_thread_ex(
    process: usize,
    attributes: *const c_void,
    stack: usize,
    routine: usize,
    param: usize,
    flags: u32,
    _list: usize,
    id: *mut u32,
) -> usize {
    if process != sunset_linux_core::CURRENT_PROCESS {
        set_last_error(sunset_linux_core::error::ACCESS_DENIED);
        return 0;
    }
    create_thread_guest(attributes, stack, routine, param, flags, id)
}

/// Ends the calling thread with `code`: back to its start for a thread we
/// made; otherwise its notices, then `pthread_exit`.
pub extern "system" fn ExitThread(code: u32) -> ! {
    if let Some(teb) = teb::current_if_any()
        // SAFETY: this thread's TEB.
        && unsafe { *((teb + teb::HAS_EXIT_POINT) as *const usize) } != 0
    {
        // SAFETY: the exit point `trampoline` set on this thread, whose
        // frames above are title code and `run_start` (nothing to drop).
        unsafe { sunset_linux_exit_leave((teb + teb::EXIT_POINT) as *const [u64; 8], u64::from(code)) };
    }
    let obj = current_obj();
    thread_ends(&obj, code);
    // SAFETY: ends this thread (not one of ours: std's, or the main thread).
    unsafe { libc::pthread_exit(std::ptr::null_mut()) }
}

extern "system" fn exit_thread_guest(code: u32) {
    ExitThread(code)
}

#[unsafe(no_mangle)]
pub extern "system" fn GetCurrentThread() -> *mut c_void {
    sunset_linux_core::CURRENT_THREAD as *mut c_void
}

#[unsafe(no_mangle)]
pub extern "system" fn GetCurrentThreadId() -> u32 {
    sys::gettid()
}

#[unsafe(no_mangle)]
pub extern "system" fn GetThreadId(h: usize) -> u32 {
    thread_or_error(h).map_or(0, |t| t.tid())
}

extern "system" fn get_process_id_of_thread(h: usize) -> u32 {
    thread_or_error(h).map_or(0, |_| sys::getpid())
}

/// A thread of this process by id; one we did not start (a library's)
/// gets an object too, whose start is in ntdll as a system thread's is.
#[unsafe(no_mangle)]
pub extern "system" fn OpenThread(_access: u32, _inherit: i32, tid: u32) -> *mut c_void {
    if let Some(t) = by_tid(tid) {
        return sunset_linux_core::insert(t, "thread") as *mut c_void;
    }
    if std::path::Path::new(&format!("/proc/self/task/{tid}")).exists() {
        let obj = Arc::new(ThreadObj::new(crate::module::system_start_address()));
        obj.tid.store(tid, Ordering::Release);
        registry().insert(tid, obj.clone());
        return sunset_linux_core::insert(obj, "thread") as *mut c_void;
    }
    set_last_error(INVALID_PARAMETER);
    std::ptr::null_mut()
}

pub extern "system" fn GetExitCodeThread(h: usize, code: *mut u32) -> i32 {
    let Some(t) = thread_or_error(h) else { return 0 };
    if !code.is_null() {
        // SAFETY: the caller's out pointer.
        unsafe { code.write(t.exit_code.load(Ordering::Acquire)) };
    }
    1
}

/// The signal that parks a terminated thread (and holds a suspended one).
fn control_signal() -> i32 {
    libc::SIGRTMAX() - 4
}

extern "C" fn on_control(_: i32, _: *mut libc::siginfo_t, uc: *mut c_void) {
    let raw = CURRENT_RAW.with(Cell::get);
    if raw == 0 {
        return;
    }
    // SAFETY: the calling thread's object, alive while it is registered.
    let obj = unsafe { &*(raw as *const ThreadObj) };
    if obj.exit_code.load(Ordering::Acquire) != STILL_ACTIVE {
        // Terminated: never runs again.
        loop {
            // SAFETY: no preconditions.
            unsafe { libc::pause() };
        }
    }
    // Suspended: its registers for GetThreadContext, then wait to be resumed.
    // SAFETY: the kernel's context of this signal; the object's context is
    // this thread's to write until `parked` says otherwise.
    unsafe { crate::seh::signal::context_from(uc.cast(), &mut *obj.context.get()) };
    obj.parked.store(1, Ordering::Release);
    sys::futex_wake(&obj.parked, i32::MAX);
    loop {
        let n = obj.suspended.load(Ordering::Acquire);
        if n == 0 {
            break;
        }
        sys::futex_wait(&obj.suspended, n, Deadline::NEVER);
    }
    obj.parked.store(0, Ordering::Release);
}

/// Installs the thread-control signal; called once by [`crate::init`].
pub(crate) fn install() {
    teb::install_exit_key();
    // SAFETY: a handler for our own real-time signal.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = on_control as *const () as usize;
        action.sa_flags = libc::SA_SIGINFO | libc::SA_RESTART;
        libc::sigemptyset(&mut action.sa_mask);
        libc::sigaction(control_signal(), &action, std::ptr::null_mut());
    }
}

fn signal_thread(tid: u32) -> bool {
    // SAFETY: a thread of this process.
    unsafe { libc::syscall(libc::SYS_tgkill, sys::getpid(), tid, control_signal()) == 0 }
}

#[unsafe(no_mangle)]
pub extern "system" fn TerminateThread(h: *mut c_void, code: u32) -> i32 {
    let Some(t) = thread_or_error(h as usize) else { return 0 };
    let tid = t.tid();
    if tid == sys::gettid() {
        ExitThread(code);
    }
    if t.exit_code.load(Ordering::Acquire) != STILL_ACTIVE {
        return 1;
    }
    t.exit_code.store(code, Ordering::Release);
    t.exited.store(crate::time::filetime_now(), Ordering::Release);
    registry().remove(&tid);
    let parked = signal_thread(tid);
    crate::sync::abandon_mutexes(tid);
    t.object.set();
    i32::from(parked)
}

#[unsafe(no_mangle)]
pub extern "system" fn SuspendThread(h: usize) -> u32 {
    let Some(t) = thread_or_error(h) else { return u32::MAX };
    let previous = t.suspended.fetch_add(1, Ordering::AcqRel);
    if previous == 0 && t.tid() != 0 && t.tid() != sys::gettid() {
        signal_thread(t.tid());
    }
    previous
}

#[unsafe(no_mangle)]
pub extern "system" fn ResumeThread(h: usize) -> u32 {
    let Some(t) = thread_or_error(h) else { return u32::MAX };
    let previous = t
        .suspended
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| Some(n.saturating_sub(1)))
        .unwrap_or(0);
    if previous == 1 {
        sys::futex_wake(&t.suspended, i32::MAX);
    }
    previous
}

/// The thread's nice value for a Win32 priority level, around the process's
/// priority class (`sunset_linux_host::priority_class_nice`).
fn nice_of(priority: i32) -> i32 {
    let delta = match priority {
        15.. => -10, // THREAD_PRIORITY_TIME_CRITICAL
        2..=14 => -4,
        1 => -2,
        0 => 0,
        -1 => 2,
        -14..=-2 => 4,
        _ => 19, // THREAD_PRIORITY_IDLE
    };
    (sunset_linux_host::priority_class_nice() + delta).clamp(-20, 19)
}

/// The registers of a thread `SuspendThread` stopped (waits for it to stop,
/// one second at most), or of the calling thread.
#[unsafe(no_mangle)]
pub extern "system" fn GetThreadContext(h: *mut c_void, out: *mut crate::seh::Context) -> i32 {
    let Some(t) = thread_or_error(h as usize) else { return 0 };
    if out.is_null() {
        set_last_error(INVALID_PARAMETER);
        return 0;
    }
    if t.tid() == sys::gettid() {
        let c = crate::seh::dispatch::capture();
        // SAFETY: the caller's CONTEXT.
        unsafe { out.write(c) };
        return 1;
    }
    let deadline = Deadline::after_ms(1000);
    while t.parked.load(Ordering::Acquire) == 0 {
        if t.suspended.load(Ordering::Acquire) == 0 || !sys::futex_wait(&t.parked, 0, deadline) {
            set_last_error(sunset_linux_core::error::ACCESS_DENIED);
            return 0;
        }
    }
    // SAFETY: parked: the thread wrote its context and waits; the caller's
    // CONTEXT (its flags ask for at most what is there).
    unsafe { out.write(*t.context.get()) };
    1
}

/// `SetThreadContext`: not done here, it fails with ERROR_NOT_SUPPORTED (50) for a thread that
/// exists. Its one caller is Sunset's diagnostics build (`sunset_loader::tls_watch`, which sets the
/// calling thread's debug registers DR0 to DR2 to watch three words of the title's thread-local
/// block): a thread cannot write its own debug registers from user mode on Linux (the kernel's
/// hardware breakpoints, `perf_event_open`, would be the way). The watch reads the registers back
/// and reports such a thread as not watched, so the rest of a diagnostics build runs. The symbol
/// exists so that such a build links: without it, and without the `Tls*` symbols of `teb.rs`, no
/// diagnostics build of this tree could be made (2026-12-07).
#[unsafe(no_mangle)]
pub extern "system" fn SetThreadContext(h: *mut c_void, _context: *const crate::seh::Context) -> i32 {
    if thread_or_error(h as usize).is_some() {
        set_last_error(sunset_linux_core::error::NOT_SUPPORTED);
    }
    0
}

/// Kept, and applied as the thread's nice value: raising it above the
/// process's needs `CAP_SYS_NICE` (or `RLIMIT_NICE`) on Linux, so a raise
/// may be refused, quietly; lowering always works.
#[unsafe(no_mangle)]
pub extern "system" fn SetThreadPriority(h: *mut c_void, priority: i32) -> i32 {
    match thread_or_error(h as usize) {
        Some(t) => {
            t.priority.store(priority, Ordering::Relaxed);
            if t.tid() != 0 {
                // SAFETY: a thread of this process; a refusal changes nothing.
                unsafe { libc::setpriority(libc::PRIO_PROCESS, t.tid(), nice_of(priority)) };
            }
            1
        }
        None => 0,
    }
}

/// The title's own `SetThreadPriority` (its import, where no module of Sunset's stands in
/// front: post-merge). Kept as asked, for `GetThreadPriority`; applied as "below normal"
/// when it asks for "lowest" or "idle", as c8258f9's sunset-hle did in its own
/// `SetThreadPriority` (`title_priority`). Six of the title's threads run at "idle" (the
/// streaming pager's among them): here "idle" is nice 19, and with the layer's pipeline
/// workers busy on every processor such a thread hardly runs. Kept so that runs compare
/// with c8258f9's; it is not what stopped runs pm-01 to pm-03 (their check at
/// title+0x4dcbc9d followed a frame held by pipelines being made on the title's threads,
/// with this or without).
extern "system" fn set_thread_priority_guest(h: *mut c_void, priority: i32) -> i32 {
    const BELOW_NORMAL: i32 = -1;
    match thread_or_error(h as usize) {
        Some(t) => {
            t.priority.store(priority, Ordering::Relaxed);
            if t.tid() != 0 {
                // The title's threads are held at normal at most, time critical (its audio
                // thread) kept (Darner DARNER_TITLE_PRIORITY_MAX=0, a606a442: ten job threads
                // ask for "highest" and spin while they wait, taking processors from the
                // submitting thread; frame variability 7.0 -> 2.7 ms on a 6-core CPU).
                let held = if priority >= 15 { priority } else { priority.clamp(BELOW_NORMAL, 0) };
                // SAFETY: a thread of this process; a refusal changes nothing.
                unsafe { libc::setpriority(libc::PRIO_PROCESS, t.tid(), nice_of(held)) };
            }
            1
        }
        None => 0,
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn GetThreadPriority(h: *mut c_void) -> i32 {
    thread_or_error(h as usize).map_or(THREAD_PRIORITY_ERROR_RETURN, |t| t.priority.load(Ordering::Relaxed))
}

extern "system" fn set_thread_priority_boost(h: usize, _disable: i32) -> i32 {
    i32::from(thread_or_error(h).is_some())
}

extern "system" fn get_thread_priority_boost(h: usize, disabled: *mut i32) -> i32 {
    if thread_or_error(h).is_none() {
        return 0;
    }
    if !disabled.is_null() {
        // SAFETY: the caller's out pointer.
        unsafe { disabled.write(0) };
    }
    1
}

fn affinity(tid: u32) -> usize {
    // SAFETY: a zeroed set filled by the kernel.
    unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        if libc::sched_getaffinity(tid as i32, size_of::<libc::cpu_set_t>(), &mut set) != 0 {
            return 0;
        }
        (0..64).filter(|&i| libc::CPU_ISSET(i, &set)).fold(0, |m, i| m | 1 << i)
    }
}

fn set_affinity(tid: u32, mask: usize) -> bool {
    let usable = mask & all_cpus();
    if usable == 0 {
        return false;
    }
    // SAFETY: a set we fill.
    unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        for i in 0..64 {
            if usable & 1 << i != 0 {
                libc::CPU_SET(i, &mut set);
            }
        }
        libc::sched_setaffinity(tid as i32, size_of::<libc::cpu_set_t>(), &set) == 0
    }
}

fn all_cpus() -> usize {
    let n = sys::cpu_count().min(64);
    if n == 64 { usize::MAX } else { (1 << n) - 1 }
}

fn tid_of(h: usize) -> Option<u32> {
    thread_or_error(h).map(|t| t.tid()).filter(|&tid| tid != 0)
}

pub extern "system" fn SetThreadAffinityMask(h: usize, mask: usize) -> usize {
    let Some(tid) = tid_of(h) else { return 0 };
    let previous = affinity(tid);
    if !set_affinity(tid, mask) {
        set_last_error(INVALID_PARAMETER);
        return 0;
    }
    previous
}

/// `GROUP_AFFINITY`: one group here (64 processors at most).
#[repr(C)]
pub struct GroupAffinity {
    mask: usize,
    group: u16,
    reserved: [u16; 3],
}

#[unsafe(no_mangle)]
pub extern "system" fn SetThreadGroupAffinity(h: *mut c_void, wanted: *const GroupAffinity, previous: *mut GroupAffinity) -> i32 {
    let Some(tid) = tid_of(h as usize) else { return 0 };
    if wanted.is_null() {
        set_last_error(INVALID_PARAMETER);
        return 0;
    }
    let old = affinity(tid);
    // SAFETY: the caller's structure.
    let mask = unsafe { (*wanted).mask };
    if !set_affinity(tid, mask) {
        set_last_error(INVALID_PARAMETER);
        return 0;
    }
    if !previous.is_null() {
        // SAFETY: the caller's out structure.
        unsafe { previous.write(GroupAffinity { mask: old, group: 0, reserved: [0; 3] }) };
    }
    1
}

#[unsafe(no_mangle)]
pub extern "system" fn GetThreadGroupAffinity(h: *mut c_void, out: *mut GroupAffinity) -> i32 {
    let Some(tid) = tid_of(h as usize) else { return 0 };
    if out.is_null() {
        return 0;
    }
    // SAFETY: the caller's out structure.
    unsafe { out.write(GroupAffinity { mask: affinity(tid), group: 0, reserved: [0; 3] }) };
    1
}

/// CPU set ids are `sunset-linux-host`'s (`GetSystemCpuSetInformation`,
/// `sunset_linux_host::cpu_of_set`).
#[unsafe(no_mangle)]
pub extern "system" fn SetThreadSelectedCpuSets(h: *mut c_void, ids: *const u32, count: u32) -> i32 {
    let Some(tid) = tid_of(h as usize) else { return 0 };
    let mask = if count == 0 || ids.is_null() {
        all_cpus()
    } else {
        // SAFETY: the caller's array of `count` ids.
        let ids = unsafe { std::slice::from_raw_parts(ids, count as usize) };
        ids.iter().filter_map(|&id| sunset_linux_host::cpu_of_set(id)).filter(|&i| i < 64).fold(0, |m, i| m | 1 << i)
    };
    i32::from(set_affinity(tid, mask) || count == 0)
}

extern "system" fn set_thread_ideal_processor(h: usize, _ideal: u32) -> u32 {
    if thread_or_error(h).is_some() { 0 } else { u32::MAX }
}

/// `PROCESSOR_NUMBER`s: one group; the ideal processor is a hint Linux
/// has no place for.
extern "system" fn set_thread_ideal_processor_ex(h: usize, _ideal: *const [u8; 4], previous: *mut [u8; 4]) -> i32 {
    if thread_or_error(h).is_none() {
        return 0;
    }
    if !previous.is_null() {
        // SAFETY: the caller's out structure.
        unsafe { previous.write([0; 4]) };
    }
    1
}

extern "system" fn get_thread_ideal_processor_ex(h: usize, ideal: *mut [u8; 4]) -> i32 {
    set_thread_ideal_processor_ex(h, std::ptr::null(), ideal)
}

#[unsafe(no_mangle)]
pub extern "system" fn GetProcessAffinityMask(_process: *mut c_void, process_mask: *mut usize, system_mask: *mut usize) -> i32 {
    // SAFETY: the caller's out pointers.
    unsafe {
        if !process_mask.is_null() {
            process_mask.write(affinity(0));
        }
        if !system_mask.is_null() {
            system_mask.write(all_cpus());
        }
    }
    1
}

#[unsafe(no_mangle)]
pub extern "system" fn GetCurrentProcessorNumber() -> u32 {
    // SAFETY: no preconditions.
    unsafe { libc::sched_getcpu() }.max(0) as u32
}

/// `PROCESSOR_NUMBER`: group 0.
extern "system" fn get_current_processor_number_ex(out: *mut [u8; 4]) {
    if !out.is_null() {
        // SAFETY: the caller's structure.
        unsafe { out.write([0, 0, GetCurrentProcessorNumber() as u8, 0]) };
    }
}

/// The calling thread's CPU time, (kernel, user) in 100 ns units.
fn cpu_times_self() -> (u64, u64) {
    // SAFETY: a valid out structure.
    let usage = unsafe {
        let mut u: libc::rusage = std::mem::zeroed();
        libc::getrusage(libc::RUSAGE_THREAD, &mut u);
        u
    };
    let ticks = |t: libc::timeval| t.tv_sec as u64 * 10_000_000 + t.tv_usec as u64 * 10;
    (ticks(usage.ru_stime), ticks(usage.ru_utime))
}

/// Another thread's CPU time from `/proc` (clock ticks), in 100 ns units.
fn cpu_times(tid: u32) -> (u64, u64) {
    if tid == sys::gettid() {
        return cpu_times_self();
    }
    let Ok(stat) = std::fs::read_to_string(format!("/proc/self/task/{tid}/stat")) else { return (0, 0) };
    // Fields after the command (in parentheses): utime is the 12th, stime the 13th.
    let Some(rest) = stat.rsplit_once(')').map(|(_, r)| r) else { return (0, 0) };
    let fields: Vec<&str> = rest.split_whitespace().collect();
    // SAFETY: no preconditions.
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as u64;
    let field = |i: usize| fields.get(i).and_then(|f| f.parse::<u64>().ok()).unwrap_or(0) * 10_000_000 / hz;
    (field(12), field(11))
}

#[unsafe(no_mangle)]
pub extern "system" fn GetThreadTimes(
    h: *mut c_void,
    creation: *mut u64,
    exit: *mut u64,
    kernel: *mut u64,
    user: *mut u64,
) -> i32 {
    let Some(t) = thread_or_error(h as usize) else { return 0 };
    let (k, u) = cpu_times(t.tid());
    // SAFETY: the caller's FILETIMEs (two u32s each, written as one u64).
    unsafe {
        for (out, value) in [(creation, t.created), (exit, t.exited.load(Ordering::Acquire)), (kernel, k), (user, u)] {
            if !out.is_null() {
                (out as *mut [u32; 2]).write([value as u32, (value >> 32) as u32]);
            }
        }
    }
    1
}

/// The thread's CPU time as a cycle count at a nominal 1 GHz (Windows counts
/// the processor's cycles; callers compare differences).
#[unsafe(no_mangle)]
pub extern "system" fn QueryThreadCycleTime(h: *mut c_void, cycles: *mut u64) -> i32 {
    let Some(t) = thread_or_error(h as usize) else { return 0 };
    let ns = if t.tid() == sys::gettid() {
        sys::clock_ns(libc::CLOCK_THREAD_CPUTIME_ID)
    } else {
        let (k, u) = cpu_times(t.tid());
        (k + u) * 100
    };
    if !cycles.is_null() {
        // SAFETY: the caller's out pointer.
        unsafe { cycles.write(ns) };
    }
    1
}

/// The description, allocated with `malloc`: the caller frees it with
/// `LocalFree`, which `sunset-linux-host` must make `free`.
#[unsafe(no_mangle)]
pub extern "system" fn GetThreadDescription(h: *mut c_void, out: *mut *mut u16) -> i32 {
    let Some(t) = thread_or_error(h as usize) else { return 0x8007_0006_u32 as i32 };
    let name = t
        .name
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .or_else(|| std::fs::read_to_string(format!("/proc/self/task/{}/comm", t.tid())).ok())
        .map(|n| n.trim_end().to_owned())
        .unwrap_or_default();
    let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
    // SAFETY: a fresh allocation of the right size, filled before it is given.
    unsafe {
        let p = libc::malloc(wide.len() * 2) as *mut u16;
        if p.is_null() {
            return 0x8007_000E_u32 as i32;
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), p, wide.len());
        if !out.is_null() {
            out.write(p);
        }
    }
    0
}

pub extern "system" fn SetThreadDescription(h: usize, description: *const u16) -> i32 {
    let Some(t) = thread_or_error(h) else { return 0x8007_0006_u32 as i32 };
    let name = crate::wide(description).unwrap_or_default();
    // The kernel keeps 15 bytes of it, for tools.
    let short: String = name.chars().take(15).collect();
    if let Ok(c) = std::ffi::CString::new(short) {
        let pthread = t.pthread.load(Ordering::Acquire);
        if pthread != 0 {
            // SAFETY: a live pthread of this process and a short name.
            unsafe { libc::pthread_setname_np(pthread as libc::pthread_t, c.as_ptr()) };
        }
    }
    *t.name.lock().unwrap_or_else(|e| e.into_inner()) = Some(name);
    0
}

#[unsafe(no_mangle)]
pub extern "system" fn GetCurrentThreadStackLimits(low: *mut usize, high: *mut usize) {
    let (l, h) = teb::stack_limits();
    // SAFETY: the caller's out pointers.
    unsafe {
        if !low.is_null() {
            low.write(l);
        }
        if !high.is_null() {
            high.write(h);
        }
    }
}

extern "system" fn set_thread_stack_guarantee(size: *mut u32) -> i32 {
    if !size.is_null() {
        // SAFETY: the caller's in/out size.
        unsafe { size.write(0) };
    }
    1
}

/// No system information classes are answered here: larp main's page-file read (pipeline/make.rs)
/// takes the failure as "no growth counted", as on a system that refuses it.
#[unsafe(no_mangle)]
pub extern "system" fn NtQuerySystemInformation(_class: i32, _out: *mut c_void, _len: u32, written: *mut u32) -> i32 {
    const STATUS_INVALID_INFO_CLASS: i32 = 0xC000_0003_u32 as i32;
    // SAFETY: the caller's count, if any.
    if let Some(w) = unsafe { written.as_mut() } {
        *w = 0;
    }
    STATUS_INVALID_INFO_CLASS
}

/// `THREADINFOCLASS` values answered: `ThreadBasicInformation` (0),
/// `ThreadTimes` (1), `ThreadQuerySetWin32StartAddress` (9).
#[unsafe(no_mangle)]
pub extern "system" fn NtQueryInformationThread(h: *mut c_void, class: i32, out: *mut c_void, len: u32, written: *mut u32) -> i32 {
    const STATUS_INVALID_HANDLE: i32 = 0xC000_0008_u32 as i32;
    const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004_u32 as i32;
    const STATUS_INVALID_INFO_CLASS: i32 = 0xC000_0003_u32 as i32;
    let Some(t) = thread_of(h as usize) else { return STATUS_INVALID_HANDLE };
    let mut buf = [0u8; 48];
    let size = match class {
        0 => {
            let code = t.exit_code.load(Ordering::Acquire);
            buf[0..4].copy_from_slice(&code.to_le_bytes());
            buf[8..16].copy_from_slice(&t.teb.load(Ordering::Acquire).to_le_bytes());
            buf[16..24].copy_from_slice(&(sys::getpid() as usize).to_le_bytes());
            buf[24..32].copy_from_slice(&(t.tid() as usize).to_le_bytes());
            buf[32..40].copy_from_slice(&affinity(t.tid()).to_le_bytes());
            buf[40..44].copy_from_slice(&t.priority.load(Ordering::Relaxed).to_le_bytes());
            48
        }
        1 => {
            let (k, u) = cpu_times(t.tid());
            for (i, v) in [t.created, t.exited.load(Ordering::Acquire), k, u].into_iter().enumerate() {
                buf[i * 8..i * 8 + 8].copy_from_slice(&v.to_le_bytes());
            }
            32
        }
        9 => {
            buf[..8].copy_from_slice(&t.start.to_le_bytes());
            8
        }
        _ => return STATUS_INVALID_INFO_CLASS,
    };
    if (len as usize) < size || out.is_null() {
        return STATUS_INFO_LENGTH_MISMATCH;
    }
    // SAFETY: `len >= size` bytes at the caller's buffer.
    unsafe {
        std::ptr::copy_nonoverlapping(buf.as_ptr(), out.cast(), size);
        if !written.is_null() {
            written.write(size as u32);
        }
    }
    0
}

// ---- Toolhelp (threads) -------------------------------------------------------------

struct Snapshot {
    threads: Vec<u32>,
    next: AtomicUsize,
}

const TH32CS_SNAPTHREAD: u32 = 0x4;

/// Threads only (`TH32CS_SNAPTHREAD`); other kinds give an empty snapshot.
#[unsafe(no_mangle)]
pub extern "system" fn CreateToolhelp32Snapshot(flags: u32, _pid: u32) -> *mut c_void {
    let threads = if flags & TH32CS_SNAPTHREAD != 0 {
        std::fs::read_dir("/proc/self/task")
            .map(|dir| dir.filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok()).collect())
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    sunset_linux_core::insert(Arc::new(Snapshot { threads, next: AtomicUsize::new(0) }), "snapshot") as *mut c_void
}

/// `THREADENTRY32`.
#[repr(C)]
pub struct ThreadEntry32 {
    size: u32,
    usage: u32,
    thread_id: u32,
    owner_process_id: u32,
    base_priority: i32,
    delta_priority: i32,
    flags: u32,
}

fn snapshot_entry(snapshot: *mut c_void, entry: *mut ThreadEntry32, first: bool) -> i32 {
    let Some(s) = sunset_linux_core::get_as::<Snapshot>(snapshot as usize) else {
        set_last_error(INVALID_HANDLE);
        return 0;
    };
    // SAFETY: the caller's entry, whose size field it set.
    if entry.is_null() || unsafe { (*entry).size } < size_of::<ThreadEntry32>() as u32 {
        set_last_error(sunset_linux_core::error::INSUFFICIENT_BUFFER);
        return 0;
    }
    let i = if first {
        s.next.store(1, Ordering::Relaxed);
        0
    } else {
        s.next.fetch_add(1, Ordering::Relaxed)
    };
    let Some(&tid) = s.threads.get(i) else {
        set_last_error(ERROR_NO_MORE_FILES);
        return 0;
    };
    // SAFETY: as above.
    unsafe {
        let e = &mut *entry;
        e.usage = 0;
        e.thread_id = tid;
        e.owner_process_id = sys::getpid();
        e.base_priority = 8;
        e.delta_priority = 0;
        e.flags = 0;
    }
    1
}

#[unsafe(no_mangle)]
pub extern "system" fn Thread32First(snapshot: *mut c_void, entry: *mut ThreadEntry32) -> i32 {
    snapshot_entry(snapshot, entry, true)
}

#[unsafe(no_mangle)]
pub extern "system" fn Thread32Next(snapshot: *mut c_void, entry: *mut ThreadEntry32) -> i32 {
    snapshot_entry(snapshot, entry, false)
}

// ---- Waits served by a thread (RegisterWaitForSingleObject) ----------------------

struct Wait {
    cancel: Arc<KObject>,
    done: Arc<KObject>,
    thread: AtomicU32,
}

const WT_EXECUTEONLYONCE: u32 = 0x8;

fn register_wait(
    out: *mut usize,
    object: usize,
    callback: usize,
    context: usize,
    ms: u32,
    flags: u32,
    abi: Abi,
) -> i32 {
    let Some(target) = crate::sync::object(object) else {
        set_last_error(INVALID_HANDLE);
        return 0;
    };
    if out.is_null() || callback == 0 {
        set_last_error(INVALID_PARAMETER);
        return 0;
    }
    let wait = Arc::new(Wait {
        cancel: crate::sync::new_event(true, false),
        done: crate::sync::new_event(true, false),
        thread: AtomicU32::new(0),
    });
    let w = wait.clone();
    let spawned = std::thread::Builder::new().name("sunset-linux-wait".into()).spawn(move || {
        w.thread.store(sys::gettid(), Ordering::Release);
        loop {
            let r = crate::sync::wait(&[target.clone(), w.cancel.clone()], false, Deadline::after_ms(ms));
            if r == 1 {
                break;
            }
            let timed_out = u8::from(r == crate::sync::WAIT_TIMEOUT);
            // SAFETY: the callback and context the caller registered.
            unsafe {
                match abi {
                    Abi::SysV => std::mem::transmute::<usize, unsafe extern "C" fn(usize, u8)>(callback)(context, timed_out),
                    Abi::Win64 => {
                        std::mem::transmute::<usize, unsafe extern "win64" fn(usize, u8)>(callback)(context, timed_out)
                    }
                }
            }
            if flags & WT_EXECUTEONLYONCE != 0 {
                break;
            }
        }
        w.done.set();
    });
    if spawned.is_err() {
        set_last_error(sunset_linux_core::error::NOT_ENOUGH_MEMORY);
        return 0;
    }
    // SAFETY: the caller's out pointer.
    unsafe { out.write(sunset_linux_core::insert(wait, "wait")) };
    1
}

/// Sunset's: `WAITORTIMERCALLBACK` is SysV here, unless it lies in a title image.
///
/// # Safety
/// As Windows' `RegisterWaitForSingleObject`.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn RegisterWaitForSingleObject(
    out: *mut usize,
    object: *mut c_void,
    callback: usize,
    context: *const c_void,
    ms: u32,
    flags: u32,
) -> i32 {
    let abi = if crate::module::in_title_image(callback) { Abi::Win64 } else { Abi::SysV };
    register_wait(out, object as usize, callback, context as usize, ms, flags, abi)
}

extern "system" fn register_wait_guest(out: *mut usize, object: usize, callback: usize, context: usize, ms: u32, flags: u32) -> i32 {
    register_wait(out, object, callback, context, ms, flags, Abi::Win64)
}

/// `completion`: `INVALID_HANDLE_VALUE` waits for a running callback, an
/// event is set when it has finished, null returns at once.
#[unsafe(no_mangle)]
pub extern "system" fn UnregisterWaitEx(handle: *mut c_void, completion: *mut c_void) -> i32 {
    let Some(wait) = sunset_linux_core::get_as::<Wait>(handle as usize) else {
        set_last_error(INVALID_HANDLE);
        return 0;
    };
    wait.cancel.set();
    sunset_linux_core::remove(handle as usize);
    let completion = completion as usize;
    let on_waiter = wait.thread.load(Ordering::Acquire) == sys::gettid();
    if completion == usize::MAX && !on_waiter {
        crate::sync::wait(&[wait.done.clone()], false, Deadline::NEVER);
    } else if completion != 0 && completion != usize::MAX {
        if let Some(event) = crate::sync::object(completion) {
            let done = wait.done.clone();
            let _ = std::thread::Builder::new().name("sunset-linux-unwait".into()).spawn(move || {
                crate::sync::wait(&[done], false, Deadline::NEVER);
                event.set();
            });
        }
    }
    1
}

extern "system" fn unregister_wait(handle: usize) -> i32 {
    UnregisterWaitEx(handle as *mut c_void, std::ptr::null_mut())
}

pub(crate) fn exports() -> Vec<Export> {
    type P = *const c_void;
    vec![
        (CORE, "CreateThread", win64!(create_thread_guest; fn(a: P, s: usize, r: usize, p: usize, f: u32, i: *mut u32) -> usize)),
        (
            CORE,
            "CreateRemoteThreadEx",
            win64!(create_remote_thread_ex; fn(h: usize, a: P, s: usize, r: usize, p: usize, f: u32, l: usize, i: *mut u32) -> usize),
        ),
        (CORE, "ExitThread", win64!(exit_thread_guest; fn(code: u32))),
        (NT, "RtlExitUserThread", win64!(exit_thread_guest; fn(code: u32))),
        (CORE, "GetCurrentThread", win64!(GetCurrentThread; fn() -> *mut c_void)),
        (CORE, "GetCurrentThreadId", win64!(GetCurrentThreadId; fn() -> u32)),
        (CORE, "GetThreadId", win64!(GetThreadId; fn(h: usize) -> u32)),
        (CORE, "GetProcessIdOfThread", win64!(get_process_id_of_thread; fn(h: usize) -> u32)),
        (CORE, "OpenThread", win64!(OpenThread; fn(a: u32, i: i32, t: u32) -> *mut c_void)),
        (CORE, "GetExitCodeThread", win64!(GetExitCodeThread; fn(h: usize, c: *mut u32) -> i32)),
        (CORE, "TerminateThread", win64!(TerminateThread; fn(h: *mut c_void, c: u32) -> i32)),
        (CORE, "SuspendThread", win64!(SuspendThread; fn(h: usize) -> u32)),
        (CORE, "GetThreadContext", win64!(GetThreadContext; fn(h: *mut c_void, c: *mut crate::seh::Context) -> i32)),
        (CORE, "ResumeThread", win64!(ResumeThread; fn(h: usize) -> u32)),
        (CORE, "SetThreadPriority", win64!(set_thread_priority_guest; fn(h: *mut c_void, p: i32) -> i32)),
        (CORE, "GetThreadPriority", win64!(GetThreadPriority; fn(h: *mut c_void) -> i32)),
        (CORE, "SetThreadPriorityBoost", win64!(set_thread_priority_boost; fn(h: usize, d: i32) -> i32)),
        (CORE, "GetThreadPriorityBoost", win64!(get_thread_priority_boost; fn(h: usize, d: *mut i32) -> i32)),
        (CORE, "SetThreadAffinityMask", win64!(SetThreadAffinityMask; fn(h: usize, m: usize) -> usize)),
        (
            CORE,
            "SetThreadGroupAffinity",
            win64!(SetThreadGroupAffinity; fn(h: *mut c_void, w: *const GroupAffinity, p: *mut GroupAffinity) -> i32),
        ),
        (CORE, "GetThreadGroupAffinity", win64!(GetThreadGroupAffinity; fn(h: *mut c_void, o: *mut GroupAffinity) -> i32)),
        (CORE, "SetThreadSelectedCpuSets", win64!(SetThreadSelectedCpuSets; fn(h: *mut c_void, i: *const u32, n: u32) -> i32)),
        (CORE, "SetThreadIdealProcessor", win64!(set_thread_ideal_processor; fn(h: usize, i: u32) -> u32)),
        (CORE, "SetThreadIdealProcessorEx", win64!(set_thread_ideal_processor_ex; fn(h: usize, i: *const [u8; 4], p: *mut [u8; 4]) -> i32)),
        (CORE, "GetThreadIdealProcessorEx", win64!(get_thread_ideal_processor_ex; fn(h: usize, i: *mut [u8; 4]) -> i32)),
        (CORE, "GetProcessAffinityMask", win64!(GetProcessAffinityMask; fn(p: *mut c_void, a: *mut usize, s: *mut usize) -> i32)),
        (CORE, "GetCurrentProcessorNumber", win64!(GetCurrentProcessorNumber; fn() -> u32)),
        (CORE, "GetCurrentProcessorNumberEx", win64!(get_current_processor_number_ex; fn(o: *mut [u8; 4]))),
        (NT, "RtlGetCurrentProcessorNumberEx", win64!(get_current_processor_number_ex; fn(o: *mut [u8; 4]))),
        (
            CORE,
            "GetThreadTimes",
            win64!(GetThreadTimes; fn(h: *mut c_void, c: *mut u64, e: *mut u64, k: *mut u64, u: *mut u64) -> i32),
        ),
        (CORE, "QueryThreadCycleTime", win64!(QueryThreadCycleTime; fn(h: *mut c_void, c: *mut u64) -> i32)),
        (CORE, "GetThreadDescription", win64!(GetThreadDescription; fn(h: *mut c_void, o: *mut *mut u16) -> i32)),
        (CORE, "SetThreadDescription", win64!(SetThreadDescription; fn(h: usize, d: *const u16) -> i32)),
        (CORE, "GetCurrentThreadStackLimits", win64!(GetCurrentThreadStackLimits; fn(l: *mut usize, h: *mut usize))),
        (CORE, "SetThreadStackGuarantee", win64!(set_thread_stack_guarantee; fn(s: *mut u32) -> i32)),
        (
            NT,
            "NtQueryInformationThread",
            win64!(NtQueryInformationThread; fn(h: *mut c_void, c: i32, o: *mut c_void, l: u32, w: *mut u32) -> i32),
        ),
        (CORE, "CreateToolhelp32Snapshot", win64!(CreateToolhelp32Snapshot; fn(f: u32, p: u32) -> *mut c_void)),
        (CORE, "Thread32First", win64!(Thread32First; fn(s: *mut c_void, e: *mut ThreadEntry32) -> i32)),
        (CORE, "Thread32Next", win64!(Thread32Next; fn(s: *mut c_void, e: *mut ThreadEntry32) -> i32)),
        (
            CORE,
            "RegisterWaitForSingleObject",
            win64!(register_wait_guest; fn(o: *mut usize, h: usize, c: usize, x: usize, ms: u32, f: u32) -> i32),
        ),
        (CORE, "UnregisterWaitEx", win64!(UnregisterWaitEx; fn(h: *mut c_void, c: *mut c_void) -> i32)),
        (CORE, "UnregisterWait", win64!(unregister_wait; fn(h: usize) -> i32)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::{WAIT_OBJECT_0, WAIT_TIMEOUT, WaitForSingleObject};
    use std::time::Duration;

    fn h(x: usize) -> *mut c_void {
        x as *mut c_void
    }

    extern "win64" fn title_start(param: usize) -> u32 {
        // A title thread reads its TEB.
        let tid: usize;
        // SAFETY: this thread's TEB.
        unsafe { std::arch::asm!("mov {}, gs:[0x48]", out(reg) tid, options(nostack, readonly)) };
        assert_eq!(tid as u32, sys::gettid());
        param as u32 + 1
    }

    extern "win64" fn exits_early(param: usize) -> u32 {
        ExitThread(param as u32 * 2);
    }

    #[test]
    fn a_title_thread_runs_with_its_teb_and_returns_its_code() {
        let mut id = 0;
        let t = create_thread_guest(std::ptr::null(), 0, title_start as *const () as usize, 41, 0, &mut id);
        assert_ne!(t, 0);
        assert_ne!(id, 0);
        assert_eq!(WaitForSingleObject(h(t), 5000), WAIT_OBJECT_0);
        let mut code = 0;
        assert_eq!(GetExitCodeThread(t, &mut code), 1);
        assert_eq!(code, 42);
        assert_eq!(GetThreadId(t), id);
        sunset_linux_core::close(t);
    }

    #[test]
    fn exit_thread_leaves_from_any_depth() {
        let t = create_thread_guest(std::ptr::null(), 0, exits_early as *const () as usize, 21, 0, std::ptr::null_mut());
        assert_eq!(WaitForSingleObject(h(t), 5000), WAIT_OBJECT_0);
        let mut code = 0;
        GetExitCodeThread(t, &mut code);
        assert_eq!(code, 42);
        sunset_linux_core::close(t);
    }

    #[test]
    fn a_suspended_thread_waits_for_resume() {
        let t = create_thread_guest(std::ptr::null(), 0, title_start as *const () as usize, 1, CREATE_SUSPENDED, std::ptr::null_mut());
        assert_eq!(WaitForSingleObject(h(t), 50), WAIT_TIMEOUT);
        assert_eq!(ResumeThread(t), 1);
        assert_eq!(WaitForSingleObject(h(t), 5000), WAIT_OBJECT_0);
        sunset_linux_core::close(t);
    }

    #[test]
    fn std_threads_get_a_teb_and_an_object() {
        let (tid, has_teb) = std::thread::spawn(|| (GetCurrentThreadId(), teb::current_if_any().is_some()))
            .join()
            .unwrap();
        assert!(has_teb, "a thread std starts gets its TEB from pthread_create");
        assert_ne!(tid, GetCurrentThreadId());
    }

    #[test]
    fn notices_reach_the_hook_on_both_kinds_of_threads() {
        static SEEN: AtomicU32 = AtomicU32::new(0);
        unsafe extern "system" fn notice(_: *mut c_void, reason: u32, _: *mut c_void) {
            if reason == DLL_THREAD_ATTACH {
                SEEN.fetch_add(1, Ordering::SeqCst);
            }
        }
        set_thread_notice(notice);
        let before = SEEN.load(Ordering::SeqCst);
        std::thread::spawn(|| {}).join().unwrap();
        let t = create_thread_guest(std::ptr::null(), 0, title_start as *const () as usize, 0, 0, std::ptr::null_mut());
        WaitForSingleObject(h(t), 5000);
        sunset_linux_core::close(t);
        assert!(SEEN.load(Ordering::SeqCst) >= before + 2);
    }

    #[test]
    fn the_snapshot_lists_this_thread() {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        let mut e = ThreadEntry32 { size: 28, usage: 0, thread_id: 0, owner_process_id: 0, base_priority: 0, delta_priority: 0, flags: 0 };
        let mut ids = Vec::new();
        let mut more = Thread32First(snap, &mut e) != 0;
        while more {
            ids.push(e.thread_id);
            more = Thread32Next(snap, &mut e) != 0;
        }
        assert!(ids.contains(&GetCurrentThreadId()), "{ids:?}");
        sunset_linux_core::close(snap as usize);
    }

    #[test]
    fn a_registered_wait_calls_back_once() {
        static CALLS: AtomicU32 = AtomicU32::new(0);
        extern "C" fn callback(context: usize, timed_out: u8) {
            assert_eq!((context, timed_out), (7, 0));
            CALLS.fetch_add(1, Ordering::SeqCst);
        }
        let e = crate::sync::CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) as usize;
        let mut wait = 0usize;
        // SAFETY: a SysV callback, as Sunset registers.
        let ok = unsafe { RegisterWaitForSingleObject(&mut wait, h(e), callback as *const () as usize, 7 as *const c_void, u32::MAX, WT_EXECUTEONLYONCE) };
        assert_eq!(ok, 1);
        crate::sync::SetEvent(h(e));
        for _ in 0..200 {
            if CALLS.load(Ordering::SeqCst) == 1 {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(CALLS.load(Ordering::SeqCst), 1);
        assert_eq!(UnregisterWaitEx(h(wait), h(usize::MAX)), 1);
        sunset_linux_core::close(e);
    }

    #[test]
    fn a_suspended_thread_shows_its_registers_and_goes_on() {
        static TICKS: AtomicU64 = AtomicU64::new(0);
        extern "win64" fn spin(_: usize) -> u32 {
            while TICKS.fetch_add(1, Ordering::SeqCst) < u64::MAX / 2 {
                std::hint::spin_loop();
            }
            0
        }
        let t = create_thread_guest(std::ptr::null(), 0, spin as *const () as usize, 0, 0, std::ptr::null_mut());
        while TICKS.load(Ordering::SeqCst) == 0 {
            std::thread::yield_now();
        }
        assert_eq!(SuspendThread(t), 0);
        let mut ctx = crate::seh::Context::zeroed();
        assert_eq!(GetThreadContext(h(t), &mut ctx), 1);
        assert_ne!(ctx.rip, 0);
        let (low, high) = (ctx.gpr[crate::seh::RSP], ctx.gpr[crate::seh::RSP] + (1 << 22));
        assert!(low < high);
        let at = TICKS.load(Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(TICKS.load(Ordering::SeqCst), at, "suspended");
        assert_eq!(ResumeThread(t), 1);
        std::thread::sleep(Duration::from_millis(20));
        assert!(TICKS.load(Ordering::SeqCst) > at, "running again");
        TerminateThread(h(t), 0);
        sunset_linux_core::close(t);
    }

    #[test]
    fn terminate_thread_stops_another_thread() {
        static TICKS: AtomicU64 = AtomicU64::new(0);
        extern "win64" fn spin(_: usize) -> u32 {
            loop {
                TICKS.fetch_add(1, Ordering::SeqCst);
                std::thread::yield_now();
            }
        }
        let t = create_thread_guest(std::ptr::null(), 0, spin as *const () as usize, 0, 0, std::ptr::null_mut());
        while TICKS.load(Ordering::SeqCst) == 0 {
            std::thread::yield_now();
        }
        assert_eq!(TerminateThread(h(t), 9), 1);
        assert_eq!(WaitForSingleObject(h(t), 1000), WAIT_OBJECT_0);
        std::thread::sleep(Duration::from_millis(20));
        let at = TICKS.load(Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(TICKS.load(Ordering::SeqCst), at, "parked");
        let mut code = 0;
        GetExitCodeThread(t, &mut code);
        assert_eq!(code, 9);
        sunset_linux_core::close(t);
    }
}
