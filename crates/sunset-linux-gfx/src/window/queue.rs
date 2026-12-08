//! Win32's per-thread message queues: posted messages, sent messages
//! (delivered inside the receiver's `GetMessageW` or while it waits on a
//! `SendMessageW` of its own), `WM_QUIT`, timers (`WM_TIMER`) and
//! `WM_PAINT`, in Win32's order: sent messages first, then posted ones,
//! then quit, timers and paint when nothing else is waiting.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::POINT;
use windows_sys::Win32::UI::WindowsAndMessaging::{MSG, WM_MOUSEMOVE, WM_PAINT, WM_TIMER};

/// The reply slot of a sent message.
pub struct Reply {
    value: Mutex<Option<isize>>,
    done: Condvar,
}

impl Reply {
    fn new() -> Arc<Reply> {
        Arc::new(Reply { value: Mutex::new(None), done: Condvar::new() })
    }
}

/// A message sent from another thread, run by the receiver.
pub struct Sent {
    pub hwnd: usize,
    pub message: u32,
    pub wparam: usize,
    pub lparam: isize,
    /// `None`: nobody waits (`SendNotifyMessage`).
    reply: Option<(Arc<Reply>, Arc<Queue>)>,
}

/// Posted messages kept for a thread that does not read them.
const MOST_POSTED: usize = 16_384;

pub struct Timer {
    pub hwnd: usize,
    pub id: usize,
    pub period: Duration,
    pub next: Instant,
    pub callback: usize,
}

/// A posted message (`MSG` holds a raw `HWND`, which is only a number here).
#[derive(Clone, Copy)]
struct Posted(MSG);
// SAFETY: the window handle in it is a number, never dereferenced.
unsafe impl Send for Posted {}

#[derive(Default)]
struct Inner {
    posted: VecDeque<Posted>,
    sent: VecDeque<Sent>,
    quit: Option<i32>,
    timers: Vec<Timer>,
    paint: Vec<usize>,
}

/// One thread's queue.
pub struct Queue {
    pub tid: u32,
    inner: Mutex<Inner>,
    wake: Condvar,
}

static QUEUES: OnceLock<Mutex<HashMap<u32, Arc<Queue>>>> = OnceLock::new();

fn queues() -> MutexGuard<'static, HashMap<u32, Arc<Queue>>> {
    QUEUES.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

unsafe extern "C" {
    fn gettid() -> i32;
}

/// This thread's id, as `GetCurrentThreadId` and `GetWindowThreadProcessId` give it.
pub fn current_tid() -> u32 {
    thread_local! {
        static TID: u32 = {
            // SAFETY: gettid has no preconditions.
            unsafe { gettid() as u32 }
        };
    }
    TID.with(|t| *t)
}

/// The queue of thread `tid` (made on first use).
pub fn of(tid: u32) -> Arc<Queue> {
    queues()
        .entry(tid)
        .or_insert_with(|| Arc::new(Queue { tid, inner: Mutex::new(Inner::default()), wake: Condvar::new() }))
        .clone()
}

/// This thread's queue.
pub fn current() -> Arc<Queue> {
    of(current_tid())
}

/// Milliseconds since this process started (`MSG::time`).
pub fn tick() -> u32 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u32
}

/// What a message filter lets through: `hwnd` 0 is any message of the
/// thread, -1 the thread's own (no window) only; `min`/`max` 0/0 is every
/// message.
#[derive(Clone, Copy)]
pub struct Filter {
    pub hwnd: usize,
    pub min: u32,
    pub max: u32,
}

impl Filter {
    pub fn matches(&self, hwnd: usize, message: u32) -> bool {
        let window = match self.hwnd {
            0 => true,
            usize::MAX => hwnd == 0,
            h => hwnd == h || super::is_child_of(hwnd, h),
        };
        let range = (self.min == 0 && self.max == 0) || (message >= self.min && message <= self.max);
        window && range
    }
}

pub enum Got {
    Message(MSG),
    Quit(i32),
    Nothing,
}

