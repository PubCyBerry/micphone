//! Modern AudioRelay-inspired Windows 10+ native UI (`CreateDIBSection` SDF AA + ClearType `Segoe UI`).
//!
//! - Zero external UI crates, ~3 MB RAM, 0.00% GUI CPU when minimized to System Tray
//! - Smooth subpixel anti-aliased rounded cards, toggle switches, sliders, and glowing VU meter
//! - Full Windows 10/11 integration: Per-Monitor DPI V2 (`GetDpiForWindow`), Immersive Dark Frame,
//!   Windows Startup (`HKCU\...\Run\MicPhone`), and pure IP multi-adapter networking (`GetAdaptersAddresses`)

#![allow(non_snake_case, non_camel_case_types)]

use core::ffi::c_void;
use core::ptr::{null, null_mut};
use std::net::Ipv4Addr;
use std::process::Command;
use std::sync::atomic::Ordering;
use std::sync::{Mutex, OnceLock};

use crate::config::{set_windows_startup, AppConfig};
use crate::net::{
    client_connected, disconnect_active_client, list_discovered_phones, seed_saved_peers,
    send_connect_invite, set_interface_broadcasts, set_target_buffer_ms, DiscoveredPhone,
    JITTER_RING, SAMPLE_RATE, STATE,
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
const WM_TIMER: u32 = 0x0113;
const WM_CHAR: u32 = 0x0102;
const WM_KEYDOWN: u32 = 0x0100;
const WM_LBUTTONDOWN: u32 = 0x0201;
const WM_LBUTTONUP: u32 = 0x0202;
const WM_MOUSEMOVE: u32 = 0x0200;
const WM_MOUSELEAVE: u32 = 0x02A3;
const WM_RBUTTONUP: u32 = 0x0205;
const WM_SETICON: u32 = 0x0080;
const WM_DPICHANGED: u32 = 0x02E0;
const WM_APP: u32 = 0x8000;
const WM_TRAYICON: u32 = WM_APP + 1;
const WM_SHOW_EXISTING: u32 = WM_APP + 2;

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

const BASE_W: i32 = 620;
const BASE_H: i32 = 640;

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
        Self {
            left,
            top,
            right,
            bottom,
        }
    }
    #[inline]
    fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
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
    fn FindWindowW(lpClassName: *const u16, lpWindowName: *const u16) -> HWND;
    fn PostMessageW(hWnd: HWND, Msg: u32, wParam: WPARAM, lParam: LPARAM) -> i32;
    fn SendMessageW(hWnd: HWND, Msg: u32, wParam: WPARAM, lParam: LPARAM) -> LRESULT;
    fn TrackMouseEvent(lpEventTrack: *mut TRACKMOUSEEVENT) -> i32;
    fn LoadImageW(
        hInst: *mut c_void,
        name: *const u16,
        imgType: u32,
        cx: i32,
        cy: i32,
        fuLoad: u32,
    ) -> *mut c_void;
    fn CreateWindowExW(
        dwExStyle: u32,
        lpClassName: *const u16,
        lpWindowName: *const u16,
        dwStyle: u32,
        X: i32,
        Y: i32,
        nWidth: i32,
        nHeight: i32,
        hWndParent: HWND,
        hMenu: HMENU,
        hInstance: *mut c_void,
        lpParam: *mut c_void,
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
    fn TrackPopupMenu(
        hMenu: HMENU,
        uFlags: u32,
        x: i32,
        y: i32,
        nReserved: i32,
        hWnd: HWND,
        prcRect: *const RECT,
    ) -> i32;
    fn DestroyMenu(hMenu: HMENU) -> i32;
    fn GetCursorPos(lpPoint: *mut POINT) -> i32;
    fn OpenClipboard(hWndNewOwner: HWND) -> i32;
    fn EmptyClipboard() -> i32;
    fn SetClipboardData(uFormat: u32, hMem: *mut c_void) -> *mut c_void;
    fn GetClipboardData(uFormat: u32) -> *mut c_void;
    fn CloseClipboard() -> i32;
    fn GetKeyState(nVirtKey: i32) -> i16;
    fn AdjustWindowRectEx(lpRect: *mut RECT, dwStyle: u32, bMenu: i32, dwExStyle: u32) -> i32;
    fn SetWindowPos(
        hWnd: HWND,
        hWndInsertAfter: HWND,
        X: i32,
        Y: i32,
        cx: i32,
        cy: i32,
        uFlags: u32,
    ) -> i32;
}

#[link(name = "gdi32")]
extern "system" {
    fn CreateFontW(
        cHeight: i32,
        cWidth: i32,
        cEscapement: i32,
        cOrientation: i32,
        cWeight: i32,
        bItalic: u32,
        bUnderline: u32,
        bStrikeOut: u32,
        iCharSet: u32,
        iOutPrecision: u32,
        iClipPrecision: u32,
        iQuality: u32,
        iPitchAndFamily: u32,
        pszFaceName: *const u16,
    ) -> HFONT;
    fn CreateCompatibleDC(hdc: HDC) -> HDC;
    fn CreateDIBSection(
        hdc: HDC,
        pbmi: *const BITMAPINFO,
        usage: u32,
        ppvBits: *mut *mut c_void,
        hSection: *mut c_void,
        offset: u32,
    ) -> HBITMAP;
    fn SelectObject(hdc: HDC, h: HGDIOBJ) -> HGDIOBJ;
    fn DeleteDC(hdc: HDC) -> i32;
    fn DeleteObject(ho: HGDIOBJ) -> i32;
    fn BitBlt(
        hdc: HDC,
        x: i32,
        y: i32,
        cx: i32,
        cy: i32,
        hdcSrc: HDC,
        x1: i32,
        y1: i32,
        rop: u32,
    ) -> i32;
    fn SetBkMode(hdc: HDC, mode: i32) -> i32;
    fn SetTextColor(hdc: HDC, color: u32) -> u32;
}

#[link(name = "shell32")]
extern "system" {
    fn Shell_NotifyIconW(dwMessage: u32, lpData: *const NOTIFYICONDATAW) -> i32;
}

// ============================================================================
// AudioRelay-Inspired Modern Charcoal + Electric Indigo Palette
// ============================================================================

#[inline]
const fn bgra(r: u8, g: u8, b: u8) -> u32 {
    0xFF00_0000 | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
}

#[inline]
const fn gdi_rgb(r: u8, g: u8, b: u8) -> u32 {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

const P_BG: u32 = bgra(16, 18, 24);           // #101218
const P_NAV: u32 = bgra(22, 25, 34);          // #161922
const P_CARD: u32 = bgra(28, 32, 43);         // #1C202B
const P_SURFACE: u32 = bgra(37, 42, 56);      // #252A38
const P_SURFACE_HOV: u32 = bgra(47, 54, 72);  // #2F3648
const P_BORDER: u32 = bgra(46, 52, 70);       // #2E3446
const P_BORDER_HOV: u32 = bgra(76, 86, 114);  // #4C5672
const P_DIVIDER: u32 = bgra(38, 44, 59);      // #262C3B
const P_INDIGO: u32 = bgra(76, 110, 245);     // #4C6EF5
const P_INDIGO_HOV: u32 = bgra(96, 128, 250); // #6080FA
const P_INDIGO_DIM: u32 = bgra(34, 47, 98);   // #222F62
const P_MINT: u32 = bgra(32, 201, 151);       // #20C997
const P_MINT_DIM: u32 = bgra(20, 58, 50);     // #143A32
const P_AMBER: u32 = bgra(250, 176, 5);       // #FAB005
const P_AMBER_DIM: u32 = bgra(82, 58, 16);
const P_CORAL: u32 = bgra(250, 82, 82);       // #FA5252
const P_CORAL_DIM: u32 = bgra(92, 31, 36);
const P_KNOB: u32 = bgra(248, 250, 252);

const T_WHITE: u32 = gdi_rgb(248, 250, 252);
const T_MUTED: u32 = gdi_rgb(148, 157, 176);
const T_INDIGO: u32 = gdi_rgb(122, 149, 255);
const T_MINT: u32 = gdi_rgb(56, 217, 169);
const T_AMBER: u32 = gdi_rgb(255, 212, 59);

// ============================================================================
// Subpixel Anti-Aliased SDF Pixel Canvas (zero jagged GDI corners!)
// ============================================================================

struct DibCanvas<'a> {
    px: &'a mut [u32],
    w: i32,
    h: i32,
}

#[inline]
fn blend_bgra(dst: u32, src: u32, alpha: f32) -> u32 {
    let a = alpha.clamp(0.0, 1.0);
    if a <= 0.002 {
        return dst;
    }
    if a >= 0.998 {
        return src;
    }
    let inv = 1.0 - a;
    let dr = ((dst >> 16) & 0xFF) as f32;
    let dg = ((dst >> 8) & 0xFF) as f32;
    let db = (dst & 0xFF) as f32;
    let sr = ((src >> 16) & 0xFF) as f32;
    let sg = ((src >> 8) & 0xFF) as f32;
    let sb = (src & 0xFF) as f32;
    let r = (sr * a + dr * inv + 0.5) as u32;
    let g = (sg * a + dg * inv + 0.5) as u32;
    let b = (sb * a + db * inv + 0.5) as u32;
    0xFF00_0000 | (r << 16) | (g << 8) | b
}

impl<'a> DibCanvas<'a> {
    fn clear(&mut self, color: u32) {
        self.px.fill(color);
    }

    fn fill_rect_solid(&mut self, rc: RECT, color: u32) {
        let x0 = rc.left.clamp(0, self.w);
        let x1 = rc.right.clamp(0, self.w);
        let y0 = rc.top.clamp(0, self.h);
        let y1 = rc.bottom.clamp(0, self.h);
        for y in y0..y1 {
            let off = (y * self.w) as usize;
            self.px[off + (x0 as usize)..off + (x1 as usize)].fill(color);
        }
    }

    /// Anti-aliased SDF rounded rectangle with optional 1px border.
    fn round_rect(&mut self, rc: RECT, fill: u32, border: u32, radius: f32) {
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
        let r = radius.min(hx).min(hy).max(1.0);
        let bx = hx - r;
        let by = hy - r;
        let has_border = border != fill;

        for y in y0..y1 {
            let py = (y as f32 + 0.5 - cy).abs() - by;
            let row = (y * self.w) as usize;
            let py_pos = py.max(0.0);
            for x in x0..x1 {
                let px = (x as f32 + 0.5 - cx).abs() - bx;
                let px_pos = px.max(0.0);
                let d = (px_pos * px_pos + py_pos * py_pos).sqrt() + px.max(py).min(0.0) - r;
                if d <= -1.2 {
                    self.px[row + (x as usize)] = fill;
                } else if d < 0.7 {
                    let outer_cov = (0.5 - d).clamp(0.0, 1.0);
                    let col = if has_border {
                        let inner_cov = (-0.6 - d).clamp(0.0, 1.0);
                        blend_bgra(border, fill, inner_cov)
                    } else {
                        fill
                    };
                    let idx = row + (x as usize);
                    self.px[idx] = blend_bgra(self.px[idx], col, outer_cov);
                }
            }
        }
    }

