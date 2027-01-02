//! Frames in step with the monitor that shows the window.
//!
//! No timer matches a refresh rate: some of its frames stay for two refreshes and others are never seen. A thread
//! waits for the vertical blank of the monitor instead, whatever its rate is, and posts `WM_FRAME` after each one.

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize};
use std::thread::{self, Thread};
use std::time::Duration;

use super::*;

pub const WM_FRAME: u32 = WM_APP + 4;

/// Frames of one window. The thread runs while any window wants some.
pub struct Frames {
    hwnd: AtomicUsize,
    lively: AtomicBool,
    /// The window has not finished the last frame yet.
    posted: AtomicBool,
}

pub static MAIN: Frames = Frames::new();
pub static OSD: Frames = Frames::new();
static REFRESHED: AtomicI64 = AtomicI64::new(0);

impl Frames {
    const fn new() -> Self {
        Self { hwnd: AtomicUsize::new(0), lively: AtomicBool::new(false), posted: AtomicBool::new(false) }
    }

    pub fn follow(&self, hwnd: HWND, pace: Pace) {
        let hwnd = if pace == Pace::Still { 0 } else { hwnd as usize };
        self.lively.store(pace == Pace::Lively, Ordering::Relaxed);
        if self.hwnd.swap(hwnd, Ordering::Release) == 0 && hwnd != 0 {
            static THREAD: OnceLock<Option<Thread>> = OnceLock::new();
            let start = || thread::Builder::new().name("soundlink-frames".into()).spawn(|| unsafe { run() });
            match THREAD.get_or_init(|| start().ok().map(|t| t.thread().clone())) {
                Some(thread) => thread.unpark(),
                None => self.hwnd.store(0, Ordering::Relaxed),
            }
        }
    }

    pub fn stop(&self) {
        self.follow(null_mut(), Pace::Still);
    }

    pub fn are_on(&self) -> bool {
        self.hwnd.load(Ordering::Relaxed) != 0
    }

    /// The window has drawn its frame. Only now does it get the next one, so that there is always time for input,
    /// which Windows delivers after all messages like `WM_FRAME`.
    pub fn done(&self) {
        self.posted.store(false, Ordering::Relaxed);
    }
}

/// Time of the last refresh.
pub fn refreshed() -> i64 {
    REFRESHED.load(Ordering::Relaxed)
}

/// Nanoseconds since the first call.
pub fn now() -> i64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_nanos() as i64
}

unsafe fn run() {
    const THREAD_PRIORITY_HIGHEST: i32 = 2;
    SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    let mut monitor = Monitor::NONE;
    let mut fast = false;
    loop {
        let windows = [&MAIN, &OSD].map(|w| (w, w.hwnd.load(Ordering::Acquire) as HWND));
        let first = windows.iter().find(|(_, hwnd)| !hwnd.is_null());
        let lively = windows.iter().any(|(w, hwnd)| !hwnd.is_null() && w.lively.load(Ordering::Relaxed));
        if fast != lively {
            fast = lively;
            ask_for_fast_refresh(fast);
        }
        let Some(&(_, hwnd)) = first else {
            thread::park();
            continue;
        };
        monitor.wait(hwnd);
        REFRESHED.store(now(), Ordering::Relaxed);
        for (window, hwnd) in windows {
            if !hwnd.is_null() && !window.posted.swap(true, Ordering::Relaxed) && PostMessageW(hwnd, WM_FRAME, 0, 0) == 0 {
                window.done();
            }
        }
    }
}

/// Laptops with a dynamic refresh rate (Windows 11) are fast for as long as a program asks for it.
unsafe fn ask_for_fast_refresh(on: bool) {
    static BOOST: OnceLock<Option<unsafe extern "system" fn(i32) -> i32>> = OnceLock::new();
    let export = || dll_export(c"dcomp.dll", c"DCompositionBoostCompositorClock".as_ptr().cast());
    if let Some(boost) = BOOST.get_or_init(|| export().map(|f| core::mem::transmute(f))) {
        boost(on as i32);
    }
}

