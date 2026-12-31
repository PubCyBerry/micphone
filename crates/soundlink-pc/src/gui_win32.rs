//! Soundlink Windows 10/11 native UI: light/dark modes, shared vector icons,
//! always-resident system tray (minimize and close to tray), and spring motion.
//!
//! - Persistent reusable DIB backbuffer + corner-only SDF rasterizer (<1.5 ms/frame)
//! - Adaptive 1 ms multimedia timer (`winmm.dll::timeBeginPeriod`) active ONLY during animation/streaming
//! - Always-resident tray icon with live tooltip updates, `TaskbarCreated` auto-restore, and minimize/close-to-tray
//! - Every tab is drawn by `Painter` on one logical grid: the card edge, content edge, icon column and
//!   control column are the same everywhere

#![allow(non_snake_case, non_camel_case_types)]

use core::ffi::c_void;
use core::ptr::{null, null_mut};
use std::net::Ipv4Addr;
use std::process::Command;
use std::sync::atomic::Ordering;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use soundlink_core::design::{approach, ease_out_cubic, radius, Rgb, Spring, ThemeColors, ThemeMode};
use soundlink_core::icons::{
    brand_badge_sdf, brand_mark_sdf, icon_sdf, transport_icon, Icon, BRAND_BG, BRAND_BOX, BRAND_FG,
};
use soundlink_core::i18n::{strings, Lang, LangPref, Strings};
use soundlink_core::protocol::{is_device_name_char, MAX_DEVICE_NAME_BYTES};

use crate::config::{
    detect_windows_ui_lang, normalize_device_name, set_windows_startup, windows_prefers_dark, AppConfig,
};
use crate::net::{
    disconnect_all_sources, disconnect_source_by_ip, list_connected_sources,
    list_discovered_phones, seed_saved_peers, send_connect_invite, set_interface_broadcasts,
    set_local_name, set_target_buffer_ms, toggle_source_mute, total_dropped_packets, ConnectedSourceInfo,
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
const WM_SETTINGCHANGE: u32 = 0x001A;
const WM_KILLFOCUS: u32 = 0x0008;
const WM_IME_STARTCOMPOSITION: u32 = 0x010D;
const WM_IME_ENDCOMPOSITION: u32 = 0x010E;
const WM_IME_COMPOSITION: u32 = 0x010F;
const WM_IME_SETCONTEXT: u32 = 0x0281;
const ISC_SHOWUICOMPOSITIONWINDOW: isize = 0x8000_0000;
const GCS_COMPSTR: u32 = 0x0008;
const CFS_CANDIDATEPOS: u32 = 0x0040;
const NI_COMPOSITIONSTR: u32 = 0x0015;
const CPS_COMPLETE: u32 = 0x0001;
const SM_CXICON: i32 = 11;
const SM_CXSMICON: i32 = 49;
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
const WM_FINISH_IME: u32 = WM_APP + 3;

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
const GGI_MARK_NONEXISTING_GLYPHS: u32 = 1;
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

// Logical layout grid shared by every tab.
const CARD_L: i32 = 20;
const CARD_R: i32 = BASE_W - CARD_L;
const COL_L: i32 = CARD_L + 16;
const COL_R: i32 = CARD_R - 16;
/// Second column: everything that follows a 32 px leading control.
const COL_2: i32 = COL_L + 40;
const ROW_H: i32 = 40;
const SEG_W: i32 = 228;
const SLIDER_KNOB_R: i32 = 8;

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
struct CANDIDATEFORM {
    dwIndex: u32,
    dwStyle: u32,
    ptCurrentPos: POINT,
    rcArea: RECT,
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
    fn AddFontMemResourceEx(pFileView: *const c_void, cjSize: u32, pvReserved: *mut c_void, pNumFonts: *mut u32) -> *mut c_void;
    fn GetGlyphIndicesW(hdc: HDC, lpstr: *const u16, c: i32, pgi: *mut u16, fl: u32) -> u32;
    fn GetTextExtentPoint32W(hdc: HDC, lpString: *const u16, c: i32, psizl: *mut POINT) -> i32;
}

/// Address of an export that is missing from the import libraries or from older Windows versions.
unsafe fn dll_export(dll: &core::ffi::CStr, name: *const u8) -> Option<*const c_void> {
    let module = LoadLibraryA(dll.as_ptr().cast());
    let proc: *const c_void = if module.is_null() { null() } else { GetProcAddress(module, name).cast() };
    (!proc.is_null()).then_some(proc)
}

/// Input method functions of `imm32.dll`.
#[derive(Clone, Copy)]
struct Imm {
    get_context: unsafe extern "system" fn(HWND) -> *mut c_void,
    release_context: unsafe extern "system" fn(HWND, *mut c_void) -> i32,
    composition_string: unsafe extern "system" fn(*mut c_void, u32, *mut c_void, u32) -> i32,
    set_candidate_window: unsafe extern "system" fn(*mut c_void, *const CANDIDATEFORM) -> i32,
    notify: unsafe extern "system" fn(*mut c_void, u32, u32, u32) -> i32,
}

impl Imm {
    fn get() -> Option<Self> {
        static IMM: OnceLock<Option<Imm>> = OnceLock::new();
        *IMM.get_or_init(|| unsafe {
            let export = |name: &core::ffi::CStr| dll_export(c"imm32.dll", name.as_ptr().cast());
            Some(Imm {
                get_context: core::mem::transmute(export(c"ImmGetContext")?),
                release_context: core::mem::transmute(export(c"ImmReleaseContext")?),
                composition_string: core::mem::transmute(export(c"ImmGetCompositionStringW")?),
                set_candidate_window: core::mem::transmute(export(c"ImmSetCandidateWindow")?),
                notify: core::mem::transmute(export(c"ImmNotifyIME")?),
            })
        })
    }

    /// Runs `f` with the input context of `hwnd`.
    unsafe fn with<R>(hwnd: HWND, f: impl FnOnce(&Imm, *mut c_void) -> R) -> Option<R> {
        let imm = Self::get()?;
        let himc = (imm.get_context)(hwnd);
        if himc.is_null() {
            return None;
        }
        let out = f(&imm, himc);
        (imm.release_context)(hwnd, himc);
        Some(out)
    }

    unsafe fn composition(&self, himc: *mut c_void) -> String {
        let bytes = (self.composition_string)(himc, GCS_COMPSTR, null_mut(), 0);
        if bytes <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; bytes as usize / 2];
        (self.composition_string)(himc, GCS_COMPSTR, buf.as_mut_ptr().cast(), bytes as u32);
        String::from_utf16_lossy(&buf)
    }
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
        self.circle_alpha(cx, cy, r, th.knob, opacity);
    }

    /// `travel` is the horizontal range of the knob center. The track extends past it by the knob radius,
    /// so the knob never leaves the content column. `u` is the DPI scale.
    fn slider(&mut self, travel: RECT, frac: f32, accent: Rgb, halo_t: f32, u: f32, th: &ThemeColors, opacity: f32) {
        let knob_r = SLIDER_KNOB_R as f32 * u;
        let cy = (travel.top + travel.bottom) / 2;
        let half = (3.0 * u).round() as i32;
        let ext = knob_r.round() as i32;
        let track = RECT::new(travel.left - ext, cy - half, travel.right + ext, cy + half);
        self.round_rect_alpha(track, th.well, th.border, half as f32, opacity);
        let x = travel.left + ((travel.right - travel.left) as f32 * frac.clamp(0.0, 1.0)).round() as i32;
        self.round_rect_alpha(RECT::new(track.left, track.top, x, track.bottom), accent, accent, half as f32, opacity);
        let (cx, cy) = (x as f32, cy as f32);
        if halo_t > 0.02 {
            self.circle_alpha(cx, cy, knob_r + halo_t * 6.0 * u, accent, 0.22 * halo_t * opacity);
        }
        self.circle_alpha(cx, cy, knob_r, th.knob, opacity);
        self.circle_ring(cx, cy, knob_r - 0.6 * u, 1.2 * u, th.border_hover, opacity);
        self.circle_alpha(cx, cy, knob_r * 0.48, accent, opacity);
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
                let d = stroke_distance(px, py, ax, cy - h, bx, cy)
                    .min(stroke_distance(px, py, bx, cy, ax, cy + h))
                    - stroke;
                if d < 0.7 {
                    let idx = row + (x as usize);
                    self.px[idx] = blend_bgra(self.px[idx], c, (0.5 - d) * opacity);
                }
            }
        }
    }

    fn draw_icon(&mut self, rc: RECT, icon: Icon, color: Rgb, opacity: f32, angle_rad: f32) {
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
                let d = icon_sdf(icon, ux, uy);
                if d < px_u {
                    let cov = (0.5 - d / px_u).clamp(0.0, 1.0) * opacity;
                    let idx = row + (x as usize);
                    self.px[idx] = blend_bgra(self.px[idx], c, cov);
                }
            }
        }
    }

    /// Brand badge: the same two colors and proportions as the tray, taskbar and launcher icons.
    fn draw_brand_badge(&mut self, rc: RECT) {
        let unit = BRAND_BOX / ((rc.right - rc.left).max(1) as f32);
        for y in rc.top.max(0)..rc.bottom.min(self.h) {
            let uy = ((y - rc.top) as f32 + 0.5) * unit;
            for x in rc.left.max(0)..rc.right.min(self.w) {
                let ux = ((x - rc.left) as f32 + 0.5) * unit;
                let badge = 0.5 - brand_badge_sdf(ux, uy) / unit;
                if badge > 0.0 {
                    let color = BRAND_BG.lerp(BRAND_FG, 0.5 - brand_mark_sdf(ux, uy) / unit);
                    let idx = (y * self.w + x) as usize;
                    self.px[idx] = blend_bgra(self.px[idx], color.bgra(), badge);
                }
            }
        }
    }
}

