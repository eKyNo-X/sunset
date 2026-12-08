//! Waitable kernel objects: events, mutexes, semaphores, waitable timers and
//! threads, and the waits on them (`WaitForSingleObject`,
//! `WaitForMultipleObjects`, `SignalObjectAndWait`).
//!
//! Their states sit under one process-wide lock, so a wait on several
//! objects checks and takes them in one step (wait-all takes all or none, as
//! Windows does). A waiting thread sleeps on a futex word of its own,
//! registered with each object it waits for; signalling an object wakes only
//! the threads registered on it, which check their wait again (an
//! auto-reset event or a semaphore unit goes to the first to take it). The
//! macOS port woke every waiter of the process at each signal (one epoch
//! counter, Native-Victory-macOS `docs/native-host.md`, "Threads"); per-object
//! registration costs a little more per wait and nothing for unrelated
//! waiters.
//!
//! Handles are `sunset_linux_core` table entries. A handle another crate made can
//! be waited on if its table entry is a [`KObject`] ([`new_event`]). A file
//! descriptor handle that is an eventfd is signalled while it is readable,
//! and a wait takes a unit of it (`sunset-linux-gfx` hands the swap chain's
//! frame-latency waitable object out that way); other descriptors count as
//! signalled (synchronous files are, on Windows).

use std::cell::UnsafeCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, Weak};

use sunset_linux_core::HandleKind;
use sunset_linux_core::error::{ALREADY_EXISTS, FILE_NOT_FOUND, INVALID_HANDLE, INVALID_PARAMETER};

use crate::sys::{self, Deadline};
use crate::teb::set_last_error;
use crate::{CORE, Export, NT, win64};

pub const WAIT_OBJECT_0: u32 = 0;
pub const WAIT_ABANDONED_0: u32 = 0x80;
pub const WAIT_TIMEOUT: u32 = 0x102;
pub const WAIT_FAILED: u32 = u32::MAX;
pub const MAXIMUM_WAIT_OBJECTS: usize = 64;
const ERROR_NOT_OWNER: u32 = 288;
const ERROR_TOO_MANY_POSTS: u32 = 298;

/// What an object is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Event { manual: bool },
    Mutex,
    Semaphore { max: i32 },
    Thread,
    Timer { manual: bool },
    /// Always signalled (a file), never taken.
    Always,
    /// Never signalled (the current process).
    Never,
    /// An eventfd: signalled while readable, a wait reads a unit.
    EventFd(i32),
    /// A child process (`sunset-linux-host`'s process handles, kind "process"),
    /// through a pidfd: signalled once the process has ended. Ours to close.
    Process(i32),
}

struct State {
    /// Events, threads and timers.
    signaled: bool,
    /// A semaphore's count; a mutex's recursion count.
    count: i32,
    /// A mutex's owner (thread id), 0 if free.
    owner: u32,
    /// A mutex whose owner ended without releasing it.
    abandoned: bool,
    /// A timer's next due time (`CLOCK_MONOTONIC` ns) and period (ns).
    due: Option<u64>,
    period: u64,
    waiters: Vec<Arc<Waiter>>,
}

/// A waitable kernel object.
pub struct KObject {
    kind: Kind,
    state: UnsafeCell<State>,
}

// SAFETY: `state` is only touched with `WORLD` held (see `KObject::st`).
unsafe impl Sync for KObject {}
// SAFETY: as above.
unsafe impl Send for KObject {}

/// A thread in a wait: woken through its own futex word.
struct Waiter {
    word: AtomicU32,
}

static WORLD: Mutex<()> = Mutex::new(());

type World = MutexGuard<'static, ()>;

fn world() -> World {
    WORLD.lock().unwrap_or_else(|e| e.into_inner())
}

/// Every mutex, for abandoning those a thread holds when it ends.
static MUTEXES: Mutex<Vec<Weak<KObject>>> = Mutex::new(Vec::new());

impl KObject {
    pub fn new(kind: Kind, signaled: bool, count: i32) -> Arc<KObject> {
        let object = Arc::new(KObject {
            kind,
            state: UnsafeCell::new(State {
                signaled,
                count,
                owner: 0,
                abandoned: false,
                due: None,
                period: 0,
                waiters: Vec::new(),
            }),
        });
        if kind == Kind::Mutex {
            let mut all = MUTEXES.lock().unwrap_or_else(|e| e.into_inner());
            all.retain(|m| m.strong_count() > 0);
            all.push(Arc::downgrade(&object));
        }
        object
    }

    pub fn kind(&self) -> Kind {
        self.kind
    }

    /// The state, with the world lock held (one borrow at a time per object).
    #[allow(clippy::mut_from_ref)]
    fn st<'a>(&'a self, _world: &'a World) -> &'a mut State {
        // SAFETY: the guard proves `WORLD` is held; callers never keep two
        // borrows of one object.
        unsafe { &mut *self.state.get() }
    }

    fn fire_timer(&self, w: &World, now: u64) {
        let st = self.st(w);
        if let Some(due) = st.due
            && now >= due
        {
            st.signaled = true;
            st.due = if st.period > 0 {
                let missed = (now - due) / st.period + 1;
                Some(due + missed * st.period)
            } else {
                None
            };
        }
    }