impl Queue {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Posts `msg`; a mouse move replaces one still waiting for the same
    /// window, as Win32 merges them.
    pub fn post(&self, msg: MSG) {
        let mut inner = self.lock();
        if msg.message == WM_MOUSEMOVE
            && let Some(last) = inner.posted.back_mut()
            && last.0.message == WM_MOUSEMOVE
            && last.0.hwnd == msg.hwnd
        {
            last.0 = msg;
        } else {
            if inner.posted.len() >= MOST_POSTED {
                // A thread that never reads its queue must not grow it forever.
                inner.posted.pop_front();
            }
            inner.posted.push_back(Posted(msg));
        }
        drop(inner);
        self.wake.notify_all();
    }

    pub fn post_quit(&self, code: i32) {
        self.lock().quit = Some(code);
        self.wake.notify_all();
    }

    /// Queues a message sent from another thread; with `wait`, blocks until
    /// the receiver ran it (processing messages sent to this thread
    /// meanwhile) and returns its result.
    pub fn send(&self, hwnd: usize, message: u32, wparam: usize, lparam: isize, wait: bool) -> isize {
        let reply = wait.then(|| (Reply::new(), current()));
        let mine = reply.as_ref().map(|(r, q)| (r.clone(), q.clone()));
        self.lock().sent.push_back(Sent { hwnd, message, wparam, lparam, reply });
        self.wake.notify_all();
        let Some((reply, me)) = mine else { return 0 };
        loop {
            if let Some(value) = *reply.value.lock().unwrap_or_else(|e| e.into_inner()) {
                return value;
            }
            if me.run_sent() {
                continue;
            }
            let inner = me.lock();
            if reply.value.lock().unwrap_or_else(|e| e.into_inner()).is_some() || !inner.sent.is_empty() {
                continue;
            }
            // The receiver notifies this queue when it replies.
            drop(me.wake.wait_timeout(inner, Duration::from_millis(50)).unwrap_or_else(|e| e.into_inner()));
        }
    }

    /// Runs the messages other threads sent here; whether there were any.
    pub fn run_sent(&self) -> bool {
        let mut ran = false;
        loop {
            let next = self.lock().sent.pop_front();
            let Some(sent) = next else { return ran };
            ran = true;
            let value = super::deliver(sent.hwnd, sent.message, sent.wparam, sent.lparam);
            if let Some((reply, sender)) = sent.reply {
                *reply.value.lock().unwrap_or_else(|e| e.into_inner()) = Some(value);
                reply.done.notify_all();
                sender.wake.notify_all();
            }
        }
    }

    pub fn set_timer(&self, hwnd: usize, id: usize, period_ms: u32, callback: usize) {
        let period = Duration::from_millis(u64::from(period_ms.max(10)));
        let mut inner = self.lock();
        inner.timers.retain(|t| !(t.hwnd == hwnd && t.id == id));
        inner.timers.push(Timer { hwnd, id, period, next: Instant::now() + period, callback });
        drop(inner);
        self.wake.notify_all();
    }

    pub fn kill_timer(&self, hwnd: usize, id: usize) -> bool {
        let mut inner = self.lock();
        let before = inner.timers.len();
        inner.timers.retain(|t| !(t.hwnd == hwnd && t.id == id));
        inner.timers.len() != before
    }

    pub fn invalidate(&self, hwnd: usize) {
        let mut inner = self.lock();
        if !inner.paint.contains(&hwnd) {
            inner.paint.push(hwnd);
        }
        drop(inner);
        self.wake.notify_all();
    }

    pub fn validate(&self, hwnd: usize) {
        self.lock().paint.retain(|&h| h != hwnd);
    }

    /// Drops everything waiting for a destroyed window.
    pub fn forget(&self, hwnd: usize) {
        let mut inner = self.lock();
        inner.posted.retain(|m| m.0.hwnd as usize != hwnd);
        inner.timers.retain(|t| t.hwnd != hwnd);
        inner.paint.retain(|&h| h != hwnd);
    }

