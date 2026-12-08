//! The locks title code keeps in its own memory: critical sections, SRW
//! locks, condition variables, one-time initialisation, `WaitOnAddress`, and
//! interlocked singly linked lists.
//!
//! Each lives in the title's structure, laid out as Windows lays it out, and
//! sleeps on a futex inside it:
//! - `CRITICAL_SECTION` (40 bytes) keeps Windows XP's protocol on its own
//!   fields (`LockCount` -1 when free, `OwningThread`, `RecursionCount`), the
//!   one code that peeks at them understands; its `LockSemaphore` word is the
//!   futex counter waiters take turns on.
//! - `SRWLOCK` and `CONDITION_VARIABLE` are one pointer each, zero when
//!   initialised: the lock is Rust std's futex reader-writer lock
//!   (`library/std/src/sys/sync/rwlock/futex.rs`: state in the low half, the
//!   writers' notification counter in the high half), the condition variable
//!   a sequence counter.
//! - `WaitOnAddress` compares any 1, 2, 4 or 8 bytes, which a futex cannot,
//!   so waiters park in a table hashed by address, each on a word of its own.
//! - `SLIST_HEADER` is the 16-byte x64 form (depth and sequence, then the
//!   first entry shifted by 4), changed with `cmpxchg16b`.

use std::sync::atomic::{AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::sys::{self, Deadline};
use crate::teb::set_last_error;
use crate::{CORE, Export, NT, win64};

const ERROR_TIMEOUT: u32 = 1460;

// ---- Critical sections -----------------------------------------------------

/// `RTL_CRITICAL_SECTION`.
#[repr(C)]
pub struct CriticalSection {
    debug_info: AtomicUsize,
    lock_count: AtomicI32,
    recursion_count: AtomicI32,
    owning_thread: AtomicUsize,
    /// The low half is the futex counter of turns handed to waiters.
    lock_semaphore: AtomicUsize,
    spin_count: AtomicUsize,
}

const _: () = assert!(size_of::<CriticalSection>() == 40);

impl CriticalSection {
    fn turns(&self) -> &AtomicU32 {
        // SAFETY: the low four bytes of an aligned 8-byte atomic (little endian).
        unsafe { &*(self.lock_semaphore.as_ptr() as *const AtomicU32) }
    }

    fn take_turn(&self) {
        let turns = self.turns();
        loop {
            let n = turns.load(Ordering::Acquire);
            if n > 0 {
                if turns.compare_exchange(n, n - 1, Ordering::Acquire, Ordering::Relaxed).is_ok() {
                    return;
                }
            } else {
                sys::futex_wait(turns, 0, Deadline::NEVER);
            }
        }
    }

    fn give_turn(&self) {
        self.turns().fetch_add(1, Ordering::Release);
        sys::futex_wake(self.turns(), 1);
    }
}

/// # Safety
/// `cs` is the title's critical section.
pub unsafe extern "system" fn InitializeCriticalSection(cs: *mut CriticalSection) {
    // SAFETY: forwarded from the caller.
    unsafe { InitializeCriticalSectionEx(cs, 0, 0) };
}

/// # Safety
/// `cs` is the title's critical section.
pub unsafe extern "system" fn InitializeCriticalSectionAndSpinCount(cs: *mut CriticalSection, spin: u32) -> i32 {
    // SAFETY: forwarded from the caller.
    unsafe { InitializeCriticalSectionEx(cs, spin, 0) }
}

/// # Safety
/// `cs` is the title's critical section.
pub unsafe extern "system" fn InitializeCriticalSectionEx(cs: *mut CriticalSection, spin: u32, _flags: u32) -> i32 {
    if cs.is_null() {
        return 0;
    }
    // SAFETY: the caller's structure, not in use yet.
    unsafe {
        cs.write(CriticalSection {
            // No debug information (what Windows 8 and later leave by default).
            debug_info: AtomicUsize::new(usize::MAX),
            lock_count: AtomicI32::new(-1),
            recursion_count: AtomicI32::new(0),
            owning_thread: AtomicUsize::new(0),
            lock_semaphore: AtomicUsize::new(0),
            spin_count: AtomicUsize::new(spin as usize & 0x00FF_FFFF),
        })
    };
    1
}

/// # Safety
/// `cs` is an initialised critical section.
pub unsafe extern "system" fn EnterCriticalSection(cs: *mut CriticalSection) {
    // SAFETY: forwarded from the caller.
    let cs = unsafe { &*cs };
    let me = sys::gettid() as usize;
    if cs.lock_count.fetch_add(1, Ordering::Acquire) == -1 {
        cs.owning_thread.store(me, Ordering::Relaxed);
        cs.recursion_count.store(1, Ordering::Relaxed);
    } else if cs.owning_thread.load(Ordering::Relaxed) == me {
        cs.recursion_count.fetch_add(1, Ordering::Relaxed);
    } else {
        cs.take_turn();
        cs.owning_thread.store(me, Ordering::Relaxed);
        cs.recursion_count.store(1, Ordering::Relaxed);
    }
}

/// # Safety
/// `cs` is an initialised critical section.
pub unsafe extern "system" fn TryEnterCriticalSection(cs: *mut CriticalSection) -> i32 {
    // SAFETY: forwarded from the caller.
    let cs = unsafe { &*cs };
    let me = sys::gettid() as usize;
    if cs.lock_count.compare_exchange(-1, 0, Ordering::Acquire, Ordering::Relaxed).is_ok() {
        cs.owning_thread.store(me, Ordering::Relaxed);
        cs.recursion_count.store(1, Ordering::Relaxed);
        1
    } else if cs.owning_thread.load(Ordering::Relaxed) == me {
        cs.lock_count.fetch_add(1, Ordering::Relaxed);
        cs.recursion_count.fetch_add(1, Ordering::Relaxed);
        1
    } else {
        0
    }
}

/// # Safety
/// `cs` is a critical section the calling thread holds.
pub unsafe extern "system" fn LeaveCriticalSection(cs: *mut CriticalSection) {
    // SAFETY: forwarded from the caller.
    let cs = unsafe { &*cs };
    if cs.recursion_count.fetch_sub(1, Ordering::Relaxed) > 1 {
        cs.lock_count.fetch_sub(1, Ordering::Release);
        return;
    }
    cs.owning_thread.store(0, Ordering::Relaxed);
    if cs.lock_count.fetch_sub(1, Ordering::Release) > 0 {
        cs.give_turn();
    }
}

/// # Safety
/// `cs` is a critical section nobody holds or waits for.
pub unsafe extern "system" fn DeleteCriticalSection(cs: *mut CriticalSection) {
    if !cs.is_null() {
        // SAFETY: the caller's structure, out of use.
        unsafe { std::ptr::write_bytes(cs as *mut u8, 0, size_of::<CriticalSection>()) };
    }
}

/// # Safety
/// `cs` is an initialised critical section.
pub unsafe extern "system" fn SetCriticalSectionSpinCount(cs: *mut CriticalSection, spin: u32) -> u32 {
    // SAFETY: forwarded from the caller.
    unsafe { (*cs).spin_count.swap(spin as usize, Ordering::Relaxed) as u32 }
}

// ---- SRW locks (Rust std's futex RwLock) ------------------------------------

const READ_LOCKED: u32 = 1;
const MASK: u32 = (1 << 30) - 1;
const WRITE_LOCKED: u32 = MASK;
const MAX_READERS: u32 = MASK - 1;
const READERS_WAITING: u32 = 1 << 30;
const WRITERS_WAITING: u32 = 1 << 31;

fn is_unlocked(state: u32) -> bool {
    state & MASK == 0
}
fn is_write_locked(state: u32) -> bool {
    state & MASK == WRITE_LOCKED
}
fn has_readers_waiting(state: u32) -> bool {
    state & READERS_WAITING != 0
}
fn has_writers_waiting(state: u32) -> bool {
    state & WRITERS_WAITING != 0
}
fn is_read_lockable(state: u32) -> bool {
    state & MASK < MAX_READERS && !has_readers_waiting(state) && !has_writers_waiting(state)
}

/// `SRWLOCK`: one pointer, zero when free.
#[repr(transparent)]
pub struct SrwLock(AtomicU64);

impl SrwLock {
    fn state(&self) -> &AtomicU32 {
        // SAFETY: the low half of an aligned 8-byte atomic.
        unsafe { &*(self.0.as_ptr() as *const AtomicU32) }
    }
    fn writer_notify(&self) -> &AtomicU32 {
        // SAFETY: the high half of an aligned 8-byte atomic.
        unsafe { &*((self.0.as_ptr() as *const AtomicU32).add(1)) }
    }

    pub fn try_read(&self) -> bool {
        self.state()
            .fetch_update(Ordering::Acquire, Ordering::Relaxed, |s| is_read_lockable(s).then(|| s + READ_LOCKED))
            .is_ok()
    }

    pub fn read(&self) {
        let state = self.state().load(Ordering::Relaxed);
        if !is_read_lockable(state)
            || self.state().compare_exchange_weak(state, state + READ_LOCKED, Ordering::Acquire, Ordering::Relaxed).is_err()
        {
            self.read_contended();
        }
    }

    pub fn read_unlock(&self) {
        let state = self.state().fetch_sub(READ_LOCKED, Ordering::Release) - READ_LOCKED;
        if is_unlocked(state) && has_writers_waiting(state) {
            self.wake_writer_or_readers(state);
        }
    }

    fn read_contended(&self) {
        let mut state = self.spin_read();
        loop {
            if is_read_lockable(state) {
                match self.state().compare_exchange_weak(state, state + READ_LOCKED, Ordering::Acquire, Ordering::Relaxed) {
                    Ok(_) => return,
                    Err(s) => {
                        state = s;
                        continue;
                    }
                }
            }
            if !has_readers_waiting(state) {
                if let Err(s) =
                    self.state().compare_exchange(state, state | READERS_WAITING, Ordering::Relaxed, Ordering::Relaxed)
                {
                    state = s;
                    continue;
                }
            }
            sys::futex_wait(self.state(), state | READERS_WAITING, Deadline::NEVER);
            state = self.spin_read();
        }
    }

    pub fn try_write(&self) -> bool {
        self.state()
            .fetch_update(Ordering::Acquire, Ordering::Relaxed, |s| is_unlocked(s).then(|| s + WRITE_LOCKED))
            .is_ok()
    }

    pub fn write(&self) {
        if self.state().compare_exchange_weak(0, WRITE_LOCKED, Ordering::Acquire, Ordering::Relaxed).is_err() {
            self.write_contended();
        }
    }

    pub fn write_unlock(&self) {
        let state = self.state().fetch_sub(WRITE_LOCKED, Ordering::Release) - WRITE_LOCKED;
        if has_writers_waiting(state) || has_readers_waiting(state) {
            self.wake_writer_or_readers(state);
        }
    }

    fn write_contended(&self) {
        let mut state = self.spin_write();
        let mut other_writers_waiting = 0;
        loop {
            if is_unlocked(state) {
                match self.state().compare_exchange_weak(
                    state,
                    state | WRITE_LOCKED | other_writers_waiting,
                    Ordering::Acquire,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => return,
                    Err(s) => {
                        state = s;
                        continue;
                    }
                }
            }
            if !has_writers_waiting(state) {
                if let Err(s) =
                    self.state().compare_exchange(state, state | WRITERS_WAITING, Ordering::Relaxed, Ordering::Relaxed)
                {
                    state = s;
                    continue;
                }
            }
            other_writers_waiting = WRITERS_WAITING;
            let seq = self.writer_notify().load(Ordering::Acquire);
            state = self.state().load(Ordering::Relaxed);
            if is_unlocked(state) || !has_writers_waiting(state) {
                continue;
            }
            sys::futex_wait(self.writer_notify(), seq, Deadline::NEVER);
            state = self.spin_write();
        }
    }

    fn wake_writer_or_readers(&self, mut state: u32) {
        if state == WRITERS_WAITING {
            match self.state().compare_exchange(state, 0, Ordering::Relaxed, Ordering::Relaxed) {
                Ok(_) => {
                    self.wake_writer();
                    return;
                }
                Err(s) => state = s,
            }
        }
        if state == READERS_WAITING + WRITERS_WAITING {
            if self.state().compare_exchange(state, READERS_WAITING, Ordering::Relaxed, Ordering::Relaxed).is_err() {
                return;
            }
            if self.wake_writer() {
                return;
            }
            state = READERS_WAITING;
        }
        if state == READERS_WAITING
            && self.state().compare_exchange(state, 0, Ordering::Relaxed, Ordering::Relaxed).is_ok()
        {
            sys::futex_wake(self.state(), i32::MAX);
        }
    }

    fn wake_writer(&self) -> bool {
        self.writer_notify().fetch_add(1, Ordering::Release);
        sys::futex_wake(self.writer_notify(), 1) > 0
    }

    fn spin_until(&self, f: impl Fn(u32) -> bool) -> u32 {
        let mut spin = 100;
        loop {
            let state = self.state().load(Ordering::Relaxed);
            if f(state) || spin == 0 {
                return state;
            }
            std::hint::spin_loop();
            spin -= 1;
        }
    }

    fn spin_write(&self) -> u32 {
        self.spin_until(|s| is_unlocked(s) || has_writers_waiting(s))
    }

    fn spin_read(&self) -> u32 {
        self.spin_until(|s| !is_write_locked(s) || has_readers_waiting(s) || has_writers_waiting(s))
    }
}

macro_rules! srw {
    ($name:ident, $method:ident) => {
        /// # Safety
        /// The argument is the title's `SRWLOCK`.
        pub unsafe extern "system" fn $name(lock: *mut SrwLock) {
            // SAFETY: forwarded from the caller.
            unsafe { (*lock).$method() }
        }
    };
}
srw!(AcquireSRWLockExclusive, write);
srw!(AcquireSRWLockShared, read);
srw!(ReleaseSRWLockExclusive, write_unlock);
srw!(ReleaseSRWLockShared, read_unlock);

/// # Safety
/// The title's `SRWLOCK`.
pub unsafe extern "system" fn TryAcquireSRWLockExclusive(lock: *mut SrwLock) -> u8 {
    // SAFETY: forwarded from the caller.
    u8::from(unsafe { (*lock).try_write() })
}

/// # Safety
/// The title's `SRWLOCK`.
pub unsafe extern "system" fn TryAcquireSRWLockShared(lock: *mut SrwLock) -> u8 {
    // SAFETY: forwarded from the caller.
    u8::from(unsafe { (*lock).try_read() })
}

/// # Safety
/// `lock` is the title's, not in use.
pub unsafe extern "system" fn InitializeSRWLock(lock: *mut SrwLock) {
    // SAFETY: forwarded from the caller.
    unsafe { (*lock).0.store(0, Ordering::Relaxed) };
}

// ---- Condition variables -----------------------------------------------------

/// `CONDITION_VARIABLE`: a sequence counter in the low half.
#[repr(transparent)]
pub struct CondVar(AtomicU64);

impl CondVar {
    fn seq(&self) -> &AtomicU32 {
        // SAFETY: the low half of an aligned 8-byte atomic.
        unsafe { &*(self.0.as_ptr() as *const AtomicU32) }
    }
}

/// # Safety
/// The title's `CONDITION_VARIABLE`.
pub unsafe extern "system" fn InitializeConditionVariable(cv: *mut CondVar) {
    // SAFETY: forwarded from the caller.
    unsafe { (*cv).0.store(0, Ordering::Relaxed) };
}

/// # Safety
/// The title's `CONDITION_VARIABLE`.
pub unsafe extern "system" fn WakeConditionVariable(cv: *mut CondVar) {
    // SAFETY: forwarded from the caller.
    let cv = unsafe { &*cv };
    cv.seq().fetch_add(1, Ordering::Release);
    sys::futex_wake(cv.seq(), 1);
}

/// # Safety
/// The title's `CONDITION_VARIABLE`.
pub unsafe extern "system" fn WakeAllConditionVariable(cv: *mut CondVar) {
    // SAFETY: forwarded from the caller.
    let cv = unsafe { &*cv };
    cv.seq().fetch_add(1, Ordering::Release);
    sys::futex_wake(cv.seq(), i32::MAX);
}

/// Sleeps on `cv` with `unlock` done and `relock` after; false on timeout
/// (`ERROR_TIMEOUT`).
fn sleep_on(cv: &CondVar, ms: u32, unlock: impl FnOnce(), relock: impl FnOnce()) -> bool {
    let seq = cv.seq().load(Ordering::Acquire);
    unlock();
    let deadline = Deadline::after_ms(ms);
    let woke = sys::futex_wait(cv.seq(), seq, deadline);
    relock();
    if !woke {
        set_last_error(ERROR_TIMEOUT);
    }
    woke
}

/// `CONDITION_VARIABLE_LOCKMODE_SHARED` (1): the lock is held shared.
///
/// # Safety
/// The title's condition variable and a lock it holds.
pub unsafe extern "system" fn SleepConditionVariableSRW(cv: *mut CondVar, lock: *mut SrwLock, ms: u32, flags: u32) -> i32 {
    // SAFETY: forwarded from the caller.
    let (cv, lock) = unsafe { (&*cv, &*lock) };
    let shared = flags & 1 != 0;
    let woke = sleep_on(
        cv,
        ms,
        || if shared { lock.read_unlock() } else { lock.write_unlock() },
        || if shared { lock.read() } else { lock.write() },
    );
    i32::from(woke)
}

/// The critical section is held once (Windows requires it).
///
/// # Safety
/// The title's condition variable and a critical section it holds.
pub unsafe extern "system" fn SleepConditionVariableCS(cv: *mut CondVar, cs: *mut CriticalSection, ms: u32) -> i32 {
    // SAFETY: forwarded from the caller.
    let woke = sleep_on(
        unsafe { &*cv },
        ms,
        // SAFETY: the caller holds it.
        || unsafe { LeaveCriticalSection(cs) },
        // SAFETY: as above.
        || unsafe { EnterCriticalSection(cs) },
    );
    i32::from(woke)
}

// ---- One-time initialisation ---------------------------------------------------

const INIT_ONCE_CHECK_ONLY: u32 = 1;
const INIT_ONCE_ASYNC: u32 = 2;
const INIT_ONCE_INIT_FAILED: u32 = 4;
/// States in the low two bits; a done state keeps the context above them.
const ONCE_IN_PROGRESS: u64 = 1;
const ONCE_DONE: u64 = 2;
const ONCE_ASYNC: u64 = 3;

/// `INIT_ONCE`: one pointer.
#[repr(transparent)]
pub struct InitOnce(AtomicU64);

impl InitOnce {
    fn futex(&self) -> &AtomicU32 {
        // SAFETY: the low half of an aligned 8-byte atomic.
        unsafe { &*(self.0.as_ptr() as *const AtomicU32) }
    }
}

/// `PINIT_ONCE_FN`, the title's: `BOOL fn(INIT_ONCE*, param, void** context)`.
type InitFn = unsafe extern "win64" fn(*mut InitOnce, usize, *mut usize) -> i32;

/// # Safety
/// The title's `INIT_ONCE`.
pub unsafe extern "system" fn InitOnceInitialize(once: *mut InitOnce) {
    // SAFETY: forwarded from the caller.
    unsafe { (*once).0.store(0, Ordering::Relaxed) };
}

/// # Safety
/// The title's `INIT_ONCE` and out pointers.
pub unsafe extern "system" fn InitOnceBeginInitialize(once: *mut InitOnce, flags: u32, pending: *mut i32, context: *mut usize) -> i32 {
    // SAFETY: forwarded from the caller.
    let once = unsafe { &*once };
    let put = |is_pending: bool, value: u64| {
        // SAFETY: the caller's out pointers, or null.
        unsafe {
            if !pending.is_null() {
                pending.write(i32::from(is_pending));
            }
            if !context.is_null() && !is_pending {
                context.write((value & !3) as usize);
            }
        }
    };
    loop {
        let v = once.0.load(Ordering::Acquire);
        match v & 3 {
            ONCE_DONE => {
                put(false, v);
                return 1;
            }
            _ if flags & INIT_ONCE_CHECK_ONLY != 0 => {
                set_last_error(sunset_linux_core::error::INVALID_PARAMETER);
                return 0;
            }
            0 => {
                let next = if flags & INIT_ONCE_ASYNC != 0 { ONCE_ASYNC } else { ONCE_IN_PROGRESS };
                if once.0.compare_exchange(0, next, Ordering::Acquire, Ordering::Relaxed).is_ok() {
                    put(true, 0);
                    return 1;
                }
            }
            ONCE_ASYNC if flags & INIT_ONCE_ASYNC != 0 => {
                put(true, 0);
                return 1;
            }
            _ => {
                sys::futex_wait(once.futex(), v as u32, Deadline::NEVER);
            }
        }
    }
}

/// # Safety
/// The title's `INIT_ONCE`, begun by this thread.
pub unsafe extern "system" fn InitOnceComplete(once: *mut InitOnce, flags: u32, context: usize) -> i32 {
    // SAFETY: forwarded from the caller.
    let once = unsafe { &*once };
    let next = if flags & INIT_ONCE_INIT_FAILED != 0 { 0 } else { (context as u64 & !3) | ONCE_DONE };
    let v = once.0.load(Ordering::Acquire);
    if v & 3 == ONCE_DONE && flags & INIT_ONCE_ASYNC != 0 {
        set_last_error(sunset_linux_core::error::ALREADY_EXISTS);
        return 0;
    }
    once.0.store(next, Ordering::Release);
    sys::futex_wake(once.futex(), i32::MAX);
    1
}

/// # Safety
/// The title's `INIT_ONCE`; `f` the title's callback.
pub unsafe extern "system" fn InitOnceExecuteOnce(once: *mut InitOnce, f: usize, param: usize, context: *mut usize) -> i32 {
    let mut pending = 0;
    let mut ctx = 0usize;
    // SAFETY: forwarded from the caller.
    if unsafe { InitOnceBeginInitialize(once, 0, &mut pending, &mut ctx) } == 0 {
        return 0;
    }
    if pending == 0 {
        if !context.is_null() {
            // SAFETY: the caller's out pointer.
            unsafe { context.write(ctx) };
        }
        return 1;
    }
    let mut made = 0usize;
    // SAFETY: the title's callback, with its own arguments.
    let ok = unsafe { std::mem::transmute::<usize, InitFn>(f)(once, param, &mut made) };
    // SAFETY: forwarded from the caller.
    unsafe { InitOnceComplete(once, if ok != 0 { 0 } else { INIT_ONCE_INIT_FAILED }, made) };
    if ok != 0 && !context.is_null() {
        // SAFETY: the caller's out pointer.
        unsafe { context.write(made & !3) };
    }
    ok
}

// ---- WaitOnAddress --------------------------------------------------------------

struct Parked {
    address: usize,
    word: Arc<AtomicU32>,
}

const BUCKETS: usize = 256;
static PARKING: [Mutex<Vec<Parked>>; BUCKETS] = [const { Mutex::new(Vec::new()) }; BUCKETS];

fn bucket(address: usize) -> std::sync::MutexGuard<'static, Vec<Parked>> {
    let i = (address >> 3).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> (64 - 8);
    PARKING[i % BUCKETS].lock().unwrap_or_else(|e| e.into_inner())
}

