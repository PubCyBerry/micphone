//! Short messages on top of whatever window is in use: the shortcut has muted, or a phone waits to be paired.

use super::*;

const WS_EX_TOPMOST: u32 = 0x0008;
const WS_EX_TRANSPARENT: u32 = 0x0020;
const WS_EX_TOOLWINDOW: u32 = 0x0080;
const WS_EX_LAYERED: u32 = 0x0008_0000;
const WS_EX_NOACTIVATE: u32 = 0x0800_0000;
const WS_POPUP: u32 = 0x8000_0000;
const SW_SHOWNOACTIVATE: i32 = 4;
const ULW_ALPHA: u32 = 2;
const MONITOR_DEFAULTTONEAREST: u32 = 2;
const TIMER_OSD: usize = 1;

const HEIGHT: i32 = 44;
const PAD: i32 = 16;
/// Distance to the bottom of the screen, above the taskbar.
const LIFT: i32 = 56;
const SLIDE: i32 = 16;

#[repr(C)]
struct SIZE {
    cx: i32,
    cy: i32,
}

#[repr(C)]
struct BLENDFUNCTION {
    op: u8,
    flags: u8,
    alpha: u8,
    format: u8,
}

#[repr(C)]
struct MONITORINFO {
    size: u32,
    monitor: RECT,
    work: RECT,
    flags: u32,
}

#[link(name = "user32")]
extern "system" {
    fn UpdateLayeredWindow(
        hwnd: HWND, hdcDst: HDC, pptDst: *const POINT, psize: *const SIZE, hdcSrc: HDC,
        pptSrc: *const POINT, crKey: u32, pblend: *const BLENDFUNCTION, dwFlags: u32,
    ) -> i32;
    fn MonitorFromWindow(hwnd: HWND, dwFlags: u32) -> *mut c_void;
    fn GetMonitorInfoW(hMonitor: *mut c_void, lpmi: *mut MONITORINFO) -> i32;
}

struct Osd {
    hwnd: HWND,
    buffer: BackBuffer,
    motion: ToastMotion,
    last_tick: Option<Instant>,
}

static mut OSD: Osd = Osd { hwnd: null_mut(), buffer: BackBuffer::EMPTY, motion: ToastMotion::hidden(), last_tick: None };

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Message {
    Muted(bool),
    Code(u32),
}

/// Draws the message into `buffer` and returns its size.
unsafe fn draw(buffer: &mut BackBuffer, ui: &mut UiState, message: Message) -> Option<(i32, i32)> {
    let (tr, th, dpi) = (ui.tr(), ui.active_colors(), ui.dpi);
    let (tone, icon, label) = match message {
        Message::Muted(true) => (Tone::Warn, Icon::MicMuted, tr.pc_osd_muted.to_string()),
        Message::Muted(false) => (Tone::Neutral, Icon::Mic, tr.pc_osd_unmuted.to_string()),
        Message::Code(code) => (Tone::Neutral, Icon::Phone, format!("Soundlink {} {}", tr.pair_code, code_text(code))),
    };
    if buffer.mem_dc.is_null() && !buffer.ensure(null_mut(), 1, 1) {
        return None;
    }
    let s = |v| scale_dpi(v, dpi);
    let text: Vec<u16> = label.encode_utf16().collect();
    let mut size = POINT { x: 0, y: 0 };
    select_font(buffer.mem_dc, Font::Bold, &text);
    GetTextExtentPoint32W(buffer.mem_dc, text.as_ptr(), text.len() as i32, &mut size);
    let (w, h) = (s(PAD * 2 + icon_size::ENTRY + space::CONTROL_GAP) + size.x + s(2), s(HEIGHT));
    if !buffer.ensure(null_mut(), w, h) {
        return None;
    }
    SetBkMode(buffer.mem_dc, TRANSPARENT);
    let px = core::slice::from_raw_parts_mut(buffer.bits_ptr, (w * h) as usize);
    let mut cv = DibCanvas { px, w, h };
    cv.clear(th.surface);
    let look = tone.look(&th, 0.0, 0.0);
    let mut p = Painter { hdc: buffer.mem_dc, cv: &mut cv, ui, tr, th, dpi, dx: 0, dy: 0 };
    let all = Rect::new(0, 0, w, h);
    p.fill(all, look.fill, look.border, HEIGHT / 2);
    let icon_rc = Rect::new(s(PAD), 0, s(PAD + icon_size::ENTRY), h);
    p.icon(icon_rc, icon_size::ENTRY, icon, look.ink);
    let text_rc = Rect::new(icon_rc.x1 + s(space::CONTROL_GAP), 0, w - s(PAD), h);
    p.text(text_rc, &label, Font::Bold, look.ink, DT_LEFT);
    GdiFlush();
    round_off(cv.px, w, h);
    Some((w, h))
}