#[repr(C)]
struct MONITORINFOEXW {
    info: MONITORINFO,
    device: [u16; 32],
}

#[repr(C)]
struct D3DKMT_OPENADAPTERFROMGDIDISPLAYNAME {
    device: [u16; 32],
    adapter: u32,
    luid: [u32; 2],
    source: u32,
}

#[repr(C)]
struct D3DKMT_WAITFORVERTICALBLANKEVENT {
    adapter: u32,
    device: u32,
    source: u32,
}

/// The monitor with the largest part of a window, and its output of the graphics card.
struct Monitor {
    handle: *mut c_void,
    output: Option<D3DKMT_WAITFORVERTICALBLANKEVENT>,
    /// Waits in a row that were over at once.
    short: u32,
}

impl Monitor {
    const NONE: Self = Self { handle: null_mut(), output: None, short: 0 };

    /// Waits for the next refresh.
    unsafe fn wait(&mut self, hwnd: HWND) {
        /// For screens without an output, such as those of Remote Desktop, and while they are turned off.
        const USUAL: Duration = Duration::from_millis(16);
        let handle = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if handle != self.handle {
            self.close();
            *self = Self { handle, output: Self::open(handle), short: 0 };
        }
        let asked = Instant::now();
        let waited = self.output.as_ref().is_some_and(|output| D3DKMTWaitForVerticalBlankEvent(output) == 0);
        if !waited {
            // The output changes with the resolution and with the graphics driver.
            self.close();
        }
        self.short = if asked.elapsed() < Duration::from_micros(100) { self.short + 1 } else { 0 };
        if !waited || self.short > 2 {
            thread::sleep(USUAL);
        }
    }

    unsafe fn open(handle: *mut c_void) -> Option<D3DKMT_WAITFORVERTICALBLANKEVENT> {
        let mut monitor: MONITORINFOEXW = core::mem::zeroed();
        monitor.info.size = core::mem::size_of::<MONITORINFOEXW>() as u32;
        if GetMonitorInfoW(handle, (&raw mut monitor).cast()) == 0 {
            return None;
        }
        let mut open = D3DKMT_OPENADAPTERFROMGDIDISPLAYNAME { device: monitor.device, adapter: 0, luid: [0; 2], source: 0 };
        let opened = D3DKMTOpenAdapterFromGdiDisplayName(&mut open) == 0;
        opened.then_some(D3DKMT_WAITFORVERTICALBLANKEVENT { adapter: open.adapter, device: 0, source: open.source })
    }

    unsafe fn close(&mut self) {
        if let Some(output) = self.output.take() {
            D3DKMTCloseAdapter(&output.adapter);
        }
        self.handle = null_mut();
    }
}

#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentThread() -> *mut c_void;
    fn SetThreadPriority(thread: *mut c_void, priority: i32) -> i32;
}

#[link(name = "gdi32")]
extern "system" {
    fn D3DKMTOpenAdapterFromGdiDisplayName(open: *mut D3DKMT_OPENADAPTERFROMGDIDISPLAYNAME) -> i32;
    fn D3DKMTWaitForVerticalBlankEvent(output: *const D3DKMT_WAITFORVERTICALBLANKEVENT) -> i32;
    fn D3DKMTCloseAdapter(adapter: *const u32) -> i32;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refreshes_come_one_by_one() {
        let mut monitor = Monitor::NONE;
        let times: Vec<i64> = (0..12)
            .map(|_| {
                unsafe { monitor.wait(null_mut()) };
                now()
            })
            .collect();
        unsafe { monitor.close() };
        // No monitor has more than 600 Hz. Computers without one wait for the usual time.
        assert!(times[11] - times[0] > 18_000_000, "{times:?}");
    }
}