    fn circle(&mut self, cx: f32, cy: f32, r: f32, color: u32) {
        let x0 = ((cx - r - 1.5).floor() as i32).clamp(0, self.w);
        let x1 = ((cx + r + 1.5).ceil() as i32).clamp(0, self.w);
        let y0 = ((cy - r - 1.5).floor() as i32).clamp(0, self.h);
        let y1 = ((cy + r + 1.5).ceil() as i32).clamp(0, self.h);
        for y in y0..y1 {
            let dy = (y as f32 + 0.5) - cy;
            let row = (y * self.w) as usize;
            for x in x0..x1 {
                let dx = (x as f32 + 0.5) - cx;
                let d = (dx * dx + dy * dy).sqrt() - r;
                if d <= -0.7 {
                    self.px[row + (x as usize)] = color;
                } else if d < 0.7 {
                    let idx = row + (x as usize);
                    self.px[idx] = blend_bgra(self.px[idx], color, 0.5 - d);
                }
            }
        }
    }

    /// Modern Material/iOS pill toggle switch with circular knob.
    fn toggle_switch(&mut self, rc: RECT, on: bool) {
        let h = (rc.bottom - rc.top) as f32;
        let track_col = if on { P_INDIGO } else { P_SURFACE };
        let border_col = if on { P_INDIGO } else { P_BORDER };
        self.round_rect(rc, track_col, border_col, h * 0.5);
        let r = h * 0.36;
        let cy = (rc.top + rc.bottom) as f32 * 0.5;
        let cx = if on {
            rc.right as f32 - h * 0.5
        } else {
            rc.left as f32 + h * 0.5
        };
        self.circle(cx, cy, r, P_KNOB);
    }

    /// Smooth rounded slider track + filled bar + circular glowing thumb.
    fn slider(&mut self, rc: RECT, frac: f32, accent: u32) {
        let f = frac.clamp(0.0, 1.0);
        let cy = (rc.top + rc.bottom) / 2;
        let track = RECT::new(rc.left, cy - 3, rc.right, cy + 3);
        self.round_rect(track, P_NAV, P_BORDER, 3.0);
        let fill_x = rc.left + (((rc.right - rc.left) as f32) * f) as i32;
        if fill_x > rc.left + 4 {
            let filled = RECT::new(rc.left, cy - 3, fill_x, cy + 3);
            self.round_rect(filled, accent, accent, 3.0);
        }
        self.circle(fill_x as f32, cy as f32, 7.5, P_KNOB);
        self.circle(fill_x as f32, cy as f32, 4.0, accent);
    }

    fn divider(&mut self, x0: i32, x1: i32, y: i32) {
        self.fill_rect_solid(RECT::new(x0, y, x1, y + 1), P_DIVIDER);
    }

    /// Crisp SDF vector chevron (left or right) for device switcher buttons.
    fn draw_chevron(&mut self, rc: RECT, right: bool, color: u32) {
        let cx = (rc.left + rc.right) as f32 * 0.5;
        let cy = (rc.top + rc.bottom) as f32 * 0.5;
        let h = ((rc.bottom - rc.top) as f32 * 0.22).max(4.0);
        let w = h * 0.55;
        let stroke = (h * 0.26).max(1.25);
        let (ax, bx) = if right { (cx - w * 0.5, cx + w * 0.6) } else { (cx + w * 0.5, cx - w * 0.6) };
        let x0 = (rc.left).clamp(0, self.w);
        let x1 = (rc.right).clamp(0, self.w);
        let y0 = (rc.top).clamp(0, self.h);
        let y1 = (rc.bottom).clamp(0, self.h);
        for y in y0..y1 {
            let py = y as f32 + 0.5;
            let row = (y * self.w) as usize;
            for x in x0..x1 {
                let px = x as f32 + 0.5;
                let d1 = pc_sdf_seg(px, py, ax, cy - h, bx, cy) - stroke;
                let d2 = pc_sdf_seg(px, py, bx, cy, ax, cy + h) - stroke;
                let d = d1.min(d2);
                if d < 0.7 {
                    let idx = row + (x as usize);
                    self.px[idx] = blend_bgra(self.px[idx], color, 0.5 - d);
                }
            }
        }
    }