fn same(address: *const u8, compare: *const u8, size: usize) -> bool {
    // SAFETY: both point to `size` readable bytes (the caller's), read once.
    unsafe {
        match size {
            1 => (*(address as *const std::sync::atomic::AtomicU8)).load(Ordering::SeqCst) == *compare,
            2 => (*(address as *const std::sync::atomic::AtomicU16)).load(Ordering::SeqCst)
                == (compare as *const u16).read_unaligned(),
            4 => (*(address as *const AtomicU32)).load(Ordering::SeqCst) == (compare as *const u32).read_unaligned(),
            _ => (*(address as *const AtomicU64)).load(Ordering::SeqCst) == (compare as *const u64).read_unaligned(),
        }
    }
}

/// Sleeps while the `size` bytes at `address` equal those at `compare`,
/// until a wake on `address` or the timeout (false, `ERROR_TIMEOUT`).
#[unsafe(no_mangle)]
pub extern "system" fn WaitOnAddress(address: *const libc::c_void, compare: *const libc::c_void, size: usize, ms: u32) -> i32 {
    if address.is_null() || compare.is_null() || !matches!(size, 1 | 2 | 4 | 8) {
        set_last_error(sunset_linux_core::error::INVALID_PARAMETER);
        return 0;
    }
    let (at, compare) = (address as usize, compare.cast::<u8>());
    let word = Arc::new(AtomicU32::new(0));
    {
        let mut parked = bucket(at);
        if !same(address.cast(), compare, size) {
            return 1;
        }
        parked.push(Parked { address: at, word: word.clone() });
    }
    let deadline = Deadline::after_ms(ms);
    loop {
        if word.load(Ordering::Acquire) != 0 {
            return 1;
        }
        if !sys::futex_wait(&word, 0, deadline) {
            let mut parked = bucket(at);
            if let Some(i) = parked.iter().position(|p| Arc::ptr_eq(&p.word, &word)) {
                parked.swap_remove(i);
                drop(parked);
                set_last_error(ERROR_TIMEOUT);
                return 0;
            }
            // A wake came as the time ran out: it counts.
            return 1;
        }
    }
}