    fn ready(&self, w: &World, tid: u32) -> bool {
        let st = self.st(w);
        match self.kind {
            Kind::Event { .. } | Kind::Thread | Kind::Timer { .. } => st.signaled,
            Kind::Mutex => st.owner == 0 || st.owner == tid,
            Kind::Semaphore { .. } => st.count > 0,
            Kind::Always => true,
            Kind::Never => false,
            Kind::EventFd(fd) | Kind::Process(fd) => fd_readable(fd, 0),
        }
    }

    /// Takes a ready object; true if it was an abandoned mutex.
    fn take(&self, w: &World, tid: u32) -> bool {
        let st = self.st(w);
        match self.kind {
            Kind::Event { manual: false } | Kind::Timer { manual: false } => st.signaled = false,
            Kind::Mutex => {
                st.owner = tid;
                st.count += 1;
                return std::mem::take(&mut st.abandoned);
            }
            Kind::Semaphore { .. } => st.count -= 1,
            Kind::EventFd(fd) => {
                let mut unit = 0u64;
                // SAFETY: reads eight bytes from the caller's eventfd.
                unsafe { libc::read(fd, (&mut unit as *mut u64).cast(), 8) };
            }
            _ => {}
        }
        false
    }

    fn wake(&self, w: &World) {
        for waiter in self.st(w).waiters.drain(..) {
            waiter.word.store(1, Ordering::Release);
            sys::futex_wake(&waiter.word, 1);
        }
    }

    fn register(&self, w: &World, me: &Arc<Waiter>) {
        let waiters = &mut self.st(w).waiters;
        if !waiters.iter().any(|x| Arc::ptr_eq(x, me)) {
            waiters.push(me.clone());
        }
    }

    fn unregister(&self, w: &World, me: &Arc<Waiter>) {
        self.st(w).waiters.retain(|x| !Arc::ptr_eq(x, me));
    }

    /// `SetEvent`; also how a thread's object is signalled when it ends.
    pub fn set(&self) {
        let w = world();
        self.st(&w).signaled = true;
        self.wake(&w);
    }

    pub fn reset(&self) {
        let w = world();
        self.st(&w).signaled = false;
    }

    /// Whether it is signalled now (events, threads, timers).
    pub fn is_set(&self) -> bool {
        let w = world();
        self.st(&w).signaled
    }
}

impl Drop for KObject {
    fn drop(&mut self) {
        if let Kind::Process(fd) = self.kind {
            // SAFETY: the pidfd this object opened.
            unsafe { libc::close(fd) };
        }
    }
}

static ALWAYS: LazyLock<Arc<KObject>> = LazyLock::new(|| KObject::new(Kind::Always, true, 0));
static NEVER: LazyLock<Arc<KObject>> = LazyLock::new(|| KObject::new(Kind::Never, false, 0));

/// An event for other crates' waitable handles: put it in the table, set it.
pub fn new_event(manual: bool, initial: bool) -> Arc<KObject> {
    KObject::new(Kind::Event { manual }, initial, 0)
}

/// The waitable object behind a handle.
pub fn object(h: usize) -> Option<Arc<KObject>> {
    match sunset_linux_core::classify(h) {
        HandleKind::Table(_) => {
            let any = sunset_linux_core::get(h)?;
            let any = match any.downcast::<KObject>() {
                Ok(k) => return Some(k),
                Err(any) => any,
            };
            let any = match any.downcast::<crate::thread::ThreadObj>() {
                Ok(t) => return Some(t.object()),
                Err(any) => any,
            };
            let child = any.downcast::<Mutex<std::process::Child>>().ok()?;
            let pid = child.lock().unwrap_or_else(|e| e.into_inner()).id();
            // SAFETY: a process this one started (pidfd_open, Linux 5.3).
            let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) } as i32;
            (fd >= 0).then(|| KObject::new(Kind::Process(fd), false, 0))
        }
        HandleKind::CurrentThread => Some(crate::thread::current_obj().object()),
        HandleKind::CurrentProcess => Some(NEVER.clone()),
        HandleKind::Fd(fd) if is_eventfd(fd) => Some(KObject::new(Kind::EventFd(fd), false, 0)),
        HandleKind::Fd(_) => Some(ALWAYS.clone()),
        HandleKind::Pthread(p) => crate::thread::by_pthread(p).map(|t| t.object()),
        _ => None,
    }
}

fn is_eventfd(fd: i32) -> bool {
    std::fs::read_link(format!("/proc/self/fd/{fd}")).is_ok_and(|p| p.as_os_str() == "anon_inode:[eventfd]")
}

/// Whether `fd` is readable within `ms` milliseconds (0: now).
fn fd_readable(fd: i32, ms: i32) -> bool {
    let mut p = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
    // SAFETY: one pollfd of ours.
    unsafe { libc::poll(&mut p, 1, ms) > 0 && p.revents & libc::POLLIN != 0 }
}

