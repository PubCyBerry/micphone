//! Soundlink Windows 10/11 Native UI: 4 Selectable Themes, Visual-First Vector Icons,
//! Always-Resident System Tray (Minimize & Close to Tray), and High-FPS Spring Motion.
//!
//! - Persistent reusable DIB backbuffer + corner-only SDF rasterizer (<1.5 ms/frame)
//! - Adaptive 1 ms multimedia timer (`winmm.dll::timeBeginPeriod`) active ONLY during animation/streaming
//! - Always-resident tray icon with live tooltip updates, `TaskbarCreated` auto-restore, and minimize/close-to-tray
//! - Visual-first controls (vector silhouettes, morphing copy->check, spinning refresh, 4 circular theme swatches)

#![allow(non_snake_case, non_camel_case_types)]

use core::ffi::c_void;
use core::ptr::{null, null_mut};
use std::net::Ipv4Addr;
use std::process::Command;
use std::sync::atomic::Ordering;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use micphone_core::design::{approach, ease_out_cubic, radius, Rgb, Spring, ThemeColors, ThemeId};
use micphone_core::i18n::{strings, Lang, LangPref, Strings};

use crate::config::{detect_windows_ui_lang, set_windows_startup, AppConfig};
use crate::net::{
    disconnect_all_sources, disconnect_source_by_ip, list_connected_sources,
    list_discovered_phones, seed_saved_peers, send_connect_invite, set_interface_broadcasts,
    set_target_buffer_ms, toggle_source_mute, total_dropped_packets, ConnectedSourceInfo,
    DiscoveredPhone, STATE,
};
use crate::net_if::{query_local_network, HostNetworkInfo};
use crate::wasapi::{probe_virtual_loopback, WasapiEndpoint};

type HWND = *mut c_void;
type HMENU = *mut c_void;
type HICON = *mut c_void;
type HBRUSH = *mut c_void;
type HDC = *mut c_void;
type HFONT = *mut c_void;
type HBITMAP = *mut c_void;
type HGDIOBJ = *mut c_void;
type LRESULT = isize;
type WPARAM = usize;
type LPARAM = isize;

const WS_OVERLAPPED: u32 = 0x0000_0000;
const WS_CAPTION: u32 = 0x00C0_0000;
const WS_SYSMENU: u32 = 0x0008_0000;
const WS_MINIMIZEBOX: u32 = 0x0002_0000;
const WIN_STYLE: u32 = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;

const SWP_NOZORDER: u32 = 0x0004;
const SWP_NOMOVE: u32 = 0x0002;
const SWP_NOACTIVATE: u32 = 0x0010;

const WM_CREATE: u32 = 0x0001;
const WM_DESTROY: u32 = 0x0002;
const WM_CLOSE: u32 = 0x0010;
const WM_PAINT: u32 = 0x000F;
const WM_ERASEBKGND: u32 = 0x0014;
const WM_SYSCOMMAND: u32 = 0x0112;
const WM_TIMER: u32 = 0x0113;
const WM_CHAR: u32 = 0x0102;
const WM_KEYDOWN: u32 = 0x0100;
const WM_LBUTTONDOWN: u32 = 0x0201;
const WM_LBUTTONUP: u32 = 0x0202;
const WM_LBUTTONDBLCLK: u32 = 0x0203;
const WM_MOUSEMOVE: u32 = 0x0200;
const WM_MOUSELEAVE: u32 = 0x02A3;
const WM_RBUTTONUP: u32 = 0x0205;
const WM_CAPTURECHANGED: u32 = 0x0215;
const WM_SETICON: u32 = 0x0080;
const WM_DPICHANGED: u32 = 0x02E0;
const WM_APP: u32 = 0x8000;
const WM_TRAYICON: u32 = WM_APP + 1;
const WM_SHOW_EXISTING: u32 = WM_APP + 2;

const SC_MINIMIZE: usize = 0xF020;

const ICON_SMALL: usize = 0;
const ICON_BIG: usize = 1;
const IMAGE_ICON: u32 = 1;
const LR_SHARED: u32 = 0x8000;
const TME_LEAVE: u32 = 0x0002;
const APP_ICON_RES_ID: *const u16 = 1 as *const u16;

const SW_HIDE: i32 = 0;
const SW_SHOW: i32 = 5;
const SW_RESTORE: i32 = 9;

const NIM_ADD: u32 = 0x0000_0000;
const NIM_MODIFY: u32 = 0x0000_0001;
const NIM_DELETE: u32 = 0x0000_0002;
const NIF_MESSAGE: u32 = 0x0000_0001;
const NIF_ICON: u32 = 0x0000_0002;
const NIF_TIP: u32 = 0x0000_0004;

const TPM_BOTTOMALIGN: u32 = 0x0020;
const TPM_LEFTALIGN: u32 = 0x0000;
const TPM_RETURNCMD: u32 = 0x0100;
const MF_STRING: u32 = 0x0000;

const TRANSPARENT: i32 = 1;
const SRCCOPY: u32 = 0x00CC_0020;
const BI_RGB: u32 = 0;
const DIB_RGB_COLORS: u32 = 0;

const DT_SINGLELINE: u32 = 0x0020;
const DT_VCENTER: u32 = 0x0004;
const DT_CENTER: u32 = 0x0001;
const DT_LEFT: u32 = 0x0000;
const DT_RIGHT: u32 = 0x0002;
const DT_NOPREFIX: u32 = 0x0800;
const DT_END_ELLIPSIS: u32 = 0x8000;

const IDI_APPLICATION: *const u16 = 32512 as *const u16;
const IDC_HAND: *const u16 = 32649 as *const u16;
const IDC_ARROW: *const u16 = 32512 as *const u16;
const CF_UNICODETEXT: u32 = 13;
const GMEM_MOVEABLE: u32 = 0x0002;

const ID_TRAY_SHOW: usize = 201;
const ID_TRAY_MUTE: usize = 202;
const ID_TRAY_QUIT: usize = 203;
const TIMER_UI_REFRESH: usize = 1;
const TIMER_FAST_MS: u32 = 10;
const TIMER_IDLE_MS: u32 = 400;

const BASE_W: i32 = 620;
const BASE_H: i32 = 668;

#[repr(C)]
struct WNDCLASSW {
    style: u32,
    lpfnWndProc: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
    cbClsExtra: i32,
    cbWndExtra: i32,
    hInstance: *mut c_void,
    hIcon: HICON,
    hCursor: *mut c_void,
    hbrBackground: HBRUSH,
    lpszMenuName: *const u16,
    lpszClassName: *const u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct POINT {
    x: i32,
    y: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct RECT {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

impl RECT {
    #[inline]
    const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self { left, top, right, bottom }
    }
    #[inline]
    fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }
    #[inline]
    fn offset_y(self, dy: i32) -> Self {
        Self { left: self.left, top: self.top + dy, right: self.right, bottom: self.bottom + dy }
    }
    #[inline]
    fn inset(self, px: i32) -> Self {
        Self { left: self.left + px, top: self.top + px, right: self.right - px, bottom: self.bottom - px }
    }
}

#[repr(C)]
struct MSG {
    hwnd: HWND,
    message: u32,
    wParam: WPARAM,
    lParam: LPARAM,
    time: u32,
    pt: POINT,
}

#[repr(C)]
struct PAINTSTRUCT {
    hdc: HDC,
    fErase: i32,
    rcPaint: RECT,
    fRestore: i32,
    fIncUpdate: i32,
    rgbReserved: [u8; 32],
}

#[repr(C)]
struct NOTIFYICONDATAW {
    cbSize: u32,
    hWnd: HWND,
    uID: u32,
    uFlags: u32,
    uCallbackMessage: u32,
    hIcon: HICON,
    szTip: [u16; 128],
}

#[repr(C)]
struct TRACKMOUSEEVENT {
    cbSize: u32,
    dwFlags: u32,
    hwndTrack: HWND,
    dwHoverTime: u32,
}

#[repr(C)]
struct BITMAPINFOHEADER {
    biSize: u32,
    biWidth: i32,
    biHeight: i32,
    biPlanes: u16,
    biBitCount: u16,
    biCompression: u32,
    biSizeImage: u32,
    biXPelsPerMeter: i32,
    biYPelsPerMeter: i32,
    biClrUsed: u32,
    biClrImportant: u32,
}

#[repr(C)]
struct BITMAPINFO {
    bmiHeader: BITMAPINFOHEADER,
    bmiColors: [u32; 1],
}

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleW(lpModuleName: *const u16) -> *mut c_void;
    fn GlobalAlloc(uFlags: u32, dwBytes: usize) -> *mut c_void;
    fn GlobalLock(hMem: *mut c_void) -> *mut c_void;
    fn GlobalUnlock(hMem: *mut c_void) -> i32;
    fn FreeConsole() -> i32;
    fn LoadLibraryA(lpLibFileName: *const u8) -> *mut c_void;
    fn GetProcAddress(hModule: *mut c_void, lpProcName: *const u8) -> *const c_void;
}

#[link(name = "user32")]
extern "system" {
    fn RegisterClassW(lpWndClass: *const WNDCLASSW) -> u16;
    fn RegisterWindowMessageW(lpString: *const u16) -> u32;
    fn FindWindowW(lpClassName: *const u16, lpWindowName: *const u16) -> HWND;
    fn PostMessageW(hWnd: HWND, Msg: u32, wParam: WPARAM, lParam: LPARAM) -> i32;
    fn SendMessageW(hWnd: HWND, Msg: u32, wParam: WPARAM, lParam: LPARAM) -> LRESULT;
    fn TrackMouseEvent(lpEventTrack: *mut TRACKMOUSEEVENT) -> i32;
    fn SetCapture(hWnd: HWND) -> HWND;
    fn ReleaseCapture() -> i32;
    fn LoadImageW(hInst: *mut c_void, name: *const u16, imgType: u32, cx: i32, cy: i32, fuLoad: u32) -> *mut c_void;
    fn CreateWindowExW(
        dwExStyle: u32, lpClassName: *const u16, lpWindowName: *const u16, dwStyle: u32,
        X: i32, Y: i32, nWidth: i32, nHeight: i32, hWndParent: HWND, hMenu: HMENU,
        hInstance: *mut c_void, lpParam: *mut c_void,
    ) -> HWND;
    fn DefWindowProcW(hWnd: HWND, Msg: u32, wParam: WPARAM, lParam: LPARAM) -> LRESULT;
    fn ShowWindow(hWnd: HWND, nCmdShow: i32) -> i32;
    fn SetForegroundWindow(hWnd: HWND) -> i32;
    fn GetMessageW(lpMsg: *mut MSG, hWnd: HWND, wMsgFilterMin: u32, wMsgFilterMax: u32) -> i32;
    fn TranslateMessage(lpMsg: *const MSG) -> i32;
    fn DispatchMessageW(lpMsg: *const MSG) -> LRESULT;
    fn PostQuitMessage(nExitCode: i32);
    fn DestroyWindow(hWnd: HWND) -> i32;
    fn SetTimer(hWnd: HWND, nIDEvent: usize, uElapse: u32, lpTimerFunc: *const c_void) -> usize;
    fn KillTimer(hWnd: HWND, uIDEvent: usize) -> i32;
    fn InvalidateRect(hWnd: HWND, lpRect: *const RECT, bErase: i32) -> i32;
    fn BeginPaint(hWnd: HWND, lpPaint: *mut PAINTSTRUCT) -> HDC;
    fn EndPaint(hWnd: HWND, lpPaint: *const PAINTSTRUCT) -> i32;
    fn DrawTextW(hDC: HDC, lpchText: *const u16, cchText: i32, lprc: *mut RECT, format: u32) -> i32;
    fn GetClientRect(hWnd: HWND, lpRect: *mut RECT) -> i32;
    fn LoadIconW(hInstance: *mut c_void, lpIconName: *const u16) -> HICON;
    fn LoadCursorW(hInstance: *mut c_void, lpCursorName: *const u16) -> *mut c_void;
    fn SetCursor(hCursor: *mut c_void) -> *mut c_void;
    fn CreatePopupMenu() -> HMENU;
    fn AppendMenuW(hMenu: HMENU, uFlags: u32, uIDNewItem: usize, lpNewItem: *const u16) -> i32;
    fn TrackPopupMenu(hMenu: HMENU, uFlags: u32, x: i32, y: i32, nReserved: i32, hWnd: HWND, prcRect: *const RECT) -> i32;
    fn DestroyMenu(hMenu: HMENU) -> i32;
    fn GetCursorPos(lpPoint: *mut POINT) -> i32;
    fn OpenClipboard(hWndNewOwner: HWND) -> i32;
    fn EmptyClipboard() -> i32;
    fn SetClipboardData(uFormat: u32, hMem: *mut c_void) -> *mut c_void;
    fn GetClipboardData(uFormat: u32) -> *mut c_void;
    fn CloseClipboard() -> i32;
    fn GetKeyState(nVirtKey: i32) -> i16;
    fn AdjustWindowRectEx(lpRect: *mut RECT, dwStyle: u32, bMenu: i32, dwExStyle: u32) -> i32;
    fn SetWindowPos(hWnd: HWND, hWndInsertAfter: HWND, X: i32, Y: i32, cx: i32, cy: i32, uFlags: u32) -> i32;
}

#[link(name = "gdi32")]
extern "system" {
    fn CreateFontW(
        cHeight: i32, cWidth: i32, cEscapement: i32, cOrientation: i32, cWeight: i32,
        bItalic: u32, bUnderline: u32, bStrikeOut: u32, iCharSet: u32, iOutPrecision: u32,
        iClipPrecision: u32, iQuality: u32, iPitchAndFamily: u32, pszFaceName: *const u16,
    ) -> HFONT;
    fn CreateCompatibleDC(hdc: HDC) -> HDC;
    fn CreateDIBSection(
        hdc: HDC, pbmi: *const BITMAPINFO, usage: u32,
        ppvBits: *mut *mut c_void, hSection: *mut c_void, offset: u32,
    ) -> HBITMAP;
    fn SelectObject(hdc: HDC, h: HGDIOBJ) -> HGDIOBJ;
    fn DeleteDC(hdc: HDC) -> i32;
    fn DeleteObject(ho: HGDIOBJ) -> i32;
    fn BitBlt(hdc: HDC, x: i32, y: i32, cx: i32, cy: i32, hdcSrc: HDC, x1: i32, y1: i32, rop: u32) -> i32;
    fn SetBkMode(hdc: HDC, mode: i32) -> i32;
    fn SetTextColor(hdc: HDC, color: u32) -> u32;
}

#[link(name = "shell32")]
extern "system" {
    fn Shell_NotifyIconW(dwMessage: u32, lpData: *const NOTIFYICONDATAW) -> i32;
}

// ============================================================================
// High-Resolution Timer & Persistent Reusable Backbuffer
// ============================================================================

struct WinMmTimer {
    begin_fn: Option<unsafe extern "system" fn(u32) -> u32>,
    end_fn: Option<unsafe extern "system" fn(u32) -> u32>,
}

static WINMM: OnceLock<WinMmTimer> = OnceLock::new();
static mut HIRES_TIMER_ACTIVE: bool = false;
static mut WM_TASKBAR_CREATED: u32 = 0;

unsafe fn winmm_fns() -> &'static WinMmTimer {
    WINMM.get_or_init(|| {
        let m = LoadLibraryA(b"winmm.dll\0".as_ptr());
        if m.is_null() {
            return WinMmTimer { begin_fn: None, end_fn: None };
        }
        let pb = GetProcAddress(m, b"timeBeginPeriod\0".as_ptr());
        let pe = GetProcAddress(m, b"timeEndPeriod\0".as_ptr());
        WinMmTimer {
            begin_fn: if pb.is_null() { None } else { Some(core::mem::transmute(pb)) },
            end_fn: if pe.is_null() { None } else { Some(core::mem::transmute(pe)) },
        }
    })
}

unsafe fn set_hires_timer(enable: bool) {
    if enable == HIRES_TIMER_ACTIVE {
        return;
    }
    let fns = winmm_fns();
    if enable {
        if let Some(f) = fns.begin_fn {
            let _ = f(1);
            HIRES_TIMER_ACTIVE = true;
        }
    } else if let Some(f) = fns.end_fn {
        let _ = f(1);
        HIRES_TIMER_ACTIVE = false;
    }
}

struct BackBuffer {
    mem_dc: HDC,
    dib: HBITMAP,
    old_obj: HGDIOBJ,
    bits_ptr: *mut u32,
    w: i32,
    h: i32,
}

static mut BACKBUF: BackBuffer = BackBuffer {
    mem_dc: null_mut(),
    dib: null_mut(),
    old_obj: null_mut(),
    bits_ptr: null_mut(),
    w: 0,
    h: 0,
};

unsafe fn destroy_backbuffer() {
    if !BACKBUF.mem_dc.is_null() {
        if !BACKBUF.old_obj.is_null() {
            SelectObject(BACKBUF.mem_dc, BACKBUF.old_obj);
        }
        if !BACKBUF.dib.is_null() {
            DeleteObject(BACKBUF.dib as HGDIOBJ);
        }
        DeleteDC(BACKBUF.mem_dc);
    }
    BACKBUF = BackBuffer { mem_dc: null_mut(), dib: null_mut(), old_obj: null_mut(), bits_ptr: null_mut(), w: 0, h: 0 };
}

unsafe fn ensure_backbuffer(hdc: HDC, w: i32, h: i32) -> bool {
    if !BACKBUF.mem_dc.is_null() && !BACKBUF.bits_ptr.is_null() && BACKBUF.w == w && BACKBUF.h == h {
        return true;
    }
    destroy_backbuffer();
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: core::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            biSizeImage: 0,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        },
        bmiColors: [0],
    };
    let mem_dc = CreateCompatibleDC(hdc);
    if mem_dc.is_null() {
        return false;
    }
    let mut bits_ptr: *mut c_void = null_mut();
    let dib = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits_ptr, null_mut(), 0);
    if dib.is_null() || bits_ptr.is_null() {
        if !dib.is_null() {
            DeleteObject(dib as HGDIOBJ);
        }
        DeleteDC(mem_dc);
        return false;
    }
    let old_obj = SelectObject(mem_dc, dib as HGDIOBJ);
    BACKBUF = BackBuffer { mem_dc, dib, old_obj, bits_ptr: bits_ptr as *mut u32, w, h };
    true
}

// ============================================================================
// Ultra-Fast Corner-Only Subpixel SDF Canvas + Vector Icon & Silhouette Library
// ============================================================================

#[derive(Clone, Copy)]
enum PcIcon {
    Mic,
    MicMuted,
    Speaker,
    Sliders,
    TrayDock,
    Refresh,
    StopSquare,
    Copy,
    Check,
    Phone,
    WaveFilter,
    Keyboard,
    Gate,
    Shield,
    Bolt,
    Power,
    AutoStart,
    Reconnect,
    ThemePalette,
    Globe,
    Play,
    Wifi,
    Usb,
    Vpn,
}

struct DibCanvas<'a> {
    px: &'a mut [u32],
    w: i32,
    h: i32,
}

#[inline]
fn blend_bgra_u8(dst: u32, src: u32, a: u32) -> u32 {
    if a == 0 {
        return dst;
    }
    if a >= 255 {
        return src;
    }
    let inv = 255 - a;
    let r = (((src >> 16) & 0xFF) * a + ((dst >> 16) & 0xFF) * inv + 127) / 255;
    let g = (((src >> 8) & 0xFF) * a + ((dst >> 8) & 0xFF) * inv + 127) / 255;
    let b = ((src & 0xFF) * a + (dst & 0xFF) * inv + 127) / 255;
    0xFF00_0000 | (r << 16) | (g << 8) | b
}