fn wake_address(address: usize, all: bool) {
    let mut parked = bucket(address);
    let mut i = 0;
    while i < parked.len() {
        if parked[i].address == address {
            let p = parked.remove(i);
            p.word.store(1, Ordering::Release);
            sys::futex_wake(&p.word, 1);
            if !all {
                return;
            }
        } else {
            i += 1;
        }
    }
}

pub extern "system" fn WakeByAddressSingle(address: *const libc::c_void) {
    wake_address(address as usize, false)
}

#[unsafe(no_mangle)]
pub extern "system" fn WakeByAddressAll(address: *const libc::c_void) {
    wake_address(address as usize, true)
}

// ---- Interlocked singly linked lists ----------------------------------------------

/// `SLIST_HEADER` (x64): `[depth:16 | sequence:48]`, `[flags:4 | next >> 4]`.
#[repr(C, align(16))]
pub struct SListHeader {
    low: u64,
    high: u64,
}

/// `lock cmpxchg16b`: replaces `*p` with `new` if it holds `old`; returns
/// what it held.
///
/// # Safety
/// `p` is 16-byte aligned and valid.
unsafe fn cas128(p: *mut SListHeader, old: (u64, u64), new: (u64, u64)) -> (u64, u64) {
    let (mut lo, mut hi) = old;
    // SAFETY: forwarded from the caller; rbx is saved around the instruction
    // (LLVM reserves it).
    unsafe {
        std::arch::asm!(
            "xchg {new_lo}, rbx",
            "lock cmpxchg16b xmmword ptr [{p}]",
            "mov rbx, {new_lo}",
            p = in(reg) p,
            new_lo = inout(reg) new.0 => _,
            in("rcx") new.1,
            inout("rax") lo,
            inout("rdx") hi,
            options(nostack),
        );
    }
    (lo, hi)
}