/// Waits for one of `objects` (`all`: for all of them), until `deadline`.
/// Returns `WAIT_OBJECT_0 + i`, `WAIT_ABANDONED_0 + i` or `WAIT_TIMEOUT`.
pub fn wait(objects: &[Arc<KObject>], all: bool, deadline: Deadline) -> u32 {
    let tid = sys::gettid();
    let me = Arc::new(Waiter { word: AtomicU32::new(0) });
    loop {
        let w = world();
        let now = sys::monotonic_ns();
        let mut next_timer = Deadline::NEVER;
        for o in objects {
            if matches!(o.kind, Kind::Timer { .. }) {
                o.fire_timer(&w, now);
                if let Some(due) = o.st(&w).due {
                    next_timer = next_timer.min(Deadline::at_ns(due));
                }
            }
        }
        let done = if all {
            objects.iter().all(|o| o.ready(&w, tid)).then(|| {
                let abandoned = objects.iter().fold(false, |a, o| o.take(&w, tid) | a);
                if abandoned { WAIT_ABANDONED_0 } else { WAIT_OBJECT_0 }
            })
        } else {
            objects.iter().position(|o| o.ready(&w, tid)).map(|i| {
                if objects[i].take(&w, tid) { WAIT_ABANDONED_0 + i as u32 } else { WAIT_OBJECT_0 + i as u32 }
            })
        };
        if let Some(result) = done.or_else(|| deadline.passed().then_some(WAIT_TIMEOUT)) {
            for o in objects {
                o.unregister(&w, &me);
            }
            return result;
        }
        me.word.store(0, Ordering::Relaxed);
        for o in objects {
            o.register(&w, &me);
        }
        drop(w);
        let fds: Vec<i32> = objects
            .iter()
            .filter_map(|o| match o.kind {
                Kind::EventFd(fd) | Kind::Process(fd) => Some(fd),
                _ => None,
            })
            .collect();
        match fds.as_slice() {
            [] => {
                sys::futex_wait(&me.word, 0, deadline.min(next_timer));
            }
            // One eventfd alone: the kernel's poll is the wait.
            [fd] if objects.len() == 1 => {
                let ms = deadline.ns().map_or(-1, |d| d.saturating_sub(sys::monotonic_ns()).div_ceil(1_000_000) as i32);
                fd_readable(*fd, ms);
            }
            // Descriptors and objects together: the descriptors are looked
            // at every millisecond, the objects wake the futex as usual.
            fds => {
                if !fds.iter().any(|&fd| fd_readable(fd, 0)) {
                    sys::futex_wait(&me.word, 0, deadline.min(next_timer).min(Deadline::after_ms(1)));
                }
            }
        }
    }
}

fn objects_of(handles: &[usize]) -> Option<Vec<Arc<KObject>>> {
    handles.iter().map(|&h| object(h)).collect()
}

// Sunset Linux: linked by name too (larp main calls it itself).
#[unsafe(no_mangle)]
pub extern "system" fn WaitForSingleObjectEx(handle: usize, ms: u32, _alertable: i32) -> u32 {
    let Some(o) = object(handle) else {
        set_last_error(INVALID_HANDLE);
        return WAIT_FAILED;
    };
    wait(&[o], false, Deadline::after_ms(ms))
}

#[unsafe(no_mangle)]
pub extern "system" fn WaitForSingleObject(handle: *mut libc::c_void, ms: u32) -> u32 {
    WaitForSingleObjectEx(handle as usize, ms, 0)
}

pub extern "system" fn WaitForMultipleObjectsEx(count: u32, handles: *const usize, all: i32, ms: u32, _alertable: i32) -> u32 {
    let n = count as usize;
    if n == 0 || n > MAXIMUM_WAIT_OBJECTS || handles.is_null() {
        set_last_error(INVALID_PARAMETER);
        return WAIT_FAILED;
    }
    // SAFETY: the caller's array of `count` handles.
    let handles = unsafe { std::slice::from_raw_parts(handles, n) };
    let Some(objects) = objects_of(handles) else {
        set_last_error(INVALID_HANDLE);
        return WAIT_FAILED;
    };
    if all != 0 && (1..n).any(|i| objects[..i].iter().any(|o| Arc::ptr_eq(o, &objects[i]))) {
        set_last_error(INVALID_PARAMETER);
        return WAIT_FAILED;
    }
    wait(&objects, all != 0, Deadline::after_ms(ms))
}

#[unsafe(no_mangle)]
pub extern "system" fn WaitForMultipleObjects(count: u32, handles: *const usize, all: i32, ms: u32) -> u32 {
    WaitForMultipleObjectsEx(count, handles, all, ms, 0)
}

/// Signals `signal` (an event, a mutex released or a semaphore unit), then
/// waits for `wait_for`.
pub extern "system" fn SignalObjectAndWait(signal: usize, wait_for: usize, ms: u32, alertable: i32) -> u32 {
    let Some(s) = object(signal) else {
        set_last_error(INVALID_HANDLE);
        return WAIT_FAILED;
    };
    let ok = match s.kind {
        Kind::Event { .. } => {
            s.set();
            true
        }
        Kind::Mutex => release_mutex(&s),
        Kind::Semaphore { .. } => release_semaphore(&s, 1).is_some(),
        _ => false,
    };
    if !ok {
        return WAIT_FAILED;
    }
    WaitForSingleObjectEx(wait_for, ms, alertable)
}

/// `NtWaitForSingleObject`: the timeout is in 100 ns units, negative
/// relative, null for none; the status values equal the `WAIT_*` ones.
pub extern "system" fn NtWaitForSingleObject(handle: usize, _alertable: u8, timeout: *const i64) -> u32 {
    let deadline = if timeout.is_null() {
        Deadline::NEVER
    } else {
        // SAFETY: the caller's timeout.
        let t = unsafe { timeout.read() };
        if t < 0 {
            Deadline::after(std::time::Duration::from_nanos(t.unsigned_abs() * 100))
        } else {
            let left = (t as u64).saturating_sub(crate::time::filetime_now()) * 100;
            Deadline::after(std::time::Duration::from_nanos(left))
        }
    };
    match object(handle) {
        Some(o) => wait(&[o], false, deadline),
        None => 0xC000_0008, // STATUS_INVALID_HANDLE
    }
}