/// Cuts the ends to half circles. Layered windows take colors that are already multiplied by their alpha.
fn round_off(px: &mut [u32], w: i32, h: i32) {
    let r = h as f32 * 0.5;
    for y in 0..h {
        for x in 0..w {
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            let dx = (r - fx).max(fx - (w as f32 - r)).max(0.0);
            let cover = (r - (dx * dx + (fy - r) * (fy - r)).sqrt() + 0.5).clamp(0.0, 1.0);
            let p = &mut px[(y * w + x) as usize];
            let part = |shift: u32| ((((*p >> shift) & 0xFF) as f32 * cover + 0.5) as u32) << shift;
            *p = ((cover * 255.0 + 0.5) as u32) << 24 | part(16) | part(8) | part(0);
        }
    }
}

unsafe fn place(osd: &mut Osd, w: i32, h: i32, dpi: i32) {
    let mut info: MONITORINFO = core::mem::zeroed();
    info.size = core::mem::size_of::<MONITORINFO>() as u32;
    GetMonitorInfoW(MonitorFromWindow(GetForegroundWindow(), MONITOR_DEFAULTTONEAREST), &mut info);
    let shown = osd.motion.position();
    let at = POINT {
        x: (info.work.left + info.work.right - w) / 2,
        y: info.work.bottom - scale_dpi(LIFT, dpi) - h + (scale_dpi(SLIDE, dpi) as f32 * (1.0 - shown)).round() as i32,
    };
    let blend = BLENDFUNCTION { op: 0, flags: 0, alpha: (shown * 255.0) as u8, format: 1 };
    UpdateLayeredWindow(osd.hwnd, null_mut(), &at, &SIZE { cx: w, cy: h }, osd.buffer.mem_dc, &POINT { x: 0, y: 0 }, 0, &blend, ULW_ALPHA);
}

/// Shows `message` for a while. Only the thread of the main window calls this.
pub unsafe fn show(ui: &mut UiState, message: Message) {
    let osd = &mut *core::ptr::addr_of_mut!(OSD);
    if osd.hwnd.is_null() {
        let class = wide("SoundlinkOsd");
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: osd_proc,
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: GetModuleHandleW(null()),
            hIcon: null_mut(),
            hCursor: null_mut(),
            hbrBackground: null_mut(),
            lpszMenuName: null(),
            lpszClassName: class.as_ptr(),
        };
        RegisterClassW(&wc);
        let style = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
        osd.hwnd = CreateWindowExW(style, class.as_ptr(), null(), WS_POPUP, 0, 0, 0, 0, null_mut(), null_mut(), wc.hInstance, null_mut());
        if osd.hwnd.is_null() {
            return;
        }
    }
    let Some((w, h)) = draw(&mut osd.buffer, ui, message) else { return };
    osd.last_tick = Some(Instant::now());
    osd.motion.show();
    place(osd, w, h, ui.dpi);
    ShowWindow(osd.hwnd, SW_SHOWNOACTIVATE);
    SetTimer(osd.hwnd, TIMER_OSD, TIMER_FAST_MS, null());
}

unsafe extern "system" fn osd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg != WM_TIMER {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let osd = &mut *core::ptr::addr_of_mut!(OSD);
    let now = Instant::now();
    let dt = osd.last_tick.replace(now).map_or(0.0, |last| now.duration_since(last).as_secs_f32().min(0.05));
    let moving = osd.motion.step(dt);
    let dpi = UI.get().and_then(|m| m.lock().ok()).map_or(96, |g| g.dpi);
    place(osd, osd.buffer.w, osd.buffer.h, dpi);
    if !moving {
        KillTimer(hwnd, TIMER_OSD);
        ShowWindow(hwnd, SW_HIDE);
        osd.buffer.destroy();
    }
    0
}

/// Draws the message for the layout tests.
#[cfg(test)]
pub unsafe fn draw_for_test(ui: &mut UiState, message: Message, see: impl FnOnce(&[u32], i32, i32)) -> seen::Recording {
    let mut buffer = BackBuffer::EMPTY;
    let mut size = None;
    let recording = seen::record(|| size = draw(&mut buffer, ui, message));
    let (w, h) = size.expect("message drawn");
    see(core::slice::from_raw_parts(buffer.bits_ptr, (w * h) as usize), w, h);
    buffer.destroy();
    recording
}