fn load(p: *mut SListHeader) -> (u64, u64) {
    // SAFETY: a no-op exchange returns the current value atomically.
    unsafe { cas128(p, (0, 0), (0, 0)) }
}

fn next_of(high: u64) -> usize {
    ((high >> 4) << 4) as usize
}

/// # Safety
/// The title's header.
pub unsafe extern "system" fn InitializeSListHead(head: *mut SListHeader) {
    // SAFETY: forwarded from the caller.
    unsafe { head.write(SListHeader { low: 0, high: 0 }) };
}

/// # Safety
/// The title's header and a 16-byte aligned entry (its first word is `Next`).
pub unsafe extern "system" fn InterlockedPushEntrySList(head: *mut SListHeader, entry: *mut usize) -> usize {
    let mut old = load(head);
    loop {
        // SAFETY: the caller's entry.
        unsafe { entry.write(next_of(old.1)) };
        let depth = (old.0 as u16).wrapping_add(1);
        let seq = (old.0 >> 16).wrapping_add(1) & ((1 << 48) - 1);
        let new = (u64::from(depth) | seq << 16, (entry as u64) | (old.1 & 0xF));
        // SAFETY: forwarded from the caller.
        let seen = unsafe { cas128(head, old, new) };
        if seen == old {
            return next_of(old.1);
        }
        old = seen;
    }
}