/// Process-local names (Windows' `Local\` namespace is all there is here).
static NAMES: LazyLock<Mutex<HashMap<String, Weak<KObject>>>> = LazyLock::new(Default::default);

/// A new named or unnamed object, or the existing one of that name and kind
/// (`ERROR_ALREADY_EXISTS`, as Windows says then).
fn create(name: Option<String>, make: impl FnOnce() -> Arc<KObject>, kind_name: &'static str) -> usize {
    let object = match name {
        None => make(),
        Some(name) => {
            let mut names = NAMES.lock().unwrap_or_else(|e| e.into_inner());
            match names.get(&name).and_then(Weak::upgrade) {
                Some(existing) => {
                    let h = sunset_linux_core::insert(existing, kind_name);
                    set_last_error(ALREADY_EXISTS);
                    return h;
                }
                None => {
                    let object = make();
                    names.insert(name, Arc::downgrade(&object));
                    object
                }
            }
        }
    };
    set_last_error(0);
    sunset_linux_core::insert(object, kind_name)
}

fn open(name: Option<String>, kind_name: &'static str) -> usize {
    let found = name.and_then(|n| NAMES.lock().unwrap_or_else(|e| e.into_inner()).get(&n).and_then(Weak::upgrade));
    match found {
        Some(object) => sunset_linux_core::insert(object, kind_name),
        None => {
            set_last_error(FILE_NOT_FOUND);
            0
        }
    }
}

fn event(manual: bool, initial: bool, name: Option<String>) -> usize {
    create(name, || KObject::new(Kind::Event { manual }, initial, 0), "event")
}

#[unsafe(no_mangle)]
pub extern "system" fn CreateEventW(_attributes: *const libc::c_void, manual: i32, initial: i32, name: *const u16) -> *mut libc::c_void {
    event(manual != 0, initial != 0, crate::wide(name)) as *mut libc::c_void
}

pub extern "system" fn CreateEventA(_attributes: *const libc::c_void, manual: i32, initial: i32, name: *const u8) -> usize {
    event(manual != 0, initial != 0, crate::narrow(name))
}

/// `CREATE_EVENT_MANUAL_RESET` (1), `CREATE_EVENT_INITIAL_SET` (2).
pub extern "system" fn CreateEventExW(_attributes: *const libc::c_void, name: *const u16, flags: u32, _access: u32) -> usize {
    event(flags & 1 != 0, flags & 2 != 0, crate::wide(name))
}

pub extern "system" fn CreateEventExA(_attributes: *const libc::c_void, name: *const u8, flags: u32, _access: u32) -> usize {
    event(flags & 1 != 0, flags & 2 != 0, crate::narrow(name))
}

pub extern "system" fn OpenEventW(_access: u32, _inherit: i32, name: *const u16) -> usize {
    open(crate::wide(name), "event")
}

pub extern "system" fn OpenEventA(_access: u32, _inherit: i32, name: *const u8) -> usize {
    open(crate::narrow(name), "event")
}

fn with_kind(handle: usize, kinds: impl Fn(Kind) -> bool) -> Option<Arc<KObject>> {
    let o = object(handle).filter(|o| kinds(o.kind));
    if o.is_none() {
        set_last_error(INVALID_HANDLE);
    }
    o
}