#[inline]
fn stroke_distance(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let (pax, pay, bax, bay) = (px - ax, py - ay, bx - ax, by - ay);
    let h = ((pax * bax + pay * bay) / (bax * bax + bay * bay).max(1e-6)).clamp(0.0, 1.0);
    (pax - bax * h).hypot(pay - bay * h)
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
    DeviceName,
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
    SetTheme(ThemeMode),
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
    mode_pill: Spring,
    tab_pill: Spring,
    tab_enter: f32,
    tab_shift: f32,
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
    fn new(cfg: &AppConfig, os_dark: bool) -> Self {
        let lp = match cfg.lang {
            LangPref::Auto => 0.0,
            LangPref::Ko => 1.0,
            LangPref::En => 2.0,
        };
        let th = cfg.theme.colors(os_dark);
        Self {
            last_tick: Instant::now(),
            theme_from: th,
            theme_to: th,
            theme_t: 1.0,
            mode_pill: Spring::control(cfg.theme as u8 as f32),
            tab_pill: Spring::nav(0.0),
            tab_enter: 1.0,
            tab_shift: 1.0,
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
    os_dark: bool,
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
    name_input: String,
    /// Text the IME is still composing in the focused field.
    composition: String,
    /// Where the focused field draws its caret, for placing the IME candidate window.
    caret_pos: POINT,
    drop_ime_result: bool,
    high_surrogate: u16,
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

    fn device_name(&self) -> &str {
        self.cfg.effective_name(&self.net_info.hostname)
    }

    /// Joins the UTF-16 units of successive `WM_CHAR` messages.
    fn decode_utf16(&mut self, unit: u16) -> Option<char> {
        let high = core::mem::take(&mut self.high_surrogate);
        if (0xD800..0xDC00).contains(&unit) {
            self.high_surrogate = unit;
            return None;
        }
        let pair = [high, unit];
        let units = if high != 0 { &pair[..] } else { &pair[1..] };
        char::decode_utf16(units.iter().copied()).next()?.ok()
    }

    /// Crossfades to the palette of the current mode.
    fn refresh_palette(&mut self) {
        let next = self.cfg.theme.colors(self.os_dark);
        if next != self.anim.theme_to {
            self.anim.theme_from = self.active_colors();
            self.anim.theme_to = next;
            self.anim.theme_t = 0.0;
        }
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
        active |= self.anim.mode_pill.step(dt);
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

static FONT_REGULAR_TTF: &[u8] = include_bytes!("../assets/fonts/SoundlinkSans-Regular.ttf");
static FONT_SEMIBOLD_TTF: &[u8] = include_bytes!("../assets/fonts/SoundlinkSans-SemiBold.ttf");

#[derive(Clone, Copy)]
enum Font {
    Title,
    H2,
    Bold,
    Body,
    Sub,
}

/// Per text style: the embedded typeface, then the system one for glyphs it lacks.
static mut FONTS: [[HFONT; 2]; 5] = [[null_mut(); 2]; 5];

/// Selects the embedded typeface, or the system one when `text` has a glyph it lacks (emoji, rare syllables).
unsafe fn select_font(hdc: HDC, font: Font, text: &[u16]) {
    let [embedded, system] = FONTS[font as usize];
    SelectObject(hdc, embedded as HGDIOBJ);
    if text.iter().any(|&c| c > 0x7e) {
        let mut glyphs = vec![0u16; text.len()];
        GetGlyphIndicesW(hdc, text.as_ptr(), text.len() as i32, glyphs.as_mut_ptr(), GGI_MARK_NONEXISTING_GLYPHS);
        if glyphs.contains(&0xffff) {
            SelectObject(hdc, system as HGDIOBJ);
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    let mut v: Vec<u16> = s.encode_utf16().collect();
    v.push(0);
    v
}

unsafe fn draw_str(hdc: HDC, font: Font, color: Rgb, mut rc: RECT, text: &str, flags: u32) {
    let w: Vec<u16> = text.encode_utf16().collect();
    select_font(hdc, font, &w);
    SetTextColor(hdc, color.gdi());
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

/// Matches the title bar and the tray menu to the current mode.
unsafe fn apply_window_theme(hwnd: HWND, th: ThemeColors, dark: bool) {
    if let Some(set_attr) = dll_export(c"dwmapi.dll", c"DwmSetWindowAttribute".as_ptr().cast()) {
        type FnDwmSetAttr = unsafe extern "system" fn(HWND, u32, *const c_void, u32) -> i32;
        let set_attr: FnDwmSetAttr = core::mem::transmute(set_attr);
        const DARK_MODE: u32 = 20;
        const CORNER_PREFERENCE: u32 = 33;
        const CAPTION_COLOR: u32 = 35;
        const TEXT_COLOR: u32 = 36;
        // Windows 10 ignores the attributes it does not know.
        for (attr, value) in [
            (DARK_MODE, dark as u32),
            (CORNER_PREFERENCE, 2),
            (CAPTION_COLOR, th.chrome.gdi()),
            (TEXT_COLOR, th.text_primary.gdi()),
        ] {
            let _ = set_attr(hwnd, attr, (&value as *const u32).cast(), 4);
        }
    }
    const SET_PREFERRED_APP_MODE: usize = 135;
    const FLUSH_MENU_THEMES: usize = 136;
    let export = |ordinal: usize| dll_export(c"uxtheme.dll", ordinal as *const u8);
    if let (Some(set_mode), Some(flush)) = (export(SET_PREFERRED_APP_MODE), export(FLUSH_MENU_THEMES)) {
        let set_mode: unsafe extern "system" fn(i32) -> i32 = core::mem::transmute(set_mode);
        let flush: unsafe extern "system" fn() = core::mem::transmute(flush);
        set_mode(if dark { 2 } else { 3 });
        flush();
    }
}

unsafe fn load_app_icon(hinst: *mut c_void, size_px: i32) -> HICON {
    let icon = LoadImageW(hinst, APP_ICON_RES_ID, IMAGE_ICON, size_px, size_px, LR_SHARED);
    if !icon.is_null() { icon } else { LoadIconW(null_mut(), IDI_APPLICATION) }
}

/// Icon size Windows wants for `metric` (large or small icon) at `dpi`.
unsafe fn icon_px(metric: i32, dpi: i32) -> i32 {
    let Some(f) = dll_export(c"user32.dll", c"GetSystemMetricsForDpi".as_ptr().cast()) else {
        return scale_dpi(if metric == SM_CXICON { 32 } else { 16 }, dpi);
    };
    let f: unsafe extern "system" fn(i32, u32) -> i32 = core::mem::transmute(f);
    f(metric, dpi as u32)
}

unsafe fn set_window_icons(hwnd: HWND, dpi: i32) {
    let hinst = GetModuleHandleW(null());
    for (which, metric) in [(ICON_BIG, SM_CXICON), (ICON_SMALL, SM_CXSMICON)] {
        SendMessageW(hwnd, WM_SETICON, which, load_app_icon(hinst, icon_px(metric, dpi)) as LPARAM);
    }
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
// Rendering: one Painter, one logical grid for every tab
// ============================================================================

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tone {
    Neutral,
    Selected,
    Primary,
    Live,
    Warn,
    Danger,
}

struct Painter<'a, 'b> {
    hdc: HDC,
    cv: &'a mut DibCanvas<'b>,
    ui: &'a mut UiState,
    tr: &'static Strings,
    th: ThemeColors,
    dpi: i32,
    dy: i32,
    alpha: f32,
}

impl Painter<'_, '_> {
    fn s(&self, v: i32) -> i32 {
        scale_dpi(v, self.dpi)
    }

    /// Logical rectangle to device pixels, including the tab entrance offset.
    fn rc(&self, x0: i32, y0: i32, x1: i32, y1: i32) -> RECT {
        RECT::new(self.s(x0), self.s(y0), self.s(x1), self.s(y1)).offset_y(self.dy)
    }

    fn fade(&self, color: Rgb) -> Rgb {
        self.th.surface.lerp(color, self.alpha)
    }

    fn zone(&mut self, rect: RECT, action: HitAction) {
        self.ui.hit_zones.push(HitZone { rect, action });
    }

    unsafe fn text(&mut self, rc: RECT, text: &str, font: Font, color: Rgb, align: u32) {
        draw_str(self.hdc, font, self.fade(color), rc, text, DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | align);
    }

    fn icon(&mut self, rc: RECT, size: i32, icon: Icon, color: Rgb) {
        let size = self.s(size);
        let (x, y) = ((rc.left + rc.right - size) / 2, (rc.top + rc.bottom - size) / 2);
        self.cv.draw_icon(RECT::new(x, y, x + size, y + size), icon, color, self.alpha, 0.0);
    }

    fn fill(&mut self, rc: RECT, bg: Rgb, border: Rgb, rad: i32) {
        let rad = self.s(rad) as f32;
        self.cv.round_rect_alpha(rc, bg, border, rad, self.alpha);
    }

    /// Card with its title in the 28 px band that header buttons share.
    unsafe fn card(&mut self, y0: i32, y1: i32, title: &str) {
        let rc = self.rc(CARD_L, y0, CARD_R, y1);
        self.fill(rc, self.th.surface, self.th.border, radius::LG);
        if !title.is_empty() {
            let rc = self.rc(COL_L, y0 + 12, COL_R, y0 + 40);
            self.text(rc, title, Font::H2, self.th.text_primary, DT_LEFT);
        }
    }

    fn tone_colors(&self, tone: Tone, act: HitAction) -> (Rgb, Rgb, Rgb) {
        let th = &self.th;
        let (h, p) = (self.ui.hover_for(act), self.ui.press_for(act));
        match tone {
            Tone::Neutral => (
                th.subtle.lerp(th.subtle_hover, h).lerp(th.subtle_pressed, p),
                th.border.lerp(th.border_hover, h),
                th.text_secondary.lerp(th.text_primary, h),
            ),
            Tone::Selected => (th.accent_soft, th.accent_border.lerp(th.accent, h), th.accent_text),
            Tone::Primary => {
                let bg = th.accent.lerp(th.accent_hover, h).lerp(th.accent_pressed, p);
                (bg, bg, th.accent_on)
            }
            Tone::Live => (th.live_soft, th.live_border.lerp(th.live, h), th.live_text),
            Tone::Warn => (th.warn_soft, th.warn_border.lerp(th.warn, h), th.warn),
            Tone::Danger => (th.danger_soft.lerp(th.danger, h * 0.2), th.danger_border.lerp(th.danger, h), th.danger),
        }
    }

    unsafe fn text_width(&self, text: &str, font: Font) -> i32 {
        let w: Vec<u16> = text.encode_utf16().collect();
        let mut size = POINT { x: 0, y: 0 };
        select_font(self.hdc, font, &w);
        GetTextExtentPoint32W(self.hdc, w.as_ptr(), w.len() as i32, &mut size);
        size.x
    }

    /// Button whose icon and label are centered together as one group.
    unsafe fn button(&mut self, rc: RECT, tone: Tone, icon: Option<Icon>, label: &str, act: HitAction) {
        let (bg, bd, fg) = self.tone_colors(tone, act);
        self.fill(rc, bg, bd, radius::SM);
        let font = if tone == Tone::Primary { Font::Bold } else { Font::Sub };
        let text_w = if label.is_empty() { 0 } else { self.text_width(label, font) };
        let icon_w = if icon.is_some() { self.s(18) } else { 0 };
        let gap = if icon.is_some() && text_w > 0 { self.s(6) } else { 0 };
        let mut x = (rc.left + rc.right - icon_w - gap - text_w) / 2;
        if let Some(ic) = icon {
            self.icon(RECT::new(x, rc.top, x + icon_w, rc.bottom), 18, ic, fg);
            x += icon_w + gap;
        }
        if text_w > 0 {
            let color = if tone == Tone::Selected { self.th.text_primary } else { fg };
            let slack = self.s(2);
            self.text(RECT::new(x, rc.top, x + text_w + slack, rc.bottom), label, font, color, DT_LEFT);
        }
        self.zone(rc, act);
    }

    /// Three-way segmented control filling the control column of the row at `y`.
    unsafe fn segmented(&mut self, y: i32, pill: f32, items: [(&str, bool, HitAction); 3]) {
        let rc = self.rc(COL_R - SEG_W, y + 4, COL_R, y + ROW_H - 4);
        self.fill(rc, self.th.well, self.th.border, radius::SM);
        let pad = self.s(3);
        let item_w = (rc.right - rc.left - pad * 2) / 3;
        let item = |i: i32, x_off: i32| {
            let x = rc.left + pad + i * item_w + x_off;
            RECT::new(x, rc.top + pad, x + item_w, rc.bottom - pad)
        };
        let glide = (pill * item_w as f32).round() as i32;
        self.fill(item(0, glide), self.th.accent_soft, self.th.accent_border, radius::XS);
        for (i, (label, active, act)) in items.into_iter().enumerate() {
            let hover = self.ui.hover_for(act);
            let color = if active { self.th.text_primary } else { self.th.text_secondary.lerp(self.th.text_primary, hover) };
            self.text(item(i as i32, 0), label, Font::Sub, color, DT_CENTER);
            self.zone(item(i as i32, 0), act);
        }
    }

    /// Row of a settings list: divider, 20 px icon in the first column, label in the second.
    unsafe fn row(&mut self, y: i32, first: bool, icon: Icon, on: bool, label: &str) {
        if !first {
            let line = self.rc(COL_L, y, COL_R, y);
            self.cv.divider(line.left, line.right, line.top, self.th.divider);
        }
        let color = if on { self.th.accent } else { self.th.text_secondary };
        let rc = self.rc(COL_L, y, COL_L + 20, y + ROW_H);
        self.icon(rc, 20, icon, color);
        let rc = self.rc(COL_L + 32, y, COL_R - SEG_W - 8, y + ROW_H);
        self.text(rc, label, Font::Bold, self.th.text_primary, DT_LEFT);
    }

    unsafe fn toggle_row(&mut self, y: i32, first: bool, icon: Icon, label: &str, on: bool, pos: f32, act: HitAction) {
        self.row(y, first, icon, on, label);
        let sw = self.rc(COL_R - 48, y + 7, COL_R, y + ROW_H - 7);
        let hover = self.ui.hover_for(act);
        self.cv.toggle_switch(sw, pos, hover, &self.th, self.alpha);
        let rc = self.rc(COL_L, y, COL_R, y + ROW_H);
        self.zone(rc, act);
    }

    fn slider(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, frac: f32, color: Rgb, which: DragSlider) -> RECT {
        let travel = self.rc(x0 + SLIDER_KNOB_R, y0, x1 - SLIDER_KNOB_R, y1);
        let halo = if self.ui.dragging == which { self.ui.anim.drag_halo.value } else { 0.0 };
        self.cv.slider(travel, frac, color, halo, self.dpi as f32 / 96.0, &self.th, self.alpha);
        let rc = self.rc(x0, y0, x1, y1);
        self.zone(rc, HitAction::Drag(which));
        travel
    }

    unsafe fn field(&mut self, rc: RECT, which: TextField, value: &str, placeholder: &str) {
        let focused = self.ui.focus == which;
        self.fill(rc, self.th.well, if focused { self.th.accent } else { self.th.border }, radius::SM);
        let inner = RECT::new(rc.left + self.s(12), rc.top, rc.right - self.s(10), rc.bottom);
        if focused {
            let shown = format!("{value}{}", self.ui.composition);
            self.text(inner, &shown, Font::Body, self.th.text_primary, DT_LEFT);
            let caret_x = (inner.left + self.text_width(&shown, Font::Body) + self.s(1)).min(inner.right);
            if self.ui.anim.caret_phase < 0.55 {
                let (mid, half) = ((rc.top + rc.bottom) / 2, self.s(8));
                let caret = RECT::new(caret_x, mid - half, caret_x + self.s(1).max(1), mid + half);
                self.cv.fill_rect_solid(caret, self.th.accent);
            }
            self.ui.caret_pos = POINT { x: caret_x, y: rc.top };
        } else if value.is_empty() {
            self.text(inner, placeholder, Font::Body, self.th.text_tertiary, DT_LEFT);
        } else {
            self.text(inner, value, Font::Body, self.th.text_primary, DT_LEFT);
        }
        self.zone(rc, HitAction::FocusField(which));
    }
}

fn peer_title(name: &str, ip: Ipv4Addr) -> String {
    if name.is_empty() { ip.to_string() } else { format!("{name} | {ip}") }
}

unsafe fn render_frame(hdc: HDC, cv: &mut DibCanvas<'_>) {
    let mut guard = UI.get().unwrap().lock().unwrap_or_else(|e| e.into_inner());
    let ui = &mut *guard;
    ui.hit_zones.clear();
    ui.connected_cache = list_connected_sources();
    for src in &ui.connected_cache {
        let ip_u32 = u32::from(src.ip);
        if !ui.last_recorded_clients.contains(&ip_u32) {
            ui.last_recorded_clients.push(ip_u32);
            ui.cfg.remember_peer(src.ip, &src.name);
            seed_saved_peers(&ui.cfg.saved_peers);
        }
    }

    let th = ui.active_colors();
    let (dpi, tab) = (ui.dpi, ui.tab);
    cv.clear(th.canvas);
    SetBkMode(hdc, TRANSPARENT);

    let mut p = Painter { hdc, cv, tr: ui.tr(), ui, th, dpi, dy: 0, alpha: 1.0 };
    p.header();

    let enter = ease_out_cubic(p.ui.anim.tab_enter);
    p.dy = ((1.0 - enter) * p.ui.anim.tab_shift * p.s(9) as f32).round() as i32;
    p.alpha = 0.25 + 0.75 * enter;
    match tab {
        Tab::Player => p.player_tab(),
        Tab::Audio => p.audio_tab(),
        Tab::Settings => p.settings_tab(),
    }
    (p.dy, p.alpha) = (0, 1.0);
    p.footer();
}

impl Painter<'_, '_> {
    unsafe fn header(&mut self) {
        let th = self.th;
        let bar = self.rc(0, 0, BASE_W, 60);
        self.cv.fill_rect_solid(bar, th.chrome);
        self.cv.divider(0, bar.right, bar.bottom - 1, th.border);
        let badge = self.rc(CARD_L, 13, CARD_L + 34, 47);
        self.cv.draw_brand_badge(badge);
        let rc = self.rc(CARD_L + 44, 13, 220, 47);
        self.text(rc, "Soundlink", Font::Title, th.text_primary, DT_LEFT);

        let tray = self.rc(CARD_R - 34, 13, CARD_R, 47);
        self.button(tray, Tone::Neutral, Some(Icon::TrayDock), "", HitAction::HideToTray);

        let seg = self.rc(CARD_R - 42 - 234, 13, CARD_R - 42, 47);
        self.fill(seg, th.well, th.border, radius::SM);
        let (pad, item_w) = (self.s(3), self.s(76));
        let item = |x_off: i32| {
            let x = seg.left + pad + x_off;
            RECT::new(x, seg.top + pad, x + item_w, seg.bottom - pad)
        };
        let glide = (self.ui.anim.tab_pill.value * item_w as f32).round() as i32;
        self.fill(item(glide), th.accent_soft, th.accent_border, radius::XS);
        let tabs = [(Tab::Player, self.tr.tab_connect), (Tab::Audio, self.tr.tab_audio), (Tab::Settings, self.tr.tab_settings)];
        for (i, (tab, label)) in tabs.into_iter().enumerate() {
            let act = HitAction::SwitchTab(tab);
            let hover = self.ui.hover_for(act);
            let color = if self.ui.tab == tab { th.text_primary } else { th.text_secondary.lerp(th.text_primary, hover) };
            let rc = item(i as i32 * item_w);
            self.text(rc, label, Font::Bold, color, DT_CENTER);
            self.zone(rc, act);
        }
    }

    unsafe fn footer(&mut self) {
        let rc = self.rc(CARD_L, BASE_H - 30, CARD_R, BASE_H - 8);
        self.text(rc, concat!("Soundlink v", env!("CARGO_PKG_VERSION")), Font::Sub, self.th.text_tertiary, DT_CENTER);

        let t = self.ui.anim.toast_anim.value.clamp(0.0, 1.0);
        if t > 0.02 && !self.ui.toast_msg.is_empty() {
            self.dy = ((1.0 - t) * self.s(20) as f32).round() as i32;
            self.alpha = t;
            let rc = self.rc(CARD_L, BASE_H - 46, CARD_R, BASE_H - 12);
            self.fill(rc, self.th.accent_soft, self.th.accent_border, radius::SM);
            if t > 0.35 {
                let msg = self.ui.toast_msg.clone();
                self.text(rc, &msg, Font::Sub, self.th.text_primary, DT_CENTER);
            }
        }
    }

    unsafe fn player_tab(&mut self) {
        let (tr, th) = (self.tr, self.th);

        // Output device
        self.card(74, 188, tr.pc_audio_output);
        let sel = STATE.selected_device_idx.load(Ordering::Relaxed).min(self.ui.devices.len().saturating_sub(1));
        let device = self.ui.devices.get(sel).cloned();
        let is_vmic = device.as_ref().is_some_and(|d| d.is_virtual);
        let pick = |on: bool| if on { Tone::Selected } else { Tone::Neutral };
        let rc = self.rc(COL_R - 240, 86, COL_R - 136, 114);
        self.button(rc, pick(is_vmic), Some(Icon::Mic), tr.pc_virtual_mic, HitAction::SelectVirtualMicMode);
        let rc = self.rc(COL_R - 128, 86, COL_R - 40, 114);
        self.button(rc, pick(!is_vmic), Some(Icon::Speaker), tr.pc_speakers, HitAction::SelectSpeakerMode);
        let rc = self.rc(COL_R - 32, 86, COL_R, 114);
        self.button(rc, Tone::Neutral, Some(Icon::Sliders), "", HitAction::OpenSoundCpl);

        for (x, delta) in [(COL_L, -1), (COL_R - 32, 1)] {
            let rc = self.rc(x, 124, x + 32, 156);
            let act = HitAction::CycleDevice(delta);
            let (bg, bd, fg) = self.tone_colors(Tone::Neutral, act);
            self.fill(rc, bg, bd, radius::SM);
            self.cv.draw_chevron(rc, delta > 0, fg, self.alpha);
            self.zone(rc, act);
        }
        let rc = self.rc(COL_2, 124, COL_R - 40, 156);
        self.fill(rc, th.well, th.border, radius::SM);
        let name = device.as_ref().map_or(tr.pc_no_device, |d| d.name.as_str());
        let rc = RECT::new(rc.left + self.s(12), rc.top, rc.right - self.s(12), rc.bottom);
        self.text(rc, name, Font::Body, th.text_primary, DT_LEFT);

        let status = match device.and_then(|d| d.paired_mic_name) {
            Some(mic) => format!("{} {mic}", tr.pc_active_mic_prefix),
            None => tr.pc_monitor_hint.to_string(),
        };
        let (dot, color) = if is_vmic { (th.live, th.live_text) } else { (th.warn, th.warn) };
        let rc = self.rc(COL_L, 162, COL_L + 32, 180);
        self.dot(rc, 3.0, dot);
        let rc = self.rc(COL_2, 162, COL_R, 180);
        self.text(rc, &status, Font::Sub, color, DT_LEFT);

        // Live mixer
        self.card(200, 336, "");
        let connected = self.ui.connected_cache.clone();
        let is_live = !connected.is_empty();
        let muted = STATE.master_muted.load(Ordering::Relaxed);
        let (halo, dot) = match (is_live, muted) {
            (true, true) => (th.warn_soft, th.warn),
            (true, false) => (th.live_soft, th.live),
            _ => (th.accent_soft, th.accent),
        };
        let pulse = if is_live { 0.5 + 0.5 * self.ui.anim.pulse_phase.sin() } else { 0.0 };
        let rc = self.rc(COL_L, 212, COL_L + 32, 240);
        self.dot(rc, 8.0 + pulse * 3.0, halo);
        self.dot(rc, 4.0, dot);
        let line = match connected.as_slice() {
            [] => {
                let ip = self.ui.net_info.interfaces.first().map_or(Ipv4Addr::UNSPECIFIED, |i| i.ip);
                format!("{} | {ip}:{}", self.ui.device_name(), STATE.port.load(Ordering::Relaxed))
            }
            [c] => format!("{} | {}", peer_title(&c.name, c.ip), link_stats(c)),
            many => {
                let names: Vec<String> =
                    many.iter().map(|c| if c.name.is_empty() { c.ip.to_string() } else { c.name.clone() }).collect();
                format!("{} ({}) | {}", tr.pc_connected_count, many.len(), names.join(" + "))
            }
        };
        let rc = self.rc(COL_2, 212, COL_R - if is_live { 40 } else { 0 }, 240);
        self.text(rc, &line, Font::Bold, th.text_primary, DT_LEFT);
        if is_live {
            let rc = self.rc(COL_R - 32, 212, COL_R, 240);
            self.button(rc, Tone::Danger, Some(Icon::Stop), "", HitAction::DisconnectAll);
        }

        self.level_meter(250, 276);

        let rc = self.rc(COL_L, 288, COL_L + 32, 320);
        let (tone, icon) = if muted { (Tone::Warn, Icon::MicMuted) } else { (Tone::Neutral, Icon::Mic) };
        self.button(rc, tone, Some(icon), "", HitAction::ToggleMute);
        let frac = self.ui.anim.vol_anim.value;
        self.ui.vol_rect = self.slider(COL_2, 288, COL_R - 132, 320, frac, th.accent, DragSlider::Volume);
        let gain = STATE.gain_pct.load(Ordering::Relaxed);
        let rc = self.rc(COL_R - 124, 288, COL_R - 80, 320);
        self.text(rc, &format!("{gain}%"), Font::Bold, th.text_primary, DT_RIGHT);
        let lost = total_dropped_packets();
        let target_ms = STATE.target_buffer_ms.load(Ordering::Relaxed);
        let badge = if is_live && lost > 0 { format!("{target_ms} ms | -{lost}") } else { format!("{target_ms} ms") };
        let rc = self.rc(COL_R - 72, 292, COL_R, 316);
        self.fill(rc, th.well, th.border, radius::XS);
        self.text(rc, &badge, Font::Sub, th.text_secondary, DT_CENTER);

        // Devices
        self.card(348, 628, tr.pc_connect_phone);
        let rc = self.rc(COL_R - 32, 360, COL_R, 388);
        let (bg, bd, fg) = self.tone_colors(Tone::Neutral, HitAction::RefreshDevices);
        self.fill(rc, bg, bd, radius::SM);
        let (half, spin) = (self.s(9), self.ui.anim.refresh_spin);
        let (cx, cy) = ((rc.left + rc.right) / 2, (rc.top + rc.bottom) / 2);
        self.cv.draw_icon(RECT::new(cx - half, cy - half, cx + half, cy + half), Icon::Refresh, fg, self.alpha, spin);
        self.zone(rc, HitAction::RefreshDevices);

        let ip_input = self.ui.ip_input.clone();
        let rc = self.rc(COL_L, 398, COL_R - 96, 432);
        self.field(rc, TextField::ConnectIp, &ip_input, tr.pc_ip_placeholder);
        let rc = self.rc(COL_R - 88, 398, COL_R, 432);
        self.button(rc, Tone::Primary, None, tr.btn_connect, HitAction::ConnectManualIp);

        let mut y = 444;
        for c in connected.iter().take(3) {
            let (icon_color, border) = if c.muted { (th.warn, th.warn_border) } else { (th.live, th.live_border) };
            let sub_color = if c.muted { th.warn } else { th.live_text };
            self.device_row(y, icon_color, border, &peer_title(&c.name, c.ip), c.transport, &link_stats(c), sub_color);
            let rc = self.rc(COL_R - 80, y + 8, COL_R - 48, y + 40);
            let (tone, icon) = if c.muted { (Tone::Warn, Icon::MicMuted) } else { (Tone::Neutral, Icon::Mic) };
            self.button(rc, tone, Some(icon), "", HitAction::ToggleSourceMute(c.ip));
            let rc = self.rc(COL_R - 40, y + 8, COL_R - 8, y + 40);
            self.button(rc, Tone::Danger, Some(Icon::Stop), "", HitAction::DisconnectSource(c.ip));
            y += 60;
        }
        for p in self.ui.phones_cache.clone() {
            if y > 564 {
                break;
            }
            if connected.iter().any(|c| c.ip == p.ip) {
                continue;
            }
            let (icon_color, sub_color, badge) = match (p.app_ready, p.saved) {
                (true, _) => (th.live, th.live_text, tr.pc_badge_ready),
                (_, true) => (th.text_tertiary, th.text_secondary, tr.pc_badge_saved),
                _ => (th.text_tertiary, th.text_secondary, tr.pc_badge_recent),
            };
            self.device_row(y, icon_color, th.border, &peer_title(&p.name, p.ip), p.transport, badge, sub_color);
            let rc = self.rc(COL_R - 88, y + 8, COL_R - 8, y + 40);
            self.button(rc, Tone::Primary, None, tr.btn_connect, HitAction::ConnectPeer(p.ip));
            y += 60;
        }
        if y == 444 {
            let rc = self.rc(COL_L, 496, COL_R, 520);
            self.text(rc, tr.pc_listening_lan, Font::Body, th.text_secondary, DT_CENTER);
            let rc = self.rc(COL_L, 520, COL_R, 542);
            self.text(rc, tr.pc_add_device_hint, Font::Sub, th.text_tertiary, DT_CENTER);
        }
    }

    fn dot(&mut self, rc: RECT, r: f32, color: Rgb) {
        let (cx, cy) = ((rc.left + rc.right) as f32 * 0.5, (rc.top + rc.bottom) as f32 * 0.5);
        self.cv.circle_alpha(cx, cy, r * self.dpi as f32 / 96.0, color, self.alpha);
    }

    /// List entry shared by devices and network adapters: 22 px icon, title, transport and state.
    unsafe fn device_row(&mut self, y: i32, icon: Rgb, border: Rgb, title: &str, transport: &str, sub: &str, sub_color: Rgb) {
        let rc = self.rc(COL_L, y, COL_R, y + 48);
        self.fill(rc, self.th.well, border, radius::SM);
        let rc = self.rc(COL_L + 5, y, COL_L + 35, y + 48);
        self.icon(rc, 22, Icon::Phone, icon);
        let rc = self.rc(COL_2, y + 5, COL_R - 96, y + 25);
        self.text(rc, title, Font::Bold, self.th.text_primary, DT_LEFT);
        let rc = self.rc(COL_2, y + 25, COL_2 + 14, y + 43);
        self.icon(rc, 14, transport_icon(transport), sub_color);
        let rc = self.rc(COL_2 + 20, y + 25, COL_R - 96, y + 43);
        self.text(rc, sub, Font::Sub, sub_color, DT_LEFT);
    }

    fn level_meter(&mut self, y0: i32, y1: i32) {
        let th = self.th;
        let rc = self.rc(COL_L, y0, COL_R, y1);
        self.fill(rc, th.well, th.border, radius::SM);
        const SEGS: i32 = 36;
        let gap = self.s(3).max(2);
        let seg_w = ((rc.right - rc.left - self.s(12) - (SEGS - 1) * gap) / SEGS).max(3);
        let start = (rc.left + rc.right - SEGS * seg_w - (SEGS - 1) * gap) / 2;
        let lit = (self.ui.anim.vu_level * SEGS as f32).round() as i32;
        let peak = if self.ui.anim.vu_peak > 0.03 {
            ((self.ui.anim.vu_peak * SEGS as f32).round() as i32 - 1).clamp(0, SEGS - 1)
        } else {
            -1
        };
        for i in 0..SEGS {
            let x = start + i * (seg_w + gap);
            let color = match i {
                _ if i >= lit && i != peak => th.subtle,
                31.. => th.danger,
                24.. => th.warn,
                _ => th.live,
            };
            let seg = RECT::new(x, rc.top + self.s(5), x + seg_w, rc.bottom - self.s(5));
            self.cv.round_rect_alpha(seg, color, color, 2.0, self.alpha);
        }
    }

    unsafe fn audio_tab(&mut self) {
        let (tr, th) = (self.tr, self.th);

        // Buffer
        self.card(74, 218, tr.pc_latency_title);
        let target_ms = STATE.target_buffer_ms.load(Ordering::Relaxed);
        let rc = self.rc(COL_L, 86, COL_R, 114);
        self.text(rc, &format!("{target_ms} ms"), Font::Bold, th.accent_text, DT_RIGHT);
        let step = (COL_R - COL_L + 8) / 3;
        for (i, (ms, label)) in [(10, tr.pc_preset_low), (25, tr.pc_preset_balanced), (60, tr.pc_preset_safe)].into_iter().enumerate() {
            let x = COL_L + i as i32 * step;
            let x1 = if i == 2 { COL_R } else { x + step - 8 };
            let rc = self.rc(x, 124, x1, 156);
            let tone = if target_ms == ms { Tone::Selected } else { Tone::Neutral };
            self.button(rc, tone, None, label, HitAction::SetBufferPreset(ms));
        }
        let frac = self.ui.anim.buf_anim.value;
        self.ui.buf_rect = self.slider(COL_L, 162, COL_R, 186, frac, th.accent, DragSlider::BufferMs);
        let rc = self.rc(COL_L, 186, COL_R, 204);
        self.text(rc, "5 ms", Font::Sub, th.text_tertiary, DT_LEFT);
        self.text(rc, "150 ms", Font::Sub, th.text_tertiary, DT_RIGHT);

        // Processing
        self.card(230, 510, tr.pc_audio_proc);
        let level = STATE.denoise_level.load(Ordering::Relaxed);
        self.row(274, true, Icon::WaveFilter, level > 0, tr.pc_env_denoise);
        let pill = self.ui.anim.denoise_pill.value;
        self.segmented(274, pill, [
            (tr.label_off, level == 0, HitAction::SetDenoiseLevel(0)),
            (tr.pc_denoise_bal, level == 1, HitAction::SetDenoiseLevel(1)),
            (tr.pc_denoise_strong, level == 2, HitAction::SetDenoiseLevel(2)),
        ]);
        let (on, pos) = (self.ui.cfg.keyboard_suppress, self.ui.anim.sw_kb_suppress.value);
        self.toggle_row(314, false, Icon::Keyboard, tr.pc_kb_suppress, on, pos, HitAction::ToggleKeyboardSuppress);

        let gate = STATE.noise_gate_permille.load(Ordering::Relaxed);
        self.row(354, false, Icon::Gate, gate > 0, tr.pc_noise_gate);
        let value = if gate == 0 { tr.label_off.to_string() } else { format!("{:.1}%", gate as f32 * 0.1) };
        let rc = self.rc(COL_R - SEG_W, 354, COL_R, 394);
        self.text(rc, &value, Font::Bold, if gate > 0 { th.accent_text } else { th.text_tertiary }, DT_RIGHT);
        let frac = self.ui.anim.gate_anim.value;
        self.ui.gate_rect = self.slider(COL_L, 388, COL_R, 412, frac, th.accent, DragSlider::NoiseGate);

        let (on, pos) = (self.ui.cfg.soft_limiter, self.ui.anim.sw_limiter.value);
        self.toggle_row(422, false, Icon::Limiter, tr.pc_peak_protect, on, pos, HitAction::ToggleSoftLimiter);
        let (on, pos) = (self.ui.cfg.use_iaudioclient3, self.ui.anim.sw_ac3.value);
        self.toggle_row(462, false, Icon::Bolt, tr.pc_low_lat_mode, on, pos, HitAction::ToggleIAudioClient3);

        // Loopback test
        self.card(522, 628, tr.pc_mic_test);
        let rc = self.rc(COL_L, 578, COL_L + 148, 612);
        self.button(rc, Tone::Primary, Some(Icon::Play), tr.pc_run_test, HitAction::RunLoopbackProbe);
        let rc = self.rc(COL_L + 156, 578, COL_L + 190, 612);
        self.button(rc, Tone::Neutral, Some(Icon::Sliders), "", HitAction::OpenSoundCpl);
        let (msg, color) = if self.ui.probe_status.is_empty() {
            (tr.pc_test_hint.to_string(), th.text_tertiary)
        } else {
            (self.ui.probe_status.clone(), if self.ui.probe_ok { th.live_text } else { th.warn })
        };
        let rc = self.rc(COL_L + 202, 578, COL_R, 612);
        self.text(rc, &msg, Font::Sub, color, DT_LEFT);
    }

    unsafe fn settings_tab(&mut self) {
        let (tr, th) = (self.tr, self.th);

        // General
        self.card(74, 406, tr.pc_general);
        let rc = self.rc(COL_R - 32, 86, COL_R, 114);
        self.button(rc, Tone::Danger, Some(Icon::Power), "", HitAction::QuitApp);

        self.row(118, true, Icon::Monitor, true, tr.pc_device_name);
        let (name, host) = (self.ui.name_input.clone(), self.ui.net_info.hostname.clone());
        let rc = self.rc(COL_R - SEG_W, 122, COL_R, 154);
        self.field(rc, TextField::DeviceName, &name, &host);

        let a = &self.ui.anim;
        let c = &self.ui.cfg;
        let toggles = [
            (Icon::AutoStart, tr.pc_startup, c.start_on_boot, a.sw_boot.value, HitAction::ToggleStartOnBoot),
            (Icon::TrayDock, tr.pc_start_min, c.start_minimized, a.sw_min.value, HitAction::ToggleStartMinimized),
            (Icon::WindowClose, tr.pc_tray_close, c.minimize_to_tray_on_close, a.sw_tray_close.value, HitAction::ToggleTrayOnClose),
            (Icon::Reconnect, tr.pc_auto_reconn, c.auto_reconnect, a.sw_reconnect.value, HitAction::ToggleAutoReconnect),
        ];
        for (i, (icon, label, on, pos, act)) in toggles.into_iter().enumerate() {
            self.toggle_row(158 + i as i32 * ROW_H, false, icon, label, on, pos, act);
        }

        self.row(318, false, Icon::Theme, true, tr.theme_section);
        let (mode, pill) = (self.ui.cfg.theme, self.ui.anim.mode_pill.value);
        self.segmented(318, pill, [
            (tr.lang_auto, mode == ThemeMode::Auto, HitAction::SetTheme(ThemeMode::Auto)),
            (tr.theme_light, mode == ThemeMode::Light, HitAction::SetTheme(ThemeMode::Light)),
            (tr.theme_dark, mode == ThemeMode::Dark, HitAction::SetTheme(ThemeMode::Dark)),
        ]);
        self.row(358, false, Icon::Globe, true, tr.lang_section);
        let (lang, pill) = (self.ui.cfg.lang, self.ui.anim.lang_pill.value);
        self.segmented(358, pill, [
            (tr.lang_auto, lang == LangPref::Auto, HitAction::SetLangPref(LangPref::Auto)),
            (tr.lang_ko, lang == LangPref::Ko, HitAction::SetLangPref(LangPref::Ko)),
            (tr.lang_en, lang == LangPref::En, HitAction::SetLangPref(LangPref::En)),
        ]);

        // Network
        self.card(418, 628, tr.pc_net_sec);
        for (x, x1, label) in [(COL_L, COL_L + 250, tr.pc_port), (COL_L + 258, COL_R - 40, tr.pc_pin_opt)] {
            let rc = self.rc(x, 460, x1, 478);
            self.text(rc, label, Font::Sub, th.text_secondary, DT_LEFT);
        }
        let (port, pin) = (self.ui.port_input.clone(), self.ui.pin_input.clone());
        let rc = self.rc(COL_L, 480, COL_L + 250, 512);
        self.field(rc, TextField::UdpPort, &port, "48765");
        let rc = self.rc(COL_L + 258, 480, COL_R - 40, 512);
        self.field(rc, TextField::SecurityPin, &pin, tr.label_off);
        let rc = self.rc(COL_R - 32, 480, COL_R, 512);
        self.button(rc, Tone::Selected, Some(Icon::Check), "", HitAction::ApplyNetworkSettings);

        let port = STATE.port.load(Ordering::Relaxed);
        for (i, iface) in self.ui.net_info.interfaces.clone().iter().take(2).enumerate() {
            let y = 524 + i as i32 * 48;
            let rc = self.rc(COL_L, y, COL_R, y + ROW_H);
            self.fill(rc, th.well, th.border, radius::SM);
            let rc = self.rc(COL_L + 5, y, COL_L + 35, y + ROW_H);
            self.icon(rc, 20, transport_icon(iface.kind), th.accent);
            let rc = self.rc(COL_2, y, COL_L + 250, y + ROW_H);
            self.text(rc, &format!("{}:{port}", iface.ip), Font::Bold, th.text_primary, DT_LEFT);
            let rc = self.rc(COL_L + 258, y, COL_R - 48, y + ROW_H);
            self.text(rc, &iface.adapter_name, Font::Sub, th.text_secondary, DT_LEFT);
            let copied = self.ui.anim.copied_ip == Some(iface.ip);
            let (tone, icon) = if copied { (Tone::Live, Icon::Check) } else { (Tone::Neutral, Icon::Copy) };
            let rc = self.rc(COL_R - 40, y + 5, COL_R - 8, y + ROW_H - 5);
            self.button(rc, tone, Some(icon), "", HitAction::CopyAdapterIp(iface.ip));
        }
    }
}

fn link_stats(c: &ConnectedSourceInfo) -> String {
    let khz = c.sample_rate / 1000;
    if c.rtt_ms > 0.0 { format!("{khz} kHz | {:.1} ms", c.rtt_ms) } else { format!("{khz} kHz") }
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
        TextField::DeviceName => {
            let typed = format!("{}{}", ui.name_input, core::mem::take(&mut ui.composition));
            let name = normalize_device_name(&typed);
            let name = if name == ui.net_info.hostname { String::new() } else { name };
            ui.name_input = name.clone();
            if ui.cfg.device_name != name {
                ui.cfg.device_name = name;
                ui.cfg.save();
                set_local_name(ui.device_name());
                ui.show_toast(tr.toast_name_saved);
            }
        }
        _ => {}
    }
}

/// Saves the focused field and leaves it. An IME composition in progress counts as typed text.
unsafe fn leave_text_field(hwnd: HWND, ui: &mut UiState) {
    if ui.focus == TextField::None {
        return;
    }
    commit_text_field(ui);
    ui.focus = TextField::None;
    ui.composition.clear();
    // The commit above already took the text, so the result string must not arrive again.
    ui.drop_ime_result = Imm::with(hwnd, |imm, himc| !imm.composition(himc).is_empty()).unwrap_or(false);
    if ui.drop_ime_result {
        PostMessageW(hwnd, WM_FINISH_IME, 0, 0);
    }
}

unsafe fn handle_mouse_down(hwnd: HWND, x: i32, y: i32) {
    let mut ui = UI.get().unwrap().lock().unwrap_or_else(|e| e.into_inner());
    let action_opt = ui.hit_zones.iter().find(|z| z.rect.contains(x, y)).map(|z| z.action);
    let prev_focus = ui.focus;

    if prev_focus != TextField::None && !matches!(action_opt, Some(HitAction::FocusField(f)) if f == prev_focus) {
        leave_text_field(hwnd, &mut ui);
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
                (ui.anim.tab_enter, ui.anim.tab_shift) = (0.0, 1.0);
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
                ui.cfg.remember_peer(ip, "");
                seed_saved_peers(&ui.cfg.saved_peers);
                ui.phones_cache = list_discovered_phones();
                send_connect_invite(ip);
                ui.show_toast(format!("{} ({ip})", tr.toast_invited));
            } else {
                ui.show_toast(tr.toast_invalid_ip);
            }
        }
        HitAction::ConnectPeer(ip) => {
            ui.ip_input = ip.to_string();
            let name = ui.phones_cache.iter().find(|p| p.ip == ip).map(|p| p.name.clone()).unwrap_or_default();
            ui.cfg.remember_peer(ip, &name);
            send_connect_invite(ip);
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
        HitAction::SetTheme(mode) => {
            if ui.cfg.theme != mode {
                ui.cfg.theme = mode;
                ui.anim.mode_pill.set_target(mode as u8 as f32);
                ui.refresh_palette();
                ui.cfg.save();
                apply_window_theme(hwnd, ui.anim.theme_to, mode.is_dark(ui.os_dark));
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
                // Fade the new text in without moving the page.
                (ui.anim.tab_enter, ui.anim.tab_shift) = (0.25, 0.0);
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
    nid.hIcon = load_app_icon(hinst, icon_px(SM_CXSMICON, query_window_dpi(hwnd)));
    let tip = wide(tip_text);
    let n = tip.len().min(nid.szTip.len());
    nid.szTip[..n].copy_from_slice(&tip[..n]);
    nid
}

unsafe fn add_tray_icon(hwnd: HWND) {
    let nid = build_tray_data(hwnd, "Soundlink");
    Shell_NotifyIconW(NIM_ADD, &nid);
}

unsafe fn update_tray_tooltip(hwnd: HWND, ui: &mut UiState) {
    let n = ui.connected_cache.len() as u32;
    let muted = STATE.master_muted.load(Ordering::Relaxed);
    let sig = (n << 2) | ((muted as u32) << 1) | (ui.lang() == Lang::Ko) as u32;
    if ui.anim.last_tray_sig == sig {
        return;
    }
    ui.anim.last_tray_sig = sig;
    let tr = ui.tr();
    let tip = if muted {
        format!("Soundlink | {}", tr.pc_mode_muted)
    } else if n > 0 {
        format!("Soundlink | {} ({n})", tr.pc_connected_count)
    } else {
        format!("Soundlink | {}", tr.pc_waiting_for_phone)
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
        (g.anim.tab_enter, g.anim.tab_shift) = (0.0, 1.0);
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
    for f in (*core::ptr::addr_of_mut!(FONTS)).iter_mut().flatten() {
        if !f.is_null() {
            DeleteObject(*f as HGDIOBJ);
        }
        *f = null_mut();
    }
}

/// Registers the embedded typeface for this process only.
unsafe fn load_embedded_fonts() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        for data in [FONT_REGULAR_TTF, FONT_SEMIBOLD_TTF] {
            let mut count = 0u32;
            AddFontMemResourceEx(data.as_ptr().cast(), data.len() as u32, null_mut(), &mut count);
        }
    });
}

unsafe fn create_dpi_fonts(dpi: i32) {
    destroy_dpi_fonts();
    load_embedded_fonts();
    let faces = [wide("Soundlink Sans"), wide("Soundlink Sans SemiBold"), wide("Segoe UI")];
    let specs = [(Font::Title, 20, 600), (Font::H2, 14, 600), (Font::Bold, 13, 600), (Font::Body, 13, 400), (Font::Sub, 12, 400)];
    for (font, px, weight) in specs {
        let make = |face: &[u16]| CreateFontW(-((px * dpi + 48) / 96), 0, 0, 0, weight, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr());
        FONTS[font as usize] = [make(&faces[(weight == 600) as usize]), make(&faces[2])];
    }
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
            set_window_icons(hwnd, dpi);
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
                set_window_icons(hwnd, new_dpi);
                if let Ok(mut g) = UI.get().unwrap().lock() {
                    g.anim.last_tray_sig = u32::MAX;
                    update_tray_tooltip(hwnd, &mut g);
                }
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
                        || fresh_conn.iter().zip(g.connected_cache.iter()).any(|(a, b)| a.ip != b.ip || a.muted != b.muted || a.mode != b.mode || a.name != b.name);
                    g.connected_cache = fresh_conn;
                    update_tray_tooltip(hwnd, &mut g);
                    let fresh_phones = list_discovered_phones();
                    let mut renamed = false;
                    for p in fresh_phones.iter().filter(|p| p.app_ready) {
                        renamed |= g.cfg.rename_peer(p.ip, &p.name);
                    }
                    if renamed { g.cfg.save(); }
                    if !g.anim.hidden_to_tray {
                        let active = g.step_animations();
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
                        if g.focus == TextField::DeviceName {
                            let joined = format!("{}{pasted}", g.name_input);
                            g.name_input = normalize_device_name(&joined);
                        } else if g.focus == TextField::ConnectIp {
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
                                TextField::DeviceName => { g.name_input.pop(); }
                                TextField::None => {}
                            }
                            dirty = true;
                        }
                        13 => {
                            if g.focus == TextField::ConnectIp {
                                let raw = g.ip_input.trim().to_string();
                                let ip_part = raw.split(':').next().unwrap_or("").trim();
                                if let Ok(ip) = ip_part.parse::<Ipv4Addr>() {
                                    let tr = g.tr();
                                    g.cfg.remember_peer(ip, "");
                                    seed_saved_peers(&g.cfg.saved_peers);
                                    send_connect_invite(ip);
                                    g.show_toast(format!("{} ({ip})", tr.toast_invited));
                                }
                                g.focus = TextField::None;
                            } else {
                                leave_text_field(hwnd, &mut g);
                            }
                            sync_timer_rate(hwnd, &mut g, true);
                            dirty = true;
                        }
                        27 => {
                            g.name_input = g.cfg.device_name.clone();
                            g.composition.clear();
                            g.focus = TextField::None;
                            dirty = true;
                        }
                        _ => {
                            if let Some(c) = g.decode_utf16(ch_u32 as u16) {
                                match g.focus {
                                    TextField::DeviceName if is_device_name_char(c) && g.name_input.len() + c.len_utf8() <= MAX_DEVICE_NAME_BYTES => {
                                        g.name_input.push(c);
                                        dirty = true;
                                    }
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
        WM_IME_SETCONTEXT => DefWindowProcW(hwnd, msg, wparam, lparam & !ISC_SHOWUICOMPOSITIONWINDOW),
        WM_IME_STARTCOMPOSITION => 0,
        WM_IME_COMPOSITION => {
            let mut pass_on = true;
            if let Ok(mut g) = UI.get().unwrap().lock() {
                if g.focus == TextField::DeviceName {
                    Imm::with(hwnd, |imm, himc| {
                        g.composition = imm.composition(himc);
                        let form = CANDIDATEFORM {
                            dwIndex: 0,
                            dwStyle: CFS_CANDIDATEPOS,
                            ptCurrentPos: POINT { x: g.caret_pos.x, y: g.caret_pos.y + scale_dpi(34, g.dpi) },
                            rcArea: RECT::new(0, 0, 0, 0),
                        };
                        (imm.set_candidate_window)(himc, &form);
                    });
                    g.anim.caret_phase = 0.0;
                } else if g.drop_ime_result {
                    pass_on = false;
                }
            }
            InvalidateRect(hwnd, null(), 0);
            if pass_on { DefWindowProcW(hwnd, msg, wparam, lparam) } else { 0 }
        }
        WM_IME_ENDCOMPOSITION => {
            if let Ok(mut g) = UI.get().unwrap().lock() { g.composition.clear(); }
            InvalidateRect(hwnd, null(), 0);
            0
        }
        WM_FINISH_IME => {
            Imm::with(hwnd, |imm, himc| (imm.notify)(himc, NI_COMPOSITIONSTR, CPS_COMPLETE, 0));
            if let Ok(mut g) = UI.get().unwrap().lock() { g.drop_ime_result = false; }
            0
        }
        WM_KILLFOCUS => {
            if let Ok(mut g) = UI.get().unwrap().lock() { leave_text_field(hwnd, &mut g); }
            InvalidateRect(hwnd, null(), 0);
            0
        }
        WM_SETTINGCHANGE => {
            let dark = windows_prefers_dark();
            if let Ok(mut g) = UI.get().unwrap().lock() {
                if g.os_dark != dark {
                    g.os_dark = dark;
                    g.refresh_palette();
                    apply_window_theme(hwnd, g.anim.theme_to, g.cfg.theme.is_dark(dark));
                    sync_timer_rate(hwnd, &mut g, true);
                }
            }
            InvalidateRect(hwnd, null(), 0);
            DefWindowProcW(hwnd, msg, wparam, lparam)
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
        let cls = wide("SoundlinkMainWindow");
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
    let os_dark = windows_prefers_dark();
    let (is_dark, init_colors) = (cfg.theme.is_dark(os_dark), cfg.theme.colors(os_dark));
    let init_name = cfg.device_name.clone();
    let anim = MotionState::new(&cfg, os_dark);

    let _ = UI.set(Mutex::new(UiState {
        dpi: 96,
        os_lang,
        os_dark,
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
        name_input: init_name,
        composition: String::new(),
        caret_pos: POINT { x: 0, y: 0 },
        drop_ime_result: false,
        high_surrogate: 0,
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
        let cls_name = wide("SoundlinkMainWindow");

        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: wnd_proc,
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: load_app_icon(hinst, icon_px(SM_CXICON, 96)),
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
        apply_window_theme(hwnd, init_colors, is_dark);

        if start_min { hide_to_tray(hwnd); } else { ShowWindow(hwnd, SW_SHOW); }

        let mut msg: MSG = core::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