    /// `GetMessageW` (`wait`) or `PeekMessageW`: the next message the filter
    /// lets through, removed from the queue if `remove`.
    pub fn get(&self, filter: Filter, remove: bool, wait: bool) -> Got {
        loop {
            self.run_sent();
            let mut inner = self.lock();
            if !inner.sent.is_empty() {
                continue;
            }
            if let Some(at) = inner.posted.iter().position(|m| filter.matches(m.0.hwnd as usize, m.0.message)) {
                let msg = if remove { inner.posted.remove(at).expect("found above") } else { inner.posted[at] };
                return Got::Message(msg.0);
            }
            if let Some(code) = inner.quit {
                if remove {
                    inner.quit = None;
                }
                return Got::Quit(code);
            }
            let now = Instant::now();
            if let Some(timer) = inner.timers.iter_mut().find(|t| t.next <= now && filter.matches(t.hwnd, WM_TIMER)) {
                if remove {
                    timer.next = now + timer.period;
                }
                let msg = message(timer.hwnd, WM_TIMER, timer.id, timer.callback as isize);
                return Got::Message(msg);
            }
            if let Some(&hwnd) = inner.paint.iter().find(|&&h| filter.matches(h, WM_PAINT)) {
                // Stays until the window is validated (BeginPaint, DefWindowProc).
                return Got::Message(message(hwnd, WM_PAINT, 0, 0));
            }
            if !wait {
                return Got::Nothing;
            }
            let next_timer = inner.timers.iter().map(|t| t.next).min();
            let timeout = next_timer.map_or(Duration::from_millis(500), |t| t.saturating_duration_since(now)).min(Duration::from_millis(500));
            drop(self.wake.wait_timeout(inner, timeout.max(Duration::from_millis(1))).unwrap_or_else(|e| e.into_inner()));
        }
    }

    /// Whether any message is waiting (for `MsgWaitForMultipleObjects`-like callers).
    pub fn has_input(&self) -> bool {
        let inner = self.lock();
        !inner.posted.is_empty() || !inner.sent.is_empty() || inner.quit.is_some()
    }
}

/// A message stamped with the time and the cursor position.
pub fn message(hwnd: usize, message: u32, wparam: usize, lparam: isize) -> MSG {
    let (x, y) = super::cursor_position();
    MSG { hwnd: hwnd as _, message, wParam: wparam, lParam: lparam, time: tick(), pt: POINT { x, y } }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WM_USER: u32 = 0x400;

    /// Posted messages come out in order, moves merge, quit comes after them.
    #[test]
    fn posted_messages_in_order_then_quit() {
        let queue = current();
        queue.post(message(0, WM_USER, 1, 0));
        queue.post(message(0, WM_MOUSEMOVE, 0, 1));
        queue.post(message(0, WM_MOUSEMOVE, 0, 2));
        queue.post_quit(7);
        let all = Filter { hwnd: 0, min: 0, max: 0 };
        let Got::Message(first) = queue.get(all, true, false) else { panic!("first") };
        assert_eq!((first.message, first.wParam), (WM_USER, 1));
        let Got::Message(moved) = queue.get(all, true, false) else { panic!("move") };
        assert_eq!((moved.message, moved.lParam), (WM_MOUSEMOVE, 2), "the two moves merged");
        assert!(matches!(queue.get(all, true, false), Got::Quit(7)));
        assert!(matches!(queue.get(all, true, false), Got::Nothing));
    }

    /// A message sent from another thread runs on the receiving thread, and
    /// the sender gets its result.
    #[test]
    fn a_sent_message_runs_on_the_receiver_and_returns() {
        let receiver = current();
        let other = std::thread::spawn({
            let receiver = receiver.clone();
            move || receiver.send(0, WM_USER + 5, 0, 0, true)
        });
        // Not a window: deliver() answers 0 for it, on this thread.
        while !other.is_finished() {
            receiver.run_sent();
            std::thread::yield_now();
        }
        assert_eq!(other.join().unwrap(), 0);
    }

    #[test]
    fn a_timer_fires_after_its_period() {
        let queue = current();
        queue.set_timer(0, 9, 10, 0);
        let timers = Filter { hwnd: 0, min: WM_TIMER, max: WM_TIMER };
        let Got::Message(fired) = queue.get(timers, true, true) else { panic!("timer") };
        assert_eq!((fired.message, fired.wParam), (WM_TIMER, 9));
        assert!(queue.kill_timer(0, 9));
    }
}