/// # Safety
/// The title's header.
pub unsafe extern "system" fn InterlockedPopEntrySList(head: *mut SListHeader) -> usize {
    let mut old = load(head);
    loop {
        let first = next_of(old.1);
        if first == 0 {
            return 0;
        }
        // SAFETY: an entry on the list (the title keeps them alive, as on
        // Windows, which also reads it before the exchange).
        let next = unsafe { *(first as *const usize) };
        let depth = (old.0 as u16).wrapping_sub(1);
        let seq = (old.0 >> 16).wrapping_add(1) & ((1 << 48) - 1);
        let new = (u64::from(depth) | seq << 16, next as u64 | (old.1 & 0xF));
        // SAFETY: forwarded from the caller.
        let seen = unsafe { cas128(head, old, new) };
        if seen == old {
            return first;
        }
        old = seen;
    }
}

/// # Safety
/// The title's header.
pub unsafe extern "system" fn InterlockedFlushSList(head: *mut SListHeader) -> usize {
    let mut old = load(head);
    loop {
        let first = next_of(old.1);
        if first == 0 {
            return 0;
        }
        let seq = (old.0 >> 16).wrapping_add(1) & ((1 << 48) - 1);
        // SAFETY: forwarded from the caller.
        let seen = unsafe { cas128(head, old, (seq << 16, old.1 & 0xF)) };
        if seen == old {
            return first;
        }
        old = seen;
    }
}