#[inline]
fn blend_bgra(dst: u32, src: u32, alpha: f32) -> u32 {
    let a = (alpha.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
    blend_bgra_u8(dst, src, a)
}

#[inline]
fn fill_span_alpha(dst: &mut [u32], src: u32, a_u8: u32) {
    if a_u8 >= 254 {
        dst.fill(src);
        return;
    }
    if a_u8 == 0 {
        return;
    }
    let inv = 256 - a_u8;
    let sr_a = ((src >> 16) & 0xFF) * a_u8;
    let sg_a = ((src >> 8) & 0xFF) * a_u8;
    let sb_a = (src & 0xFF) * a_u8;
    for p in dst.iter_mut() {
        let d = *p;
        let r = (sr_a + ((d >> 16) & 0xFF) * inv + 128) >> 8;
        let g = (sg_a + ((d >> 8) & 0xFF) * inv + 128) >> 8;
        let b = (sb_a + (d & 0xFF) * inv + 128) >> 8;
        *p = 0xFF00_0000 | (r << 16) | (g << 8) | b;
    }
}

impl<'a> DibCanvas<'a> {
    fn clear(&mut self, color: Rgb) {
        self.px.fill(color.bgra());
    }

    fn fill_rect_solid(&mut self, rc: RECT, color: Rgb) {
        let x0 = rc.left.clamp(0, self.w);
        let x1 = rc.right.clamp(0, self.w);
        let y0 = rc.top.clamp(0, self.h);
        let y1 = rc.bottom.clamp(0, self.h);
        let c = color.bgra();
        for y in y0..y1 {
            let off = (y * self.w) as usize;
            self.px[off + (x0 as usize)..off + (x1 as usize)].fill(c);
        }
    }

    fn round_rect(&mut self, rc: RECT, fill: Rgb, border: Rgb, rad: f32) {
        self.round_rect_alpha(rc, fill, border, rad, 1.0);
    }

    fn round_rect_alpha(&mut self, rc: RECT, fill: Rgb, border: Rgb, rad: f32, opacity: f32) {
        if opacity <= 0.01 {
            return;
        }
        let x0 = rc.left.clamp(0, self.w);
        let x1 = rc.right.clamp(0, self.w);
        let y0 = rc.top.clamp(0, self.h);
        let y1 = rc.bottom.clamp(0, self.h);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let cx = (rc.left + rc.right) as f32 * 0.5;
        let cy = (rc.top + rc.bottom) as f32 * 0.5;
        let hx = ((rc.right - rc.left) as f32 * 0.5).max(1.0);
        let hy = ((rc.bottom - rc.top) as f32 * 0.5).max(1.0);
        let r = rad.min(hx).min(hy).max(1.0);
        let bx = hx - r;
        let by = hy - r;
        let has_border = border != fill;
        let fill_c = fill.bgra();
        let border_c = border.bgra();
        let op_u8 = (opacity.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;

        let cpad = (r.ceil() as i32) + 2;
        let mid_y0 = (rc.top + cpad).clamp(y0, y1);
        let mid_y1 = (rc.bottom - cpad).clamp(mid_y0, y1);
        let mid_x0 = (rc.left + cpad).clamp(x0, x1);
        let mid_x1 = (rc.right - cpad).clamp(mid_x0, x1);
        let edge_x0 = (rc.left + 2).clamp(x0, x1);
        let edge_x1 = (rc.right - 2).clamp(edge_x0, x1);

        let eval_sdf = |px_arr: &mut [u32], row: usize, x: i32, py: f32, py_pos: f32| {
            let px = (x as f32 + 0.5 - cx).abs() - bx;
            let px_pos = px.max(0.0);
            let d = (px_pos * px_pos + py_pos * py_pos).sqrt() + px.max(py).min(0.0) - r;
            if d <= -1.2 {
                let idx = row + (x as usize);
                px_arr[idx] = if op_u8 >= 254 { fill_c } else { blend_bgra_u8(px_arr[idx], fill_c, op_u8) };
            } else if d < 0.7 {
                let outer_cov = (0.5 - d).clamp(0.0, 1.0) * opacity;
                let col = if has_border { blend_bgra(border_c, fill_c, (-0.6 - d).clamp(0.0, 1.0)) } else { fill_c };
                let idx = row + (x as usize);
                px_arr[idx] = blend_bgra(px_arr[idx], col, outer_cov);
            }
        };

        for y in y0..y1 {
            let row = (y * self.w) as usize;
            if y >= mid_y0 && y < mid_y1 {
                if edge_x1 > edge_x0 {
                    fill_span_alpha(&mut self.px[row + (edge_x0 as usize)..row + (edge_x1 as usize)], fill_c, op_u8);
                }
                let py = (y as f32 + 0.5 - cy).abs() - by;
                let py_pos = py.max(0.0);
                for x in x0..edge_x0 { eval_sdf(self.px, row, x, py, py_pos); }
                for x in edge_x1..x1 { eval_sdf(self.px, row, x, py, py_pos); }
            } else {
                let py = (y as f32 + 0.5 - cy).abs() - by;
                let py_pos = py.max(0.0);
                for x in x0..mid_x0 { eval_sdf(self.px, row, x, py, py_pos); }
                if mid_x1 > mid_x0 {
                    let top_or_bot = (y - rc.top) < 2 || (rc.bottom - 1 - y) < 2;
                    if top_or_bot {
                        let d = py - r;
                        if d <= -1.2 {
                            fill_span_alpha(&mut self.px[row + (mid_x0 as usize)..row + (mid_x1 as usize)], fill_c, op_u8);
                        } else if d < 0.7 {
                            let outer_cov = (0.5 - d).clamp(0.0, 1.0) * opacity;
                            let col = if has_border { blend_bgra(border_c, fill_c, (-0.6 - d).clamp(0.0, 1.0)) } else { fill_c };
                            let ca = (outer_cov * 255.0 + 0.5) as u32;
                            fill_span_alpha(&mut self.px[row + (mid_x0 as usize)..row + (mid_x1 as usize)], col, ca);
                        }
                    } else {
                        fill_span_alpha(&mut self.px[row + (mid_x0 as usize)..row + (mid_x1 as usize)], fill_c, op_u8);
                    }
                }
                for x in mid_x1..x1 { eval_sdf(self.px, row, x, py, py_pos); }
            }
        }
    }

    fn circle_alpha(&mut self, cx: f32, cy: f32, r: f32, color: Rgb, opacity: f32) {
        if opacity <= 0.01 || r <= 0.3 {
            return;
        }
        let x0 = ((cx - r - 1.5).floor() as i32).clamp(0, self.w);
        let x1 = ((cx + r + 1.5).ceil() as i32).clamp(0, self.w);
        let y0 = ((cy - r - 1.5).floor() as i32).clamp(0, self.h);
        let y1 = ((cy + r + 1.5).ceil() as i32).clamp(0, self.h);
        let c = color.bgra();
        let op_u8 = (opacity.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
        for y in y0..y1 {
            let dy = (y as f32 + 0.5) - cy;
            let dy2 = dy * dy;
            let row = (y * self.w) as usize;
            for x in x0..x1 {
                let dx = (x as f32 + 0.5) - cx;
                let d = (dx * dx + dy2).sqrt() - r;
                if d <= -0.7 {
                    let idx = row + (x as usize);
                    self.px[idx] = if op_u8 >= 254 { c } else { blend_bgra_u8(self.px[idx], c, op_u8) };
                } else if d < 0.7 {
                    let idx = row + (x as usize);
                    self.px[idx] = blend_bgra(self.px[idx], c, (0.5 - d) * opacity);
                }
            }
        }
    }

    fn circle_ring(&mut self, cx: f32, cy: f32, r: f32, stroke: f32, color: Rgb, opacity: f32) {
        if opacity <= 0.01 { return; }
        let x0 = ((cx - r - stroke - 2.0).floor() as i32).clamp(0, self.w);
        let x1 = ((cx + r + stroke + 2.0).ceil() as i32).clamp(0, self.w);
        let y0 = ((cy - r - stroke - 2.0).floor() as i32).clamp(0, self.h);
        let y1 = ((cy + r + stroke + 2.0).ceil() as i32).clamp(0, self.h);
        let c = color.bgra();
        for y in y0..y1 {
            let dy = (y as f32 + 0.5) - cy;
            let row = (y * self.w) as usize;
            for x in x0..x1 {
                let dx = (x as f32 + 0.5) - cx;
                let d = ((dx * dx + dy * dy).sqrt() - r).abs() - stroke * 0.5;
                if d < 0.7 {
                    let idx = row + (x as usize);
                    self.px[idx] = blend_bgra(self.px[idx], c, (0.5 - d).clamp(0.0, 1.0) * opacity);
                }
            }
        }
    }

    fn toggle_switch(&mut self, rc: RECT, pos: f32, hover: f32, th: &ThemeColors, opacity: f32) {
        let p = pos.clamp(0.0, 1.0);
        let h = (rc.bottom - rc.top) as f32;
        let track_off = th.subtle.lerp(th.subtle_hover, hover);
        let border_off = th.border.lerp(th.border_hover, hover);
        let track_col = track_off.lerp(th.accent, p);
        let border_col = border_off.lerp(th.accent, p);
        self.round_rect_alpha(rc, track_col, border_col, h * 0.5, opacity);
        let r = h * 0.35;
        let cy = (rc.top + rc.bottom) as f32 * 0.5;
        let cx_off = rc.left as f32 + h * 0.5;
        let cx_on = rc.right as f32 - h * 0.5;
        let cx = cx_off + (cx_on - cx_off) * p;
        let knob_c = th.knob.lerp(th.accent_on, if th.accent.r > 220 && th.accent.g > 220 { p } else { 0.0 });
        self.circle_alpha(cx, cy, r, knob_c, opacity);
    }

    fn slider(&mut self, rc: RECT, frac: f32, accent: Rgb, halo_t: f32, th: &ThemeColors, opacity: f32) {
        let f = frac.clamp(0.0, 1.0);
        let cy = (rc.top + rc.bottom) / 2;
        let track = RECT::new(rc.left, cy - 3, rc.right, cy + 3);
        self.round_rect_alpha(track, th.well, th.border, 3.0, opacity);
        let fill_x = rc.left + (((rc.right - rc.left) as f32) * f) as i32;
        if fill_x > rc.left + 4 {
            let filled = RECT::new(rc.left, cy - 3, fill_x, cy + 3);
            self.round_rect_alpha(filled, accent, accent, 3.0, opacity);
        }
        if halo_t > 0.02 {
            self.circle_alpha(fill_x as f32, cy as f32, 7.5 + halo_t * 6.5, accent, 0.22 * halo_t * opacity);
        }
        self.circle_alpha(fill_x as f32, cy as f32, 7.2 + halo_t * 1.1, th.knob, opacity);
        self.circle_ring(fill_x as f32, cy as f32, 7.2 + halo_t * 1.1, 1.3, th.border_hover, opacity);
        self.circle_alpha(fill_x as f32, cy as f32, 3.6, accent, opacity);
    }

    fn divider(&mut self, x0: i32, x1: i32, y: i32, color: Rgb) {
        self.fill_rect_solid(RECT::new(x0, y, x1, y + 1), color);
    }

    fn draw_chevron(&mut self, rc: RECT, right: bool, color: Rgb, opacity: f32) {
        let cx = (rc.left + rc.right) as f32 * 0.5;
        let cy = (rc.top + rc.bottom) as f32 * 0.5;
        let h = ((rc.bottom - rc.top) as f32 * 0.21).max(4.0);
        let w = h * 0.54;
        let stroke = (h * 0.25).max(1.2);
        let (ax, bx) = if right { (cx - w * 0.5, cx + w * 0.6) } else { (cx + w * 0.5, cx - w * 0.6) };
        let x0 = rc.left.clamp(0, self.w);
        let x1 = rc.right.clamp(0, self.w);
        let y0 = rc.top.clamp(0, self.h);
        let y1 = rc.bottom.clamp(0, self.h);
        let c = color.bgra();
        for y in y0..y1 {
            let py = y as f32 + 0.5;
            let row = (y * self.w) as usize;
            for x in x0..x1 {
                let px = x as f32 + 0.5;
                let d = pc_sdf_seg(px, py, ax, cy - h, bx, cy)
                    .min(pc_sdf_seg(px, py, bx, cy, ax, cy + h))
                    - stroke;
                if d < 0.7 {
                    let idx = row + (x as usize);
                    self.px[idx] = blend_bgra(self.px[idx], c, (0.5 - d) * opacity);
                }
            }
        }
    }

    fn draw_icon(&mut self, rc: RECT, icon: PcIcon, color: Rgb, opacity: f32, angle_rad: f32) {
        if opacity <= 0.01 { return; }
        let x0 = rc.left.clamp(0, self.w);
        let x1 = rc.right.clamp(0, self.w);
        let y0 = rc.top.clamp(0, self.h);
        let y1 = rc.bottom.clamp(0, self.h);
        if x1 <= x0 || y1 <= y0 { return; }
        let inv_w = 24.0 / ((rc.right - rc.left).max(1) as f32);
        let inv_h = 24.0 / ((rc.bottom - rc.top).max(1) as f32);
        let px_u = inv_w.max(inv_h);
        let c = color.bgra();
        let (sin_a, cos_a) = if angle_rad.abs() > 0.001 { angle_rad.sin_cos() } else { (0.0, 1.0) };

        for y in y0..y1 {
            let raw_y = ((y - rc.top) as f32 + 0.5) * inv_h;
            let row = (y * self.w) as usize;
            for x in x0..x1 {
                let raw_x = ((x - rc.left) as f32 + 0.5) * inv_w;
                let (ux, uy) = if angle_rad.abs() > 0.001 {
                    let dx = raw_x - 12.0;
                    let dy = raw_y - 12.0;
                    (12.0 + dx * cos_a - dy * sin_a, 12.0 + dx * sin_a + dy * cos_a)
                } else {
                    (raw_x, raw_y)
                };
                let d = sdf_pc_icon(icon, ux, uy);
                if d < px_u {
                    let cov = (0.5 - d / px_u).clamp(0.0, 1.0) * opacity;
                    let idx = row + (x as usize);
                    self.px[idx] = blend_bgra(self.px[idx], c, cov);
                }
            }
        }
    }

    fn draw_brand_logo(&mut self, rc: RECT, fg: Rgb) {
        let x0 = rc.left.clamp(0, self.w);
        let x1 = rc.right.clamp(0, self.w);
        let y0 = rc.top.clamp(0, self.h);
        let y1 = rc.bottom.clamp(0, self.h);
        if x1 <= x0 || y1 <= y0 { return; }
        let inv_w = 108.0 / ((rc.right - rc.left).max(1) as f32);
        let inv_h = 108.0 / ((rc.bottom - rc.top).max(1) as f32);
        let px_u = inv_w.max(inv_h);
        let c = fg.bgra();
        for y in y0..y1 {
            let uy = ((y - rc.top) as f32 + 0.5) * inv_h;
            let row = (y * self.w) as usize;
            for x in x0..x1 {
                let ux = ((x - rc.left) as f32 + 0.5) * inv_w;
                let d = pc_sdf_mobius_flow(ux, uy);
                if d < px_u {
                    let cov = (0.5 - d / px_u).clamp(0.0, 1.0);
                    let idx = row + (x as usize);
                    self.px[idx] = blend_bgra(self.px[idx], c, cov);
                }
            }
        }
    }
}

#[inline]
fn pc_sdf_rbox(px: f32, py: f32, cx: f32, cy: f32, hx: f32, hy: f32, r: f32) -> f32 {
    let qx = (px - cx).abs() - (hx - r);
    let qy = (py - cy).abs() - (hy - r);
    (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - r
}

#[inline]
fn pc_sdf_seg(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let pax = px - ax;
    let pay = py - ay;
    let bax = bx - ax;
    let bay = by - ay;
    let h = ((pax * bax + pay * bay) / (bax * bax + bay * bay).max(1e-6)).clamp(0.0, 1.0);
    let dx = pax - bax * h;
    let dy = pay - bay * h;
    (dx * dx + dy * dy).sqrt()
}

fn pc_sdf_arc(px: f32, py: f32, cx: f32, cy: f32, rad: f32, a0_deg: f32, a1_deg: f32, half_w: f32) -> f32 {
    let dx = px - cx;
    let dy = py - cy;
    let mut ang = dy.atan2(dx).to_degrees();
    let mid = 0.5 * (a0_deg + a1_deg);
    let half_span = 0.5 * (a1_deg - a0_deg);
    while ang - mid > 180.0 { ang -= 360.0; }
    while ang - mid < -180.0 { ang += 360.0; }
    let d_center = if (ang - mid).abs() <= half_span {
        ((dx * dx + dy * dy).sqrt() - rad).abs()
    } else {
        let r0 = a0_deg.to_radians();
        let r1 = a1_deg.to_radians();
        let d0 = ((px - (cx + rad * r0.cos())).powi(2) + (py - (cy + rad * r0.sin())).powi(2)).sqrt();
        let d1 = ((px - (cx + rad * r1.cos())).powi(2) + (py - (cy + rad * r1.sin())).powi(2)).sqrt();
        d0.min(d1)
    };
    d_center - half_w
}

fn sdf_pc_icon(icon: PcIcon, x: f32, y: f32) -> f32 {
    match icon {
        PcIcon::Mic => {
            let mut d = pc_sdf_rbox(x, y, 12.0, 9.2, 3.0, 5.2, 3.0);
            d = d.min(pc_sdf_arc(x, y, 12.0, 11.4, 5.6, 12.0, 168.0, 1.0));
            d = d.min(pc_sdf_seg(x, y, 12.0, 17.0, 12.0, 20.2) - 1.0);
            d = d.min(pc_sdf_seg(x, y, 8.6, 20.4, 15.4, 20.4) - 1.0);
            d
        }
        PcIcon::MicMuted => {
            let base = sdf_pc_icon(PcIcon::Mic, x, y);
            let slash = pc_sdf_seg(x, y, 4.8, 4.8, 19.2, 19.2) - 1.15;
            base.min(slash)
        }
        PcIcon::Speaker => {
            let mut d = pc_sdf_rbox(x, y, 7.2, 12.0, 2.2, 3.2, 1.0);
            d = d.min(pc_sdf_seg(x, y, 9.2, 9.2, 13.0, 6.2) - 1.0);
            d = d.min(pc_sdf_seg(x, y, 9.2, 14.8, 13.0, 17.8) - 1.0);
            d = d.min(pc_sdf_seg(x, y, 13.0, 6.2, 13.0, 17.8) - 1.0);
            d = d.min(pc_sdf_arc(x, y, 13.2, 12.0, 4.2, -45.0, 45.0, 0.95));
            d = d.min(pc_sdf_arc(x, y, 13.2, 12.0, 7.2, -52.0, 52.0, 0.95));
            d
        }
        PcIcon::Sliders => {
            let mut d = pc_sdf_seg(x, y, 4.5, 8.0, 19.5, 8.0) - 0.95;
            d = d.min(pc_sdf_seg(x, y, 4.5, 16.0, 19.5, 16.0) - 0.95);
            d = d.min(((x - 14.8).powi(2) + (y - 8.0).powi(2)).sqrt() - 2.3);
            d = d.min(((x - 9.2).powi(2) + (y - 16.0).powi(2)).sqrt() - 2.3);
            d
        }
        PcIcon::TrayDock => {
            let mut d = pc_sdf_seg(x, y, 5.0, 18.5, 19.0, 18.5) - 1.05;
            d = d.min(pc_sdf_seg(x, y, 5.0, 14.5, 5.0, 18.5) - 1.05);
            d = d.min(pc_sdf_seg(x, y, 19.0, 14.5, 19.0, 18.5) - 1.05);
            d = d.min(pc_sdf_seg(x, y, 12.0, 4.8, 12.0, 14.2) - 1.05);
            d = d.min(pc_sdf_seg(x, y, 8.5, 10.8, 12.0, 14.4) - 1.05);
            d = d.min(pc_sdf_seg(x, y, 15.5, 10.8, 12.0, 14.4) - 1.05);
            d
        }
        PcIcon::Refresh => {
            let mut d = pc_sdf_arc(x, y, 12.0, 12.0, 6.4, -50.0, 240.0, 1.05);
            d = d.min(pc_sdf_seg(x, y, 16.2, 4.8, 16.8, 8.6) - 1.0);
            d = d.min(pc_sdf_seg(x, y, 13.0, 8.2, 16.8, 8.6) - 1.0);
            d
        }
        PcIcon::StopSquare => pc_sdf_rbox(x, y, 12.0, 12.0, 5.2, 5.2, 1.6),
        PcIcon::Copy => {
            let front = pc_sdf_rbox(x, y, 14.0, 14.0, 4.6, 5.0, 1.4).abs() - 0.95;
            let back = pc_sdf_seg(x, y, 6.2, 14.8, 6.2, 6.2)
                .min(pc_sdf_seg(x, y, 6.2, 6.2, 14.2, 6.2))
                - 0.95;
            front.min(back)
        }
        PcIcon::Check => {
            pc_sdf_seg(x, y, 5.6, 12.4, 10.2, 16.8)
                .min(pc_sdf_seg(x, y, 10.2, 16.8, 18.6, 7.6))
                - 1.25
        }
        PcIcon::Phone => {
            let body = pc_sdf_rbox(x, y, 12.0, 12.0, 4.8, 7.8, 1.8).abs() - 0.95;
            let bar = pc_sdf_seg(x, y, 10.2, 17.4, 13.8, 17.4) - 0.85;
            body.min(bar)
        }
        PcIcon::WaveFilter => {
            let mut d = pc_sdf_rbox(x, y, 6.0, 12.0, 1.1, 3.8, 1.1);
            d = d.min(pc_sdf_rbox(x, y, 10.0, 12.0, 1.1, 6.8, 1.1));
            d = d.min(pc_sdf_rbox(x, y, 14.0, 12.0, 1.1, 5.0, 1.1));
            d = d.min(pc_sdf_rbox(x, y, 18.0, 12.0, 1.1, 2.8, 1.1));
            d
        }
        PcIcon::Keyboard => {
            let frame = pc_sdf_rbox(x, y, 12.0, 12.0, 7.8, 5.2, 1.6).abs() - 0.95;
            let k1 = pc_sdf_rbox(x, y, 8.2, 10.2, 0.9, 0.9, 0.4);
            let k2 = pc_sdf_rbox(x, y, 12.0, 10.2, 0.9, 0.9, 0.4);
            let k3 = pc_sdf_rbox(x, y, 15.8, 10.2, 0.9, 0.9, 0.4);
            let sp = pc_sdf_seg(x, y, 8.6, 14.2, 15.4, 14.2) - 0.85;
            frame.min(k1).min(k2).min(k3).min(sp)
        }
        PcIcon::Gate => {
            let mut d = pc_sdf_seg(x, y, 4.5, 16.5, 19.5, 16.5) - 0.95;
            d = d.min(pc_sdf_seg(x, y, 6.0, 11.5, 18.0, 11.5) - 0.85);
            d = d.min(pc_sdf_rbox(x, y, 12.0, 7.8, 2.6, 2.0, 0.8));
            d
        }
        PcIcon::Shield => {
            let mut d = pc_sdf_seg(x, y, 12.0, 4.5, 18.2, 7.2) - 0.95;
            d = d.min(pc_sdf_seg(x, y, 12.0, 4.5, 5.8, 7.2) - 0.95);
            d = d.min(pc_sdf_seg(x, y, 18.2, 7.2, 17.2, 13.8) - 0.95);
            d = d.min(pc_sdf_seg(x, y, 5.8, 7.2, 6.8, 13.8) - 0.95);
            d = d.min(pc_sdf_seg(x, y, 17.2, 13.8, 12.0, 19.5) - 0.95);
            d = d.min(pc_sdf_seg(x, y, 6.8, 13.8, 12.0, 19.5) - 0.95);
            d
        }
        PcIcon::Bolt => {
            pc_sdf_seg(x, y, 13.5, 4.5, 7.4, 12.6)
                .min(pc_sdf_seg(x, y, 7.4, 12.6, 12.2, 12.6))
                .min(pc_sdf_seg(x, y, 12.2, 12.6, 10.5, 19.5))
                .min(pc_sdf_seg(x, y, 10.5, 19.5, 16.6, 11.4))
                .min(pc_sdf_seg(x, y, 16.6, 11.4, 11.8, 11.4))
                - 0.9
        }
        PcIcon::Power => {
            let arc = pc_sdf_arc(x, y, 12.0, 12.8, 6.2, -52.0, 232.0, 1.1);
            let stem = pc_sdf_seg(x, y, 12.0, 4.8, 12.0, 11.5) - 1.1;
            arc.min(stem)
        }
        PcIcon::AutoStart => {
            let ring = (((x - 12.0).powi(2) + (y - 12.0).powi(2)).sqrt() - 7.2).abs() - 0.95;
            let tri = pc_sdf_seg(x, y, 10.2, 8.6, 15.6, 12.0)
                .min(pc_sdf_seg(x, y, 15.6, 12.0, 10.2, 15.4))
                .min(pc_sdf_seg(x, y, 10.2, 15.4, 10.2, 8.6))
                - 0.9;
            ring.min(tri)
        }
        PcIcon::Reconnect => {
            let a1 = pc_sdf_arc(x, y, 12.0, 12.0, 6.2, -155.0, -25.0, 1.0);
            let h1 = pc_sdf_seg(x, y, 17.6, 9.4, 17.8, 5.8).min(pc_sdf_seg(x, y, 17.6, 9.4, 14.0, 9.4)) - 0.95;
            let a2 = pc_sdf_arc(x, y, 12.0, 12.0, 6.2, 25.0, 155.0, 1.0);
            let h2 = pc_sdf_seg(x, y, 6.4, 14.6, 6.2, 18.2).min(pc_sdf_seg(x, y, 6.4, 14.6, 10.0, 14.6)) - 0.95;
            a1.min(h1).min(a2).min(h2)
        }
        PcIcon::ThemePalette => {
            // Sleek overlapping dual-circle color swatch icon (filled + outlined)
            let c1 = ((x - 9.4).powi(2) + (y - 12.0).powi(2)).sqrt() - 4.8;
            let c2 = (((x - 14.6).powi(2) + (y - 12.0).powi(2)).sqrt() - 4.8).abs() - 1.05;
            c1.min(c2)
        }
        PcIcon::Globe => {
            let ring = (((x - 12.0).powi(2) + (y - 12.0).powi(2)).sqrt() - 7.2).abs() - 0.95;
            let h = pc_sdf_seg(x, y, 5.2, 12.0, 18.8, 12.0) - 0.8;
            let v = pc_sdf_seg(x, y, 12.0, 5.2, 12.0, 18.8) - 0.8;
            ring.min(h).min(v)
        }
        PcIcon::Play => {
            pc_sdf_seg(x, y, 8.4, 6.8, 17.4, 12.0)
                .min(pc_sdf_seg(x, y, 17.4, 12.0, 8.4, 17.2))
                .min(pc_sdf_seg(x, y, 8.4, 17.2, 8.4, 6.8))
                - 1.0
        }
        PcIcon::Wifi => {
            let dot = ((x - 12.0).powi(2) + (y - 17.2).powi(2)).sqrt() - 1.4;
            let a1 = pc_sdf_arc(x, y, 12.0, 17.2, 4.6, -135.0, -45.0, 0.95);
            let a2 = pc_sdf_arc(x, y, 12.0, 17.2, 8.4, -135.0, -45.0, 0.95);
            dot.min(a1).min(a2)
        }
        PcIcon::Usb => {
            let stem = pc_sdf_seg(x, y, 12.0, 5.5, 12.0, 18.5) - 0.95;
            let b1 = pc_sdf_seg(x, y, 12.0, 13.5, 8.2, 10.5) - 0.85;
            let b2 = pc_sdf_seg(x, y, 12.0, 13.5, 15.8, 10.5) - 0.85;
            let dot = ((x - 12.0).powi(2) + (y - 18.2).powi(2)).sqrt() - 1.6;
            stem.min(b1).min(b2).min(dot)
        }
        PcIcon::Vpn => sdf_pc_icon(PcIcon::Shield, x, y),
    }
}

fn pc_sdf_mobius_half(u: f32, v: f32) -> f32 {
    let hw = 4.6f32;
    let hw_o = 2.6f32;
    let mut d = pc_sdf_seg(u, v, -11.5, -4.5, -6.5, -13.0) - hw;
    d = d.min(pc_sdf_seg(u, v, -6.5, -13.0, 14.0, -13.0) - hw);
    d = d.min(pc_sdf_arc(u, v, 14.0, 0.0, 13.0, -90.0, 45.0, hw));
    d = d.min(pc_sdf_arc(u, v, 14.0, 0.0, 23.8, -112.0, -18.0, hw_o));
    d
}

fn pc_sdf_mobius_flow(x: f32, y: f32) -> f32 {
    let dx = x - 54.0;
    let dy = y - 54.0;
    let s = 0.70710678f32 * 0.86;
    let u = (dx - dy) * s;
    let v = (dx + dy) * s;
    pc_sdf_mobius_half(u, v).min(pc_sdf_mobius_half(-u, -v))
}

// ============================================================================
// UI State, Motion Engine, Theme Crossfader & Hit Actions
// ============================================================================

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Player,
    Audio,
    Settings,
}

impl Tab {
    fn index(self) -> f32 {
        match self {
            Tab::Player => 0.0,
            Tab::Audio => 1.0,
            Tab::Settings => 2.0,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TextField {
    None,
    ConnectIp,
    UdpPort,
    SecurityPin,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DragSlider {
    None,
    Volume,
    BufferMs,
    NoiseGate,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HitAction {
    SwitchTab(Tab),
    SelectVirtualMicMode,
    SelectSpeakerMode,
    CycleDevice(i32),
    OpenSoundCpl,
    ToggleMute,
    DisconnectAll,
    ToggleSourceMute(Ipv4Addr),
    DisconnectSource(Ipv4Addr),
    Drag(DragSlider),
    FocusField(TextField),
    ConnectManualIp,
    ConnectPeer(Ipv4Addr),
    RefreshDevices,
    SetBufferPreset(u32),
    SetDenoiseLevel(u8),
    ToggleKeyboardSuppress,
    ToggleSoftLimiter,
    ToggleIAudioClient3,
    RunLoopbackProbe,
    ToggleStartOnBoot,
    ToggleStartMinimized,
    ToggleTrayOnClose,
    ToggleAutoReconnect,
    SetTheme(ThemeId),
    SetLangPref(LangPref),
    ApplyNetworkSettings,
    CopyAdapterIp(Ipv4Addr),
    HideToTray,
    QuitApp,
}

struct HitZone {
    rect: RECT,
    action: HitAction,
}

struct MotionState {
    last_tick: Instant,
    theme_from: ThemeColors,
    theme_to: ThemeColors,
    theme_t: f32,
    tab_pill: Spring,
    tab_enter: f32,
    lang_pill: Spring,
    denoise_pill: Spring,
    sw_kb_suppress: Spring,
    sw_limiter: Spring,
    sw_ac3: Spring,
    sw_boot: Spring,
    sw_min: Spring,
    sw_tray_close: Spring,
    sw_reconnect: Spring,
    vol_anim: Spring,
    buf_anim: Spring,
    gate_anim: Spring,
    drag_halo: Spring,
    toast_anim: Spring,
    toast_hold_sec: f32,
    refresh_spin: f32,
    copied_ip: Option<Ipv4Addr>,
    copied_hold_sec: f32,
    hover_levels: Vec<(HitAction, f32)>,
    press_levels: Vec<(HitAction, f32)>,
    vu_level: f32,
    vu_peak: f32,
    vu_peak_hold: f32,
    pulse_phase: f32,
    caret_phase: f32,
    fast_timer: bool,
    hidden_to_tray: bool,
    last_tray_sig: u32,
}

impl MotionState {
    fn new(cfg: &AppConfig) -> Self {
        let lp = match cfg.lang {
            LangPref::Auto => 0.0,
            LangPref::Ko => 1.0,
            LangPref::En => 2.0,
        };
        let th = cfg.theme.colors();
        Self {
            last_tick: Instant::now(),
            theme_from: th,
            theme_to: th,
            theme_t: 1.0,
            tab_pill: Spring::nav(0.0),
            tab_enter: 1.0,
            lang_pill: Spring::control(lp),
            denoise_pill: Spring::control(cfg.denoise_level.min(2) as f32),
            sw_kb_suppress: Spring::control(if cfg.keyboard_suppress { 1.0 } else { 0.0 }),
            sw_limiter: Spring::control(if cfg.soft_limiter { 1.0 } else { 0.0 }),
            sw_ac3: Spring::control(if cfg.use_iaudioclient3 { 1.0 } else { 0.0 }),
            sw_boot: Spring::control(if cfg.start_on_boot { 1.0 } else { 0.0 }),
            sw_min: Spring::control(if cfg.start_minimized { 1.0 } else { 0.0 }),
            sw_tray_close: Spring::control(if cfg.minimize_to_tray_on_close { 1.0 } else { 0.0 }),
            sw_reconnect: Spring::control(if cfg.auto_reconnect { 1.0 } else { 0.0 }),
            vol_anim: Spring::control(cfg.gain_pct as f32 / 300.0),
            buf_anim: Spring::control(cfg.target_buffer_ms.saturating_sub(5) as f32 / 145.0),
            gate_anim: Spring::control(cfg.noise_gate_permille as f32 / 150.0),
            drag_halo: Spring::micro(0.0),
            toast_anim: Spring::nav(0.0),
            toast_hold_sec: 0.0,
            refresh_spin: 0.0,
            copied_ip: None,
            copied_hold_sec: 0.0,
            hover_levels: Vec::with_capacity(16),
            press_levels: Vec::with_capacity(8),
            vu_level: 0.0,
            vu_peak: 0.0,
            vu_peak_hold: 0.0,
            pulse_phase: 0.0,
            caret_phase: 0.0,
            fast_timer: false,
            hidden_to_tray: false,
            last_tray_sig: u32::MAX,
        }
    }
}

struct UiState {
    dpi: i32,
    os_lang: Lang,
    tab: Tab,
    focus: TextField,
    dragging: DragSlider,
    hover_action: Option<HitAction>,
    pressed_action: Option<HitAction>,
    tracking_leave: bool,
    cfg: AppConfig,
    net_info: HostNetworkInfo,
    devices: Vec<WasapiEndpoint>,
    connected_cache: Vec<ConnectedSourceInfo>,
    phones_cache: Vec<DiscoveredPhone>,
    hit_zones: Vec<HitZone>,
    ip_input: String,
    port_input: String,
    pin_input: String,
    vol_rect: RECT,
    buf_rect: RECT,
    gate_rect: RECT,
    toast_msg: String,
    probe_status: String,
    probe_ok: bool,
    last_recorded_clients: Vec<u32>,
    anim: MotionState,
}

#[inline]
const fn scale_dpi(logical: i32, dpi: i32) -> i32 {
    (logical * dpi + 48) / 96
}

impl UiState {
    #[inline]
    fn lang(&self) -> Lang {
        self.cfg.lang.resolve(self.os_lang)
    }

    #[inline]
    fn tr(&self) -> &'static Strings {
        strings(self.lang())
    }

    #[inline]
    fn active_colors(&self) -> ThemeColors {
        self.anim.theme_from.lerp(self.anim.theme_to, ease_out_cubic(self.anim.theme_t))
    }

    fn show_toast(&mut self, msg: impl Into<String>) {
        self.toast_msg = msg.into();
        self.anim.toast_hold_sec = 2.0;
        self.anim.toast_anim.set_target(1.0);
    }

    fn step_animations(&mut self) -> bool {
        let now = Instant::now();
        let dt = now.duration_since(self.anim.last_tick).as_secs_f32().clamp(0.001, 0.035);
        self.anim.last_tick = now;

        let mut active = false;
        if self.anim.theme_t < 1.0 {
            self.anim.theme_t = (self.anim.theme_t + dt * 4.8).min(1.0);
            active = true;
        }
        active |= self.anim.tab_pill.step(dt);
        if self.anim.tab_enter < 1.0 {
            self.anim.tab_enter = (self.anim.tab_enter + dt * 5.2).min(1.0);
            active = true;
        }
        active |= self.anim.lang_pill.step(dt);
        active |= self.anim.denoise_pill.step(dt);
        active |= self.anim.sw_kb_suppress.step(dt);
        active |= self.anim.sw_limiter.step(dt);
        active |= self.anim.sw_ac3.step(dt);
        active |= self.anim.sw_boot.step(dt);
        active |= self.anim.sw_min.step(dt);
        active |= self.anim.sw_tray_close.step(dt);
        active |= self.anim.sw_reconnect.step(dt);
        active |= self.anim.vol_anim.step(dt);
        active |= self.anim.buf_anim.step(dt);
        active |= self.anim.gate_anim.step(dt);
        active |= self.anim.drag_halo.step(dt);

        if self.anim.refresh_spin > 0.01 {
            self.anim.refresh_spin = (self.anim.refresh_spin - dt * 11.0).max(0.0);
            active = true;
        }
        if self.anim.copied_hold_sec > 0.0 {
            self.anim.copied_hold_sec = (self.anim.copied_hold_sec - dt).max(0.0);
            if self.anim.copied_hold_sec <= 0.0 {
                self.anim.copied_ip = None;
            }
            active = true;
        }

        if self.anim.toast_hold_sec > 0.0 {
            self.anim.toast_hold_sec = (self.anim.toast_hold_sec - dt).max(0.0);
            if self.anim.toast_hold_sec <= 0.0 {
                self.anim.toast_anim.set_target(0.0);
            }
            active = true;
        }
        active |= self.anim.toast_anim.step(dt);

        if let Some(ha) = self.hover_action {
            if !self.anim.hover_levels.iter().any(|(a, _)| *a == ha) {
                self.anim.hover_levels.push((ha, 0.0));
            }
        }
        let cur_h = self.hover_action;
        for (a, val) in &mut self.anim.hover_levels {
            let tgt = if cur_h == Some(*a) { 1.0 } else { 0.0 };
            let rate = if tgt > *val { 18.0 } else { 13.0 };
            let (nv, m) = approach(*val, tgt, rate, dt);
            *val = nv;
            active |= m;
        }
        self.anim.hover_levels.retain(|(a, v)| cur_h == Some(*a) || *v > 0.005);

        if let Some(pa) = self.pressed_action {
            if !self.anim.press_levels.iter().any(|(a, _)| *a == pa) {
                self.anim.press_levels.push((pa, 0.0));
            }
        }
        let cur_p = self.pressed_action;
        for (a, val) in &mut self.anim.press_levels {
            let tgt = if cur_p == Some(*a) { 1.0 } else { 0.0 };
            let rate = if tgt > *val { 28.0 } else { 18.0 };
            let (nv, m) = approach(*val, tgt, rate, dt);
            *val = nv;
            active |= m;
        }
        self.anim.press_levels.retain(|(a, v)| cur_p == Some(*a) || *v > 0.005);

        let live = !self.connected_cache.is_empty();
        let muted = STATE.master_muted.load(Ordering::Relaxed);
        let raw_peak = if live && !muted {
            ((STATE.last_peak_permille.load(Ordering::Relaxed).min(1000) as f32) / 1000.0).powf(0.68)
        } else {
            0.0
        };
        let vu_rate = if raw_peak > self.anim.vu_level { 26.0 } else { 9.5 };
        let (nv, vm) = approach(self.anim.vu_level, raw_peak, vu_rate, dt);
        self.anim.vu_level = nv;
        active |= vm;

        if self.anim.vu_level >= self.anim.vu_peak {
            self.anim.vu_peak = self.anim.vu_level;
            self.anim.vu_peak_hold = 0.45;
        } else if self.anim.vu_peak > 0.004 {
            if self.anim.vu_peak_hold > 0.0 {
                self.anim.vu_peak_hold = (self.anim.vu_peak_hold - dt).max(0.0);
            } else {
                self.anim.vu_peak = (self.anim.vu_peak - dt * 0.65).max(0.0);
            }
            active = true;
        }

        if live {
            self.anim.pulse_phase = (self.anim.pulse_phase + dt * 2.4) % core::f32::consts::TAU;
            active = true;
        }
        if self.focus != TextField::None {
            self.anim.caret_phase = (self.anim.caret_phase + dt) % 1.0;
            active = true;
        }
        active
    }

    #[inline]
    fn hover_for(&self, act: HitAction) -> f32 {
        self.anim.hover_levels.iter().find(|(a, _)| *a == act).map(|(_, v)| *v).unwrap_or(0.0)
    }

    #[inline]
    fn press_for(&self, act: HitAction) -> f32 {
        self.anim.press_levels.iter().find(|(a, _)| *a == act).map(|(_, v)| *v).unwrap_or(0.0)
    }
}

static UI: OnceLock<Mutex<UiState>> = OnceLock::new();

static mut FONT_TITLE: HFONT = null_mut();
static mut FONT_H2: HFONT = null_mut();
static mut FONT_BOLD: HFONT = null_mut();
static mut FONT_BODY: HFONT = null_mut();
static mut FONT_SUB: HFONT = null_mut();

fn wide(s: &str) -> Vec<u16> {
    let mut v: Vec<u16> = s.encode_utf16().collect();
    v.push(0);
    v
}

unsafe fn draw_str(hdc: HDC, font: HFONT, color: Rgb, mut rc: RECT, text: &str, flags: u32) {
    SelectObject(hdc, font as HGDIOBJ);
    SetTextColor(hdc, color.gdi());
    let w: Vec<u16> = text.encode_utf16().collect();
    if !w.is_empty() {
        DrawTextW(hdc, w.as_ptr(), w.len() as i32, &mut rc, flags | DT_NOPREFIX);
    }
}

unsafe fn copy_to_clipboard(hwnd: HWND, text: &str) {
    let u16s = wide(text);
    let bytes = u16s.len() * 2;
    if OpenClipboard(hwnd) != 0 {
        EmptyClipboard();
        let hmem = GlobalAlloc(GMEM_MOVEABLE, bytes);
        if !hmem.is_null() {
            let ptr = GlobalLock(hmem) as *mut u16;
            if !ptr.is_null() {
                core::ptr::copy_nonoverlapping(u16s.as_ptr(), ptr, u16s.len());
                GlobalUnlock(hmem);
                SetClipboardData(CF_UNICODETEXT, hmem);
            }
        }
        CloseClipboard();
    }
}

unsafe fn paste_from_clipboard(hwnd: HWND) -> Option<String> {
    if OpenClipboard(hwnd) == 0 { return None; }
    let handle = GetClipboardData(CF_UNICODETEXT);
    let mut out = None;
    if !handle.is_null() {
        let ptr = GlobalLock(handle) as *const u16;
        if !ptr.is_null() {
            let mut len = 0usize;
            while *ptr.add(len) != 0 && len < 64 { len += 1; }
            out = Some(String::from_utf16_lossy(core::slice::from_raw_parts(ptr, len)));
            GlobalUnlock(handle);
        }
    }
    CloseClipboard();
    out
}

unsafe fn enable_win10_per_monitor_dpi_v2() {
    let u32_mod = LoadLibraryA(b"user32.dll\0".as_ptr());
    if !u32_mod.is_null() {
        let p = GetProcAddress(u32_mod, b"SetProcessDpiAwarenessContext\0".as_ptr());
        if !p.is_null() {
            type FnSetDpiCtx = unsafe extern "system" fn(isize) -> i32;
            let f: FnSetDpiCtx = core::mem::transmute(p);
            let _ = f(-4);
        }
    }
}

unsafe fn query_window_dpi(hwnd: HWND) -> i32 {
    let u32_mod = LoadLibraryA(b"user32.dll\0".as_ptr());
    if !u32_mod.is_null() {
        let p = GetProcAddress(u32_mod, b"GetDpiForWindow\0".as_ptr());
        if !p.is_null() {
            type FnGetDpi = unsafe extern "system" fn(HWND) -> u32;
            let f: FnGetDpi = core::mem::transmute(p);
            let d = f(hwnd) as i32;
            if (72..=384).contains(&d) { return d; }
        }
    }
    96
}

unsafe fn resize_client_to_dpi(hwnd: HWND, dpi: i32) {
    let mut rc = RECT::new(0, 0, scale_dpi(BASE_W, dpi), scale_dpi(BASE_H, dpi));
    let mut adjusted = false;
    let u32_mod = LoadLibraryA(b"user32.dll\0".as_ptr());
    if !u32_mod.is_null() {
        let p = GetProcAddress(u32_mod, b"AdjustWindowRectExForDpi\0".as_ptr());
        if !p.is_null() {
            type FnAdjDpi = unsafe extern "system" fn(*mut RECT, u32, i32, u32, u32) -> i32;
            let f: FnAdjDpi = core::mem::transmute(p);
            adjusted = f(&mut rc, WIN_STYLE, 0, 0, dpi as u32) != 0;
        }
    }
    if !adjusted { AdjustWindowRectEx(&mut rc, WIN_STYLE, 0, 0); }
    SetWindowPos(hwnd, null_mut(), 0, 0, rc.right - rc.left, rc.bottom - rc.top, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
}

unsafe fn apply_win10_titlebar_theme(hwnd: HWND, dark_mode: bool) {
    let dwm = LoadLibraryA(b"dwmapi.dll\0".as_ptr());
    if !dwm.is_null() {
        let p = GetProcAddress(dwm, b"DwmSetWindowAttribute\0".as_ptr());
        if !p.is_null() {
            type FnDwmSetAttr = unsafe extern "system" fn(HWND, u32, *const c_void, u32) -> i32;
            let set_attr: FnDwmSetAttr = core::mem::transmute(p);
            let dark_val: i32 = if dark_mode { 1 } else { 0 };
            let _ = set_attr(hwnd, 20, (&dark_val as *const i32).cast(), 4);
            let round_pref: i32 = 2;
            let _ = set_attr(hwnd, 33, (&round_pref as *const i32).cast(), 4);
        }
    }
}

unsafe fn load_app_icon(hinst: *mut c_void, size_px: i32) -> HICON {
    let icon = LoadImageW(hinst, APP_ICON_RES_ID, IMAGE_ICON, size_px, size_px, LR_SHARED);
    if !icon.is_null() { icon } else { LoadIconW(null_mut(), IDI_APPLICATION) }
}

unsafe fn sync_timer_rate(hwnd: HWND, ui: &mut UiState, active: bool) {
    if ui.anim.hidden_to_tray {
        set_hires_timer(false);
        return;
    }
    if active && !ui.anim.fast_timer {
        ui.anim.fast_timer = true;
        set_hires_timer(true);
        SetTimer(hwnd, TIMER_UI_REFRESH, TIMER_FAST_MS, null());
    } else if !active && ui.anim.fast_timer {
        ui.anim.fast_timer = false;
        set_hires_timer(false);
        SetTimer(hwnd, TIMER_UI_REFRESH, TIMER_IDLE_MS, null());
    }
}

// ============================================================================
// Visual-First, Theme-Aware Rendering Pipeline
// ============================================================================

unsafe fn render_frame(hdc: HDC, cv: &mut DibCanvas<'_>) {
    let mut ui = match UI.get().unwrap().lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    ui.hit_zones.clear();

    let live_sources = list_connected_sources();
    for src in &live_sources {
        let ip_u32 = u32::from(src.ip);
        if !ui.last_recorded_clients.contains(&ip_u32) {
            ui.last_recorded_clients.push(ip_u32);
            let s_ip = src.ip.to_string();
            ui.cfg.remember_peer_ip(&s_ip);
            seed_saved_peers(&ui.cfg.saved_peers);
        }
    }
    ui.connected_cache = live_sources;

    let th = ui.active_colors();
    let w = cv.w;
    let h = cv.h;
    let dpi = ui.dpi;
    let tr = ui.tr();
    let s = move |v: i32| scale_dpi(v, dpi);
    cv.clear(th.canvas);
    SetBkMode(hdc, TRANSPARENT);

    // Top Chrome Bar (clean: Logo + Soundlink + Gliding Tabs + Tray Dock Icon Button)
    let nav_h = s(60);
    cv.fill_rect_solid(RECT::new(0, 0, w, nav_h), th.chrome);
    cv.fill_rect_solid(RECT::new(0, nav_h - 1, w, nav_h), th.border);

    let logo_rc = RECT::new(s(20), s(13), s(54), s(47));
    cv.round_rect(logo_rc, th.canvas, th.border_hover, s(radius::MD) as f32);
    cv.draw_brand_logo(logo_rc.inset(s(1)), th.accent);
    draw_str(hdc, FONT_TITLE, th.text_primary, RECT::new(s(64), s(13), s(210), s(47)), "Soundlink", DT_SINGLELINE | DT_LEFT | DT_VCENTER);

    let tabs = [
        (Tab::Player, tr.tab_player),
        (Tab::Audio, tr.tab_audio),
        (Tab::Settings, tr.tab_settings),
    ];
    let tab_w = s(76);
    let tray_btn_w = s(36);
    let seg_pad = s(3);
    let seg_w = tab_w * 3 + seg_pad * 2;
    let seg_x = w - s(20) - tray_btn_w - s(10) - seg_w;
    let seg_rc = RECT::new(seg_x, s(13), seg_x + seg_w, s(47));
    cv.round_rect(seg_rc, th.well, th.border, s(radius::MD) as f32);

    let pill_x = seg_x + seg_pad + (ui.anim.tab_pill.value * (tab_w as f32)).round() as i32;
    let pill_rc = RECT::new(pill_x, seg_rc.top + seg_pad, pill_x + tab_w, seg_rc.bottom - seg_pad);
    cv.round_rect(pill_rc, th.accent_soft, th.accent_border, s(radius::SM) as f32);

    for (idx, (t, lbl)) in tabs.iter().enumerate() {
        let tx = seg_x + seg_pad + (idx as i32) * tab_w;
        let trc = RECT::new(tx, seg_rc.top + seg_pad, tx + tab_w, seg_rc.bottom - seg_pad);
        let active = ui.tab == *t;
        let hov = ui.hover_for(HitAction::SwitchTab(*t));
        let txt_col = if active { th.text_primary } else { th.text_secondary.lerp(th.text_primary, hov) };
        draw_str(hdc, FONT_BOLD, txt_col, trc, lbl, DT_SINGLELINE | DT_CENTER | DT_VCENTER);
        ui.hit_zones.push(HitZone { rect: trc, action: HitAction::SwitchTab(*t) });
    }

    // Visual Tray-Dock Icon Button (replaces text "Tray")
    let tray_rc = RECT::new(w - s(20) - tray_btn_w, s(13), w - s(20), s(47));
    let tray_h = ui.hover_for(HitAction::HideToTray);
    let tray_p = ui.press_for(HitAction::HideToTray);
    cv.round_rect(
        tray_rc,
        th.subtle.lerp(th.subtle_hover, tray_h).lerp(th.subtle_pressed, tray_p),
        th.border.lerp(th.border_hover, tray_h),
        s(radius::MD) as f32,
    );
    cv.draw_icon(tray_rc.inset(s(7)), PcIcon::TrayDock, th.text_secondary.lerp(th.text_primary, tray_h), 1.0, 0.0);
    ui.hit_zones.push(HitZone { rect: tray_rc, action: HitAction::HideToTray });

    let enter_eased = ease_out_cubic(ui.anim.tab_enter);
    let dy = ((1.0 - enter_eased) * (s(9) as f32)).round() as i32;
    let alpha = 0.25 + 0.75 * enter_eased;

    match ui.tab {
        Tab::Player => render_player_tab(hdc, cv, &mut ui, &th, w, dy, alpha),
        Tab::Audio => render_audio_tab(hdc, cv, &mut ui, &th, w, dy, alpha),
        Tab::Settings => render_settings_tab(hdc, cv, &mut ui, &th, w, dy, alpha),
    }

    // Minimal Version Footer
    draw_str(
        hdc,
        FONT_SUB,
        th.text_tertiary,
        RECT::new(s(20), h - s(28), w - s(20), h - s(8)),
        concat!("Soundlink v", env!("CARGO_PKG_VERSION")),
        DT_SINGLELINE | DT_CENTER | DT_VCENTER,
    );

    // Smooth Sliding Toast Banner
    let toast_t = ui.anim.toast_anim.value.clamp(0.0, 1.0);
    if toast_t > 0.02 && !ui.toast_msg.is_empty() {
        let slide = ((1.0 - toast_t) * (s(20) as f32)).round() as i32;
        let trc = RECT::new(s(24), h - s(44) + slide, w - s(24), h - s(12) + slide);
        cv.round_rect_alpha(trc, th.accent_soft, th.accent_border, s(radius::MD) as f32, toast_t);
        if toast_t > 0.35 {
            draw_str(hdc, FONT_SUB, th.text_primary, trc, &ui.toast_msg, DT_SINGLELINE | DT_CENTER | DT_VCENTER);
        }
    }
}

unsafe fn render_player_tab(hdc: HDC, cv: &mut DibCanvas<'_>, ui: &mut UiState, th: &ThemeColors, w: i32, dy: i32, alpha: f32) {
    let dpi = ui.dpi;
    let tr = ui.tr();
    let s = move |v: i32| scale_dpi(v, dpi);
    let pad = s(20);
    let txt_pri = th.canvas.lerp(th.text_primary, alpha);
    let txt_sec = th.canvas.lerp(th.text_secondary, alpha);

    // Card 1: Audio Output (icon-first: Virtual Mic icon, Speaker icon, System Mixer sliders icon)
    let c1 = RECT::new(pad, s(74), w - pad, s(184)).offset_y(dy);
    cv.round_rect_alpha(c1, th.surface, th.border, s(radius::LG) as f32, alpha);
    draw_str(hdc, FONT_H2, txt_pri, RECT::new(pad + s(16), s(86), s(210), s(110)).offset_y(dy), tr.pc_audio_output, DT_SINGLELINE | DT_LEFT | DT_VCENTER);

    let sel_idx = STATE.selected_device_idx.load(Ordering::Relaxed).min(ui.devices.len().saturating_sub(1));
    let cur_dev = ui.devices.get(sel_idx).cloned();
    let is_vmic = cur_dev.as_ref().map(|d| d.is_virtual).unwrap_or(false);

    let b_cpl = RECT::new(w - pad - s(48), s(84), w - pad - s(16), s(112)).offset_y(dy);
    let b_spk = RECT::new(b_cpl.left - s(92), s(84), b_cpl.left - s(8), s(112)).offset_y(dy);
    let b_vmic = RECT::new(b_spk.left - s(108), s(84), b_spk.left - s(8), s(112)).offset_y(dy);

    let vh = ui.hover_for(HitAction::SelectVirtualMicMode);
    let sh = ui.hover_for(HitAction::SelectSpeakerMode);
    let ch = ui.hover_for(HitAction::OpenSoundCpl);

    cv.round_rect_alpha(
        b_vmic,
        if is_vmic { th.accent_soft } else { th.subtle.lerp(th.subtle_hover, vh) },
        if is_vmic { th.accent_border } else { th.border.lerp(th.border_hover, vh) },
        s(radius::SM) as f32,
        alpha,
    );
    cv.draw_icon(RECT::new(b_vmic.left + s(7), b_vmic.top + s(5), b_vmic.left + s(25), b_vmic.bottom - s(5)), PcIcon::Mic, if is_vmic { th.accent_text } else { txt_sec }, alpha, 0.0);
    draw_str(hdc, FONT_SUB, if is_vmic { txt_pri } else { txt_sec.lerp(txt_pri, vh) }, RECT::new(b_vmic.left + s(24), b_vmic.top, b_vmic.right - s(6), b_vmic.bottom), tr.pc_virtual_mic, DT_SINGLELINE | DT_CENTER | DT_VCENTER);

    cv.round_rect_alpha(
        b_spk,
        if !is_vmic { th.live_soft } else { th.subtle.lerp(th.subtle_hover, sh) },
        if !is_vmic { th.live_border } else { th.border.lerp(th.border_hover, sh) },
        s(radius::SM) as f32,
        alpha,
    );
    cv.draw_icon(RECT::new(b_spk.left + s(7), b_spk.top + s(5), b_spk.left + s(25), b_spk.bottom - s(5)), PcIcon::Speaker, if !is_vmic { th.live_text } else { txt_sec }, alpha, 0.0);
    draw_str(hdc, FONT_SUB, if !is_vmic { txt_pri } else { txt_sec.lerp(txt_pri, sh) }, RECT::new(b_spk.left + s(24), b_spk.top, b_spk.right - s(6), b_spk.bottom), tr.pc_speakers, DT_SINGLELINE | DT_CENTER | DT_VCENTER);

    cv.round_rect_alpha(b_cpl, th.subtle.lerp(th.subtle_hover, ch), th.border.lerp(th.border_hover, ch), s(radius::SM) as f32, alpha);
    cv.draw_icon(b_cpl.inset(s(5)), PcIcon::Sliders, txt_sec.lerp(txt_pri, ch), alpha, 0.0);

    ui.hit_zones.push(HitZone { rect: b_vmic, action: HitAction::SelectVirtualMicMode });
    ui.hit_zones.push(HitZone { rect: b_spk, action: HitAction::SelectSpeakerMode });
    ui.hit_zones.push(HitZone { rect: b_cpl, action: HitAction::OpenSoundCpl });

    let prev_rc = RECT::new(pad + s(16), s(120), pad + s(48), s(150)).offset_y(dy);
    let dev_box = RECT::new(pad + s(54), s(120), w - pad - s(54), s(150)).offset_y(dy);
    let next_rc = RECT::new(w - pad - s(48), s(120), w - pad - s(16), s(150)).offset_y(dy);
    let ph = ui.hover_for(HitAction::CycleDevice(-1));
    let nh = ui.hover_for(HitAction::CycleDevice(1));

    cv.round_rect_alpha(prev_rc, th.subtle.lerp(th.subtle_hover, ph), th.border.lerp(th.border_hover, ph), s(radius::SM) as f32, alpha);
    cv.draw_chevron(prev_rc, false, th.text_primary, alpha);
    cv.round_rect_alpha(dev_box, th.well, th.border, s(radius::SM) as f32, alpha);
    let dev_name = cur_dev.as_ref().map(|d| d.name.as_str()).unwrap_or(tr.pc_no_device);
    draw_str(hdc, FONT_BODY, txt_pri, RECT::new(dev_box.left + s(12), dev_box.top, dev_box.right - s(12), dev_box.bottom), dev_name, DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
    cv.round_rect_alpha(next_rc, th.subtle.lerp(th.subtle_hover, nh), th.border.lerp(th.border_hover, nh), s(radius::SM) as f32, alpha);
    cv.draw_chevron(next_rc, true, th.text_primary, alpha);

    ui.hit_zones.push(HitZone { rect: prev_rc, action: HitAction::CycleDevice(-1) });
    ui.hit_zones.push(HitZone { rect: next_rc, action: HitAction::CycleDevice(1) });

    let mic_sub = match cur_dev.and_then(|d| d.paired_mic_name) {
        Some(m) => format!("{} {m}", tr.pc_active_mic_prefix),
        None => tr.pc_monitor_hint.to_string(),
    };
    cv.circle_alpha((pad + s(21)) as f32, (s(166) + dy) as f32, s(3) as f32, if is_vmic { th.live } else { th.warn }, alpha);
    draw_str(hdc, FONT_SUB, if is_vmic { th.live_text } else { th.warn }, RECT::new(pad + s(30), s(156), w - pad - s(16), s(176)).offset_y(dy), &mic_sub, DT_SINGLELINE | DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS);

    // Card 2: Live Mixer + Symmetrical VU + Visual Mute Icon & Gain Slider
    let c2 = RECT::new(pad, s(196), w - pad, s(336)).offset_y(dy);
    cv.round_rect_alpha(c2, th.surface, th.border, s(radius::LG) as f32, alpha);

    let connected = ui.connected_cache.clone();
    let is_live = !connected.is_empty();
    let muted = STATE.master_muted.load(Ordering::Relaxed);
    let pulse = if is_live { 0.5 + 0.5 * ui.anim.pulse_phase.sin() } else { 0.0 };
    let (halo_col, dot_col) = if is_live {
        if muted { (th.warn_soft, th.warn) } else { (th.live_soft, th.live) }
    } else {
        (th.accent_soft, th.accent)
    };
    let dot_cx = (pad + s(24)) as f32;
    let dot_cy = (s(220) + dy) as f32;
    cv.circle_alpha(dot_cx, dot_cy, (s(8) as f32) + pulse * (s(3) as f32), halo_col, alpha);
    cv.circle_alpha(dot_cx, dot_cy, s(4) as f32, dot_col, alpha);

    if is_live {
        let line = if connected.len() == 1 {
            let c = &connected[0];
            let khz = c.sample_rate / 1000;
            let ip_s = c.ip.to_string();
            let tag = if c.name.contains(&ip_s) { c.name.clone() } else { format!("{} | {}", c.name, ip_s) };
            if c.rtt_ms > 0.0 { format!("{tag} | {khz} kHz | {:.1} ms", c.rtt_ms) } else { format!("{tag} | {khz} kHz") }
        } else {
            let names: Vec<&str> = connected.iter().map(|c| c.name.as_str()).collect();
            format!("{} ({}) | {}", tr.pc_connected_count, connected.len(), names.join(" + "))
        };
        draw_str(hdc, FONT_BOLD, txt_pri, RECT::new(pad + s(40), s(208), w - pad - s(58), s(232)).offset_y(dy), &line, DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
        let stop_rc = RECT::new(w - pad - s(48), s(206), w - pad - s(16), s(234)).offset_y(dy);
        let sth = ui.hover_for(HitAction::DisconnectAll);
        cv.round_rect_alpha(stop_rc, th.danger_soft.lerp(th.danger, sth * 0.25), th.danger_border.lerp(th.danger, sth), s(radius::SM) as f32, alpha);
        cv.draw_icon(stop_rc.inset(s(6)), PcIcon::StopSquare, th.danger, alpha, 0.0);
        ui.hit_zones.push(HitZone { rect: stop_rc, action: HitAction::DisconnectAll });
    } else {
        let primary_ip = ui.net_info.interfaces.first().map(|i| i.ip.to_string()).unwrap_or_else(|| String::from("0.0.0.0"));
        let port = STATE.port.load(Ordering::Relaxed);
        draw_str(hdc, FONT_BOLD, txt_pri, RECT::new(pad + s(40), s(208), w - pad - s(16), s(232)).offset_y(dy), &format!("{primary_ip}:{port}"), DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
    }

    // Symmetrical Animated VU Meter
    let vu_rc = RECT::new(pad + s(16), s(246), w - pad - s(16), s(272)).offset_y(dy);
    cv.round_rect_alpha(vu_rc, th.well, th.border, s(radius::SM) as f32, alpha);
    let segs = 36;
    let inner_w = vu_rc.right - vu_rc.left - s(12);
    let seg_gap = s(3).max(2);
    let seg_w = ((inner_w - (segs - 1) * seg_gap) / segs).max(3);
    let total_segs_w = segs * seg_w + (segs - 1) * seg_gap;
    let vu_start_x = vu_rc.left + ((vu_rc.right - vu_rc.left) - total_segs_w) / 2;
    let lit = (ui.anim.vu_level * (segs as f32)).round() as i32;
    let peak_idx = if ui.anim.vu_peak > 0.03 { ((ui.anim.vu_peak * (segs as f32)).round() as i32 - 1).clamp(0, segs - 1) } else { -1 };
    for i in 0..segs {
        let sx = vu_start_x + i * (seg_w + seg_gap);
        let sr = RECT::new(sx, vu_rc.top + s(5), sx + seg_w, vu_rc.bottom - s(5));
        let col = if i < lit || i == peak_idx {
            if i > 30 { th.danger } else if i > 23 { th.warn } else { th.live }
        } else {
            th.subtle
        };
        cv.round_rect_alpha(sr, col, col, 2.0, alpha);
    }

    // Visual Mic / Mic-Slash Mute Icon Button + Gain Slider + Compact Telemetry
    let mute_rc = RECT::new(pad + s(16), s(284), pad + s(52), s(316)).offset_y(dy);
    let mh = ui.hover_for(HitAction::ToggleMute);
    let mp = ui.press_for(HitAction::ToggleMute);
    cv.round_rect_alpha(
        mute_rc,
        if muted { th.warn_soft } else { th.subtle.lerp(th.subtle_hover, mh).lerp(th.subtle_pressed, mp) },
        if muted { th.warn_border } else { th.border.lerp(th.border_hover, mh) },
        s(radius::SM) as f32,
        alpha,
    );
    cv.draw_icon(mute_rc.inset(s(6)), if muted { PcIcon::MicMuted } else { PcIcon::Mic }, if muted { th.warn } else { txt_pri }, alpha, 0.0);
    ui.hit_zones.push(HitZone { rect: mute_rc, action: HitAction::ToggleMute });

    let gain = STATE.gain_pct.load(Ordering::Relaxed);
    let vol_rc = RECT::new(pad + s(64), s(284), w - pad - s(134), s(316)).offset_y(dy);
    ui.vol_rect = vol_rc;
    let vol_halo = if ui.dragging == DragSlider::Volume { ui.anim.drag_halo.value } else { 0.0 };
    cv.slider(vol_rc, ui.anim.vol_anim.value, th.accent, vol_halo, th, alpha);
    ui.hit_zones.push(HitZone { rect: vol_rc, action: HitAction::Drag(DragSlider::Volume) });
    draw_str(hdc, FONT_BOLD, txt_pri, RECT::new(w - pad - s(126), s(286), w - pad - s(76), s(314)).offset_y(dy), &format!("{gain}%"), DT_SINGLELINE | DT_RIGHT | DT_VCENTER);

    let target_ms = STATE.target_buffer_ms.load(Ordering::Relaxed);
    let lost = total_dropped_packets();
    let badge_txt = if is_live && lost > 0 { format!("{target_ms}ms | -{lost}") } else { format!("{target_ms} ms") };
    let buf_badge = RECT::new(w - pad - s(68), s(288), w - pad - s(16), s(312)).offset_y(dy);
    cv.round_rect_alpha(buf_badge, th.well, th.border, s(6) as f32, alpha);
    draw_str(hdc, FONT_SUB, th.text_tertiary, buf_badge, &badge_txt, DT_SINGLELINE | DT_CENTER | DT_VCENTER);

    // Card 3: Multi-Device Connection & Live Sources
    let c3 = RECT::new(pad, s(348), w - pad, s(628)).offset_y(dy);
    cv.round_rect_alpha(c3, th.surface, th.border, s(radius::LG) as f32, alpha);
    draw_str(hdc, FONT_H2, txt_pri, RECT::new(pad + s(16), s(360), s(280), s(384)).offset_y(dy), tr.pc_connect_phone, DT_SINGLELINE | DT_LEFT | DT_VCENTER);

    // Spinning Refresh Icon Button
    let ref_rc = RECT::new(w - pad - s(48), s(358), w - pad - s(16), s(386)).offset_y(dy);
    let rh = ui.hover_for(HitAction::RefreshDevices);
    let rp = ui.press_for(HitAction::RefreshDevices);
    cv.round_rect_alpha(ref_rc, th.subtle.lerp(th.subtle_hover, rh).lerp(th.subtle_pressed, rp), th.border.lerp(th.border_hover, rh), s(radius::SM) as f32, alpha);
    cv.draw_icon(ref_rc.inset(s(5)), PcIcon::Refresh, txt_sec.lerp(txt_pri, rh), alpha, ui.anim.refresh_spin);
    ui.hit_zones.push(HitZone { rect: ref_rc, action: HitAction::RefreshDevices });

    // IP Input + Connect CTA
    let ip_focused = ui.focus == TextField::ConnectIp;
    let caret_on = ip_focused && ui.anim.caret_phase < 0.55;
    let ip_rc = RECT::new(pad + s(16), s(396), w - pad - s(110), s(430)).offset_y(dy);
    let conn_ip_rc = RECT::new(w - pad - s(102), s(396), w - pad - s(16), s(430)).offset_y(dy);
    let cih = ui.hover_for(HitAction::ConnectManualIp);
    let cip = ui.press_for(HitAction::ConnectManualIp);
    cv.round_rect_alpha(ip_rc, th.well, if ip_focused { th.accent } else { th.border }, s(radius::MD) as f32, alpha);
    let ip_disp = if ui.ip_input.is_empty() {
        if caret_on { String::from("|") } else if ip_focused { String::new() } else { tr.pc_ip_placeholder.to_string() }
    } else if caret_on {
        format!("{}|", ui.ip_input)
    } else {
        ui.ip_input.clone()
    };
    draw_str(hdc, FONT_BODY, if ui.ip_input.is_empty() && !ip_focused { th.text_tertiary } else { txt_pri }, RECT::new(ip_rc.left + s(12), ip_rc.top, ip_rc.right - s(10), ip_rc.bottom), &ip_disp, DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
    let cta_col = th.accent.lerp(th.accent_hover, cih).lerp(th.accent_pressed, cip);
    cv.round_rect_alpha(conn_ip_rc, cta_col, cta_col, s(radius::MD) as f32, alpha);
    draw_str(hdc, FONT_BOLD, th.accent_on, conn_ip_rc, tr.btn_connect, DT_SINGLELINE | DT_CENTER | DT_VCENTER);
    ui.hit_zones.push(HitZone { rect: ip_rc, action: HitAction::FocusField(TextField::ConnectIp) });
    ui.hit_zones.push(HitZone { rect: conn_ip_rc, action: HitAction::ConnectManualIp });

    // Device Rows with Phone Silhouettes + Icon Controls (Mute + Stop)
    let mut row_idx = 0i32;
    for c in connected.iter().take(3) {
        let ry = s(442) + row_idx * s(56);
        let row = RECT::new(pad + s(16), ry, w - pad - s(16), ry + s(48)).offset_y(dy);
        cv.round_rect_alpha(row, th.well, if c.muted { th.warn_border } else { th.live_border }, s(radius::MD) as f32, alpha);

        let phone_ic = RECT::new(row.left + s(10), row.top + s(13), row.left + s(32), row.bottom - s(13));
        cv.draw_icon(phone_ic, PcIcon::Phone, if c.muted { th.warn } else { th.live }, alpha, 0.0);

        let ip_s = c.ip.to_string();
        let row_title = if c.name.contains(&ip_s) { c.name.clone() } else { format!("{} | {}", c.name, ip_s) };
        let khz = c.sample_rate / 1000;
        let sub = if c.rtt_ms > 0.0 { format!("{khz} kHz | {:.1} ms", c.rtt_ms) } else { format!("{khz} kHz") };
        draw_str(hdc, FONT_BOLD, txt_pri, RECT::new(row.left + s(38), row.top + s(6), row.right - s(104), row.top + s(25)), &row_title, DT_SINGLELINE | DT_LEFT | DT_END_ELLIPSIS);
        draw_str(hdc, FONT_SUB, if c.muted { th.warn } else { th.live_text }, RECT::new(row.left + s(38), row.top + s(25), row.right - s(104), row.bottom - s(5)), &sub, DT_SINGLELINE | DT_LEFT);

        // Per-device Mic Mute Icon Button
        let mbtn = RECT::new(row.right - s(84), row.top + s(8), row.right - s(50), row.bottom - s(8));
        let mbh = ui.hover_for(HitAction::ToggleSourceMute(c.ip));
        cv.round_rect_alpha(
            mbtn,
            if c.muted { th.warn_soft } else { th.subtle.lerp(th.subtle_hover, mbh) },
            if c.muted { th.warn_border } else { th.border.lerp(th.border_hover, mbh) },
            s(radius::SM) as f32,
            alpha,
        );
        cv.draw_icon(mbtn.inset(s(6)), if c.muted { PcIcon::MicMuted } else { PcIcon::Mic }, if c.muted { th.warn } else { txt_pri }, alpha, 0.0);
        ui.hit_zones.push(HitZone { rect: mbtn, action: HitAction::ToggleSourceMute(c.ip) });

        // Per-device Stop Icon Button
        let sbtn = RECT::new(row.right - s(42), row.top + s(8), row.right - s(8), row.bottom - s(8));
        let sbh = ui.hover_for(HitAction::DisconnectSource(c.ip));
        cv.round_rect_alpha(sbtn, th.danger_soft.lerp(th.danger, sbh * 0.22), th.danger_border.lerp(th.danger, sbh), s(radius::SM) as f32, alpha);
        cv.draw_icon(sbtn.inset(s(7)), PcIcon::StopSquare, th.danger, alpha, 0.0);
        ui.hit_zones.push(HitZone { rect: sbtn, action: HitAction::DisconnectSource(c.ip) });

        row_idx += 1;
    }

    let phones = ui.phones_cache.clone();
    for p in &phones {
        if row_idx >= 3 { break; }
        if connected.iter().any(|c| c.ip == p.ip) { continue; }
        let ry = s(442) + row_idx * s(56);
        let row = RECT::new(pad + s(16), ry, w - pad - s(16), ry + s(48)).offset_y(dy);
        cv.round_rect_alpha(row, th.well, th.border, s(radius::MD) as f32, alpha);

        let phone_ic = RECT::new(row.left + s(10), row.top + s(13), row.left + s(32), row.bottom - s(13));
        cv.draw_icon(phone_ic, PcIcon::Phone, if p.app_ready { th.live } else { th.text_tertiary }, alpha, 0.0);

        let ip_s = p.ip.to_string();
        let peer_title = if p.name.contains(&ip_s) { p.name.clone() } else { format!("{} | {}", p.name, ip_s) };
        let badge = if p.app_ready { tr.pc_badge_ready } else if p.saved { tr.pc_badge_saved } else { tr.pc_badge_recent };
        let t_icon = match p.transport {
            "USB" => PcIcon::Usb,
            "VPN" => PcIcon::Vpn,
            _ => PcIcon::Wifi,
        };
        let sub_col = if p.app_ready { th.live_text } else { txt_sec };
        draw_str(hdc, FONT_BOLD, txt_pri, RECT::new(row.left + s(38), row.top + s(6), row.right - s(100), row.top + s(25)), &peer_title, DT_SINGLELINE | DT_LEFT | DT_END_ELLIPSIS);
        cv.draw_icon(RECT::new(row.left + s(38), row.top + s(27), row.left + s(52), row.top + s(41)), t_icon, sub_col, alpha, 0.0);
        draw_str(hdc, FONT_SUB, sub_col, RECT::new(row.left + s(56), row.top + s(25), row.right - s(100), row.bottom - s(5)), badge, DT_SINGLELINE | DT_LEFT);

        let cbtn = RECT::new(row.right - s(88), row.top + s(8), row.right - s(8), row.bottom - s(8));
        let cbh = ui.hover_for(HitAction::ConnectPeer(p.ip));
        let cbp = ui.press_for(HitAction::ConnectPeer(p.ip));
        let btn_bg = th.accent.lerp(th.accent_hover, cbh).lerp(th.accent_pressed, cbp);
        cv.round_rect_alpha(cbtn, btn_bg, btn_bg, s(radius::SM) as f32, alpha);
        draw_str(hdc, FONT_BOLD, th.accent_on, cbtn, tr.btn_connect, DT_SINGLELINE | DT_CENTER | DT_VCENTER);
        ui.hit_zones.push(HitZone { rect: cbtn, action: HitAction::ConnectPeer(p.ip) });

        row_idx += 1;
    }

    if row_idx == 0 {
        draw_str(hdc, FONT_BODY, txt_sec, RECT::new(pad + s(16), s(464), w - pad - s(16), s(488)).offset_y(dy), tr.pc_listening_lan, DT_SINGLELINE | DT_LEFT | DT_END_ELLIPSIS);
        draw_str(hdc, FONT_SUB, th.text_tertiary, RECT::new(pad + s(16), s(492), w - pad - s(16), s(514)).offset_y(dy), tr.pc_add_device_hint, DT_SINGLELINE | DT_LEFT | DT_END_ELLIPSIS);
    }
}

unsafe fn render_audio_tab(hdc: HDC, cv: &mut DibCanvas<'_>, ui: &mut UiState, th: &ThemeColors, w: i32, dy: i32, alpha: f32) {
    let dpi = ui.dpi;
    let tr = ui.tr();
    let s = move |v: i32| scale_dpi(v, dpi);
    let pad = s(20);
    let txt_pri = th.canvas.lerp(th.text_primary, alpha);
    let txt_sec = th.canvas.lerp(th.text_secondary, alpha);

    // Card 1: Buffer & Latency
    let c1 = RECT::new(pad, s(74), w - pad, s(212)).offset_y(dy);
    cv.round_rect_alpha(c1, th.surface, th.border, s(radius::LG) as f32, alpha);
    let target_ms = STATE.target_buffer_ms.load(Ordering::Relaxed);
    draw_str(hdc, FONT_H2, txt_pri, RECT::new(pad + s(16), s(86), s(360), s(108)).offset_y(dy), &format!("{} ({target_ms} ms)", tr.pc_latency_title), DT_SINGLELINE | DT_LEFT);

    let presets = [(10u32, tr.pc_preset_low), (25, tr.pc_preset_balanced), (60, tr.pc_preset_safe)];
    let pw = (w - pad * 2 - s(52)) / 3;
    for (i, (ms, lbl)) in presets.iter().enumerate() {
        let bx = pad + s(16) + (i as i32) * (pw + s(10));
        let rc = RECT::new(bx, s(116), bx + pw, s(146)).offset_y(dy);
        let active = target_ms == *ms;
        let hv = ui.hover_for(HitAction::SetBufferPreset(*ms));
        cv.round_rect_alpha(
            rc,
            if active { th.accent_soft } else { th.subtle.lerp(th.subtle_hover, hv) },
            if active { th.accent_border } else { th.border.lerp(th.border_hover, hv) },
            s(radius::MD) as f32,
            alpha,
        );
        draw_str(hdc, FONT_BOLD, if active { txt_pri } else { txt_sec.lerp(txt_pri, hv) }, rc, lbl, DT_SINGLELINE | DT_CENTER | DT_VCENTER);
        ui.hit_zones.push(HitZone { rect: rc, action: HitAction::SetBufferPreset(*ms) });
    }

    let buf_rc = RECT::new(pad + s(16), s(158), w - pad - s(16), s(184)).offset_y(dy);
    ui.buf_rect = buf_rc;
    let buf_halo = if ui.dragging == DragSlider::BufferMs { ui.anim.drag_halo.value } else { 0.0 };
    cv.slider(buf_rc, ui.anim.buf_anim.value, th.accent, buf_halo, th, alpha);
    ui.hit_zones.push(HitZone { rect: buf_rc, action: HitAction::Drag(DragSlider::BufferMs) });
    draw_str(hdc, FONT_SUB, th.text_tertiary, RECT::new(pad + s(16), s(186), pad + s(72), s(202)).offset_y(dy), "5 ms", DT_SINGLELINE | DT_LEFT);
    draw_str(hdc, FONT_SUB, th.text_tertiary, RECT::new(w - pad - s(72), s(186), w - pad - s(16), s(202)).offset_y(dy), "150 ms", DT_SINGLELINE | DT_RIGHT);

    // Card 2: Visual-First Single-Line Processing Rows (Icon + Crisp Title + Control)
    let c2 = RECT::new(pad, s(224), w - pad, s(520)).offset_y(dy);
    cv.round_rect_alpha(c2, th.surface, th.border, s(radius::LG) as f32, alpha);
    draw_str(hdc, FONT_H2, txt_pri, RECT::new(pad + s(16), s(236), s(360), s(258)).offset_y(dy), tr.pc_audio_proc, DT_SINGLELINE | DT_LEFT);

    // Row 1: Ambient Noise Removal
    let dn_y = s(266) + dy;
    let cur_dn = STATE.denoise_level.load(Ordering::Relaxed);
    cv.draw_icon(RECT::new(pad + s(16), dn_y + s(6), pad + s(38), dn_y + s(28)), PcIcon::WaveFilter, if cur_dn > 0 { th.accent } else { txt_sec }, alpha, 0.0);
    draw_str(hdc, FONT_BOLD, txt_pri, RECT::new(pad + s(46), dn_y, s(300), dn_y + s(34)), tr.pc_env_denoise, DT_SINGLELINE | DT_VCENTER);
    let d_item_w = s(74);
    let d_pad = s(3);
    let d_seg_w = d_item_w * 3 + d_pad * 2;
    let d_seg = RECT::new(w - pad - s(16) - d_seg_w, dn_y + s(1), w - pad - s(16), dn_y + s(33));
    cv.round_rect_alpha(d_seg, th.well, th.border, s(radius::SM) as f32, alpha);
    let d_px = d_seg.left + d_pad + (ui.anim.denoise_pill.value * (d_item_w as f32)).round() as i32;
    cv.round_rect_alpha(RECT::new(d_px, d_seg.top + d_pad, d_px + d_item_w, d_seg.bottom - d_pad), th.accent_soft, th.accent_border, s(6) as f32, alpha);
    for (i, (lvl, lbl)) in [(0u8, tr.label_off), (1, tr.pc_denoise_bal), (2, tr.pc_denoise_strong)].iter().enumerate() {
        let bx = d_seg.left + d_pad + (i as i32) * d_item_w;
        let rc = RECT::new(bx, d_seg.top + d_pad, bx + d_item_w, d_seg.bottom - d_pad);
        let active = cur_dn == *lvl;
        let hv = ui.hover_for(HitAction::SetDenoiseLevel(*lvl));
        draw_str(hdc, FONT_SUB, if active { txt_pri } else { txt_sec.lerp(txt_pri, hv) }, rc, lbl, DT_SINGLELINE | DT_CENTER | DT_VCENTER);
        ui.hit_zones.push(HitZone { rect: rc, action: HitAction::SetDenoiseLevel(*lvl) });
    }

    cv.divider(pad + s(16), w - pad - s(16), s(308) + dy, th.divider);

    // Row 2: Keyboard Filter
    let kb_y = s(316) + dy;
    let kb_on = ui.cfg.keyboard_suppress;
    cv.draw_icon(RECT::new(pad + s(16), kb_y + s(6), pad + s(38), kb_y + s(28)), PcIcon::Keyboard, if kb_on { th.accent } else { txt_sec }, alpha, 0.0);
    draw_str(hdc, FONT_BOLD, txt_pri, RECT::new(pad + s(46), kb_y, w - pad - s(80), kb_y + s(34)), tr.pc_kb_suppress, DT_SINGLELINE | DT_VCENTER);
    cv.toggle_switch(RECT::new(w - pad - s(64), kb_y + s(4), w - pad - s(16), kb_y + s(30)), ui.anim.sw_kb_suppress.value, ui.hover_for(HitAction::ToggleKeyboardSuppress), th, alpha);
    ui.hit_zones.push(HitZone { rect: RECT::new(pad + s(16), kb_y, w - pad - s(16), kb_y + s(34)), action: HitAction::ToggleKeyboardSuppress });

    cv.divider(pad + s(16), w - pad - s(16), s(358) + dy, th.divider);

    // Row 3: Noise Gate Slider
    let ng_y = s(366) + dy;
    let gate_pm = STATE.noise_gate_permille.load(Ordering::Relaxed);
    cv.draw_icon(RECT::new(pad + s(16), ng_y + s(1), pad + s(38), ng_y + s(23)), PcIcon::Gate, if gate_pm > 0 { th.live } else { txt_sec }, alpha, 0.0);
    let gate_lbl = if gate_pm == 0 { format!("{}: {}", tr.pc_noise_gate, tr.label_off) } else { format!("{}: {:.1}%", tr.pc_noise_gate, (gate_pm as f32) * 0.1) };
    draw_str(hdc, FONT_BOLD, txt_pri, RECT::new(pad + s(46), ng_y, w - pad - s(16), ng_y + s(24)), &gate_lbl, DT_SINGLELINE | DT_VCENTER);
    let gate_rc = RECT::new(pad + s(16), ng_y + s(26), w - pad - s(16), ng_y + s(50));
    ui.gate_rect = gate_rc;
    let gate_halo = if ui.dragging == DragSlider::NoiseGate { ui.anim.drag_halo.value } else { 0.0 };
    cv.slider(gate_rc, ui.anim.gate_anim.value, th.live, gate_halo, th, alpha);
    ui.hit_zones.push(HitZone { rect: gate_rc, action: HitAction::Drag(DragSlider::NoiseGate) });

    cv.divider(pad + s(16), w - pad - s(16), s(424) + dy, th.divider);

    // Row 4: Peak Guard
    let pk_y = s(432) + dy;
    cv.draw_icon(RECT::new(pad + s(16), pk_y + s(6), pad + s(38), pk_y + s(28)), PcIcon::Shield, if ui.cfg.soft_limiter { th.accent } else { txt_sec }, alpha, 0.0);
    draw_str(hdc, FONT_BOLD, txt_pri, RECT::new(pad + s(46), pk_y, w - pad - s(80), pk_y + s(34)), tr.pc_peak_protect, DT_SINGLELINE | DT_VCENTER);
    cv.toggle_switch(RECT::new(w - pad - s(64), pk_y + s(4), w - pad - s(16), pk_y + s(30)), ui.anim.sw_limiter.value, ui.hover_for(HitAction::ToggleSoftLimiter), th, alpha);
    ui.hit_zones.push(HitZone { rect: RECT::new(pad + s(16), pk_y, w - pad - s(16), pk_y + s(34)), action: HitAction::ToggleSoftLimiter });

    cv.divider(pad + s(16), w - pad - s(16), s(472) + dy, th.divider);

    // Row 5: Low Latency
    let ll_y = s(478) + dy;
    cv.draw_icon(RECT::new(pad + s(16), ll_y + s(6), pad + s(38), ll_y + s(28)), PcIcon::Bolt, if ui.cfg.use_iaudioclient3 { th.accent } else { txt_sec }, alpha, 0.0);
    draw_str(hdc, FONT_BOLD, txt_pri, RECT::new(pad + s(46), ll_y, w - pad - s(80), ll_y + s(34)), tr.pc_low_lat_mode, DT_SINGLELINE | DT_VCENTER);
    cv.toggle_switch(RECT::new(w - pad - s(64), ll_y + s(4), w - pad - s(16), ll_y + s(30)), ui.anim.sw_ac3.value, ui.hover_for(HitAction::ToggleIAudioClient3), th, alpha);
    ui.hit_zones.push(HitZone { rect: RECT::new(pad + s(16), ll_y, w - pad - s(16), ll_y + s(34)), action: HitAction::ToggleIAudioClient3 });

    // Card 3: Loopback Test
    let c3 = RECT::new(pad, s(532), w - pad, s(628)).offset_y(dy);
    cv.round_rect_alpha(c3, th.surface, th.border, s(radius::LG) as f32, alpha);
    draw_str(hdc, FONT_H2, txt_pri, RECT::new(pad + s(16), s(544), s(260), s(566)).offset_y(dy), tr.pc_mic_test, DT_SINGLELINE | DT_LEFT);

    let probe_rc = RECT::new(pad + s(16), s(574), pad + s(162), s(608)).offset_y(dy);
    let cpl_rc = RECT::new(pad + s(172), s(574), pad + s(208), s(608)).offset_y(dy);
    let prh = ui.hover_for(HitAction::RunLoopbackProbe);
    let prp = ui.press_for(HitAction::RunLoopbackProbe);
    let cph = ui.hover_for(HitAction::OpenSoundCpl);
    let pr_bg = th.accent.lerp(th.accent_hover, prh).lerp(th.accent_pressed, prp);
    cv.round_rect_alpha(probe_rc, pr_bg, pr_bg, s(radius::MD) as f32, alpha);
    cv.draw_icon(RECT::new(probe_rc.left + s(10), probe_rc.top + s(7), probe_rc.left + s(30), probe_rc.bottom - s(7)), PcIcon::Play, th.accent_on, alpha, 0.0);
    draw_str(hdc, FONT_BOLD, th.accent_on, RECT::new(probe_rc.left + s(28), probe_rc.top, probe_rc.right - s(8), probe_rc.bottom), tr.pc_run_test, DT_SINGLELINE | DT_CENTER | DT_VCENTER);

    cv.round_rect_alpha(cpl_rc, th.subtle.lerp(th.subtle_hover, cph), th.border.lerp(th.border_hover, cph), s(radius::MD) as f32, alpha);
    cv.draw_icon(cpl_rc.inset(s(7)), PcIcon::Sliders, txt_pri, alpha, 0.0);
    ui.hit_zones.push(HitZone { rect: probe_rc, action: HitAction::RunLoopbackProbe });
    ui.hit_zones.push(HitZone { rect: cpl_rc, action: HitAction::OpenSoundCpl });

    let pmsg = if ui.probe_status.is_empty() { tr.pc_test_hint } else { ui.probe_status.as_str() };
    draw_str(hdc, FONT_SUB, if ui.probe_ok { th.live_text } else { th.text_tertiary }, RECT::new(pad + s(222), s(574), w - pad - s(16), s(608)).offset_y(dy), pmsg, DT_SINGLELINE | DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS);
}

unsafe fn render_settings_tab(hdc: HDC, cv: &mut DibCanvas<'_>, ui: &mut UiState, th: &ThemeColors, w: i32, dy: i32, alpha: f32) {
    let dpi = ui.dpi;
    let tr = ui.tr();
    let s = move |v: i32| scale_dpi(v, dpi);
    let pad = s(20);
    let txt_pri = th.canvas.lerp(th.text_primary, alpha);
    let txt_sec = th.canvas.lerp(th.text_secondary, alpha);

    // Card 1: Clean Single-Line Preferences + Visual 4-Theme Swatch Picker + Language Switcher
    let c1 = RECT::new(pad, s(74), w - pad, s(362)).offset_y(dy);
    cv.round_rect_alpha(c1, th.surface, th.border, s(radius::LG) as f32, alpha);
    draw_str(hdc, FONT_H2, txt_pri, RECT::new(pad + s(16), s(86), s(260), s(108)).offset_y(dy), tr.pc_general, DT_SINGLELINE | DT_LEFT);

    let toggles = [
        (PcIcon::AutoStart, tr.pc_startup, ui.anim.sw_boot.value, ui.cfg.start_on_boot, HitAction::ToggleStartOnBoot),
        (PcIcon::TrayDock, tr.pc_start_min, ui.anim.sw_min.value, ui.cfg.start_minimized, HitAction::ToggleStartMinimized),
        (PcIcon::TrayDock, tr.pc_tray_close, ui.anim.sw_tray_close.value, ui.cfg.minimize_to_tray_on_close, HitAction::ToggleTrayOnClose),
        (PcIcon::Reconnect, tr.pc_auto_reconn, ui.anim.sw_reconnect.value, ui.cfg.auto_reconnect, HitAction::ToggleAutoReconnect),
    ];

    for (idx, (ic, title, anim_v, on, act)) in toggles.iter().enumerate() {
        let ry = s(114) + (idx as i32) * s(38) + dy;
        if idx > 0 { cv.divider(pad + s(16), w - pad - s(16), ry - s(3), th.divider); }
        cv.draw_icon(RECT::new(pad + s(16), ry + s(6), pad + s(36), ry + s(26)), *ic, if *on { th.accent } else { txt_sec }, alpha, 0.0);
        draw_str(hdc, FONT_BOLD, txt_pri, RECT::new(pad + s(44), ry, w - pad - s(80), ry + s(32)), title, DT_SINGLELINE | DT_VCENTER);
        cv.toggle_switch(RECT::new(w - pad - s(64), ry + s(3), w - pad - s(16), ry + s(29)), *anim_v, ui.hover_for(*act), th, alpha);
        ui.hit_zones.push(HitZone { rect: RECT::new(pad + s(16), ry, w - pad - s(16), ry + s(32)), action: *act });
    }

    // Visual 4-Theme Swatch Selector (zero theme-name text needed!)
    let th_y = s(268) + dy;
    cv.divider(pad + s(16), w - pad - s(16), th_y - s(4), th.divider);
    cv.draw_icon(RECT::new(pad + s(16), th_y + s(7), pad + s(36), th_y + s(27)), PcIcon::ThemePalette, th.accent, alpha, 0.0);
    draw_str(hdc, FONT_BOLD, txt_pri, RECT::new(pad + s(44), th_y, s(220), th_y + s(34)), tr.theme_section, DT_SINGLELINE | DT_VCENTER);

    let sw_size = s(26);
    let sw_gap = s(12);
    let total_sw_w = sw_size * 4 + sw_gap * 3;
    let sw_start_x = w - pad - s(16) - total_sw_w;
    for (idx, tid) in ThemeId::ALL.iter().enumerate() {
        let tc = tid.colors();
        let sx = sw_start_x + (idx as i32) * (sw_size + sw_gap);
        let rc = RECT::new(sx, th_y + s(4), sx + sw_size, th_y + s(4) + sw_size);
        let cx = (rc.left + rc.right) as f32 * 0.5;
        let cy = (rc.top + rc.bottom) as f32 * 0.5;
        let active = ui.cfg.theme == *tid;
        let hv = ui.hover_for(HitAction::SetTheme(*tid));
        let r_out = (sw_size as f32) * 0.5;
        if active {
            cv.circle_ring(cx, cy, r_out + 2.5, 2.0, th.accent, alpha);
        } else if hv > 0.05 {
            cv.circle_ring(cx, cy, r_out + 2.0, 1.5, th.border_hover, hv * alpha);
        }
        cv.circle_alpha(cx, cy, r_out - 0.5, tc.canvas, alpha);
        cv.circle_ring(cx, cy, r_out - 0.5, 1.2, tc.border_hover, alpha);
        cv.circle_alpha(cx, cy, r_out * 0.46, tc.accent, alpha);
        ui.hit_zones.push(HitZone { rect: rc.inset(-s(3)), action: HitAction::SetTheme(*tid) });
    }

    // Language Row
    let lang_y = s(314) + dy;
    cv.divider(pad + s(16), w - pad - s(16), lang_y - s(4), th.divider);
    cv.draw_icon(RECT::new(pad + s(16), lang_y + s(7), pad + s(36), lang_y + s(27)), PcIcon::Globe, txt_sec, alpha, 0.0);
    draw_str(hdc, FONT_BOLD, txt_pri, RECT::new(pad + s(44), lang_y, s(220), lang_y + s(34)), tr.lang_section, DT_SINGLELINE | DT_VCENTER);

    let l_item_w = s(74);
    let l_pad = s(3);
    let l_seg_w = l_item_w * 3 + l_pad * 2;
    let l_seg = RECT::new(w - pad - s(16) - l_seg_w, lang_y + s(1), w - pad - s(16), lang_y + s(33));
    cv.round_rect_alpha(l_seg, th.well, th.border, s(radius::SM) as f32, alpha);
    let l_px = l_seg.left + l_pad + (ui.anim.lang_pill.value * (l_item_w as f32)).round() as i32;
    cv.round_rect_alpha(RECT::new(l_px, l_seg.top + l_pad, l_px + l_item_w, l_seg.bottom - l_pad), th.accent_soft, th.accent_border, s(6) as f32, alpha);
    for (i, (pref, lbl)) in [(LangPref::Auto, tr.lang_auto), (LangPref::Ko, tr.lang_ko), (LangPref::En, tr.lang_en)].iter().enumerate() {
        let bx = l_seg.left + l_pad + (i as i32) * l_item_w;
        let rc = RECT::new(bx, l_seg.top + l_pad, bx + l_item_w, l_seg.bottom - l_pad);
        let active = ui.cfg.lang == *pref;
        let hv = ui.hover_for(HitAction::SetLangPref(*pref));
        draw_str(hdc, FONT_SUB, if active { txt_pri } else { txt_sec.lerp(txt_pri, hv) }, rc, lbl, DT_SINGLELINE | DT_CENTER | DT_VCENTER);
        ui.hit_zones.push(HitZone { rect: rc, action: HitAction::SetLangPref(*pref) });
    }

    // Card 2: Network & Host IPs (with Icon-Based Copy -> Checkmark Morph & Power-Off Icon)
    let c2 = RECT::new(pad, s(374), w - pad, s(628)).offset_y(dy);
    cv.round_rect_alpha(c2, th.surface, th.border, s(radius::LG) as f32, alpha);
    draw_str(hdc, FONT_H2, txt_pri, RECT::new(pad + s(16), s(386), s(320), s(410)).offset_y(dy), tr.pc_net_sec, DT_SINGLELINE | DT_LEFT | DT_VCENTER);

    let quit_rc = RECT::new(w - pad - s(48), s(384), w - pad - s(16), s(412)).offset_y(dy);
    let qh = ui.hover_for(HitAction::QuitApp);
    cv.round_rect_alpha(quit_rc, th.danger_soft.lerp(th.danger, qh * 0.25), th.danger_border.lerp(th.danger, qh), s(radius::SM) as f32, alpha);
    cv.draw_icon(quit_rc.inset(s(5)), PcIcon::Power, th.danger, alpha, 0.0);
    ui.hit_zones.push(HitZone { rect: quit_rc, action: HitAction::QuitApp });

    let port_f = ui.focus == TextField::UdpPort;
    let pin_f = ui.focus == TextField::SecurityPin;
    let caret_on = ui.anim.caret_phase < 0.55;
    draw_str(hdc, FONT_SUB, th.text_tertiary, RECT::new(pad + s(16), s(418), pad + s(150), s(434)).offset_y(dy), tr.pc_port, DT_SINGLELINE | DT_LEFT);
    draw_str(hdc, FONT_SUB, th.text_tertiary, RECT::new(pad + s(176), s(418), pad + s(340), s(434)).offset_y(dy), tr.pc_pin_opt, DT_SINGLELINE | DT_LEFT);

    let port_rc = RECT::new(pad + s(16), s(436), pad + s(164), s(468)).offset_y(dy);
    let pin_rc = RECT::new(pad + s(176), s(436), w - pad - s(60), s(468)).offset_y(dy);
    let apply_rc = RECT::new(w - pad - s(52), s(436), w - pad - s(16), s(468)).offset_y(dy);
    let aph = ui.hover_for(HitAction::ApplyNetworkSettings);
    cv.round_rect_alpha(port_rc, th.well, if port_f { th.accent } else { th.border }, s(radius::SM) as f32, alpha);
    cv.round_rect_alpha(pin_rc, th.well, if pin_f { th.accent } else { th.border }, s(radius::SM) as f32, alpha);
    cv.round_rect_alpha(apply_rc, th.accent_soft.lerp(th.accent, aph * 0.2), th.accent_border, s(radius::SM) as f32, alpha);
    cv.draw_icon(apply_rc.inset(s(6)), PcIcon::Check, th.accent_text, alpha, 0.0);

    let p_disp = if port_f && caret_on { format!("{}|", ui.port_input) } else { ui.port_input.clone() };
    let pin_disp = if pin_f {
        if caret_on { format!("{}|", ui.pin_input) } else { ui.pin_input.clone() }
    } else if ui.pin_input.is_empty() || ui.pin_input == "0" {
        tr.label_off.to_string()
    } else {
        ui.pin_input.clone()
    };
    draw_str(hdc, FONT_BODY, txt_pri, RECT::new(port_rc.left + s(10), port_rc.top, port_rc.right - s(8), port_rc.bottom), &p_disp, DT_SINGLELINE | DT_VCENTER);
    draw_str(hdc, FONT_BODY, if pin_disp == tr.label_off { th.text_tertiary } else { txt_pri }, RECT::new(pin_rc.left + s(10), pin_rc.top, pin_rc.right - s(8), pin_rc.bottom), &pin_disp, DT_SINGLELINE | DT_VCENTER);
    ui.hit_zones.push(HitZone { rect: port_rc, action: HitAction::FocusField(TextField::UdpPort) });
    ui.hit_zones.push(HitZone { rect: pin_rc, action: HitAction::FocusField(TextField::SecurityPin) });
    ui.hit_zones.push(HitZone { rect: apply_rc, action: HitAction::ApplyNetworkSettings });

    // Host IP Adapters with Transport Icon & Copy->Check Morphing Button
    draw_str(hdc, FONT_SUB, th.text_tertiary, RECT::new(pad + s(16), s(480), w - pad - s(16), s(496)).offset_y(dy), tr.pc_this_ip, DT_SINGLELINE | DT_LEFT);
    let ifaces = ui.net_info.interfaces.clone();
    let port_cur = STATE.port.load(Ordering::Relaxed);
    for (idx, iface) in ifaces.iter().take(2).enumerate() {
        let iy = s(502) + (idx as i32) * s(48) + dy;
        let row = RECT::new(pad + s(16), iy, w - pad - s(16), iy + s(40));
        cv.round_rect_alpha(row, th.well, th.border, s(radius::SM) as f32, alpha);

        let kind_rc = RECT::new(row.left + s(8), row.top + s(7), row.left + s(34), row.bottom - s(7));
        let (k_ic, k_bg, k_bd, k_fg) = match iface.kind {
            "VPN" => (PcIcon::Vpn, th.accent_soft, th.accent_border, th.accent_text),
            "USB" => (PcIcon::Usb, th.warn_soft, th.warn_border, th.warn),
            _ => (PcIcon::Wifi, th.live_soft, th.live_border, th.live_text),
        };
        cv.round_rect_alpha(kind_rc, k_bg, k_bd, s(6) as f32, alpha);
        cv.draw_icon(kind_rc.inset(s(4)), k_ic, k_fg, alpha, 0.0);

        draw_str(hdc, FONT_BOLD, txt_pri, RECT::new(row.left + s(44), row.top, row.left + s(230), row.bottom), &format!("{}:{}", iface.ip, port_cur), DT_SINGLELINE | DT_VCENTER);
        draw_str(hdc, FONT_SUB, txt_sec, RECT::new(row.left + s(236), row.top, row.right - s(48), row.bottom), &iface.adapter_name, DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);

        let cp_rc = RECT::new(row.right - s(40), row.top + s(5), row.right - s(8), row.bottom - s(5));
        let cph = ui.hover_for(HitAction::CopyAdapterIp(iface.ip));
        let copied = ui.anim.copied_ip == Some(iface.ip);
        cv.round_rect_alpha(
            cp_rc,
            if copied { th.live_soft } else { th.subtle.lerp(th.subtle_hover, cph) },
            if copied { th.live_border } else { th.border.lerp(th.border_hover, cph) },
            s(6) as f32,
            alpha,
        );
        cv.draw_icon(cp_rc.inset(s(6)), if copied { PcIcon::Check } else { PcIcon::Copy }, if copied { th.live_text } else { txt_pri }, alpha, 0.0);
        ui.hit_zones.push(HitZone { rect: cp_rc, action: HitAction::CopyAdapterIp(iface.ip) });
    }

    draw_str(hdc, FONT_SUB, th.text_tertiary, RECT::new(pad + s(16), s(602), w - pad - s(16), s(620)).offset_y(dy), tr.pc_vpn_tip_short, DT_SINGLELINE | DT_LEFT | DT_END_ELLIPSIS);
}

fn apply_slider_drag(ui: &mut UiState, which: DragSlider, x: i32) {
    match which {
        DragSlider::Volume => {
            let span = (ui.vol_rect.right - ui.vol_rect.left).max(1);
            let rel = (x - ui.vol_rect.left).clamp(0, span);
            let pct = (((rel as u32) * 300) / (span as u32)).clamp(10, 300);
            STATE.gain_pct.store(pct, Ordering::Relaxed);
            ui.cfg.gain_pct = pct;
            ui.anim.vol_anim.snap(pct as f32 / 300.0);
        }
        DragSlider::BufferMs => {
            let span = (ui.buf_rect.right - ui.buf_rect.left).max(1);
            let rel = (x - ui.buf_rect.left).clamp(0, span);
            let ms = 5 + (((rel as u32) * 145) / (span as u32));
            let snapped = ((ms + 2) / 5) * 5;
            set_target_buffer_ms(snapped);
            ui.cfg.target_buffer_ms = snapped;
            ui.anim.buf_anim.snap(snapped.saturating_sub(5) as f32 / 145.0);
        }
        DragSlider::NoiseGate => {
            let span = (ui.gate_rect.right - ui.gate_rect.left).max(1);
            let rel = (x - ui.gate_rect.left).clamp(0, span);
            let pm = ((rel as u32) * 150) / (span as u32);
            STATE.noise_gate_permille.store(pm, Ordering::Relaxed);
            ui.cfg.noise_gate_permille = pm;
            ui.anim.gate_anim.snap(pm as f32 / 150.0);
        }
        DragSlider::None => {}
    }
}

fn commit_text_field(ui: &mut UiState) {
    let tr = ui.tr();
    match ui.focus {
        TextField::UdpPort => {
            if let Ok(p) = ui.port_input.trim().parse::<u16>() {
                if p > 0 {
                    ui.cfg.port = p;
                    ui.cfg.save();
                    ui.show_toast(tr.toast_saved_port_restart);
                }
            }
        }
        TextField::SecurityPin => {
            let pin_val = ui.pin_input.trim().parse::<u32>().unwrap_or(0);
            ui.cfg.pin = pin_val;
            STATE.pin.store(pin_val, Ordering::Relaxed);
            ui.cfg.save();
            ui.show_toast(tr.toast_saved_net);
        }
        _ => {}
    }
}

unsafe fn handle_mouse_down(hwnd: HWND, x: i32, y: i32) {
    let mut ui = UI.get().unwrap().lock().unwrap_or_else(|e| e.into_inner());
    let action_opt = ui.hit_zones.iter().find(|z| z.rect.contains(x, y)).map(|z| z.action);
    let prev_focus = ui.focus;

    if prev_focus != TextField::None && !matches!(action_opt, Some(HitAction::FocusField(f)) if f == prev_focus) {
        commit_text_field(&mut ui);
        ui.focus = TextField::None;
    }

    match action_opt {
        Some(HitAction::Drag(which)) => {
            ui.dragging = which;
            ui.pressed_action = None;
            ui.anim.drag_halo.set_target(1.0);
            apply_slider_drag(&mut ui, which, x);
            sync_timer_rate(hwnd, &mut ui, true);
            drop(ui);
            SetCapture(hwnd);
            InvalidateRect(hwnd, null(), 0);
        }
        Some(HitAction::FocusField(f)) => {
            ui.focus = f;
            ui.anim.caret_phase = 0.0;
            ui.pressed_action = None;
            sync_timer_rate(hwnd, &mut ui, true);
            drop(ui);
            InvalidateRect(hwnd, null(), 0);
        }
        Some(act) => {
            ui.pressed_action = Some(act);
            sync_timer_rate(hwnd, &mut ui, true);
            drop(ui);
            SetCapture(hwnd);
            InvalidateRect(hwnd, null(), 0);
        }
        None => {
            ui.pressed_action = None;
            sync_timer_rate(hwnd, &mut ui, true);
            drop(ui);
            InvalidateRect(hwnd, null(), 0);
        }
    }
}

unsafe fn handle_mouse_up(hwnd: HWND, x: i32, y: i32) {
    let (was_dragging, pressed_opt) = {
        let mut ui = UI.get().unwrap().lock().unwrap_or_else(|e| e.into_inner());
        let wd = ui.dragging != DragSlider::None;
        if wd {
            ui.dragging = DragSlider::None;
            ui.anim.drag_halo.set_target(0.0);
            ui.cfg.save();
            sync_timer_rate(hwnd, &mut ui, true);
        }
        (wd, ui.pressed_action.take())
    };
    ReleaseCapture();

    if was_dragging {
        InvalidateRect(hwnd, null(), 0);
        return;
    }

    let Some(pressed) = pressed_opt else { return; };
    let mut ui = UI.get().unwrap().lock().unwrap_or_else(|e| e.into_inner());
    let still_inside = ui.hit_zones.iter().any(|z| z.action == pressed && z.rect.contains(x, y));

    if !still_inside {
        sync_timer_rate(hwnd, &mut ui, true);
        drop(ui);
        InvalidateRect(hwnd, null(), 0);
        return;
    }

    let tr = ui.tr();
    match pressed {
        HitAction::SwitchTab(t) => {
            if ui.tab != t {
                ui.tab = t;
                ui.anim.tab_pill.set_target(t.index());
                ui.anim.tab_enter = 0.0;
            }
        }
        HitAction::SelectVirtualMicMode => {
            if let Some((idx, id)) = ui.devices.iter().enumerate().find(|(_, d)| d.is_virtual).map(|(i, d)| (i, d.id.clone())) {
                STATE.selected_device_idx.store(idx, Ordering::Relaxed);
                STATE.device_switch_seq.fetch_add(1, Ordering::Release);
                ui.cfg.preferred_device_id = id;
                ui.cfg.save();
            } else {
                ui.show_toast(tr.toast_no_vmic);
            }
        }
        HitAction::SelectSpeakerMode => {
            if let Some((idx, id)) = ui.devices.iter().enumerate().find(|(_, d)| !d.is_virtual).map(|(i, d)| (i, d.id.clone())) {
                STATE.selected_device_idx.store(idx, Ordering::Relaxed);
                STATE.device_switch_seq.fetch_add(1, Ordering::Release);
                ui.cfg.preferred_device_id = id;
                ui.cfg.save();
            }
        }
        HitAction::CycleDevice(delta) => {
            let n = ui.devices.len();
            if n > 0 {
                let cur = STATE.selected_device_idx.load(Ordering::Relaxed) as isize;
                let next = (cur + delta as isize).rem_euclid(n as isize) as usize;
                STATE.selected_device_idx.store(next, Ordering::Relaxed);
                STATE.device_switch_seq.fetch_add(1, Ordering::Release);
                ui.cfg.preferred_device_id = ui.devices[next].id.clone();
                ui.cfg.save();
            }
        }
        HitAction::OpenSoundCpl => {
            let _ = Command::new("control.exe").args(["mmsys.cpl", ",1"]).spawn();
        }
        HitAction::ToggleMute => {
            let next = !STATE.master_muted.load(Ordering::Relaxed);
            STATE.master_muted.store(next, Ordering::Relaxed);
            update_tray_tooltip(hwnd, &mut ui);
        }
        HitAction::DisconnectAll => {
            disconnect_all_sources();
            ui.connected_cache.clear();
            update_tray_tooltip(hwnd, &mut ui);
        }
        HitAction::ToggleSourceMute(ip) => {
            toggle_source_mute(ip);
        }
        HitAction::DisconnectSource(ip) => {
            disconnect_source_by_ip(ip);
            update_tray_tooltip(hwnd, &mut ui);
        }
        HitAction::ConnectManualIp => {
            let raw = ui.ip_input.trim().to_string();
            let ip_part = raw.split(':').next().unwrap_or("").trim();
            if let Ok(ip) = ip_part.parse::<Ipv4Addr>() {
                let host = ui.net_info.hostname.clone();
                ui.cfg.remember_peer_ip(&ip.to_string());
                seed_saved_peers(&ui.cfg.saved_peers);
                ui.phones_cache = list_discovered_phones();
                send_connect_invite(ip, &host);
                ui.show_toast(format!("{} ({ip})", tr.toast_invited));
            } else {
                ui.show_toast(tr.toast_invalid_ip);
            }
        }
        HitAction::ConnectPeer(ip) => {
            let host = ui.net_info.hostname.clone();
            ui.ip_input = ip.to_string();
            ui.cfg.remember_peer_ip(&ip.to_string());
            send_connect_invite(ip, &host);
            ui.show_toast(format!("{} ({ip})", tr.toast_invited));
        }
        HitAction::RefreshDevices => {
            let fresh = query_local_network();
            set_interface_broadcasts(&fresh.interfaces);
            ui.net_info = fresh;
            ui.phones_cache = list_discovered_phones();
            ui.anim.refresh_spin = core::f32::consts::TAU;
        }
        HitAction::SetBufferPreset(ms) => {
            set_target_buffer_ms(ms);
            ui.cfg.target_buffer_ms = ms;
            ui.anim.buf_anim.set_target(ms.saturating_sub(5) as f32 / 145.0);
            ui.cfg.save();
        }
        HitAction::SetDenoiseLevel(lvl) => {
            let v = lvl.min(2);
            ui.cfg.denoise_level = v;
            STATE.denoise_level.store(v, Ordering::Relaxed);
            ui.anim.denoise_pill.set_target(v as f32);
            ui.cfg.save();
        }
        HitAction::ToggleKeyboardSuppress => {
            let next = !ui.cfg.keyboard_suppress;
            ui.cfg.keyboard_suppress = next;
            STATE.keyboard_suppress.store(next, Ordering::Relaxed);
            ui.anim.sw_kb_suppress.set_target(if next { 1.0 } else { 0.0 });
            ui.cfg.save();
        }
        HitAction::ToggleSoftLimiter => {
            let next = !ui.cfg.soft_limiter;
            ui.cfg.soft_limiter = next;
            STATE.soft_limiter.store(next, Ordering::Relaxed);
            ui.anim.sw_limiter.set_target(if next { 1.0 } else { 0.0 });
            ui.cfg.save();
        }
        HitAction::ToggleIAudioClient3 => {
            let next = !ui.cfg.use_iaudioclient3;
            ui.cfg.use_iaudioclient3 = next;
            STATE.use_iaudioclient3.store(next, Ordering::Relaxed);
            STATE.device_switch_seq.fetch_add(1, Ordering::Release);
            ui.anim.sw_ac3.set_target(if next { 1.0 } else { 0.0 });
            ui.cfg.save();
        }
        HitAction::RunLoopbackProbe => {
            let idx = STATE.selected_device_idx.load(Ordering::Relaxed).min(ui.devices.len().saturating_sub(1));
            if let Some(dev) = ui.devices.get(idx).cloned() {
                if let (Some(mid), Some(mname)) = (dev.paired_mic_id, dev.paired_mic_name) {
                    drop(ui);
                    let (ok, msg) = match probe_virtual_loopback(&dev.id, &mid) {
                        Ok(p) if p > 0.01 => (true, format!("{} | {mname}", tr.pc_test_ok_prefix)),
                        Ok(_) => (false, tr.pc_test_no_sig.to_string()),
                        Err(e) => (false, e),
                    };
                    if let Ok(mut g2) = UI.get().unwrap().lock() {
                        g2.probe_ok = ok;
                        g2.probe_status = msg;
                    }
                    InvalidateRect(hwnd, null(), 0);
                    return;
                } else {
                    ui.probe_ok = false;
                    ui.probe_status = tr.pc_test_need_vmic.to_string();
                }
            }
        }
        HitAction::ToggleStartOnBoot => {
            let next = !ui.cfg.start_on_boot;
            match set_windows_startup(next, ui.cfg.start_minimized) {
                Ok(()) => {
                    ui.cfg.start_on_boot = next;
                    ui.anim.sw_boot.set_target(if next { 1.0 } else { 0.0 });
                    ui.cfg.save();
                }
                Err(e) => ui.show_toast(e),
            }
        }
        HitAction::ToggleStartMinimized => {
            let next = !ui.cfg.start_minimized;
            ui.cfg.start_minimized = next;
            ui.anim.sw_min.set_target(if next { 1.0 } else { 0.0 });
            if ui.cfg.start_on_boot { let _ = set_windows_startup(true, next); }
            ui.cfg.save();
        }
        HitAction::ToggleTrayOnClose => {
            let next = !ui.cfg.minimize_to_tray_on_close;
            ui.cfg.minimize_to_tray_on_close = next;
            ui.anim.sw_tray_close.set_target(if next { 1.0 } else { 0.0 });
            ui.cfg.save();
        }
        HitAction::ToggleAutoReconnect => {
            let next = !ui.cfg.auto_reconnect;
            ui.cfg.auto_reconnect = next;
            ui.anim.sw_reconnect.set_target(if next { 1.0 } else { 0.0 });
            ui.cfg.save();
        }
        HitAction::SetTheme(tid) => {
            if ui.cfg.theme != tid {
                ui.anim.theme_from = ui.active_colors();
                ui.anim.theme_to = tid.colors();
                ui.anim.theme_t = 0.0;
                ui.cfg.theme = tid;
                ui.cfg.save();
                apply_win10_titlebar_theme(hwnd, !tid.is_light());
            }
        }
        HitAction::SetLangPref(pref) => {
            if ui.cfg.lang != pref {
                ui.cfg.lang = pref;
                ui.anim.lang_pill.set_target(match pref {
                    LangPref::Auto => 0.0,
                    LangPref::Ko => 1.0,
                    LangPref::En => 2.0,
                });
                ui.anim.tab_enter = 0.25;
                ui.cfg.save();
            }
        }
        HitAction::ApplyNetworkSettings => {
            let mut msg = tr.toast_saved_net;
            if let Ok(p) = ui.port_input.trim().parse::<u16>() {
                if p > 0 {
                    ui.cfg.port = p;
                    if p != STATE.port.load(Ordering::Relaxed) { msg = tr.toast_saved_port_restart; }
                }
            }
            let pin_val = ui.pin_input.trim().parse::<u32>().unwrap_or(0);
            ui.cfg.pin = pin_val;
            STATE.pin.store(pin_val, Ordering::Relaxed);
            ui.cfg.save();
            ui.show_toast(msg);
        }
        HitAction::CopyAdapterIp(ip) => {
            let port = STATE.port.load(Ordering::Relaxed);
            let txt = format!("{ip}:{port}");
            copy_to_clipboard(hwnd, &txt);
            ui.anim.copied_ip = Some(ip);
            ui.anim.copied_hold_sec = 1.6;
        }
        HitAction::HideToTray => {
            drop(ui);
            hide_to_tray(hwnd);
            return;
        }
        HitAction::QuitApp => {
            drop(ui);
            DestroyWindow(hwnd);
            return;
        }
        HitAction::Drag(_) | HitAction::FocusField(_) => {}
    }

    sync_timer_rate(hwnd, &mut ui, true);
    drop(ui);
    InvalidateRect(hwnd, null(), 0);
}

// ============================================================================
// Always-Resident System Tray (Auto-Restore on Explorer Restart + Live Tooltip)
// ============================================================================

unsafe fn build_tray_data(hwnd: HWND, tip_text: &str) -> NOTIFYICONDATAW {
    let hinst = GetModuleHandleW(null());
    let mut nid: NOTIFYICONDATAW = core::mem::zeroed();
    nid.cbSize = core::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = 1;
    nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    nid.uCallbackMessage = WM_TRAYICON;
    nid.hIcon = load_app_icon(hinst, 16);
    let tip = wide(tip_text);
    let n = tip.len().min(nid.szTip.len());
    nid.szTip[..n].copy_from_slice(&tip[..n]);
    nid
}

unsafe fn add_tray_icon(hwnd: HWND) {
    let nid = build_tray_data(hwnd, "Soundlink | Standby");
    Shell_NotifyIconW(NIM_ADD, &nid);
}

unsafe fn update_tray_tooltip(hwnd: HWND, ui: &mut UiState) {
    let n = ui.connected_cache.len() as u32;
    let muted = STATE.master_muted.load(Ordering::Relaxed);
    let sig = (n << 1) | (if muted { 1 } else { 0 });
    if ui.anim.last_tray_sig == sig {
        return;
    }
    ui.anim.last_tray_sig = sig;
    let tip = if muted {
        String::from("Soundlink | Muted")
    } else if n > 0 {
        format!("Soundlink | Live ({n})")
    } else {
        String::from("Soundlink | Standby")
    };
    let nid = build_tray_data(hwnd, &tip);
    Shell_NotifyIconW(NIM_MODIFY, &nid);
}

unsafe fn remove_tray_icon(hwnd: HWND) {
    let mut nid: NOTIFYICONDATAW = core::mem::zeroed();
    nid.cbSize = core::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = 1;
    Shell_NotifyIconW(NIM_DELETE, &nid);
}

unsafe fn show_from_tray(hwnd: HWND) {
    if let Ok(mut g) = UI.get().unwrap().lock() {
        g.anim.hidden_to_tray = false;
        g.anim.fast_timer = true;
        g.anim.tab_enter = 0.0;
        g.anim.last_tick = Instant::now();
    }
    set_hires_timer(true);
    ShowWindow(hwnd, SW_SHOW);
    ShowWindow(hwnd, SW_RESTORE);
    SetForegroundWindow(hwnd);
    SetTimer(hwnd, TIMER_UI_REFRESH, TIMER_FAST_MS, null());
    InvalidateRect(hwnd, null(), 0);
}

unsafe fn hide_to_tray(hwnd: HWND) {
    // Keep a slow 1200ms background poll ONLY to refresh tray tooltip state cleanly; 0% paint CPU!
    set_hires_timer(false);
    SetTimer(hwnd, TIMER_UI_REFRESH, 1200, null());
    if let Ok(mut g) = UI.get().unwrap().lock() {
        g.anim.hidden_to_tray = true;
        g.anim.fast_timer = false;
    }
    ShowWindow(hwnd, SW_HIDE);
}

unsafe fn destroy_dpi_fonts() {
    for f in [FONT_TITLE, FONT_H2, FONT_BOLD, FONT_BODY, FONT_SUB] {
        if !f.is_null() { DeleteObject(f as HGDIOBJ); }
    }
    FONT_TITLE = null_mut();
    FONT_H2 = null_mut();
    FONT_BOLD = null_mut();
    FONT_BODY = null_mut();
    FONT_SUB = null_mut();
}

unsafe fn create_dpi_fonts(dpi: i32) {
    destroy_dpi_fonts();
    let sc = |pt: i32| -((pt * dpi + 48) / 96);
    let face = wide("Segoe UI");
    FONT_TITLE = CreateFontW(sc(19), 0, 0, 0, 700, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr());
    FONT_H2 = CreateFontW(sc(14), 0, 0, 0, 600, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr());
    FONT_BOLD = CreateFontW(sc(13), 0, 0, 0, 600, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr());
    FONT_BODY = CreateFontW(sc(13), 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr());
    FONT_SUB = CreateFontW(sc(12), 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr());
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if WM_TASKBAR_CREATED != 0 && msg == WM_TASKBAR_CREATED {
        add_tray_icon(hwnd);
        if let Ok(mut g) = UI.get().unwrap().lock() {
            g.anim.last_tray_sig = u32::MAX;
            update_tray_tooltip(hwnd, &mut g);
        }
        return 0;
    }

    match msg {
        WM_CREATE => {
            WM_TASKBAR_CREATED = RegisterWindowMessageW(wide("TaskbarCreated").as_ptr());
            let dpi = query_window_dpi(hwnd);
            if let Ok(mut g) = UI.get().unwrap().lock() {
                g.dpi = dpi;
                g.anim.fast_timer = false;
            }
            let hinst = GetModuleHandleW(null());
            SendMessageW(hwnd, WM_SETICON, ICON_BIG, load_app_icon(hinst, 32) as LPARAM);
            SendMessageW(hwnd, WM_SETICON, ICON_SMALL, load_app_icon(hinst, 16) as LPARAM);
            create_dpi_fonts(dpi);
            resize_client_to_dpi(hwnd, dpi);
            add_tray_icon(hwnd);
            SetTimer(hwnd, TIMER_UI_REFRESH, TIMER_IDLE_MS, null());
            0
        }
        WM_DPICHANGED => {
            let new_dpi = (wparam & 0xFFFF) as i32;
            if (72..=384).contains(&new_dpi) {
                if let Ok(mut g) = UI.get().unwrap().lock() { g.dpi = new_dpi; }
                create_dpi_fonts(new_dpi);
                resize_client_to_dpi(hwnd, new_dpi);
                InvalidateRect(hwnd, null(), 0);
            }
            0
        }
        WM_ERASEBKGND => 1,
        WM_SYSCOMMAND => {
            if (wparam & 0xFFF0) == SC_MINIMIZE {
                let to_tray = UI.get().and_then(|m| m.lock().ok()).map(|g| g.cfg.minimize_to_tray_on_close).unwrap_or(true);
                if to_tray {
                    hide_to_tray(hwnd);
                    return 0;
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_TIMER => {
            if wparam == TIMER_UI_REFRESH {
                let mut need_paint = false;
                if let Ok(mut g) = UI.get().unwrap().lock() {
                    let fresh_conn = list_connected_sources();
                    let conn_changed = fresh_conn.len() != g.connected_cache.len()
                        || fresh_conn.iter().zip(g.connected_cache.iter()).any(|(a, b)| a.ip != b.ip || a.muted != b.muted || a.mode != b.mode);
                    g.connected_cache = fresh_conn;
                    update_tray_tooltip(hwnd, &mut g);
                    if !g.anim.hidden_to_tray {
                        let active = g.step_animations();
                        let fresh_phones = list_discovered_phones();
                        if fresh_phones.len() != g.phones_cache.len()
                            || fresh_phones.iter().zip(g.phones_cache.iter()).any(|(a, b)| a.ip != b.ip || a.app_ready != b.app_ready || a.name != b.name)
                        {
                            g.phones_cache = fresh_phones;
                            need_paint = true;
                        }
                        sync_timer_rate(hwnd, &mut g, active);
                        if active || conn_changed { need_paint = true; }
                    }
                }
                if need_paint { InvalidateRect(hwnd, null(), 0); }
            }
            0
        }
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = core::mem::zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rc = RECT::new(0, 0, BASE_W, BASE_H);
            GetClientRect(hwnd, &mut rc);
            let cw = (rc.right - rc.left).max(1);
            let ch = (rc.bottom - rc.top).max(1);

            if ensure_backbuffer(hdc, cw, ch) {
                let slice = core::slice::from_raw_parts_mut(BACKBUF.bits_ptr, (cw as usize) * (ch as usize));
                let mut cv = DibCanvas { px: slice, w: cw, h: ch };
                render_frame(BACKBUF.mem_dc, &mut cv);
                BitBlt(hdc, 0, 0, cw, ch, BACKBUF.mem_dc, 0, 0, SRCCOPY);
            }
            EndPaint(hwnd, &ps);
            0
        }
        WM_LBUTTONDOWN => {
            let x = (lparam & 0xFFFF) as i16 as i32;
            let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            handle_mouse_down(hwnd, x, y);
            0
        }
        WM_MOUSEMOVE => {
            let x = (lparam & 0xFFFF) as i16 as i32;
            let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            let mut over_zone = false;
            let mut redrawn = false;
            let mut need_track = false;
            if let Ok(mut g) = UI.get().unwrap().lock() {
                let next_act = g.hit_zones.iter().find(|z| z.rect.contains(x, y)).map(|z| z.action);
                over_zone = next_act.is_some();
                if g.hover_action != next_act {
                    g.hover_action = next_act;
                    sync_timer_rate(hwnd, &mut g, true);
                    redrawn = true;
                }
                if !g.tracking_leave {
                    g.tracking_leave = true;
                    need_track = true;
                }
                if g.dragging != DragSlider::None && (wparam & 1) != 0 {
                    let which = g.dragging;
                    apply_slider_drag(&mut g, which, x);
                    redrawn = true;
                }
            }
            if need_track {
                let mut tme = TRACKMOUSEEVENT { cbSize: core::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                TrackMouseEvent(&mut tme);
            }
            if redrawn { InvalidateRect(hwnd, null(), 0); }
            SetCursor(LoadCursorW(null_mut(), if over_zone { IDC_HAND } else { IDC_ARROW }));
            0
        }
        WM_MOUSELEAVE => {
            let mut redrawn = false;
            if let Ok(mut g) = UI.get().unwrap().lock() {
                g.tracking_leave = false;
                if g.hover_action.take().is_some() {
                    sync_timer_rate(hwnd, &mut g, true);
                    redrawn = true;
                }
            }
            if redrawn { InvalidateRect(hwnd, null(), 0); }
            0
        }
        WM_CAPTURECHANGED => {
            if let Ok(mut g) = UI.get().unwrap().lock() {
                g.pressed_action = None;
                if g.dragging != DragSlider::None {
                    g.dragging = DragSlider::None;
                    g.anim.drag_halo.set_target(0.0);
                    g.cfg.save();
                }
                sync_timer_rate(hwnd, &mut g, true);
            }
            InvalidateRect(hwnd, null(), 0);
            0
        }
        WM_LBUTTONUP => {
            let x = (lparam & 0xFFFF) as i16 as i32;
            let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            handle_mouse_up(hwnd, x, y);
            0
        }
        WM_KEYDOWN => {
            if wparam == 0x56 && (GetKeyState(0x11) < 0) {
                if let Some(pasted) = paste_from_clipboard(hwnd) {
                    if let Ok(mut g) = UI.get().unwrap().lock() {
                        if g.focus == TextField::ConnectIp {
                            g.ip_input = pasted.chars().filter(|c| c.is_ascii_digit() || *c == '.' || *c == ':').take(21).collect();
                        }
                    }
                    InvalidateRect(hwnd, null(), 0);
                }
            }
            0
        }
        WM_CHAR => {
            let ch_u32 = wparam as u32;
            let mut dirty = false;
            if let Ok(mut g) = UI.get().unwrap().lock() {
                if g.focus != TextField::None {
                    g.anim.caret_phase = 0.0;
                    match ch_u32 {
                        8 => {
                            match g.focus {
                                TextField::ConnectIp => { g.ip_input.pop(); }
                                TextField::UdpPort => { g.port_input.pop(); }
                                TextField::SecurityPin => { g.pin_input.pop(); }
                                TextField::None => {}
                            }
                            dirty = true;
                        }
                        13 => {
                            if g.focus == TextField::ConnectIp {
                                let raw = g.ip_input.trim().to_string();
                                let ip_part = raw.split(':').next().unwrap_or("").trim();
                                if let Ok(ip) = ip_part.parse::<Ipv4Addr>() {
                                    let host = g.net_info.hostname.clone();
                                    let tr = g.tr();
                                    g.cfg.remember_peer_ip(&ip.to_string());
                                    seed_saved_peers(&g.cfg.saved_peers);
                                    send_connect_invite(ip, &host);
                                    g.show_toast(format!("{} ({ip})", tr.toast_invited));
                                }
                            } else {
                                commit_text_field(&mut g);
                            }
                            g.focus = TextField::None;
                            sync_timer_rate(hwnd, &mut g, true);
                            dirty = true;
                        }
                        27 => { g.focus = TextField::None; dirty = true; }
                        _ => {
                            if let Some(c) = char::from_u32(ch_u32) {
                                match g.focus {
                                    TextField::ConnectIp if (c.is_ascii_digit() || c == '.' || c == ':') && g.ip_input.len() < 21 => { g.ip_input.push(c); dirty = true; }
                                    TextField::UdpPort if c.is_ascii_digit() && g.port_input.len() < 5 => { g.port_input.push(c); dirty = true; }
                                    TextField::SecurityPin if c.is_ascii_digit() && g.pin_input.len() < 8 => { g.pin_input.push(c); dirty = true; }
                                    _ => {}
                                }
                            }
                        }
                    }
                }
            }
            if dirty { InvalidateRect(hwnd, null(), 0); }
            0
        }
        WM_TRAYICON => {
            let ev = (lparam as u32) & 0xFFFF;
            if ev == WM_LBUTTONUP || ev == WM_LBUTTONDBLCLK {
                show_from_tray(hwnd);
            } else if ev == WM_RBUTTONUP {
                let tr = UI.get().and_then(|m| m.lock().ok()).map(|g| g.tr()).unwrap_or(strings(Lang::En));
                let mut pt = POINT { x: 0, y: 0 };
                GetCursorPos(&mut pt);
                let menu = CreatePopupMenu();
                AppendMenuW(menu, MF_STRING, ID_TRAY_SHOW, wide(tr.pc_tray_open).as_ptr());
                let m_txt = if STATE.master_muted.load(Ordering::Relaxed) { tr.btn_unmute } else { tr.btn_mute };
                AppendMenuW(menu, MF_STRING, ID_TRAY_MUTE, wide(m_txt).as_ptr());
                AppendMenuW(menu, MF_STRING, ID_TRAY_QUIT, wide(tr.btn_quit).as_ptr());
                SetForegroundWindow(hwnd);
                let cmd = TrackPopupMenu(menu, TPM_BOTTOMALIGN | TPM_LEFTALIGN | TPM_RETURNCMD, pt.x, pt.y, 0, hwnd, null()) as usize;
                DestroyMenu(menu);
                match cmd {
                    ID_TRAY_SHOW => show_from_tray(hwnd),
                    ID_TRAY_MUTE => {
                        let next = !STATE.master_muted.load(Ordering::Relaxed);
                        STATE.master_muted.store(next, Ordering::Relaxed);
                        if let Ok(mut g) = UI.get().unwrap().lock() { update_tray_tooltip(hwnd, &mut g); }
                    }
                    ID_TRAY_QUIT => { DestroyWindow(hwnd); }
                    _ => {}
                }
            }
            0
        }
        WM_CLOSE => {
            let to_tray = UI.get().and_then(|m| m.lock().ok()).map(|g| g.cfg.minimize_to_tray_on_close).unwrap_or(true);
            if to_tray { hide_to_tray(hwnd); } else { DestroyWindow(hwnd); }
            0
        }
        WM_SHOW_EXISTING => {
            show_from_tray(hwnd);
            0
        }
        WM_DESTROY => {
            KillTimer(hwnd, TIMER_UI_REFRESH);
            set_hires_timer(false);
            remove_tray_icon(hwnd);
            destroy_backbuffer();
            destroy_dpi_fonts();
            STATE.running.store(false, Ordering::Release);
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

pub fn focus_existing_instance() -> bool {
    unsafe {
        let cls = wide("MicPhoneModernWin32Class");
        let existing = FindWindowW(cls.as_ptr(), null());
        if !existing.is_null() {
            PostMessageW(existing, WM_SHOW_EXISTING, 0, 0);
            SetForegroundWindow(existing);
            return true;
        }
        false
    }
}

pub fn run_win32_gui(cfg: AppConfig, net_info: HostNetworkInfo, devices: Vec<WasapiEndpoint>, force_minimized: bool) {
    let start_min = force_minimized || cfg.start_minimized;
    let init_ip = cfg.last_phone_ip.clone();
    let init_port = cfg.port.to_string();
    let init_pin = if cfg.pin > 0 { cfg.pin.to_string() } else { String::new() };
    let initial_phones = list_discovered_phones();
    let os_lang = detect_windows_ui_lang();
    let is_light = cfg.theme.is_light();
    let anim = MotionState::new(&cfg);

    let _ = UI.set(Mutex::new(UiState {
        dpi: 96,
        os_lang,
        tab: Tab::Player,
        focus: TextField::None,
        dragging: DragSlider::None,
        hover_action: None,
        pressed_action: None,
        tracking_leave: false,
        cfg,
        net_info,
        devices,
        connected_cache: Vec::new(),
        phones_cache: initial_phones,
        hit_zones: Vec::with_capacity(48),
        ip_input: init_ip,
        port_input: init_port,
        pin_input: init_pin,
        vol_rect: RECT::new(0, 0, 0, 0),
        buf_rect: RECT::new(0, 0, 0, 0),
        gate_rect: RECT::new(0, 0, 0, 0),
        toast_msg: String::new(),
        probe_status: String::new(),
        probe_ok: false,
        last_recorded_clients: Vec::new(),
        anim,
    }));

    unsafe {
        let _ = FreeConsole();
        enable_win10_per_monitor_dpi_v2();
        let hinst = GetModuleHandleW(null());
        let cls_name = wide("MicPhoneModernWin32Class");

        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: wnd_proc,
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: load_app_icon(hinst, 32),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: null_mut(),
            lpszMenuName: null(),
            lpszClassName: cls_name.as_ptr(),
        };
        RegisterClassW(&wc);

        let hwnd = CreateWindowExW(
            0,
            cls_name.as_ptr(),
            wide("Soundlink").as_ptr(),
            WIN_STYLE,
            140,
            100,
            BASE_W,
            BASE_H,
            null_mut(),
            null_mut(),
            hinst,
            null_mut(),
        );
        if hwnd.is_null() { return; }
        let actual_dpi = query_window_dpi(hwnd);
        if let Ok(mut g) = UI.get().unwrap().lock() { g.dpi = actual_dpi; }
        create_dpi_fonts(actual_dpi);
        resize_client_to_dpi(hwnd, actual_dpi);
        apply_win10_titlebar_theme(hwnd, !is_light);

        if start_min { hide_to_tray(hwnd); } else { ShowWindow(hwnd, SW_SHOW); }

        let mut msg: MSG = core::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