    /// Official 2-color Concept C "Beacon Mic" SDF logo inside the top-left header emblem.
    fn draw_beacon_mic(&mut self, rc: RECT, fg: u32) {
        let x0 = rc.left.clamp(0, self.w);
        let x1 = rc.right.clamp(0, self.w);
        let y0 = rc.top.clamp(0, self.h);
        let y1 = rc.bottom.clamp(0, self.h);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let inv_w = 108.0 / ((rc.right - rc.left).max(1) as f32);
        let inv_h = 108.0 / ((rc.bottom - rc.top).max(1) as f32);
        let px_u = inv_w.max(inv_h);
        for y in y0..y1 {
            let uy = ((y - rc.top) as f32 + 0.5) * inv_h;
            let row = (y * self.w) as usize;
            for x in x0..x1 {
                let ux = ((x - rc.left) as f32 + 0.5) * inv_w;
                let d = pc_sdf_beacon_mic(ux, uy);
                if d < px_u {
                    let cov = (0.5 - d / px_u).clamp(0.0, 1.0);
                    let idx = row + (x as usize);
                    self.px[idx] = blend_bgra(self.px[idx], fg, cov);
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
    while ang - mid > 180.0 {
        ang -= 360.0;
    }
    while ang - mid < -180.0 {
        ang += 360.0;
    }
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

fn pc_sdf_beacon_mic(x: f32, y: f32) -> f32 {
    let cx = 46.0f32;
    let cy = 54.5f32;
    let mut d = pc_sdf_rbox(x, y, cx, cy - 6.5, 10.0, 16.5, 10.0);
    d = d.min(pc_sdf_arc(x, y, cx, cy, 18.5, 10.0, 170.0, 3.2));
    d = d.min(pc_sdf_seg(x, y, cx, cy + 18.5, cx, cy + 27.5) - 3.2);
    d = d.min(pc_sdf_seg(x, y, cx - 10.5, cy + 28.5, cx + 10.5, cy + 28.5) - 3.2);
    let ox = 57.5f32;
    let oy = 42.5f32;
    d = d.min(pc_sdf_arc(x, y, ox, oy, 15.5, -82.0, -8.0, 2.9));
    d = d.min(pc_sdf_arc(x, y, ox, oy, 26.8, -84.0, -6.0, 2.9));
    d
}

// ============================================================================
// UI State, Navigation & Actions
// ============================================================================

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Player,
    Audio,
    Settings,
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

#[derive(Clone, Copy)]
enum HitAction {
    SwitchTab(Tab),
    SelectVirtualMicMode,
    SelectSpeakerMode,
    CycleDevice(i32),
    OpenSoundCpl,
    ToggleMute,
    DisconnectClient,
    Drag(DragSlider),
    FocusField(TextField),
    ConnectManualIp,
    ConnectPeer(Ipv4Addr),
    RefreshDevices,
    SetBufferPreset(u32),
    ToggleSoftLimiter,
    ToggleIAudioClient3,
    RunLoopbackProbe,
    ToggleStartOnBoot,
    ToggleStartMinimized,
    ToggleTrayOnClose,
    ToggleAutoReconnect,
    ApplyNetworkSettings,
    CopyAdapterIp(Ipv4Addr),
    HideToTray,
    QuitApp,
}

struct HitZone {
    rect: RECT,
    action: HitAction,
}

struct UiState {
    dpi: i32,
    tab: Tab,
    focus: TextField,
    dragging: DragSlider,
    hover_pt: Option<(i32, i32)>,
    tracking_leave: bool,
    cfg: AppConfig,
    net_info: HostNetworkInfo,
    devices: Vec<WasapiEndpoint>,
    phones_cache: Vec<DiscoveredPhone>,
    hit_zones: Vec<HitZone>,
    ip_input: String,
    port_input: String,
    pin_input: String,
    vol_rect: RECT,
    buf_rect: RECT,
    gate_rect: RECT,
    toast_msg: String,
    toast_ticks: u32,
    probe_status: String,
    last_recorded_client: u32,
}

#[inline]
const fn scale_dpi(logical: i32, dpi: i32) -> i32 {
    (logical * dpi + 48) / 96
}

impl UiState {
    fn show_toast(&mut self, msg: impl Into<String>) {
        self.toast_msg = msg.into();
        self.toast_ticks = 26;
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

unsafe fn draw_str(hdc: HDC, font: HFONT, color: u32, mut rc: RECT, text: &str, flags: u32) {
    SelectObject(hdc, font as HGDIOBJ);
    SetTextColor(hdc, color);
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
    if OpenClipboard(hwnd) == 0 {
        return None;
    }
    let handle = GetClipboardData(CF_UNICODETEXT);
    let mut out = None;
    if !handle.is_null() {
        let ptr = GlobalLock(handle) as *const u16;
        if !ptr.is_null() {
            let mut len = 0usize;
            while *ptr.add(len) != 0 && len < 64 {
                len += 1;
            }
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
            if (72..=384).contains(&d) {
                return d;
            }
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
    if !adjusted {
        AdjustWindowRectEx(&mut rc, WIN_STYLE, 0, 0);
    }
    SetWindowPos(
        hwnd,
        null_mut(),
        0,
        0,
        rc.right - rc.left,
        rc.bottom - rc.top,
        SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
    );
}

unsafe fn apply_win10_dark_frame_and_corners(hwnd: HWND) {
    let dwm = LoadLibraryA(b"dwmapi.dll\0".as_ptr());
    if !dwm.is_null() {
        let p = GetProcAddress(dwm, b"DwmSetWindowAttribute\0".as_ptr());
        if !p.is_null() {
            type FnDwmSetAttr = unsafe extern "system" fn(HWND, u32, *const c_void, u32) -> i32;
            let set_attr: FnDwmSetAttr = core::mem::transmute(p);
            let dark_on: i32 = 1;
            let _ = set_attr(hwnd, 20, (&dark_on as *const i32).cast(), 4);
            let round_pref: i32 = 2;
            let _ = set_attr(hwnd, 33, (&round_pref as *const i32).cast(), 4);
        }
    }
}

unsafe fn load_app_icon(hinst: *mut c_void, size_px: i32) -> HICON {
    let icon = LoadImageW(hinst, APP_ICON_RES_ID, IMAGE_ICON, size_px, size_px, LR_SHARED);
    if !icon.is_null() {
        icon
    } else {
        LoadIconW(null_mut(), IDI_APPLICATION)
    }
}

#[inline]
fn rect_hovered(hover: Option<(i32, i32)>, rc: RECT) -> bool {
    hover.map(|(x, y)| rc.contains(x, y)).unwrap_or(false)
}

unsafe fn render_frame(hdc: HDC, cv: &mut DibCanvas<'_>) {
    let mut ui = match UI.get().unwrap().lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    ui.hit_zones.clear();

    // Auto-remember newly connected phone IPs so VPN/LAN reconnects work seamlessly
    if let Some((ip, _, _, _)) = client_connected() {
        let ip_u32 = u32::from(ip);
        if ui.last_recorded_client != ip_u32 {
            ui.last_recorded_client = ip_u32;
            let s_ip = ip.to_string();
            ui.cfg.remember_peer_ip(&s_ip);
            seed_saved_peers(&ui.cfg.saved_peers);
        }
    }

    let w = cv.w;
    let h = cv.h;
    let dpi = ui.dpi;
    let hover = ui.hover_pt;
    let s = move |v: i32| scale_dpi(v, dpi);
    cv.clear(P_BG);
    SetBkMode(hdc, TRANSPARENT);

    // Top Navigation Bar
    let nav_h = s(64);
    cv.fill_rect_solid(RECT::new(0, 0, w, nav_h), P_NAV);
    cv.fill_rect_solid(RECT::new(0, nav_h - 1, w, nav_h), P_BORDER);

    // Official 2-color Concept C Beacon Mic brand emblem (#4C6EF5 + #F8FAFC)
    let logo_rc = RECT::new(s(20), s(14), s(56), s(50));
    cv.round_rect(logo_rc, P_INDIGO, P_INDIGO, s(10) as f32);
    let logo_in = RECT::new(logo_rc.left + s(2), logo_rc.top + s(2), logo_rc.right - s(2), logo_rc.bottom - s(2));
    cv.draw_beacon_mic(logo_in, P_KNOB);
    draw_str(
        hdc,
        FONT_TITLE,
        T_WHITE,
        RECT::new(s(66), s(11), s(230), s(34)),
        "MicPhone",
        DT_SINGLELINE | DT_LEFT,
    );
    draw_str(
        hdc,
        FONT_SUB,
        T_MUTED,
        RECT::new(s(66), s(35), s(240), s(52)),
        "Wireless IP Microphone",
        DT_SINGLELINE | DT_LEFT,
    );

    // 3 Tabs: Player | Audio | Settings + Tray pill
    let tabs = [
        (Tab::Player, "Player"),
        (Tab::Audio, "Audio"),
        (Tab::Settings, "Settings"),
    ];
    let tab_w = s(78);
    let tray_w = s(54);
    let gap = s(8);
    let start_x = w - s(20) - tray_w - gap - (tab_w + gap) * 3;
    for (idx, (t, lbl)) in tabs.iter().enumerate() {
        let tx = start_x + (idx as i32) * (tab_w + gap);
        let trc = RECT::new(tx, s(16), tx + tab_w, s(48));
        let active = ui.tab == *t;
        let hov = rect_hovered(hover, trc);
        cv.round_rect(
            trc,
            if active { P_INDIGO_DIM } else if hov { P_SURFACE_HOV } else { P_SURFACE },
            if active { P_INDIGO } else if hov { P_BORDER_HOV } else { P_BORDER },
            s(9) as f32,
        );
        draw_str(
            hdc,
            FONT_BOLD,
            if active || hov { T_WHITE } else { T_MUTED },
            trc,
            lbl,
            DT_SINGLELINE | DT_CENTER | DT_VCENTER,
        );
        ui.hit_zones.push(HitZone {
            rect: trc,
            action: HitAction::SwitchTab(*t),
        });
    }

    let tray_rc = RECT::new(w - s(20) - tray_w, s(16), w - s(20), s(48));
    let tray_hov = rect_hovered(hover, tray_rc);
    cv.round_rect(
        tray_rc,
        if tray_hov { P_SURFACE_HOV } else { P_SURFACE },
        if tray_hov { P_BORDER_HOV } else { P_BORDER },
        s(9) as f32,
    );
    draw_str(
        hdc,
        FONT_SUB,
        if tray_hov { T_WHITE } else { T_MUTED },
        tray_rc,
        "Tray",
        DT_SINGLELINE | DT_CENTER | DT_VCENTER,
    );
    ui.hit_zones.push(HitZone {
        rect: tray_rc,
        action: HitAction::HideToTray,
    });

    match ui.tab {
        Tab::Player => render_player_tab(hdc, cv, &mut ui, w),
        Tab::Audio => render_audio_tab(hdc, cv, &mut ui, w),
        Tab::Settings => render_settings_tab(hdc, cv, &mut ui, w),
    }

    // Subtle product footer (overlaid by toast when active)
    if ui.toast_ticks > 0 && !ui.toast_msg.is_empty() {
        let tr = RECT::new(s(20), h - s(40), w - s(20), h - s(12));
        cv.round_rect(tr, P_INDIGO_DIM, P_INDIGO, s(8) as f32);
        draw_str(
            hdc,
            FONT_SUB,
            T_WHITE,
            tr,
            &ui.toast_msg,
            DT_SINGLELINE | DT_CENTER | DT_VCENTER,
        );
    } else {
        draw_str(
            hdc,
            FONT_SUB,
            T_MUTED,
            RECT::new(s(22), h - s(34), w - s(22), h - s(14)),
            concat!(
                "MicPhone v",
                env!("CARGO_PKG_VERSION"),
                "   ·   Windows 10/11 Native   ·   Pure Rust + SIMD"
            ),
            DT_SINGLELINE | DT_CENTER | DT_VCENTER,
        );
    }
}

unsafe fn render_player_tab(hdc: HDC, cv: &mut DibCanvas<'_>, ui: &mut UiState, w: i32) {
    let dpi = ui.dpi;
    let hover = ui.hover_pt;
    let s = move |v: i32| scale_dpi(v, dpi);
    let pad = s(20);

    // Card 1: Audio Output Target (Virtual Mic vs Speakers)
    let c1 = RECT::new(pad, s(78), w - pad, s(194));
    cv.round_rect(c1, P_CARD, P_BORDER, s(14) as f32);
    draw_str(
        hdc,
        FONT_H2,
        T_WHITE,
        RECT::new(pad + s(16), s(90), s(260), s(114)),
        "Audio Output",
        DT_SINGLELINE | DT_LEFT,
    );

    let sel_idx = STATE
        .selected_device_idx
        .load(Ordering::Relaxed)
        .min(ui.devices.len().saturating_sub(1));
    let cur_dev = ui.devices.get(sel_idx).cloned();
    let is_vmic = cur_dev.as_ref().map(|d| d.is_virtual).unwrap_or(false);

    let b_vmic = RECT::new(w - pad - s(288), s(88), w - pad - s(192), s(116));
    let b_spk = RECT::new(w - pad - s(184), s(88), w - pad - s(100), s(116));
    let b_cpl = RECT::new(w - pad - s(92), s(88), w - pad - s(16), s(116));

    let v_hov = rect_hovered(hover, b_vmic);
    let s_hov = rect_hovered(hover, b_spk);
    let c_hov = rect_hovered(hover, b_cpl);

    cv.round_rect(
        b_vmic,
        if is_vmic { P_INDIGO_DIM } else if v_hov { P_SURFACE_HOV } else { P_SURFACE },
        if is_vmic { P_INDIGO } else if v_hov { P_BORDER_HOV } else { P_BORDER },
        s(8) as f32,
    );
    draw_str(hdc, FONT_SUB, T_WHITE, b_vmic, "Virtual Mic", DT_SINGLELINE | DT_CENTER | DT_VCENTER);

    cv.round_rect(
        b_spk,
        if !is_vmic { P_MINT_DIM } else if s_hov { P_SURFACE_HOV } else { P_SURFACE },
        if !is_vmic { P_MINT } else if s_hov { P_BORDER_HOV } else { P_BORDER },
        s(8) as f32,
    );
    draw_str(hdc, FONT_SUB, T_WHITE, b_spk, "Speakers", DT_SINGLELINE | DT_CENTER | DT_VCENTER);

    cv.round_rect(
        b_cpl,
        if c_hov { P_SURFACE_HOV } else { P_SURFACE },
        if c_hov { P_BORDER_HOV } else { P_BORDER },
        s(8) as f32,
    );
    draw_str(hdc, FONT_SUB, if c_hov { T_WHITE } else { T_MUTED }, b_cpl, "Win Sound", DT_SINGLELINE | DT_CENTER | DT_VCENTER);

    ui.hit_zones.push(HitZone {
        rect: b_vmic,
        action: HitAction::SelectVirtualMicMode,
    });
    ui.hit_zones.push(HitZone {
        rect: b_spk,
        action: HitAction::SelectSpeakerMode,
    });
    ui.hit_zones.push(HitZone {
        rect: b_cpl,
        action: HitAction::OpenSoundCpl,
    });

    let prev_rc = RECT::new(pad + s(16), s(126), pad + s(48), s(156));
    let dev_box = RECT::new(pad + s(54), s(126), w - pad - s(54), s(156));
    let next_rc = RECT::new(w - pad - s(48), s(126), w - pad - s(16), s(156));
    let p_hov = rect_hovered(hover, prev_rc);
    let n_hov = rect_hovered(hover, next_rc);
    cv.round_rect(
        prev_rc,
        if p_hov { P_SURFACE_HOV } else { P_SURFACE },
        if p_hov { P_BORDER_HOV } else { P_BORDER },
        s(8) as f32,
    );
    cv.draw_chevron(prev_rc, false, P_KNOB);
    cv.round_rect(dev_box, P_NAV, P_BORDER, s(8) as f32);
    let dev_name = cur_dev
        .as_ref()
        .map(|d| d.name.as_str())
        .unwrap_or("No WASAPI output device");
    draw_str(
        hdc,
        FONT_BODY,
        T_WHITE,
        RECT::new(dev_box.left + s(12), dev_box.top, dev_box.right - s(12), dev_box.bottom),
        dev_name,
        DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
    );
    cv.round_rect(
        next_rc,
        if n_hov { P_SURFACE_HOV } else { P_SURFACE },
        if n_hov { P_BORDER_HOV } else { P_BORDER },
        s(8) as f32,
    );
    cv.draw_chevron(next_rc, true, P_KNOB);

    ui.hit_zones.push(HitZone {
        rect: prev_rc,
        action: HitAction::CycleDevice(-1),
    });
    ui.hit_zones.push(HitZone {
        rect: next_rc,
        action: HitAction::CycleDevice(1),
    });

    let mic_sub = match cur_dev.and_then(|d| d.paired_mic_name) {
        Some(m) => format!("Windows Input Microphone:  {m}"),
        None => String::from("Monitoring locally — select Virtual Mic for Discord / Zoom / OBS"),
    };
    draw_str(
        hdc,
        FONT_SUB,
        if is_vmic { T_MINT } else { T_AMBER },
        RECT::new(pad + s(16), s(164), w - pad - s(16), s(186)),
        &mic_sub,
        DT_SINGLELINE | DT_LEFT | DT_END_ELLIPSIS,
    );

    // Card 2: Active Stream + Glowing VU Bar + Volume Slider
    let c2 = RECT::new(pad, s(208), w - pad, s(360));
    cv.round_rect(c2, P_CARD, P_BORDER, s(14) as f32);

    let conn = client_connected();
    let muted = JITTER_RING.is_muted();
    let (halo_col, dot_col) = if conn.is_some() {
        if muted { (P_AMBER_DIM, P_AMBER) } else { (P_MINT_DIM, P_MINT) }
    } else {
        (P_INDIGO_DIM, P_INDIGO)
    };
    cv.circle((pad + s(24)) as f32, s(232) as f32, s(9) as f32, halo_col);
    cv.circle((pad + s(24)) as f32, s(232) as f32, s(5) as f32, dot_col);

    if let Some((ip, _, cname, transport)) = &conn {
        let mode_lbl = match STATE.client_mode.load(Ordering::Relaxed) {
            1 => "48 kHz PCM",
            2 => "24 kHz ADPCM Eco",
            3 => "DTX Sleep",
            4 => "Phone Muted",
            _ => "Connected",
        };
        let rtt_ms = (STATE.client_rtt_us.load(Ordering::Relaxed) as f32) / 1000.0;
        let line = if rtt_ms > 0.0 {
            format!("{cname} · {ip} ({transport}) · {mode_lbl} · {rtt_ms:.1} ms")
        } else {
            format!("{cname} · {ip} ({transport}) · {mode_lbl}")
        };
        draw_str(
            hdc,
            FONT_BOLD,
            T_WHITE,
            RECT::new(pad + s(40), s(220), w - pad - s(92), s(244)),
            &line,
            DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
        );
        let stop_rc = RECT::new(w - pad - s(84), s(218), w - pad - s(16), s(246));
        cv.round_rect(stop_rc, P_CORAL_DIM, P_CORAL, s(8) as f32);
        draw_str(hdc, FONT_BOLD, T_WHITE, stop_rc, "Stop", DT_SINGLELINE | DT_CENTER | DT_VCENTER);
        ui.hit_zones.push(HitZone {
            rect: stop_rc,
            action: HitAction::DisconnectClient,
        });
    } else {
        let primary_ip = ui
            .net_info
            .interfaces
            .first()
            .map(|i| format!("{} ({})", i.ip, i.kind))
            .unwrap_or_else(|| String::from("0.0.0.0"));
        let port = STATE.port.load(Ordering::Relaxed);
        draw_str(
            hdc,
            FONT_BOLD,
            T_WHITE,
            RECT::new(pad + s(40), s(220), w - pad - s(16), s(244)),
            &format!("Ready on port {port}  ·  {primary_ip}"),
            DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
        );
    }

    // Smooth Segmented VU Bar with logarithmic perceptual scaling
    let vu_rc = RECT::new(pad + s(16), s(258), w - pad - s(16), s(284));
    cv.round_rect(vu_rc, P_NAV, P_BORDER, s(8) as f32);
    let permille = if muted {
        0
    } else {
        STATE.last_peak_permille.load(Ordering::Relaxed).min(1000)
    };
    let segs = 36;
    let inner_w = vu_rc.right - vu_rc.left - s(12);
    let seg_gap = s(3).max(2);
    let seg_w = ((inner_w / segs) - seg_gap).max(3);
    let lit = if permille > 0 {
        (((permille as f32) / 1000.0).powf(0.68) * (segs as f32)).round() as i32
    } else {
        0
    };
    for i in 0..segs {
        let sx = vu_rc.left + s(6) + i * (seg_w + seg_gap);
        let sr = RECT::new(sx, vu_rc.top + s(5), sx + seg_w, vu_rc.bottom - s(5));
        let col = if i >= lit {
            P_SURFACE
        } else if i > 30 {
            P_CORAL
        } else if i > 23 {
            P_AMBER
        } else {
            P_MINT
        };
        cv.round_rect(sr, col, col, 2.0);
    }

    // Mute + Smooth Draggable Volume Slider
    let mute_rc = RECT::new(pad + s(16), s(296), pad + s(96), s(326));
    let m_hov = rect_hovered(hover, mute_rc);
    cv.round_rect(
        mute_rc,
        if muted { P_AMBER_DIM } else if m_hov { P_SURFACE_HOV } else { P_SURFACE },
        if muted { P_AMBER } else if m_hov { P_BORDER_HOV } else { P_BORDER },
        s(8) as f32,
    );
    draw_str(
        hdc,
        FONT_BOLD,
        if muted { T_AMBER } else { T_WHITE },
        mute_rc,
        if muted { "Unmute" } else { "Mute" },
        DT_SINGLELINE | DT_CENTER | DT_VCENTER,
    );
    ui.hit_zones.push(HitZone {
        rect: mute_rc,
        action: HitAction::ToggleMute,
    });

    let gain = STATE.gain_pct.load(Ordering::Relaxed);
    draw_str(
        hdc,
        FONT_SUB,
        T_MUTED,
        RECT::new(pad + s(108), s(300), pad + s(162), s(322)),
        "Volume",
        DT_SINGLELINE | DT_VCENTER,
    );
    let vol_rc = RECT::new(pad + s(168), s(296), w - pad - s(72), s(326));
    ui.vol_rect = vol_rc;
    cv.slider(vol_rc, (gain as f32) / 300.0, P_INDIGO);
    ui.hit_zones.push(HitZone {
        rect: vol_rc,
        action: HitAction::Drag(DragSlider::Volume),
    });
    draw_str(
        hdc,
        FONT_BOLD,
        T_WHITE,
        RECT::new(w - pad - s(66), s(298), w - pad - s(16), s(324)),
        &format!("{gain}%"),
        DT_SINGLELINE | DT_RIGHT | DT_VCENTER,
    );

    let buf_ms = (JITTER_RING.buffered_samples() * 1000) / (SAMPLE_RATE as usize);
    let target_ms = STATE.target_buffer_ms.load(Ordering::Relaxed);
    let rx = JITTER_RING.packets_received.load(Ordering::Relaxed);
    let lost = JITTER_RING.packets_lost.load(Ordering::Relaxed);
    let under = JITTER_RING.underruns.load(Ordering::Relaxed);
    let ac3_lbl = if STATE.active_wasapi_ac3.load(Ordering::Relaxed) {
        "IAudioClient3"
    } else {
        "WASAPI"
    };
    draw_str(
        hdc,
        FONT_SUB,
        T_MUTED,
        RECT::new(pad + s(16), s(334), w - pad - s(16), s(354)),
        &format!("Buffer {buf_ms}/{target_ms} ms   ·   {ac3_lbl}   ·   Packets {rx} (Lost {lost}, Underrun {under})"),
        DT_SINGLELINE | DT_LEFT,
    );

    // Card 3: Connect by IP + Discovered / Saved Phones
    let c3 = RECT::new(pad, s(374), w - pad, s(592));
    cv.round_rect(c3, P_CARD, P_BORDER, s(14) as f32);
    draw_str(
        hdc,
        FONT_H2,
        T_WHITE,
        RECT::new(pad + s(16), s(386), s(220), s(410)),
        "Connect Phone",
        DT_SINGLELINE | DT_LEFT,
    );
    draw_str(
        hdc,
        FONT_SUB,
        T_MUTED,
        RECT::new(pad + s(144), s(389), w - pad - s(98), s(408)),
        "LAN · USB · VPN · Direct IP",
        DT_SINGLELINE | DT_LEFT,
    );

    let ref_rc = RECT::new(w - pad - s(88), s(384), w - pad - s(16), s(412));
    let r_hov = rect_hovered(hover, ref_rc);
    cv.round_rect(
        ref_rc,
        if r_hov { P_SURFACE_HOV } else { P_SURFACE },
        if r_hov { P_BORDER_HOV } else { P_BORDER },
        s(8) as f32,
    );
    draw_str(hdc, FONT_SUB, T_WHITE, ref_rc, "Refresh", DT_SINGLELINE | DT_CENTER | DT_VCENTER);
    ui.hit_zones.push(HitZone {
        rect: ref_rc,
        action: HitAction::RefreshDevices,
    });

    // Direct IP entry box + Connect button
    let ip_focused = ui.focus == TextField::ConnectIp;
    let ip_rc = RECT::new(pad + s(16), s(422), w - pad - s(112), s(456));
    let conn_ip_rc = RECT::new(w - pad - s(104), s(422), w - pad - s(16), s(456));
    let cip_hov = rect_hovered(hover, conn_ip_rc);
    cv.round_rect(
        ip_rc,
        P_NAV,
        if ip_focused { P_INDIGO } else { P_BORDER },
        s(9) as f32,
    );
    let ip_disp = if ui.ip_input.is_empty() {
        if ip_focused { String::from("|") } else { String::from("Enter phone IP (e.g. 192.168.0.47 or 100.x.y.z)...") }
    } else if ip_focused {
        format!("{}|", ui.ip_input)
    } else {
        ui.ip_input.clone()
    };
    draw_str(
        hdc,
        FONT_BODY,
        if ui.ip_input.is_empty() && !ip_focused { T_MUTED } else { T_WHITE },
        RECT::new(ip_rc.left + s(12), ip_rc.top, ip_rc.right - s(10), ip_rc.bottom),
        &ip_disp,
        DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
    );
    cv.round_rect(
        conn_ip_rc,
        if cip_hov { P_INDIGO_HOV } else { P_INDIGO },
        if cip_hov { P_INDIGO_HOV } else { P_INDIGO },
        s(9) as f32,
    );
    draw_str(hdc, FONT_BOLD, T_WHITE, conn_ip_rc, "Connect", DT_SINGLELINE | DT_CENTER | DT_VCENTER);
    ui.hit_zones.push(HitZone {
        rect: ip_rc,
        action: HitAction::FocusField(TextField::ConnectIp),
    });
    ui.hit_zones.push(HitZone {
        rect: conn_ip_rc,
        action: HitAction::ConnectManualIp,
    });

    // Discovered / Saved Phones List (up to 2 visible rows cleanly spaced)
    let phones = ui.phones_cache.clone();
    if phones.is_empty() {
        draw_str(
            hdc,
            FONT_BODY,
            T_MUTED,
            RECT::new(pad + s(16), s(480), w - pad - s(16), s(506)),
            "Listening for phones running MicPhone on Wi-Fi or USB...",
            DT_SINGLELINE | DT_LEFT | DT_END_ELLIPSIS,
        );
        draw_str(
            hdc,
            FONT_SUB,
            T_MUTED,
            RECT::new(pad + s(16), s(508), w - pad - s(16), s(532)),
            "For VPN or different subnets, enter your phone's IP address once above.",
            DT_SINGLELINE | DT_LEFT | DT_END_ELLIPSIS,
        );
    } else {
        for (idx, p) in phones.iter().take(2).enumerate() {
            let ry = s(468) + (idx as i32) * s(54);
            let row = RECT::new(pad + s(16), ry, w - pad - s(16), ry + s(46));
            cv.round_rect(row, P_NAV, P_BORDER, s(10) as f32);

            let badge = if p.app_ready {
                "Ready on Network"
            } else if p.saved {
                "Saved IP"
            } else {
                "Recent"
            };
            draw_str(
                hdc,
                FONT_BOLD,
                T_WHITE,
                RECT::new(row.left + s(14), row.top + s(5), row.right - s(104), row.top + s(25)),
                &format!("{}  ·  {}  ({})", p.name, p.ip, p.transport),
                DT_SINGLELINE | DT_LEFT | DT_END_ELLIPSIS,
            );
            draw_str(
                hdc,
                FONT_SUB,
                if p.app_ready { T_MINT } else { T_MUTED },
                RECT::new(row.left + s(14), row.top + s(25), row.right - s(104), row.bottom - s(4)),
                badge,
                DT_SINGLELINE | DT_LEFT,
            );

            let is_cur = conn.as_ref().map(|c| c.0 == p.ip).unwrap_or(false);
            let cbtn = RECT::new(row.right - s(92), row.top + s(8), row.right - s(10), row.bottom - s(8));
            let cb_hov = rect_hovered(hover, cbtn);
            cv.round_rect(
                cbtn,
                if is_cur { P_MINT_DIM } else if cb_hov { P_INDIGO_HOV } else { P_INDIGO },
                if is_cur { P_MINT } else if cb_hov { P_INDIGO_HOV } else { P_INDIGO },
                s(8) as f32,
            );
            draw_str(
                hdc,
                FONT_BOLD,
                T_WHITE,
                cbtn,
                if is_cur { "Active" } else { "Connect" },
                DT_SINGLELINE | DT_CENTER | DT_VCENTER,
            );
            if !is_cur {
                ui.hit_zones.push(HitZone {
                    rect: cbtn,
                    action: HitAction::ConnectPeer(p.ip),
                });
            }
        }
        if phones.len() == 1 {
            draw_str(
                hdc,
                FONT_SUB,
                T_MUTED,
                RECT::new(pad + s(16), s(532), w - pad - s(16), s(556)),
                "Tip: You can also connect across VPN or another subnet by entering any IPv4 address above.",
                DT_SINGLELINE | DT_LEFT | DT_END_ELLIPSIS,
            );
        }
    }
}

unsafe fn render_audio_tab(hdc: HDC, cv: &mut DibCanvas<'_>, ui: &mut UiState, w: i32) {
    let dpi = ui.dpi;
    let hover = ui.hover_pt;
    let s = move |v: i32| scale_dpi(v, dpi);
    let pad = s(20);

    // Card 1: Jitter Buffer & Latency
    let c1 = RECT::new(pad, s(78), w - pad, s(234));
    cv.round_rect(c1, P_CARD, P_BORDER, s(14) as f32);
    let target_ms = STATE.target_buffer_ms.load(Ordering::Relaxed);
    draw_str(
        hdc,
        FONT_H2,
        T_WHITE,
        RECT::new(pad + s(16), s(90), s(380), s(114)),
        &format!("Audio Buffer & Latency   ({target_ms} ms)"),
        DT_SINGLELINE | DT_LEFT,
    );

    let presets = [(10u32, "Low · 10 ms"), (25, "Balanced · 25 ms"), (60, "Safe · 60 ms")];
    let pw = (w - pad * 2 - s(52)) / 3;
    for (i, (ms, lbl)) in presets.iter().enumerate() {
        let bx = pad + s(16) + (i as i32) * (pw + s(10));
        let rc = RECT::new(bx, s(124), bx + pw, s(158));
        let active = target_ms == *ms;
        let hov = rect_hovered(hover, rc);
        cv.round_rect(
            rc,
            if active { P_INDIGO_DIM } else if hov { P_SURFACE_HOV } else { P_SURFACE },
            if active { P_INDIGO } else if hov { P_BORDER_HOV } else { P_BORDER },
            s(9) as f32,
        );
        draw_str(hdc, FONT_BOLD, T_WHITE, rc, lbl, DT_SINGLELINE | DT_CENTER | DT_VCENTER);
        ui.hit_zones.push(HitZone {
            rect: rc,
            action: HitAction::SetBufferPreset(*ms),
        });
    }

    let buf_rc = RECT::new(pad + s(16), s(170), w - pad - s(16), s(198));
    ui.buf_rect = buf_rc;
    cv.slider(buf_rc, ((target_ms.saturating_sub(10)) as f32) / 140.0, P_INDIGO);
    ui.hit_zones.push(HitZone {
        rect: buf_rc,
        action: HitAction::Drag(DragSlider::BufferMs),
    });
    draw_str(hdc, FONT_SUB, T_MUTED, RECT::new(pad + s(16), s(202), pad + s(80), s(222)), "10 ms", DT_SINGLELINE | DT_LEFT);
    draw_str(hdc, FONT_SUB, T_MUTED, RECT::new(pad + s(86), s(202), w - pad - s(86), s(222)), "Lower reduces delay · higher smooths Wi-Fi jitter", DT_SINGLELINE | DT_CENTER | DT_END_ELLIPSIS);
    draw_str(hdc, FONT_SUB, T_MUTED, RECT::new(w - pad - s(80), s(202), w - pad - s(16), s(222)), "150 ms", DT_SINGLELINE | DT_RIGHT);

    // Card 2: Receiver DSP (Noise Gate, Soft Limiter, IAudioClient3)
    let c2 = RECT::new(pad, s(248), w - pad, s(464));
    cv.round_rect(c2, P_CARD, P_BORDER, s(14) as f32);
    draw_str(
        hdc,
        FONT_H2,
        T_WHITE,
        RECT::new(pad + s(16), s(260), s(360), s(284)),
        "Audio Processing & Engine",
        DT_SINGLELINE | DT_LEFT,
    );

    let gate_pm = STATE.noise_gate_permille.load(Ordering::Relaxed);
    let gate_lbl = if gate_pm == 0 {
        String::from("Receiver Noise Gate:  Off")
    } else {
        format!("Receiver Noise Gate:  {:.1}%", (gate_pm as f32) * 0.1)
    };
    draw_str(
        hdc,
        FONT_BOLD,
        T_WHITE,
        RECT::new(pad + s(16), s(290), w - pad - s(16), s(312)),
        &gate_lbl,
        DT_SINGLELINE | DT_LEFT,
    );
    let gate_rc = RECT::new(pad + s(16), s(314), w - pad - s(16), s(340));
    ui.gate_rect = gate_rc;
    cv.slider(gate_rc, (gate_pm as f32) / 150.0, P_MINT);
    ui.hit_zones.push(HitZone {
        rect: gate_rc,
        action: HitAction::Drag(DragSlider::NoiseGate),
    });
    draw_str(hdc, FONT_SUB, T_MUTED, RECT::new(pad + s(16), s(340), pad + s(70), s(356)), "Off", DT_SINGLELINE | DT_LEFT);
    draw_str(hdc, FONT_SUB, T_MUTED, RECT::new(w - pad - s(70), s(340), w - pad - s(16), s(356)), "15%", DT_SINGLELINE | DT_RIGHT);

    cv.divider(pad + s(16), w - pad - s(16), s(361));

    // Toggle row 1: Soft Limiter
    let r1_y = s(368);
    draw_str(
        hdc,
        FONT_BOLD,
        T_WHITE,
        RECT::new(pad + s(16), r1_y, w - pad - s(80), r1_y + s(20)),
        "Soft Limiter",
        DT_SINGLELINE | DT_LEFT,
    );
    draw_str(
        hdc,
        FONT_SUB,
        T_MUTED,
        RECT::new(pad + s(16), r1_y + s(19), w - pad - s(80), r1_y + s(37)),
        "Prevents harsh digital clipping on sudden loud peaks",
        DT_SINGLELINE | DT_LEFT,
    );
    let sw1 = RECT::new(w - pad - s(64), r1_y + s(6), w - pad - s(16), r1_y + s(32));
    cv.toggle_switch(sw1, ui.cfg.soft_limiter);
    ui.hit_zones.push(HitZone {
        rect: RECT::new(pad + s(16), r1_y, w - pad - s(16), r1_y + s(40)),
        action: HitAction::ToggleSoftLimiter,
    });

    cv.divider(pad + s(16), w - pad - s(16), s(412));

    // Toggle row 2: Win10+ IAudioClient3
    let r2_y = s(418);
    draw_str(
        hdc,
        FONT_BOLD,
        T_WHITE,
        RECT::new(pad + s(16), r2_y, w - pad - s(80), r2_y + s(20)),
        "Ultra-Low Latency Engine (IAudioClient3)",
        DT_SINGLELINE | DT_LEFT,
    );
    draw_str(
        hdc,
        FONT_SUB,
        T_MUTED,
        RECT::new(pad + s(16), r2_y + s(19), w - pad - s(80), r2_y + s(37)),
        "Requests minimum hardware WASAPI engine period on Windows 10+",
        DT_SINGLELINE | DT_LEFT,
    );
    let sw2 = RECT::new(w - pad - s(64), r2_y + s(6), w - pad - s(16), r2_y + s(32));
    cv.toggle_switch(sw2, ui.cfg.use_iaudioclient3);
    ui.hit_zones.push(HitZone {
        rect: RECT::new(pad + s(16), r2_y, w - pad - s(16), r2_y + s(40)),
        action: HitAction::ToggleIAudioClient3,
    });

    // Card 3: Diagnostics
    let c3 = RECT::new(pad, s(478), w - pad, s(592));
    cv.round_rect(c3, P_CARD, P_BORDER, s(14) as f32);
    draw_str(
        hdc,
        FONT_H2,
        T_WHITE,
        RECT::new(pad + s(16), s(490), s(360), s(514)),
        "Virtual Microphone Verification",
        DT_SINGLELINE | DT_LEFT,
    );
    let probe_rc = RECT::new(pad + s(16), s(522), pad + s(228), s(556));
    let cpl_rc = RECT::new(pad + s(240), s(522), pad + s(440), s(556));
    let pr_hov = rect_hovered(hover, probe_rc);
    let cp_hov = rect_hovered(hover, cpl_rc);
    cv.round_rect(
        probe_rc,
        if pr_hov { P_INDIGO_HOV } else { P_INDIGO },
        if pr_hov { P_INDIGO_HOV } else { P_INDIGO },
        s(9) as f32,
    );
    draw_str(hdc, FONT_BOLD, T_WHITE, probe_rc, "Test Virtual Mic Loopback", DT_SINGLELINE | DT_CENTER | DT_VCENTER);
    cv.round_rect(
        cpl_rc,
        if cp_hov { P_SURFACE_HOV } else { P_SURFACE },
        if cp_hov { P_BORDER_HOV } else { P_BORDER },
        s(9) as f32,
    );
    draw_str(hdc, FONT_SUB, T_WHITE, cpl_rc, "Open Recording Devices", DT_SINGLELINE | DT_CENTER | DT_VCENTER);
    ui.hit_zones.push(HitZone {
        rect: probe_rc,
        action: HitAction::RunLoopbackProbe,
    });
    ui.hit_zones.push(HitZone {
        rect: cpl_rc,
        action: HitAction::OpenSoundCpl,
    });

    let pmsg = if ui.probe_status.is_empty() {
        "Plays a short internal test tone to verify your virtual cable routes audio to Windows Mic."
    } else {
        ui.probe_status.as_str()
    };
    draw_str(
        hdc,
        FONT_SUB,
        if ui.probe_status.starts_with("Verified") { T_MINT } else { T_MUTED },
        RECT::new(pad + s(16), s(564), w - pad - s(16), s(584)),
        pmsg,
        DT_SINGLELINE | DT_LEFT | DT_END_ELLIPSIS,
    );
}

unsafe fn render_settings_tab(hdc: HDC, cv: &mut DibCanvas<'_>, ui: &mut UiState, w: i32) {
    let dpi = ui.dpi;
    let hover = ui.hover_pt;
    let s = move |v: i32| scale_dpi(v, dpi);
    let pad = s(20);

    // Card 1: Personalization & Startup (including Launch on Windows Startup!)
    let c1 = RECT::new(pad, s(78), w - pad, s(308));
    cv.round_rect(c1, P_CARD, P_BORDER, s(14) as f32);
    draw_str(
        hdc,
        FONT_H2,
        T_WHITE,
        RECT::new(pad + s(16), s(90), s(360), s(114)),
        "General & Startup Preferences",
        DT_SINGLELINE | DT_LEFT,
    );

    let toggles = [
        (
            "Launch MicPhone on Windows Startup",
            "Automatically start when you sign in to Windows",
            ui.cfg.start_on_boot,
            HitAction::ToggleStartOnBoot,
        ),
        (
            "Start Minimized in System Tray",
            "Run quietly in background (0.00% GUI CPU while hidden)",
            ui.cfg.start_minimized,
            HitAction::ToggleStartMinimized,
        ),
        (
            "Minimize to System Tray on Close",
            "Clicking X hides MicPhone instead of exiting",
            ui.cfg.minimize_to_tray_on_close,
            HitAction::ToggleTrayOnClose,
        ),
        (
            "Auto-Reconnect Last Phone on Launch",
            "Automatically invite your last connected phone IP",
            ui.cfg.auto_reconnect,
            HitAction::ToggleAutoReconnect,
        ),
    ];

    for (idx, (title, sub, val, act)) in toggles.iter().enumerate() {
        let ry = s(122) + (idx as i32) * s(45);
        if idx > 0 {
            cv.divider(pad + s(16), w - pad - s(16), ry - s(4));
        }
        draw_str(
            hdc,
            FONT_BOLD,
            T_WHITE,
            RECT::new(pad + s(16), ry, w - pad - s(80), ry + s(20)),
            title,
            DT_SINGLELINE | DT_LEFT,
        );
        draw_str(
            hdc,
            FONT_SUB,
            T_MUTED,
            RECT::new(pad + s(16), ry + s(19), w - pad - s(80), ry + s(37)),
            sub,
            DT_SINGLELINE | DT_LEFT,
        );
        let sw = RECT::new(w - pad - s(64), ry + s(5), w - pad - s(16), ry + s(31));
        cv.toggle_switch(sw, *val);
        ui.hit_zones.push(HitZone {
            rect: RECT::new(pad + s(16), ry, w - pad - s(16), ry + s(40)),
            action: *act,
        });
    }

    // Card 2: Network Port, PIN & All Local Network Adapters
    let c2 = RECT::new(pad, s(322), w - pad, s(592));
    cv.round_rect(c2, P_CARD, P_BORDER, s(14) as f32);
    draw_str(
        hdc,
        FONT_H2,
        T_WHITE,
        RECT::new(pad + s(16), s(334), s(360), s(358)),
        "Network & Security",
        DT_SINGLELINE | DT_LEFT,
    );

    let quit_rc = RECT::new(w - pad - s(94), s(332), w - pad - s(16), s(360));
    cv.round_rect(quit_rc, P_CORAL_DIM, P_CORAL, s(8) as f32);
    draw_str(hdc, FONT_BOLD, T_WHITE, quit_rc, "Quit App", DT_SINGLELINE | DT_CENTER | DT_VCENTER);
    ui.hit_zones.push(HitZone {
        rect: quit_rc,
        action: HitAction::QuitApp,
    });

    // Editable Port & PIN fields + explicit Apply button
    let port_f = ui.focus == TextField::UdpPort;
    let pin_f = ui.focus == TextField::SecurityPin;
    draw_str(hdc, FONT_SUB, T_MUTED, RECT::new(pad + s(16), s(368), pad + s(160), s(386)), "UDP Listening Port", DT_SINGLELINE | DT_LEFT);
    draw_str(hdc, FONT_SUB, T_MUTED, RECT::new(pad + s(188), s(368), pad + s(360), s(386)), "Security PIN (0 = Off)", DT_SINGLELINE | DT_LEFT);

    let port_rc = RECT::new(pad + s(16), s(388), pad + s(172), s(420));
    let pin_rc = RECT::new(pad + s(188), s(388), w - pad - s(106), s(420));
    let apply_rc = RECT::new(w - pad - s(96), s(388), w - pad - s(16), s(420));
    let ap_hov = rect_hovered(hover, apply_rc);
    cv.round_rect(port_rc, P_NAV, if port_f { P_INDIGO } else { P_BORDER }, s(8) as f32);
    cv.round_rect(pin_rc, P_NAV, if pin_f { P_INDIGO } else { P_BORDER }, s(8) as f32);
    cv.round_rect(
        apply_rc,
        if ap_hov { P_SURFACE_HOV } else { P_SURFACE },
        if ap_hov { P_INDIGO } else { P_BORDER },
        s(8) as f32,
    );
    draw_str(hdc, FONT_BOLD, T_WHITE, apply_rc, "Apply", DT_SINGLELINE | DT_CENTER | DT_VCENTER);

    let p_disp = if port_f { format!("{}|", ui.port_input) } else { ui.port_input.clone() };
    let pin_disp = if pin_f {
        format!("{}|", ui.pin_input)
    } else if ui.pin_input.is_empty() || ui.pin_input == "0" {
        String::from("Disabled")
    } else {
        ui.pin_input.clone()
    };
    draw_str(hdc, FONT_BODY, T_WHITE, RECT::new(port_rc.left + s(10), port_rc.top, port_rc.right - s(8), port_rc.bottom), &p_disp, DT_SINGLELINE | DT_VCENTER);
    draw_str(
        hdc,
        FONT_BODY,
        if pin_disp == "Disabled" { T_MUTED } else { T_WHITE },
        RECT::new(pin_rc.left + s(10), pin_rc.top, pin_rc.right - s(8), pin_rc.bottom),
        &pin_disp,
        DT_SINGLELINE | DT_VCENTER,
    );
    ui.hit_zones.push(HitZone {
        rect: port_rc,
        action: HitAction::FocusField(TextField::UdpPort),
    });
    ui.hit_zones.push(HitZone {
        rect: pin_rc,
        action: HitAction::FocusField(TextField::SecurityPin),
    });
    ui.hit_zones.push(HitZone {
        rect: apply_rc,
        action: HitAction::ApplyNetworkSettings,
    });

    // Local IP Adapters list (up to 3 adapters with tinted network kind badge + 1-click Copy)
    draw_str(
        hdc,
        FONT_SUB,
        T_MUTED,
        RECT::new(pad + s(16), s(430), w - pad - s(16), s(448)),
        "This PC's IP Addresses (enter any on your phone):",
        DT_SINGLELINE | DT_LEFT,
    );
    let ifaces = ui.net_info.interfaces.clone();
    let port_cur = STATE.port.load(Ordering::Relaxed);
    for (idx, iface) in ifaces.iter().take(3).enumerate() {
        let iy = s(452) + (idx as i32) * s(42);
        let row = RECT::new(pad + s(16), iy, w - pad - s(16), iy + s(36));
        cv.round_rect(row, P_NAV, P_BORDER, s(8) as f32);

        let kind_rc = RECT::new(row.left + s(8), row.top + s(7), row.left + s(54), row.bottom - s(7));
        let (k_bg, k_bd, k_fg) = match iface.kind {
            "VPN" => (P_INDIGO_DIM, P_INDIGO, T_INDIGO),
            "USB" => (P_AMBER_DIM, P_AMBER, T_AMBER),
            _ => (P_MINT_DIM, P_MINT, T_MINT),
        };
        cv.round_rect(kind_rc, k_bg, k_bd, s(5) as f32);
        draw_str(hdc, FONT_SUB, k_fg, kind_rc, iface.kind, DT_SINGLELINE | DT_CENTER | DT_VCENTER);

        draw_str(
            hdc,
            FONT_BOLD,
            T_WHITE,
            RECT::new(row.left + s(64), row.top, row.left + s(248), row.bottom),
            &format!("{}:{}", iface.ip, port_cur),
            DT_SINGLELINE | DT_VCENTER,
        );
        draw_str(
            hdc,
            FONT_SUB,
            T_MUTED,
            RECT::new(row.left + s(254), row.top, row.right - s(78), row.bottom),
            &iface.adapter_name,
            DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
        );
        let cp_rc = RECT::new(row.right - s(68), row.top + s(5), row.right - s(8), row.bottom - s(5));
        let cp_hov = rect_hovered(hover, cp_rc);
        cv.round_rect(
            cp_rc,
            if cp_hov { P_SURFACE_HOV } else { P_SURFACE },
            if cp_hov { P_BORDER_HOV } else { P_BORDER },
            s(6) as f32,
        );
        draw_str(hdc, FONT_SUB, T_WHITE, cp_rc, "Copy", DT_SINGLELINE | DT_CENTER | DT_VCENTER);
        ui.hit_zones.push(HitZone {
            rect: cp_rc,
            action: HitAction::CopyAdapterIp(iface.ip),
        });
    }
}

fn apply_slider_drag(ui: &mut UiState, which: DragSlider, x: i32) {
    match which {
        DragSlider::Volume => {
            let span = (ui.vol_rect.right - ui.vol_rect.left).max(1);
            let rel = (x - ui.vol_rect.left).clamp(0, span);
            let pct = (((rel as u32) * 300) / (span as u32)).clamp(10, 300);
            STATE.gain_pct.store(pct, Ordering::Relaxed);
            ui.cfg.gain_pct = pct;
        }
        DragSlider::BufferMs => {
            let span = (ui.buf_rect.right - ui.buf_rect.left).max(1);
            let rel = (x - ui.buf_rect.left).clamp(0, span);
            let ms = 10 + (((rel as u32) * 140) / (span as u32));
            let snapped = ((ms + 2) / 5) * 5;
            set_target_buffer_ms(snapped);
            ui.cfg.target_buffer_ms = snapped;
        }
        DragSlider::NoiseGate => {
            let span = (ui.gate_rect.right - ui.gate_rect.left).max(1);
            let rel = (x - ui.gate_rect.left).clamp(0, span);
            let pm = ((rel as u32) * 150) / (span as u32);
            STATE.noise_gate_permille.store(pm, Ordering::Relaxed);
            ui.cfg.noise_gate_permille = pm;
        }
        DragSlider::None => {}
    }
}

fn commit_text_field(ui: &mut UiState) {
    match ui.focus {
        TextField::UdpPort => {
            if let Ok(p) = ui.port_input.trim().parse::<u16>() {
                if p > 0 {
                    ui.cfg.port = p;
                    ui.cfg.save();
                    ui.show_toast(format!("Saved UDP port {p} (takes effect on next restart)"));
                }
            }
        }
        TextField::SecurityPin => {
            let pin_val = ui.pin_input.trim().parse::<u32>().unwrap_or(0);
            ui.cfg.pin = pin_val;
            STATE.pin.store(pin_val, Ordering::Relaxed);
            ui.cfg.save();
            ui.show_toast(if pin_val > 0 {
                format!("Security PIN set to {pin_val}")
            } else {
                String::from("Security PIN disabled")
            });
        }
        _ => {}
    }
}

unsafe fn handle_click(hwnd: HWND, x: i32, y: i32) {
    let action_opt = {
        let g = UI.get().unwrap().lock().unwrap_or_else(|e| e.into_inner());
        g.hit_zones.iter().find(|z| z.rect.contains(x, y)).map(|z| z.action)
    };

    let mut ui = UI.get().unwrap().lock().unwrap_or_else(|e| e.into_inner());
    let prev_focus = ui.focus;
    ui.focus = TextField::None;

    let Some(action) = action_opt else {
        if prev_focus != TextField::None {
            ui.focus = prev_focus;
            commit_text_field(&mut ui);
            ui.focus = TextField::None;
        }
        drop(ui);
        InvalidateRect(hwnd, null(), 0);
        return;
    };

    if prev_focus != TextField::None && !matches!(action, HitAction::FocusField(f) if f == prev_focus) {
        ui.focus = prev_focus;
        commit_text_field(&mut ui);
        ui.focus = TextField::None;
    }

    match action {
        HitAction::SwitchTab(t) => ui.tab = t,
        HitAction::SelectVirtualMicMode => {
            if let Some((idx, id)) = ui
                .devices
                .iter()
                .enumerate()
                .find(|(_, d)| d.is_virtual)
                .map(|(i, d)| (i, d.id.clone()))
            {
                STATE.selected_device_idx.store(idx, Ordering::Relaxed);
                STATE.device_switch_seq.fetch_add(1, Ordering::Release);
                ui.cfg.preferred_device_id = id;
                ui.cfg.save();
                ui.show_toast("Switched output to Virtual Microphone");
            } else {
                ui.show_toast("No virtual audio cable found (install VB-Audio Virtual Cable)");
            }
        }
        HitAction::SelectSpeakerMode => {
            if let Some((idx, id, name)) = ui
                .devices
                .iter()
                .enumerate()
                .find(|(_, d)| !d.is_virtual)
                .map(|(i, d)| (i, d.id.clone(), d.name.clone()))
            {
                STATE.selected_device_idx.store(idx, Ordering::Relaxed);
                STATE.device_switch_seq.fetch_add(1, Ordering::Release);
                ui.cfg.preferred_device_id = id;
                ui.cfg.save();
                ui.show_toast(format!("Listening on {name}"));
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
            JITTER_RING.set_muted(!JITTER_RING.is_muted());
        }
        HitAction::DisconnectClient => {
            disconnect_active_client();
            ui.show_toast("Disconnected phone stream");
        }
        HitAction::Drag(which) => {
            ui.dragging = which;
            apply_slider_drag(&mut ui, which, x);
        }
        HitAction::FocusField(f) => {
            ui.focus = f;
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
                ui.show_toast(format!("Invited {ip} to start streaming..."));
            } else {
                ui.show_toast("Enter a valid IPv4 address (e.g. 192.168.0.47 or 100.x.y.z)");
            }
        }
        HitAction::ConnectPeer(ip) => {
            let host = ui.net_info.hostname.clone();
            ui.ip_input = ip.to_string();
            ui.cfg.remember_peer_ip(&ip.to_string());
            send_connect_invite(ip, &host);
            ui.show_toast(format!("Invited {ip} to start streaming..."));
        }
        HitAction::RefreshDevices => {
            let fresh = query_local_network();
            set_interface_broadcasts(&fresh.interfaces);
            ui.net_info = fresh;
            ui.phones_cache = list_discovered_phones();
            ui.show_toast("Refreshed network adapters & discovered phones");
        }
        HitAction::SetBufferPreset(ms) => {
            set_target_buffer_ms(ms);
            ui.cfg.target_buffer_ms = ms;
            ui.cfg.save();
        }
        HitAction::ToggleSoftLimiter => {
            ui.cfg.soft_limiter = !ui.cfg.soft_limiter;
            STATE.soft_limiter.store(ui.cfg.soft_limiter, Ordering::Relaxed);
            ui.cfg.save();
        }
        HitAction::ToggleIAudioClient3 => {
            ui.cfg.use_iaudioclient3 = !ui.cfg.use_iaudioclient3;
            STATE.use_iaudioclient3.store(ui.cfg.use_iaudioclient3, Ordering::Relaxed);
            STATE.device_switch_seq.fetch_add(1, Ordering::Release);
            ui.cfg.save();
        }
        HitAction::RunLoopbackProbe => {
            let idx = STATE
                .selected_device_idx
                .load(Ordering::Relaxed)
                .min(ui.devices.len().saturating_sub(1));
            if let Some(dev) = ui.devices.get(idx).cloned() {
                if let (Some(mid), Some(mname)) = (dev.paired_mic_id, dev.paired_mic_name) {
                    drop(ui);
                    let msg = match probe_virtual_loopback(&dev.id, &mid) {
                        Ok(p) if p > 0.01 => format!("Verified OK (peak {p:.2}) -> {mname}"),
                        Ok(p) => format!("No signal detected on {mname} (peak {p:.4})"),
                        Err(e) => format!("Loopback error: {e}"),
                    };
                    if let Ok(mut g2) = UI.get().unwrap().lock() {
                        g2.probe_status = msg;
                    }
                    InvalidateRect(hwnd, null(), 0);
                    return;
                } else {
                    ui.probe_status = String::from("Select a Virtual Mic output first to run loopback probe.");
                }
            }
        }
        HitAction::ToggleStartOnBoot => {
            let next = !ui.cfg.start_on_boot;
            match set_windows_startup(next, ui.cfg.start_minimized) {
                Ok(()) => {
                    ui.cfg.start_on_boot = next;
                    ui.cfg.save();
                    ui.show_toast(if next {
                        "Enabled automatic launch on Windows startup"
                    } else {
                        "Disabled automatic launch on Windows startup"
                    });
                }
                Err(e) => ui.show_toast(format!("Startup registry error: {e}")),
            }
        }
        HitAction::ToggleStartMinimized => {
            ui.cfg.start_minimized = !ui.cfg.start_minimized;
            if ui.cfg.start_on_boot {
                let _ = set_windows_startup(true, ui.cfg.start_minimized);
            }
            ui.cfg.save();
        }
        HitAction::ToggleTrayOnClose => {
            ui.cfg.minimize_to_tray_on_close = !ui.cfg.minimize_to_tray_on_close;
            ui.cfg.save();
        }
        HitAction::ToggleAutoReconnect => {
            ui.cfg.auto_reconnect = !ui.cfg.auto_reconnect;
            ui.cfg.save();
        }
        HitAction::ApplyNetworkSettings => {
            let mut msg = String::from("Saved network settings");
            if let Ok(p) = ui.port_input.trim().parse::<u16>() {
                if p > 0 {
                    ui.cfg.port = p;
                    if p != STATE.port.load(Ordering::Relaxed) {
                        msg = format!("Saved port {p} (restart to apply) & PIN");
                    }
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
            ui.show_toast(format!("Copied {txt} to clipboard"));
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
    }

    drop(ui);
    InvalidateRect(hwnd, null(), 0);
}

unsafe fn add_tray_icon(hwnd: HWND) {
    let hinst = GetModuleHandleW(null());
    let mut nid: NOTIFYICONDATAW = core::mem::zeroed();
    nid.cbSize = core::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = 1;
    nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    nid.uCallbackMessage = WM_TRAYICON;
    nid.hIcon = load_app_icon(hinst, 16);
    let tip = wide("MicPhone — Wireless IP Microphone");
    let n = tip.len().min(nid.szTip.len());
    nid.szTip[..n].copy_from_slice(&tip[..n]);
    Shell_NotifyIconW(NIM_ADD, &nid);
}

unsafe fn remove_tray_icon(hwnd: HWND) {
    let mut nid: NOTIFYICONDATAW = core::mem::zeroed();
    nid.cbSize = core::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = 1;
    Shell_NotifyIconW(NIM_DELETE, &nid);
}

unsafe fn show_from_tray(hwnd: HWND) {
    ShowWindow(hwnd, SW_SHOW);
    ShowWindow(hwnd, SW_RESTORE);
    SetForegroundWindow(hwnd);
    SetTimer(hwnd, TIMER_UI_REFRESH, 70, null());
    InvalidateRect(hwnd, null(), 0);
}

unsafe fn hide_to_tray(hwnd: HWND) {
    KillTimer(hwnd, TIMER_UI_REFRESH);
    ShowWindow(hwnd, SW_HIDE);
}

unsafe fn destroy_dpi_fonts() {
    for f in [FONT_TITLE, FONT_H2, FONT_BOLD, FONT_BODY, FONT_SUB] {
        if !f.is_null() {
            DeleteObject(f as HGDIOBJ);
        }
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
    FONT_TITLE = CreateFontW(sc(20), 0, 0, 0, 700, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr());
    FONT_H2 = CreateFontW(sc(15), 0, 0, 0, 600, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr());
    FONT_BOLD = CreateFontW(sc(14), 0, 0, 0, 600, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr());
    FONT_BODY = CreateFontW(sc(14), 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr());
    FONT_SUB = CreateFontW(sc(12), 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr());
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_CREATE => {
            let dpi = query_window_dpi(hwnd);
            if let Ok(mut g) = UI.get().unwrap().lock() {
                g.dpi = dpi;
            }
            let hinst = GetModuleHandleW(null());
            let ico_big = load_app_icon(hinst, 32);
            let ico_small = load_app_icon(hinst, 16);
            SendMessageW(hwnd, WM_SETICON, ICON_BIG, ico_big as LPARAM);
            SendMessageW(hwnd, WM_SETICON, ICON_SMALL, ico_small as LPARAM);
            create_dpi_fonts(dpi);
            resize_client_to_dpi(hwnd, dpi);
            add_tray_icon(hwnd);
            SetTimer(hwnd, TIMER_UI_REFRESH, 70, null());
            0
        }
        WM_DPICHANGED => {
            let new_dpi = (wparam & 0xFFFF) as i32;
            if (72..=384).contains(&new_dpi) {
                if let Ok(mut g) = UI.get().unwrap().lock() {
                    g.dpi = new_dpi;
                }
                create_dpi_fonts(new_dpi);
                resize_client_to_dpi(hwnd, new_dpi);
                InvalidateRect(hwnd, null(), 0);
            }
            0
        }
        WM_ERASEBKGND => 1,
        WM_TIMER => {
            if wparam == TIMER_UI_REFRESH {
                if let Ok(mut g) = UI.get().unwrap().lock() {
                    g.phones_cache = list_discovered_phones();
                    if g.toast_ticks > 0 {
                        g.toast_ticks -= 1;
                    }
                }
                InvalidateRect(hwnd, null(), 0);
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

            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: core::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: cw,
                    biHeight: -ch, // top-down DIB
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
            let mut bits_ptr: *mut c_void = null_mut();
            let dib = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits_ptr, null_mut(), 0);
            if !dib.is_null() && !bits_ptr.is_null() {
                let old = SelectObject(mem_dc, dib as HGDIOBJ);
                let slice = core::slice::from_raw_parts_mut(
                    bits_ptr as *mut u32,
                    (cw as usize) * (ch as usize),
                );
                let mut cv = DibCanvas {
                    px: slice,
                    w: cw,
                    h: ch,
                };
                render_frame(mem_dc, &mut cv);
                BitBlt(hdc, 0, 0, cw, ch, mem_dc, 0, 0, SRCCOPY);
                SelectObject(mem_dc, old);
                DeleteObject(dib as HGDIOBJ);
            }
            DeleteDC(mem_dc);
            EndPaint(hwnd, &ps);
            0
        }
        WM_LBUTTONDOWN => {
            let x = (lparam & 0xFFFF) as i16 as i32;
            let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            handle_click(hwnd, x, y);
            0
        }
        WM_MOUSEMOVE => {
            let x = (lparam & 0xFFFF) as i16 as i32;
            let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            let mut over_zone = false;
            let mut redrawn = false;
            let mut need_track = false;
            if let Ok(mut g) = UI.get().unwrap().lock() {
                let prev_zone = g.hover_pt.and_then(|(hx, hy)| g.hit_zones.iter().position(|z| z.rect.contains(hx, hy)));
                let next_zone = g.hit_zones.iter().position(|z| z.rect.contains(x, y));
                over_zone = next_zone.is_some();
                g.hover_pt = Some((x, y));
                if !g.tracking_leave {
                    g.tracking_leave = true;
                    need_track = true;
                }
                if prev_zone != next_zone {
                    redrawn = true;
                }
                if g.dragging != DragSlider::None && (wparam & 1) != 0 {
                    let which = g.dragging;
                    apply_slider_drag(&mut g, which, x);
                    redrawn = true;
                }
            }
            if need_track {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: core::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                TrackMouseEvent(&mut tme);
            }
            if redrawn {
                InvalidateRect(hwnd, null(), 0);
            }
            SetCursor(LoadCursorW(null_mut(), if over_zone { IDC_HAND } else { IDC_ARROW }));
            0
        }
        WM_MOUSELEAVE => {
            let mut redrawn = false;
            if let Ok(mut g) = UI.get().unwrap().lock() {
                g.tracking_leave = false;
                if g.hover_pt.take().is_some() {
                    redrawn = true;
                }
            }
            if redrawn {
                InvalidateRect(hwnd, null(), 0);
            }
            0
        }
        WM_LBUTTONUP => {
            if let Ok(mut g) = UI.get().unwrap().lock() {
                if g.dragging != DragSlider::None {
                    g.dragging = DragSlider::None;
                    g.cfg.save();
                }
            }
            0
        }
        WM_KEYDOWN => {
            // Ctrl+V paste into focused IP field
            if wparam == 0x56 && (GetKeyState(0x11) < 0) {
                if let Some(pasted) = paste_from_clipboard(hwnd) {
                    if let Ok(mut g) = UI.get().unwrap().lock() {
                        if g.focus == TextField::ConnectIp {
                            let clean: String = pasted
                                .chars()
                                .filter(|c| c.is_ascii_digit() || *c == '.' || *c == ':')
                                .take(21)
                                .collect();
                            g.ip_input = clean;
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
                    match ch_u32 {
                        8 => {
                            // Backspace
                            match g.focus {
                                TextField::ConnectIp => { g.ip_input.pop(); }
                                TextField::UdpPort => { g.port_input.pop(); }
                                TextField::SecurityPin => { g.pin_input.pop(); }
                                TextField::None => {}
                            }
                            dirty = true;
                        }
                        13 => {
                            // Enter
                            if g.focus == TextField::ConnectIp {
                                let raw = g.ip_input.trim().to_string();
                                let ip_part = raw.split(':').next().unwrap_or("").trim();
                                if let Ok(ip) = ip_part.parse::<Ipv4Addr>() {
                                    let host = g.net_info.hostname.clone();
                                    g.cfg.remember_peer_ip(&ip.to_string());
                                    seed_saved_peers(&g.cfg.saved_peers);
                                    send_connect_invite(ip, &host);
                                    g.show_toast(format!("Invited {ip} to start streaming..."));
                                }
                            } else {
                                commit_text_field(&mut g);
                            }
                            g.focus = TextField::None;
                            dirty = true;
                        }
                        27 => {
                            g.focus = TextField::None;
                            dirty = true;
                        }
                        _ => {
                            if let Some(c) = char::from_u32(ch_u32) {
                                match g.focus {
                                    TextField::ConnectIp if (c.is_ascii_digit() || c == '.' || c == ':') && g.ip_input.len() < 21 => {
                                        g.ip_input.push(c);
                                        dirty = true;
                                    }
                                    TextField::UdpPort if c.is_ascii_digit() && g.port_input.len() < 5 => {
                                        g.port_input.push(c);
                                        dirty = true;
                                    }
                                    TextField::SecurityPin if c.is_ascii_digit() && g.pin_input.len() < 8 => {
                                        g.pin_input.push(c);
                                        dirty = true;
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                }
            }
            if dirty {
                InvalidateRect(hwnd, null(), 0);
            }
            0
        }
        WM_TRAYICON => {
            let ev = (lparam as u32) & 0xFFFF;
            if ev == WM_LBUTTONUP {
                show_from_tray(hwnd);
            } else if ev == WM_RBUTTONUP {
                let mut pt = POINT { x: 0, y: 0 };
                GetCursorPos(&mut pt);
                let menu = CreatePopupMenu();
                AppendMenuW(menu, MF_STRING, ID_TRAY_SHOW, wide("Open MicPhone").as_ptr());
                let m_txt = if JITTER_RING.is_muted() { "Unmute" } else { "Mute" };
                AppendMenuW(menu, MF_STRING, ID_TRAY_MUTE, wide(m_txt).as_ptr());
                AppendMenuW(menu, MF_STRING, ID_TRAY_QUIT, wide("Quit").as_ptr());
                SetForegroundWindow(hwnd);
                let cmd = TrackPopupMenu(
                    menu,
                    TPM_BOTTOMALIGN | TPM_LEFTALIGN | TPM_RETURNCMD,
                    pt.x,
                    pt.y,
                    0,
                    hwnd,
                    null(),
                ) as usize;
                DestroyMenu(menu);
                match cmd {
                    ID_TRAY_SHOW => show_from_tray(hwnd),
                    ID_TRAY_MUTE => JITTER_RING.set_muted(!JITTER_RING.is_muted()),
                    ID_TRAY_QUIT => {
                        DestroyWindow(hwnd);
                    }
                    _ => {}
                }
            }
            0
        }
        WM_CLOSE => {
            let to_tray = UI
                .get()
                .and_then(|m| m.lock().ok())
                .map(|g| g.cfg.minimize_to_tray_on_close)
                .unwrap_or(true);
            if to_tray {
                hide_to_tray(hwnd);
            } else {
                DestroyWindow(hwnd);
            }
            0
        }
        WM_SHOW_EXISTING => {
            show_from_tray(hwnd);
            0
        }
        WM_DESTROY => {
            KillTimer(hwnd, TIMER_UI_REFRESH);
            remove_tray_icon(hwnd);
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

pub fn run_win32_gui(
    cfg: AppConfig,
    net_info: HostNetworkInfo,
    devices: Vec<WasapiEndpoint>,
    force_minimized: bool,
) {
    let start_min = force_minimized || cfg.start_minimized;
    let init_ip = cfg.last_phone_ip.clone();
    let init_port = cfg.port.to_string();
    let init_pin = if cfg.pin > 0 { cfg.pin.to_string() } else { String::new() };
    let initial_phones = list_discovered_phones();

    let _ = UI.set(Mutex::new(UiState {
        dpi: 96,
        tab: Tab::Player,
        focus: TextField::None,
        dragging: DragSlider::None,
        hover_pt: None,
        tracking_leave: false,
        cfg,
        net_info,
        devices,
        phones_cache: initial_phones,
        hit_zones: Vec::with_capacity(32),
        ip_input: init_ip,
        port_input: init_port,
        pin_input: init_pin,
        vol_rect: RECT::new(0, 0, 0, 0),
        buf_rect: RECT::new(0, 0, 0, 0),
        gate_rect: RECT::new(0, 0, 0, 0),
        toast_msg: String::new(),
        toast_ticks: 0,
        probe_status: String::new(),
        last_recorded_client: 0,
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
            wide("MicPhone — Wireless IP Microphone").as_ptr(),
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
        if hwnd.is_null() {
            return;
        }
        let actual_dpi = query_window_dpi(hwnd);
        if let Ok(mut g) = UI.get().unwrap().lock() {
            g.dpi = actual_dpi;
        }
        create_dpi_fonts(actual_dpi);
        resize_client_to_dpi(hwnd, actual_dpi);
        apply_win10_dark_frame_and_corners(hwnd);

        if start_min {
            hide_to_tray(hwnd);
        } else {
            ShowWindow(hwnd, SW_SHOW);
        }

        let mut msg: MSG = core::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