/// # Safety
/// The title's header.
pub unsafe extern "system" fn QueryDepthSList(head: *mut SListHeader) -> u16 {
    load(head).0 as u16
}

/// Pushes the chain `list..=end` (`count` entries) in one step.
///
/// # Safety
/// The title's header and chain.
pub unsafe extern "system" fn InterlockedPushListSListEx(head: *mut SListHeader, list: usize, end: *mut usize, count: u32) -> usize {
    let mut old = load(head);
    loop {
        // SAFETY: the chain's last entry, the caller's.
        unsafe { end.write(next_of(old.1)) };
        let depth = (old.0 as u16).wrapping_add(count as u16);
        let seq = (old.0 >> 16).wrapping_add(1) & ((1 << 48) - 1);
        let new = (u64::from(depth) | seq << 16, list as u64 | (old.1 & 0xF));
        // SAFETY: forwarded from the caller.
        let seen = unsafe { cas128(head, old, new) };
        if seen == old {
            return next_of(old.1);
        }
        old = seen;
    }
}

/// `RtlFirstEntrySList`.
///
/// # Safety
/// The title's header.
pub unsafe extern "system" fn RtlFirstEntrySList(head: *mut SListHeader) -> usize {
    next_of(load(head).1)
}

pub(crate) fn exports() -> Vec<Export> {
    type Cs = *mut CriticalSection;
    type Srw = *mut SrwLock;
    type Cv = *mut CondVar;
    type Once = *mut InitOnce;
    type Sl = *mut SListHeader;
    type V = *const libc::c_void;
    vec![
        (CORE, "InitializeCriticalSection", win64!(InitializeCriticalSection; fn(c: Cs))),
        (NT, "RtlInitializeCriticalSection", win64!(InitializeCriticalSection; fn(c: Cs))),
        (
            CORE,
            "InitializeCriticalSectionAndSpinCount",
            win64!(InitializeCriticalSectionAndSpinCount; fn(c: Cs, s: u32) -> i32),
        ),
        (CORE, "InitializeCriticalSectionEx", win64!(InitializeCriticalSectionEx; fn(c: Cs, s: u32, f: u32) -> i32)),
        (CORE, "EnterCriticalSection", win64!(EnterCriticalSection; fn(c: Cs))),
        (NT, "RtlEnterCriticalSection", win64!(EnterCriticalSection; fn(c: Cs))),
        (CORE, "TryEnterCriticalSection", win64!(TryEnterCriticalSection; fn(c: Cs) -> i32)),
        (NT, "RtlTryEnterCriticalSection", win64!(TryEnterCriticalSection; fn(c: Cs) -> i32)),
        (CORE, "LeaveCriticalSection", win64!(LeaveCriticalSection; fn(c: Cs))),
        (NT, "RtlLeaveCriticalSection", win64!(LeaveCriticalSection; fn(c: Cs))),
        (CORE, "DeleteCriticalSection", win64!(DeleteCriticalSection; fn(c: Cs))),
        (NT, "RtlDeleteCriticalSection", win64!(DeleteCriticalSection; fn(c: Cs))),
        (CORE, "SetCriticalSectionSpinCount", win64!(SetCriticalSectionSpinCount; fn(c: Cs, s: u32) -> u32)),
        (CORE, "AcquireSRWLockExclusive", win64!(AcquireSRWLockExclusive; fn(l: Srw))),
        (CORE, "AcquireSRWLockShared", win64!(AcquireSRWLockShared; fn(l: Srw))),
        (CORE, "ReleaseSRWLockExclusive", win64!(ReleaseSRWLockExclusive; fn(l: Srw))),
        (CORE, "ReleaseSRWLockShared", win64!(ReleaseSRWLockShared; fn(l: Srw))),
        (CORE, "TryAcquireSRWLockExclusive", win64!(TryAcquireSRWLockExclusive; fn(l: Srw) -> u8)),
        (CORE, "TryAcquireSRWLockShared", win64!(TryAcquireSRWLockShared; fn(l: Srw) -> u8)),
        (CORE, "InitializeSRWLock", win64!(InitializeSRWLock; fn(l: Srw))),
        (NT, "RtlAcquireSRWLockExclusive", win64!(AcquireSRWLockExclusive; fn(l: Srw))),
        (NT, "RtlAcquireSRWLockShared", win64!(AcquireSRWLockShared; fn(l: Srw))),
        (NT, "RtlReleaseSRWLockExclusive", win64!(ReleaseSRWLockExclusive; fn(l: Srw))),
        (NT, "RtlReleaseSRWLockShared", win64!(ReleaseSRWLockShared; fn(l: Srw))),
        (NT, "RtlInitializeSRWLock", win64!(InitializeSRWLock; fn(l: Srw))),
        (CORE, "InitializeConditionVariable", win64!(InitializeConditionVariable; fn(c: Cv))),
        (CORE, "WakeConditionVariable", win64!(WakeConditionVariable; fn(c: Cv))),
        (CORE, "WakeAllConditionVariable", win64!(WakeAllConditionVariable; fn(c: Cv))),
        (
            CORE,
            "SleepConditionVariableSRW",
            win64!(SleepConditionVariableSRW; fn(c: Cv, l: Srw, ms: u32, f: u32) -> i32),
        ),
        (CORE, "SleepConditionVariableCS", win64!(SleepConditionVariableCS; fn(c: Cv, s: Cs, ms: u32) -> i32)),
        (CORE, "InitOnceInitialize", win64!(InitOnceInitialize; fn(o: Once))),
        (
            CORE,
            "InitOnceBeginInitialize",
            win64!(InitOnceBeginInitialize; fn(o: Once, f: u32, p: *mut i32, c: *mut usize) -> i32),
        ),
        (CORE, "InitOnceComplete", win64!(InitOnceComplete; fn(o: Once, f: u32, c: usize) -> i32)),
        (
            CORE,
            "InitOnceExecuteOnce",
            win64!(InitOnceExecuteOnce; fn(o: Once, f: usize, p: usize, c: *mut usize) -> i32),
        ),
        (CORE, "WaitOnAddress", win64!(WaitOnAddress; fn(a: V, c: V, s: usize, ms: u32) -> i32)),
        (CORE, "WakeByAddressSingle", win64!(WakeByAddressSingle; fn(a: V))),
        (CORE, "WakeByAddressAll", win64!(WakeByAddressAll; fn(a: V))),
        (CORE, "InitializeSListHead", win64!(InitializeSListHead; fn(h: Sl))),
        (NT, "RtlInitializeSListHead", win64!(InitializeSListHead; fn(h: Sl))),
        (CORE, "InterlockedPushEntrySList", win64!(InterlockedPushEntrySList; fn(h: Sl, e: *mut usize) -> usize)),
        (NT, "RtlInterlockedPushEntrySList", win64!(InterlockedPushEntrySList; fn(h: Sl, e: *mut usize) -> usize)),
        (CORE, "InterlockedPopEntrySList", win64!(InterlockedPopEntrySList; fn(h: Sl) -> usize)),
        (NT, "RtlInterlockedPopEntrySList", win64!(InterlockedPopEntrySList; fn(h: Sl) -> usize)),
        (CORE, "InterlockedFlushSList", win64!(InterlockedFlushSList; fn(h: Sl) -> usize)),
        (NT, "RtlInterlockedFlushSList", win64!(InterlockedFlushSList; fn(h: Sl) -> usize)),
        (CORE, "QueryDepthSList", win64!(QueryDepthSList; fn(h: Sl) -> u16)),
        (NT, "RtlQueryDepthSList", win64!(QueryDepthSList; fn(h: Sl) -> u16)),
        (
            CORE,
            "InterlockedPushListSListEx",
            win64!(InterlockedPushListSListEx; fn(h: Sl, l: usize, e: *mut usize, n: u32) -> usize),
        ),
        (
            NT,
            "RtlInterlockedPushListSListEx",
            win64!(InterlockedPushListSListEx; fn(h: Sl, l: usize, e: *mut usize, n: u32) -> usize),
        ),
        (NT, "RtlFirstEntrySList", win64!(RtlFirstEntrySList; fn(h: Sl) -> usize)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    #[test]
    fn a_critical_section_is_recursive_and_exclusive() {
        let cs = Box::into_raw(Box::new(std::mem::MaybeUninit::<CriticalSection>::uninit())) as *mut CriticalSection;
        let counter = Box::into_raw(Box::new(0u64)) as usize;
        // SAFETY: our own structure throughout.
        unsafe {
            InitializeCriticalSection(cs);
            EnterCriticalSection(cs);
            EnterCriticalSection(cs);
            assert_eq!((*cs).recursion_count.load(Ordering::Relaxed), 2);
            LeaveCriticalSection(cs);
            LeaveCriticalSection(cs);
            assert_eq!((*cs).lock_count.load(Ordering::Relaxed), -1, "free again");
            let cs_addr = cs as usize;
            let threads: Vec<_> = (0..4)
                .map(|_| {
                    std::thread::spawn(move || {
                        let cs = cs_addr as *mut CriticalSection;
                        for _ in 0..10_000 {
                            EnterCriticalSection(cs);
                            let c = counter as *mut u64;
                            c.write(c.read() + 1);
                            LeaveCriticalSection(cs);
                        }
                    })
                })
                .collect();
            for t in threads {
                t.join().unwrap();
            }
            assert_eq!(*(counter as *const u64), 40_000);
            EnterCriticalSection(cs);
            let held = std::thread::spawn(move || TryEnterCriticalSection(cs_addr as *mut CriticalSection)).join().unwrap();
            assert_eq!(held, 0, "held by another thread");
            LeaveCriticalSection(cs);
            DeleteCriticalSection(cs);
        }
    }

    #[test]
    fn an_srw_lock_shares_readers_and_excludes_writers() {
        let lock: &'static SrwLock = Box::leak(Box::new(SrwLock(AtomicU64::new(0))));
        let p = lock as *const SrwLock as *mut SrwLock;
        // SAFETY: our own lock throughout.
        unsafe {
            AcquireSRWLockShared(p);
            assert_eq!(TryAcquireSRWLockShared(p), 1);
            assert_eq!(TryAcquireSRWLockExclusive(p), 0);
            ReleaseSRWLockShared(p);
            ReleaseSRWLockShared(p);
            assert_eq!(TryAcquireSRWLockExclusive(p), 1);
            assert_eq!(TryAcquireSRWLockShared(p), 0);
            ReleaseSRWLockExclusive(p);
        }
        let value: &'static AtomicU64 = Box::leak(Box::new(AtomicU64::new(0)));
        let threads: Vec<_> = (0..4)
            .map(|_| {
                let p = p as usize;
                std::thread::spawn(move || {
                    for _ in 0..5_000 {
                        // SAFETY: our own lock.
                        unsafe { AcquireSRWLockExclusive(p as *mut SrwLock) };
                        let v = value.load(Ordering::Relaxed);
                        value.store(v + 1, Ordering::Relaxed);
                        // SAFETY: held.
                        unsafe { ReleaseSRWLockExclusive(p as *mut SrwLock) };
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(value.load(Ordering::Relaxed), 20_000);
    }

    #[test]
    fn a_condition_variable_wakes_a_sleeper_and_times_out() {
        let lock: &'static SrwLock = Box::leak(Box::new(SrwLock(AtomicU64::new(0))));
        let cv: &'static CondVar = Box::leak(Box::new(CondVar(AtomicU64::new(0))));
        let ready: &'static AtomicBool = Box::leak(Box::new(AtomicBool::new(false)));
        let (l, c) = (lock as *const SrwLock as usize, cv as *const CondVar as usize);
        let sleeper = std::thread::spawn(move || {
            let (l, c) = (l as *mut SrwLock, c as *mut CondVar);
            // SAFETY: our own lock and condition variable.
            unsafe {
                AcquireSRWLockExclusive(l);
                while !ready.load(Ordering::Relaxed) {
                    assert_eq!(SleepConditionVariableSRW(c, l, 5000, 0), 1);
                }
                ReleaseSRWLockExclusive(l);
            }
        });
        std::thread::sleep(Duration::from_millis(30));
        // SAFETY: as above.
        unsafe {
            AcquireSRWLockExclusive(l as *mut SrwLock);
            ready.store(true, Ordering::Relaxed);
            ReleaseSRWLockExclusive(l as *mut SrwLock);
            WakeConditionVariable(c as *mut CondVar);
        }
        sleeper.join().unwrap();
        // SAFETY: as above.
        unsafe {
            AcquireSRWLockShared(l as *mut SrwLock);
            assert_eq!(SleepConditionVariableSRW(c as *mut CondVar, l as *mut SrwLock, 20, 1), 0);
            assert_eq!(sunset_linux_core::last_error(), ERROR_TIMEOUT);
            ReleaseSRWLockShared(l as *mut SrwLock);
        }
    }

    #[test]
    fn init_once_runs_its_function_once() {
        use std::sync::atomic::AtomicUsize;
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        extern "win64" fn init(_: *mut InitOnce, param: usize, context: *mut usize) -> i32 {
            CALLS.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(20));
            // SAFETY: the out pointer InitOnceExecuteOnce passes.
            unsafe { context.write(param << 2) };
            1
        }
        let once: &'static InitOnce = Box::leak(Box::new(InitOnce(AtomicU64::new(0))));
        let p = once as *const InitOnce as usize;
        let threads: Vec<_> = (0..4)
            .map(|_| {
                std::thread::spawn(move || {
                    let mut context = 0;
                    // SAFETY: our own INIT_ONCE and a win64 callback.
                    let ok = unsafe { InitOnceExecuteOnce(p as *mut InitOnce, init as *const () as usize, 0x10, &mut context) };
                    (ok, context)
                })
            })
            .collect();
        for t in threads {
            assert_eq!(t.join().unwrap(), (1, 0x40));
        }
        assert_eq!(CALLS.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn wait_on_address_compares_and_wakes() {
        let value: &'static AtomicU64 = Box::leak(Box::new(AtomicU64::new(5)));
        let address = value.as_ptr() as usize;
        let different = 6u64;
        // Unequal: returns at once.
        assert_eq!(WaitOnAddress(address as _, &different as *const u64 as _, 8, u32::MAX), 1);
        // Equal with a timeout.
        let same = 5u64;
        assert_eq!(WaitOnAddress(address as _, &same as *const u64 as _, 8, 20), 0);
        let waiter = std::thread::spawn(move || {
            let same = 5u64;
            while value.load(Ordering::SeqCst) == 5 {
                WaitOnAddress(address as _, &same as *const u64 as _, 8, 5000);
            }
        });
        std::thread::sleep(Duration::from_millis(20));
        value.store(7, Ordering::SeqCst);
        WakeByAddressAll(address as _);
        waiter.join().unwrap();
    }

    #[test]
    fn an_slist_pushes_and_pops_in_lifo_order() {
        #[repr(C, align(16))]
        struct Entry {
            next: usize,
            value: u32,
        }
        let head: &'static mut SListHeader = Box::leak(Box::new(SListHeader { low: 1, high: 1 }));
        let head = head as *mut SListHeader;
        let entries: Vec<&'static mut Entry> = (0..3).map(|v| Box::leak(Box::new(Entry { next: 0, value: v }))).collect();
        let addresses: Vec<usize> = entries.iter().map(|e| &**e as *const Entry as usize).collect();
        // SAFETY: our own header and entries.
        unsafe {
            InitializeSListHead(head);
            for &a in &addresses {
                InterlockedPushEntrySList(head, a as *mut usize);
            }
            assert_eq!(QueryDepthSList(head), 3);
            assert_eq!((*(InterlockedPopEntrySList(head) as *const Entry)).value, 2);
            assert_eq!(QueryDepthSList(head), 2);
            assert_eq!(InterlockedFlushSList(head), addresses[1]);
            assert_eq!(InterlockedPopEntrySList(head), 0);
        }
    }
}
