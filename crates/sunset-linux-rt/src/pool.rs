//! The thread pool the title uses (`api-ms-win-core-threadpool-*`): work
//! objects, timer objects, simple callbacks, and what a callback instance can
//! ask for when it returns.
//!
//! One process pool, as Windows' default: workers are threads std starts
//! (so they get a TEB and the title images' thread notices, as Windows' pool
//! threads do), started as callbacks queue up while every worker is busy,
//! and kept. Callback environments name the default pool or one the title
//! made; both are this one (the title's census has no `CreateThreadpool`).
//! One timer thread queues timer callbacks when they fall due.
//!
//! Every callback is the title's (win64): `PTP_WORK_CALLBACK(instance,
//! context, work)`, `PTP_TIMER_CALLBACK(instance, context, timer)`,
//! `PTP_SIMPLE_CALLBACK(instance, context)`.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::{CORE, Export, win64};

/// Callbacks of one object: queued and not started, and running.
#[derive(Default)]
struct Counts {
    queued: usize,
    running: usize,
}

/// A work or timer object (`TP_WORK`, `TP_TIMER`): its pointer is what the
/// title holds.
struct Object {
    callback: usize,
    context: usize,
    timer: bool,
    counts: Mutex<Counts>,
    idle: Condvar,
    /// A timer's next due time and period.
    due: Mutex<Option<(Instant, Duration)>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

enum Job {
    Object(Arc<Object>),
    Simple { callback: usize, context: usize },
    Item { routine: usize, context: usize },
}

struct Pool {
    queue: VecDeque<Job>,
    workers: usize,
    idle: usize,
}

static POOL: Mutex<Pool> = Mutex::new(Pool { queue: VecDeque::new(), workers: 0, idle: 0 });
static WORK: Condvar = Condvar::new();
const MAX_WORKERS: usize = 64;

/// What a callback instance (`PTP_CALLBACK_INSTANCE`) asks for at its end.
#[derive(Default)]
struct Instance {
    object: Option<Arc<Object>>,
    /// `DisassociateCurrentThreadFromCallback` was called: the object no
    /// longer waits for this callback.
    left: bool,
    set_event: usize,
    release_semaphore: (usize, i32),
    release_mutex: usize,
    leave_section: usize,
    free_library: usize,
}

fn queue(job: Job) {
    let mut pool = lock(&POOL);
    pool.queue.push_back(job);
    if pool.idle == 0 && pool.workers < MAX_WORKERS {
        pool.workers += 1;
        let n = pool.workers;
        drop(pool);
        let _ = std::thread::Builder::new().name(format!("sunset-linux-pool-{n}")).spawn(worker);
    } else {
        drop(pool);
        WORK.notify_one();
    }
}

fn worker() {
    loop {
        let job = {
            let mut pool = lock(&POOL);
            loop {
                if let Some(job) = pool.queue.pop_front() {
                    break job;
                }
                pool.idle += 1;
                pool = WORK.wait(pool).unwrap_or_else(|e| e.into_inner());
                pool.idle -= 1;
            }
        };
        run(job);
    }
}

fn run(job: Job) {
    let mut instance = Instance::default();
    let at = &mut instance as *mut Instance as usize;
    // SAFETY: the title's callbacks, with their own context and the
    // instance and object pointers they expect.
    unsafe {
        match job {
            Job::Object(object) => {
                {
                    let mut counts = lock(&object.counts);
                    counts.queued -= 1;
                    counts.running += 1;
                }
                instance.object = Some(object.clone());
                type Callback = unsafe extern "win64" fn(usize, usize, usize);
                let handle = Arc::as_ptr(&object) as usize;
                std::mem::transmute::<usize, Callback>(object.callback)(at, object.context, handle);
            }
            Job::Simple { callback, context } => {
                type Callback = unsafe extern "win64" fn(usize, usize);
                std::mem::transmute::<usize, Callback>(callback)(at, context);
            }
            Job::Item { routine, context } => {
                type Routine = unsafe extern "win64" fn(usize) -> u32;
                std::mem::transmute::<usize, Routine>(routine)(context);
            }
        }
    }
    finish(&mut instance);
}

/// The end of a callback: its instance's requests, then its object hears it.
fn finish(instance: &mut Instance) {
    if instance.leave_section != 0 {
        // SAFETY: the title's critical section, held by this callback.
        unsafe { crate::locks::LeaveCriticalSection(instance.leave_section as *mut crate::locks::CriticalSection) };
    }
    if instance.release_mutex != 0 {
        crate::sync::ReleaseMutex(instance.release_mutex as *mut libc::c_void);
    }
    if instance.release_semaphore.0 != 0 {
        crate::sync::ReleaseSemaphore(instance.release_semaphore.0, instance.release_semaphore.1, std::ptr::null_mut());
    }
    if instance.set_event != 0 {
        crate::sync::SetEvent(instance.set_event as *mut libc::c_void);
    }
    if instance.free_library != 0 {
        crate::module::FreeLibrary(instance.free_library as *mut libc::c_void);
    }
    leave(instance);
}

fn leave(instance: &mut Instance) {
    if instance.left {
        return;
    }
    instance.left = true;
    if let Some(object) = instance.object.take() {
        let mut counts = lock(&object.counts);
        counts.running -= 1;
        if counts.running == 0 && counts.queued == 0 {
            object.idle.notify_all();
        }
    }
}

// ---- Objects --------------------------------------------------------------------

/// The title holds the object's address (`Arc::into_raw`).
fn new_object(callback: usize, context: usize, timer: bool) -> usize {
    let object = Arc::new(Object {
        callback,
        context,
        timer,
        counts: Mutex::new(Counts::default()),
        idle: Condvar::new(),
        due: Mutex::new(None),
    });
    Arc::into_raw(object) as usize
}

/// The object at `handle`, one more reference to it.
///
/// # Safety
/// `handle` is an object `new_object` made and not closed.
unsafe fn object(handle: usize) -> Arc<Object> {
    let raw = handle as *const Object;
    // SAFETY: forwarded from the caller.
    unsafe {
        Arc::increment_strong_count(raw);
        Arc::from_raw(raw)
    }
}

fn submit(object: &Arc<Object>) {
    lock(&object.counts).queued += 1;
    queue(Job::Object(object.clone()));
}

/// Waits for the object's callbacks to end; `cancel`: the queued ones are
/// dropped first.
fn wait_callbacks(object: &Arc<Object>, cancel: bool) {
    if cancel {
        let mut pool = lock(&POOL);
        let before = pool.queue.len();
        pool.queue.retain(|job| !matches!(job, Job::Object(o) if Arc::ptr_eq(o, object)));
        let dropped = before - pool.queue.len();
        drop(pool);
        lock(&object.counts).queued -= dropped;
    }
    let mut counts = lock(&object.counts);
    while counts.running > 0 || counts.queued > 0 {
        counts = object.idle.wait(counts).unwrap_or_else(|e| e.into_inner());
    }
}

extern "system" fn create_work(callback: usize, context: usize, _environment: usize) -> usize {
    if callback == 0 {
        crate::teb::set_last_error(sunset_linux_core::error::INVALID_PARAMETER);
        return 0;
    }
    new_object(callback, context, false)
}

extern "system" fn submit_work(work: usize) {
    // SAFETY: the title's work object.
    submit(&unsafe { object(work) });
}

extern "system" fn wait_work(work: usize, cancel: i32) {
    // SAFETY: the title's work object.
    wait_callbacks(&unsafe { object(work) }, cancel != 0);
}

/// Freed when its last callback has run (each queued callback holds it).
extern "system" fn close_object(handle: usize) {
    if handle == 0 {
        return;
    }
    // SAFETY: the title's object; its own reference goes, queued and
    // running callbacks keep theirs.
    let object = unsafe { Arc::from_raw(handle as *const Object) };
    if object.timer {
        *lock(&object.due) = None;
        TIMERS.1.notify_all();
    }
}

extern "system" fn try_submit(callback: usize, context: usize, _environment: usize) -> i32 {
    if callback == 0 {
        return 0;
    }
    queue(Job::Simple { callback, context });
    1
}

extern "system" fn queue_user_work_item(routine: usize, context: usize, _flags: u32) -> i32 {
    if routine == 0 {
        return 0;
    }
    queue(Job::Item { routine, context });
    1
}

// ---- Timers ------------------------------------------------------------------------

/// The armed timers, and the timer thread's wake-up.
static TIMERS: LazyLock<(Mutex<Vec<Arc<Object>>>, Condvar)> = LazyLock::new(|| {
    let _ = std::thread::Builder::new().name("sunset-linux-timers".into()).spawn(timer_thread);
    (Mutex::new(Vec::new()), Condvar::new())
});

fn timer_thread() {
    let (armed, wake) = &*TIMERS;
    let mut list = lock(armed);
    loop {
        let now = Instant::now();
        let mut next: Option<Instant> = None;
        let mut fire = Vec::new();
        list.retain(|t| {
            let mut due = lock(&t.due);
            match *due {
                Some((at, period)) if at <= now => {
                    fire.push(t.clone());
                    if period.is_zero() {
                        *due = None;
                        false
                    } else {
                        let at = at + period;
                        *due = Some((at, period));
                        next = Some(next.map_or(at, |n| n.min(at)));
                        true
                    }
                }
                Some((at, _)) => {
                    next = Some(next.map_or(at, |n| n.min(at)));
                    true
                }
                None => false,
            }
        });
        drop(list);
        for t in fire {
            submit(&t);
        }
        list = lock(armed);
        list = match next {
            Some(at) => wake.wait_timeout(list, at.saturating_duration_since(Instant::now())).unwrap_or_else(|e| e.into_inner()).0,
            None => wake.wait(list).unwrap_or_else(|e| e.into_inner()),
        };
    }
}

extern "system" fn create_timer(callback: usize, context: usize, _environment: usize) -> usize {
    if callback == 0 {
        crate::teb::set_last_error(sunset_linux_core::error::INVALID_PARAMETER);
        return 0;
    }
    new_object(callback, context, true)
}

/// `due`: null disarms; negative is relative (100 ns), positive an absolute
/// `FILETIME`, 0 now. `period_ms` 0 fires once.
extern "system" fn set_timer(timer: usize, due: *const i64, period_ms: u32, _window_ms: u32) {
    // SAFETY: the title's timer object.
    let t = unsafe { object(timer) };
    let at = if due.is_null() {
        None
    } else {
        // SAFETY: the title's FILETIME.
        let due = unsafe { due.read() };
        let from_now = if due < 0 {
            Duration::from_nanos(due.unsigned_abs() * 100)
        } else {
            Duration::from_nanos((due as u64).saturating_sub(crate::time::filetime_now()) * 100)
        };
        Some((Instant::now() + from_now, Duration::from_millis(u64::from(period_ms))))
    };
    *lock(&t.due) = at;
    let (armed, wake) = &*TIMERS;
    let mut list = lock(armed);
    if at.is_some() && !list.iter().any(|x| Arc::ptr_eq(x, &t)) {
        list.push(t);
    }
    drop(list);
    wake.notify_all();
}

extern "system" fn is_timer_set(timer: usize) -> i32 {
    // SAFETY: the title's timer object.
    i32::from(lock(&unsafe { object(timer) }.due).is_some())
}

extern "system" fn wait_timer(timer: usize, cancel: i32) {
    // SAFETY: the title's timer object.
    wait_callbacks(&unsafe { object(timer) }, cancel != 0);
}

// ---- Callback instances ---------------------------------------------------------------

/// # Safety
/// `instance` is the instance a running callback was given.
unsafe fn instance<'a>(instance: usize) -> &'a mut Instance {
    // SAFETY: forwarded from the caller (it lives in the worker's frame).
    unsafe { &mut *(instance as *mut Instance) }
}

/// Always: the pool starts another worker when every one is busy.
extern "system" fn callback_may_run_long(_instance: usize) -> i32 {
    1
}

extern "system" fn disassociate(i: usize) {
    // SAFETY: the running callback's instance.
    leave(unsafe { instance(i) });
}

extern "system" fn set_event_when_done(i: usize, event: usize) {
    // SAFETY: the running callback's instance.
    unsafe { instance(i) }.set_event = event;
}

extern "system" fn release_semaphore_when_done(i: usize, semaphore: usize, count: u32) {
    // SAFETY: the running callback's instance.
    unsafe { instance(i) }.release_semaphore = (semaphore, count as i32);
}

extern "system" fn release_mutex_when_done(i: usize, mutex: usize) {
    // SAFETY: the running callback's instance.
    unsafe { instance(i) }.release_mutex = mutex;
}

extern "system" fn leave_section_when_done(i: usize, section: usize) {
    // SAFETY: the running callback's instance.
    unsafe { instance(i) }.leave_section = section;
}

extern "system" fn free_library_when_done(i: usize, module: usize) {
    // SAFETY: the running callback's instance.
    unsafe { instance(i) }.free_library = module;
}

pub(crate) fn exports() -> Vec<Export> {
    vec![
        (CORE, "CreateThreadpoolWork", win64!(create_work; fn(c: usize, x: usize, e: usize) -> usize)),
        (CORE, "SubmitThreadpoolWork", win64!(submit_work; fn(w: usize))),
        (CORE, "WaitForThreadpoolWorkCallbacks", win64!(wait_work; fn(w: usize, c: i32))),
        (CORE, "CloseThreadpoolWork", win64!(close_object; fn(w: usize))),
        (CORE, "TrySubmitThreadpoolCallback", win64!(try_submit; fn(c: usize, x: usize, e: usize) -> i32)),
        (CORE, "QueueUserWorkItem", win64!(queue_user_work_item; fn(r: usize, x: usize, f: u32) -> i32)),
        (CORE, "CreateThreadpoolTimer", win64!(create_timer; fn(c: usize, x: usize, e: usize) -> usize)),
        (CORE, "SetThreadpoolTimer", win64!(set_timer; fn(t: usize, d: *const i64, p: u32, w: u32))),
        (CORE, "SetThreadpoolTimerEx", win64!(set_timer; fn(t: usize, d: *const i64, p: u32, w: u32))),
        (CORE, "IsThreadpoolTimerSet", win64!(is_timer_set; fn(t: usize) -> i32)),
        (CORE, "WaitForThreadpoolTimerCallbacks", win64!(wait_timer; fn(t: usize, c: i32))),
        (CORE, "CloseThreadpoolTimer", win64!(close_object; fn(t: usize))),
        (CORE, "CallbackMayRunLong", win64!(callback_may_run_long; fn(i: usize) -> i32)),
        (CORE, "DisassociateCurrentThreadFromCallback", win64!(disassociate; fn(i: usize))),
        (CORE, "SetEventWhenCallbackReturns", win64!(set_event_when_done; fn(i: usize, e: usize))),
        (CORE, "ReleaseSemaphoreWhenCallbackReturns", win64!(release_semaphore_when_done; fn(i: usize, s: usize, n: u32))),
        (CORE, "ReleaseMutexWhenCallbackReturns", win64!(release_mutex_when_done; fn(i: usize, m: usize))),
        (CORE, "LeaveCriticalSectionWhenCallbackReturns", win64!(leave_section_when_done; fn(i: usize, s: usize))),
        (CORE, "FreeLibraryWhenCallbackReturns", win64!(free_library_when_done; fn(i: usize, m: usize))),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

    #[test]
    fn work_runs_each_submission_and_waits_for_them() {
        static RUNS: AtomicU32 = AtomicU32::new(0);
        extern "win64" fn work(instance: usize, context: usize, _: usize) {
            assert_ne!(instance, 0);
            assert_eq!(context, 9);
            std::thread::sleep(Duration::from_millis(5));
            RUNS.fetch_add(1, Ordering::SeqCst);
        }
        let w = create_work(work as *const () as usize, 9, 0);
        for _ in 0..4 {
            submit_work(w);
        }
        wait_work(w, 0);
        assert_eq!(RUNS.load(Ordering::SeqCst), 4);
        close_object(w);
    }

    #[test]
    fn a_periodic_timer_fires_until_disarmed_and_sets_its_event() {
        static FIRED: AtomicUsize = AtomicUsize::new(0);
        static EVENT: AtomicUsize = AtomicUsize::new(0);
        extern "win64" fn tick(instance: usize, _: usize, _: usize) {
            FIRED.fetch_add(1, Ordering::SeqCst);
            set_event_when_done(instance, EVENT.load(Ordering::SeqCst));
        }
        let e = crate::sync::CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) as usize;
        EVENT.store(e, Ordering::SeqCst);
        let t = create_timer(tick as *const () as usize, 0, 0);
        let due: i64 = -10 * 10_000; // 10 ms
        set_timer(t, &due, 10, 0);
        assert_eq!(is_timer_set(t), 1);
        assert_eq!(crate::sync::WaitForSingleObject(e as *mut libc::c_void, 2000), crate::sync::WAIT_OBJECT_0);
        std::thread::sleep(Duration::from_millis(60));
        set_timer(t, std::ptr::null(), 0, 0);
        wait_timer(t, 1);
        let fired = FIRED.load(Ordering::SeqCst);
        assert!(fired >= 2, "{fired}");
        std::thread::sleep(Duration::from_millis(40));
        assert_eq!(FIRED.load(Ordering::SeqCst), fired, "disarmed");
        close_object(t);
        sunset_linux_core::close(e);
    }
}