#[unsafe(no_mangle)]
pub extern "system" fn SetEvent(handle: *mut libc::c_void) -> i32 {
    match with_kind(handle as usize, |k| matches!(k, Kind::Event { .. })) {
        Some(o) => {
            o.set();
            1
        }
        None => 0,
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn ResetEvent(handle: *mut libc::c_void) -> i32 {
    match with_kind(handle as usize, |k| matches!(k, Kind::Event { .. })) {
        Some(o) => {
            o.reset();
            1
        }
        None => 0,
    }
}

/// Releases the threads waiting now, then leaves the event reset.
/// shortcut: a manual-reset event's waiters must take it before it is reset
/// again; one that checks late misses the pulse (PulseEvent is documented as
/// unreliable on Windows too).
pub extern "system" fn PulseEvent(handle: usize) -> i32 {
    let Some(o) = with_kind(handle, |k| matches!(k, Kind::Event { .. })) else { return 0 };
    let w = world();
    let had_waiters = !o.st(&w).waiters.is_empty();
    o.st(&w).signaled = had_waiters;
    o.wake(&w);
    if matches!(o.kind, Kind::Event { manual: true }) {
        drop(w);
        std::thread::yield_now();
        o.reset();
    }
    1
}

fn mutex(initial_owner: bool, name: Option<String>) -> usize {
    let tid = sys::gettid();
    create(
        name,
        || {
            let m = KObject::new(Kind::Mutex, false, 0);
            if initial_owner {
                let w = world();
                m.take(&w, tid);
            }
            m
        },
        "mutex",
    )
}

#[unsafe(no_mangle)]
pub extern "system" fn CreateMutexW(_attributes: *const libc::c_void, initial_owner: i32, name: *const u16) -> *mut libc::c_void {
    mutex(initial_owner != 0, crate::wide(name)) as *mut libc::c_void
}

pub extern "system" fn CreateMutexA(_attributes: *const libc::c_void, initial_owner: i32, name: *const u8) -> usize {
    mutex(initial_owner != 0, crate::narrow(name))
}

/// `CREATE_MUTEX_INITIAL_OWNER` (1).
pub extern "system" fn CreateMutexExW(_attributes: *const libc::c_void, name: *const u16, flags: u32, _access: u32) -> usize {
    mutex(flags & 1 != 0, crate::wide(name))
}

pub extern "system" fn CreateMutexExA(_attributes: *const libc::c_void, name: *const u8, flags: u32, _access: u32) -> usize {
    mutex(flags & 1 != 0, crate::narrow(name))
}

pub extern "system" fn OpenMutexW(_access: u32, _inherit: i32, name: *const u16) -> usize {
    open(crate::wide(name), "mutex")
}

fn release_mutex(o: &KObject) -> bool {
    let w = world();
    let st = o.st(&w);
    if st.owner != sys::gettid() {
        drop(w);
        set_last_error(ERROR_NOT_OWNER);
        return false;
    }
    st.count -= 1;
    if st.count == 0 {
        st.owner = 0;
        o.wake(&w);
    }
    true
}

#[unsafe(no_mangle)]
pub extern "system" fn ReleaseMutex(handle: *mut libc::c_void) -> i32 {
    match with_kind(handle as usize, |k| k == Kind::Mutex) {
        Some(o) => i32::from(release_mutex(&o)),
        None => 0,
    }
}

/// A thread ended: the mutexes it still holds are abandoned (the next owner
/// is told `WAIT_ABANDONED`).
pub(crate) fn abandon_mutexes(tid: u32) {
    let all: Vec<Arc<KObject>> =
        MUTEXES.lock().unwrap_or_else(|e| e.into_inner()).iter().filter_map(Weak::upgrade).collect();
    let w = world();
    for m in all {
        let st = m.st(&w);
        if st.owner == tid {
            st.owner = 0;
            st.count = 0;
            st.abandoned = true;
            m.wake(&w);
        }
    }
}

fn semaphore(initial: i32, max: i32, name: Option<String>) -> usize {
    if max <= 0 || initial < 0 || initial > max {
        set_last_error(INVALID_PARAMETER);
        return 0;
    }
    create(name, || KObject::new(Kind::Semaphore { max }, false, initial), "semaphore")
}

pub extern "system" fn CreateSemaphoreW(_attributes: *const libc::c_void, initial: i32, max: i32, name: *const u16) -> usize {
    semaphore(initial, max, crate::wide(name))
}

pub extern "system" fn CreateSemaphoreA(_attributes: *const libc::c_void, initial: i32, max: i32, name: *const u8) -> usize {
    semaphore(initial, max, crate::narrow(name))
}

pub extern "system" fn CreateSemaphoreExW(
    _attributes: *const libc::c_void,
    initial: i32,
    max: i32,
    name: *const u16,
    _flags: u32,
    _access: u32,
) -> usize {
    semaphore(initial, max, crate::wide(name))
}

pub extern "system" fn OpenSemaphoreW(_access: u32, _inherit: i32, name: *const u16) -> usize {
    open(crate::wide(name), "semaphore")
}

/// Adds `n` units; the previous count, or `None` past the maximum.
fn release_semaphore(o: &KObject, n: i32) -> Option<i32> {
    let Kind::Semaphore { max } = o.kind else { return None };
    let w = world();
    let st = o.st(&w);
    let previous = st.count;
    if n <= 0 || previous.checked_add(n).is_none_or(|c| c > max) {
        drop(w);
        set_last_error(ERROR_TOO_MANY_POSTS);
        return None;
    }
    st.count += n;
    o.wake(&w);
    Some(previous)
}

pub extern "system" fn ReleaseSemaphore(handle: usize, n: i32, previous: *mut i32) -> i32 {
    let Some(o) = with_kind(handle, |k| matches!(k, Kind::Semaphore { .. })) else { return 0 };
    match release_semaphore(&o, n) {
        Some(p) => {
            if !previous.is_null() {
                // SAFETY: the caller's out pointer.
                unsafe { previous.write(p) };
            }
            1
        }
        None => 0,
    }
}

/// `CREATE_WAITABLE_TIMER_MANUAL_RESET` (1).
fn timer(manual: bool, name: Option<String>) -> usize {
    create(name, || KObject::new(Kind::Timer { manual }, false, 0), "timer")
}

pub extern "system" fn CreateWaitableTimerW(_attributes: *const libc::c_void, manual: i32, name: *const u16) -> usize {
    timer(manual != 0, crate::wide(name))
}

pub extern "system" fn CreateWaitableTimerExW(_attributes: *const libc::c_void, name: *const u16, flags: u32, _access: u32) -> usize {
    timer(flags & 1 != 0, crate::wide(name))
}

/// `due`: negative is relative (100 ns units), positive an absolute
/// `FILETIME`. The completion routine (an APC) is not called: no APCs here.
pub extern "system" fn SetWaitableTimer(
    handle: usize,
    due: *const i64,
    period_ms: i32,
    _routine: usize,
    _argument: usize,
    _resume: i32,
) -> i32 {
    let Some(o) = with_kind(handle, |k| matches!(k, Kind::Timer { .. })) else { return 0 };
    if due.is_null() {
        set_last_error(INVALID_PARAMETER);
        return 0;
    }
    // SAFETY: the caller's due time.
    let due = unsafe { due.read() };
    let from_now_ns = if due < 0 {
        due.unsigned_abs() * 100
    } else {
        (due as u64).saturating_sub(crate::time::filetime_now()) * 100
    };
    let w = world();
    let st = o.st(&w);
    st.signaled = false;
    st.due = Some(sys::monotonic_ns() + from_now_ns);
    st.period = u64::from(period_ms.max(0) as u32) * 1_000_000;
    // Waiters recompute their deadline from the new due time.
    o.wake(&w);
    1
}

pub extern "system" fn SetWaitableTimerEx(
    handle: usize,
    due: *const i64,
    period_ms: i32,
    routine: usize,
    argument: usize,
    _context: usize,
    _tolerable_delay: u32,
) -> i32 {
    SetWaitableTimer(handle, due, period_ms, routine, argument, 0)
}

pub extern "system" fn CancelWaitableTimer(handle: usize) -> i32 {
    let Some(o) = with_kind(handle, |k| matches!(k, Kind::Timer { .. })) else { return 0 };
    let w = world();
    o.st(&w).due = None;
    1
}

/// `DUPLICATE_CLOSE_SOURCE` (1). Only handles of this process exist.
#[unsafe(no_mangle)]
pub extern "system" fn DuplicateHandle(
    _source_process: *mut libc::c_void,
    source: *mut libc::c_void,
    _target_process: *mut libc::c_void,
    target: *mut *mut libc::c_void,
    _access: u32,
    _inherit: i32,
    options: u32,
) -> i32 {
    let source = source as usize;
    let duplicate = match sunset_linux_core::classify(source) {
        // A real handle to this thread, as Windows makes of the pseudo one.
        HandleKind::CurrentThread => Some(sunset_linux_core::insert(crate::thread::current_obj(), "thread")),
        _ => sunset_linux_core::duplicate(source),
    };
    let Some(duplicate) = duplicate else {
        set_last_error(INVALID_HANDLE);
        return 0;
    };
    if options & 1 != 0 {
        sunset_linux_core::close(source);
    }
    if !target.is_null() {
        // SAFETY: the caller's out pointer.
        unsafe { target.write(duplicate as *mut libc::c_void) };
    }
    1
}

extern "system" fn close_handle(handle: usize) -> i32 {
    sunset_linux_core::CloseHandle(handle as *mut libc::c_void)
}

pub(crate) fn exports() -> Vec<Export> {
    type P = *const libc::c_void;
    vec![
        (CORE, "WaitForSingleObject", win64!(WaitForSingleObject; fn(h: *mut libc::c_void, ms: u32) -> u32)),
        (CORE, "WaitForSingleObjectEx", win64!(WaitForSingleObjectEx; fn(h: usize, ms: u32, a: i32) -> u32)),
        (CORE, "WaitForMultipleObjects", win64!(WaitForMultipleObjects; fn(n: u32, h: *const usize, all: i32, ms: u32) -> u32)),
        (
            CORE,
            "WaitForMultipleObjectsEx",
            win64!(WaitForMultipleObjectsEx; fn(n: u32, h: *const usize, all: i32, ms: u32, a: i32) -> u32),
        ),
        (CORE, "SignalObjectAndWait", win64!(SignalObjectAndWait; fn(s: usize, w: usize, ms: u32, a: i32) -> u32)),
        (NT, "NtWaitForSingleObject", win64!(NtWaitForSingleObject; fn(h: usize, a: u8, t: *const i64) -> u32)),
        (CORE, "CreateEventW", win64!(CreateEventW; fn(a: P, m: i32, i: i32, n: *const u16) -> *mut libc::c_void)),
        (CORE, "CreateEventA", win64!(CreateEventA; fn(a: P, m: i32, i: i32, n: *const u8) -> usize)),
        (CORE, "CreateEventExW", win64!(CreateEventExW; fn(a: P, n: *const u16, f: u32, x: u32) -> usize)),
        (CORE, "CreateEventExA", win64!(CreateEventExA; fn(a: P, n: *const u8, f: u32, x: u32) -> usize)),
        (CORE, "OpenEventW", win64!(OpenEventW; fn(a: u32, i: i32, n: *const u16) -> usize)),
        (CORE, "OpenEventA", win64!(OpenEventA; fn(a: u32, i: i32, n: *const u8) -> usize)),
        (CORE, "SetEvent", win64!(SetEvent; fn(h: *mut libc::c_void) -> i32)),
        (CORE, "ResetEvent", win64!(ResetEvent; fn(h: *mut libc::c_void) -> i32)),
        (CORE, "PulseEvent", win64!(PulseEvent; fn(h: usize) -> i32)),
        (CORE, "CreateMutexW", win64!(CreateMutexW; fn(a: P, o: i32, n: *const u16) -> *mut libc::c_void)),
        (CORE, "CreateMutexA", win64!(CreateMutexA; fn(a: P, o: i32, n: *const u8) -> usize)),
        (CORE, "CreateMutexExW", win64!(CreateMutexExW; fn(a: P, n: *const u16, f: u32, x: u32) -> usize)),
        (CORE, "CreateMutexExA", win64!(CreateMutexExA; fn(a: P, n: *const u8, f: u32, x: u32) -> usize)),
        (CORE, "OpenMutexW", win64!(OpenMutexW; fn(a: u32, i: i32, n: *const u16) -> usize)),
        (CORE, "ReleaseMutex", win64!(ReleaseMutex; fn(h: *mut libc::c_void) -> i32)),
        (CORE, "CreateSemaphoreW", win64!(CreateSemaphoreW; fn(a: P, i: i32, m: i32, n: *const u16) -> usize)),
        (CORE, "CreateSemaphoreA", win64!(CreateSemaphoreA; fn(a: P, i: i32, m: i32, n: *const u8) -> usize)),
        (
            CORE,
            "CreateSemaphoreExW",
            win64!(CreateSemaphoreExW; fn(a: P, i: i32, m: i32, n: *const u16, f: u32, x: u32) -> usize),
        ),
        (CORE, "OpenSemaphoreW", win64!(OpenSemaphoreW; fn(a: u32, i: i32, n: *const u16) -> usize)),
        (CORE, "ReleaseSemaphore", win64!(ReleaseSemaphore; fn(h: usize, n: i32, p: *mut i32) -> i32)),
        (CORE, "CreateWaitableTimerW", win64!(CreateWaitableTimerW; fn(a: P, m: i32, n: *const u16) -> usize)),
        (CORE, "CreateWaitableTimerExW", win64!(CreateWaitableTimerExW; fn(a: P, n: *const u16, f: u32, x: u32) -> usize)),
        (
            CORE,
            "SetWaitableTimer",
            win64!(SetWaitableTimer; fn(h: usize, d: *const i64, p: i32, r: usize, a: usize, s: i32) -> i32),
        ),
        (
            CORE,
            "SetWaitableTimerEx",
            win64!(SetWaitableTimerEx; fn(h: usize, d: *const i64, p: i32, r: usize, a: usize, c: usize, t: u32) -> i32),
        ),
        (CORE, "CancelWaitableTimer", win64!(CancelWaitableTimer; fn(h: usize) -> i32)),
        (
            CORE,
            "DuplicateHandle",
            win64!(DuplicateHandle; fn(sp: *mut libc::c_void, s: *mut libc::c_void, tp: *mut libc::c_void, t: *mut *mut libc::c_void, a: u32, i: i32, o: u32) -> i32),
        ),
        (NT, "NtClose", win64!(close_handle; fn(h: usize) -> i32)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn h(x: usize) -> *mut libc::c_void {
        x as *mut libc::c_void
    }

    #[test]
    fn an_auto_reset_event_releases_one_waiter_per_set() {
        let e = CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) as usize;
        assert_eq!(WaitForSingleObject(h(e), 0), WAIT_TIMEOUT);
        let woke = Arc::new(AtomicU32::new(0));
        let threads: Vec<_> = (0..2)
            .map(|_| {
                let woke = woke.clone();
                std::thread::spawn(move || {
                    if WaitForSingleObject(h(e), 2000) == WAIT_OBJECT_0 {
                        woke.fetch_add(1, Ordering::SeqCst);
                    }
                })
            })
            .collect();
        std::thread::sleep(Duration::from_millis(50));
        SetEvent(h(e));
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(woke.load(Ordering::SeqCst), 1, "one set, one waiter released");
        SetEvent(h(e));
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(woke.load(Ordering::SeqCst), 2);
        assert_eq!(WaitForSingleObject(h(e), 0), WAIT_TIMEOUT, "taken by the second waiter");
        sunset_linux_core::close(e);
    }

    #[test]
    fn a_manual_reset_event_stays_set() {
        let e = CreateEventExW(std::ptr::null(), std::ptr::null(), 1 | 2, 0);
        assert_eq!(WaitForSingleObject(h(e), 0), WAIT_OBJECT_0);
        assert_eq!(WaitForSingleObject(h(e), 0), WAIT_OBJECT_0);
        ResetEvent(h(e));
        let start = Instant::now();
        assert_eq!(WaitForSingleObject(h(e), 30), WAIT_TIMEOUT);
        assert!(start.elapsed() >= Duration::from_millis(29));
        sunset_linux_core::close(e);
    }

    #[test]
    fn mutexes_are_recursive_owned_and_abandoned() {
        let m = CreateMutexW(std::ptr::null(), 1, std::ptr::null()) as usize;
        assert_eq!(WaitForSingleObject(h(m), 0), WAIT_OBJECT_0, "the owner takes it again");
        assert_eq!(ReleaseMutex(h(m)), 1);
        std::thread::spawn(move || {
            assert_eq!(WaitForSingleObject(h(m), 0), WAIT_TIMEOUT);
            assert_eq!(ReleaseMutex(h(m)), 0, "not the owner");
        })
        .join()
        .unwrap();
        assert_eq!(ReleaseMutex(h(m)), 1);
        // A thread that ends holding it abandons it.
        std::thread::spawn(move || {
            assert_eq!(WaitForSingleObject(h(m), 0), WAIT_OBJECT_0);
            abandon_mutexes(sys::gettid());
        })
        .join()
        .unwrap();
        assert_eq!(WaitForSingleObject(h(m), 0), WAIT_ABANDONED_0);
        assert_eq!(ReleaseMutex(h(m)), 1);
        sunset_linux_core::close(m);
    }

    #[test]
    fn semaphores_count_and_refuse_past_the_maximum() {
        let s = CreateSemaphoreW(std::ptr::null(), 1, 2, std::ptr::null());
        assert_eq!(WaitForSingleObject(h(s), 0), WAIT_OBJECT_0);
        assert_eq!(WaitForSingleObject(h(s), 0), WAIT_TIMEOUT);
        let mut previous = -1;
        assert_eq!(ReleaseSemaphore(s, 2, &mut previous), 1);
        assert_eq!(previous, 0);
        assert_eq!(ReleaseSemaphore(s, 1, &mut previous), 0, "past the maximum");
        sunset_linux_core::close(s);
    }

    #[test]
    fn wait_all_takes_all_or_none() {
        let a = CreateEventW(std::ptr::null(), 0, 1, std::ptr::null()) as usize;
        let b = CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) as usize;
        assert_eq!(WaitForMultipleObjects(2, [a, b].as_ptr(), 1, 0), WAIT_TIMEOUT);
        assert_eq!(WaitForSingleObject(h(a), 0), WAIT_OBJECT_0, "a was not taken by the failed wait-all");
        SetEvent(h(a));
        SetEvent(h(b));
        assert_eq!(WaitForMultipleObjects(2, [a, b].as_ptr(), 1, 0), WAIT_OBJECT_0);
        assert_eq!(WaitForMultipleObjects(2, [a, b].as_ptr(), 0, 0), WAIT_TIMEOUT);
        SetEvent(h(b));
        assert_eq!(WaitForMultipleObjects(2, [a, b].as_ptr(), 0, 0), WAIT_OBJECT_0 + 1);
        assert_eq!(WaitForMultipleObjects(2, [a, a].as_ptr(), 1, 0), WAIT_FAILED, "duplicates in wait-all");
        sunset_linux_core::close(a);
        sunset_linux_core::close(b);
    }

    #[test]
    fn named_objects_are_shared() {
        let name: Vec<u16> = "sunset-linux-test-event".encode_utf16().chain([0]).collect();
        let a = CreateEventW(std::ptr::null(), 1, 0, name.as_ptr()) as usize;
        let b = CreateEventW(std::ptr::null(), 1, 0, name.as_ptr()) as usize;
        assert_eq!(sunset_linux_core::last_error(), ALREADY_EXISTS);
        assert_ne!(a, b);
        SetEvent(h(a));
        assert_eq!(WaitForSingleObject(h(b), 0), WAIT_OBJECT_0);
        let c = OpenEventW(0, 0, name.as_ptr());
        assert_eq!(WaitForSingleObject(h(c), 0), WAIT_OBJECT_0);
        for x in [a, b, c] {
            sunset_linux_core::close(x);
        }
    }

    #[test]
    fn a_waitable_timer_fires_at_its_due_time() {
        let t = CreateWaitableTimerW(std::ptr::null(), 0, std::ptr::null());
        let due: i64 = -20 * 10_000; // 20 ms from now
        assert_eq!(SetWaitableTimer(t, &due, 0, 0, 0, 0), 1);
        let start = Instant::now();
        assert_eq!(WaitForSingleObject(h(t), 1000), WAIT_OBJECT_0);
        let took = start.elapsed();
        assert!(took >= Duration::from_millis(19) && took < Duration::from_millis(500), "{took:?}");
        assert_eq!(WaitForSingleObject(h(t), 0), WAIT_TIMEOUT, "a synchronization timer is taken");
        sunset_linux_core::close(t);
    }

    #[test]
    fn an_eventfd_handle_waits_until_readable_and_takes_a_unit() {
        // SAFETY: a fresh eventfd of ours, semaphore mode, count 0.
        let fd = unsafe { libc::eventfd(0, libc::EFD_SEMAPHORE | libc::EFD_NONBLOCK) };
        let handle = sunset_linux_core::fd_handle(fd);
        assert_eq!(WaitForSingleObject(h(handle), 20), WAIT_TIMEOUT);
        let one = 1u64;
        // SAFETY: eight bytes to our eventfd.
        unsafe { libc::write(fd, (&one as *const u64).cast(), 8) };
        assert_eq!(WaitForSingleObject(h(handle), 1000), WAIT_OBJECT_0);
        assert_eq!(WaitForSingleObject(h(handle), 0), WAIT_TIMEOUT, "the unit was taken");
        let e = CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) as usize;
        let writer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            // SAFETY: as above.
            unsafe { libc::write(fd, (&one as *const u64).cast(), 8) };
        });
        assert_eq!(WaitForMultipleObjects(2, [e, handle].as_ptr(), 0, 2000), WAIT_OBJECT_0 + 1);
        writer.join().unwrap();
        sunset_linux_core::close(e);
        sunset_linux_core::close(handle);
    }

    #[test]
    fn a_child_process_handle_is_signalled_when_it_ends() {
        let child = std::process::Command::new("sleep").arg("0.05").spawn().unwrap();
        let handle = sunset_linux_core::insert(Arc::new(Mutex::new(child)), "process");
        assert_eq!(WaitForSingleObject(h(handle), 0), WAIT_TIMEOUT);
        assert_eq!(WaitForSingleObject(h(handle), 5000), WAIT_OBJECT_0);
        assert_eq!(WaitForSingleObject(h(handle), 0), WAIT_OBJECT_0, "stays signalled");
        sunset_linux_core::close(handle);
    }

    #[test]
    fn duplicates_wait_on_the_same_object() {
        let e = CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) as usize;
        let mut d = std::ptr::null_mut();
        assert_eq!(DuplicateHandle(h(usize::MAX), h(e), h(usize::MAX), &mut d, 0, 0, 2), 1);
        SetEvent(h(e));
        assert_eq!(WaitForSingleObject(d, 0), WAIT_OBJECT_0);
        sunset_linux_core::close(e);
        sunset_linux_core::close(d as usize);
        assert_eq!(WaitForSingleObject(h(e), 0), WAIT_FAILED, "a closed handle");
    }
}
