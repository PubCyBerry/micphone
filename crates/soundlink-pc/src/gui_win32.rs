//! Soundlink Windows 10/11 native UI: light/dark modes, shared vector icons,
//! always-resident system tray (minimize and close to tray), and spring motion.
//!
//! - Persistent reusable DIB backbuffer + corner-only SDF rasterizer (<1.5 ms/frame)
//! - Adaptive 1 ms multimedia timer (`winmm.dll::timeBeginPeriod`) active ONLY during animation/streaming
//! - Always-resident tray icon with live tooltip updates, `TaskbarCreated` auto-restore, and minimize/close-to-tray
//! - Every tab is drawn by `Painter` on one logical grid: the card edge, content edge, icon column and
//!   control column are the same everywhere

#![allow(non_snake_case, non_camel_case_types)]

#[cfg(test)]
mod layout_test;
mod osd;
mod text_edit;

use core::ffi::c_void;
use core::ptr::{null, null_mut};
use std::net::Ipv4Addr;
use std::process::{Command, Stdio};
use std::sync::atomic::Ordering;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use soundlink_core::components::{self, Canvas, LinkState, Look, Rect, Tone, Topic};
use soundlink_core::design::{approach, icon_size, radius, space, Rgb, Spring, ThemeColors, ThemeMode};
use soundlink_core::icons::{
    brand_badge_sdf, brand_mark_sdf, icon_sdf, transport_icon, Icon, BRAND_BG, BRAND_BOX, BRAND_FG, BRAND_MUTED,
};
use soundlink_core::i18n::{strings, Lang, LangPref, Strings};
use soundlink_core::motion::{
    selection, swap, Exchange, LevelMeter, Levels, ListMotion, PageMotion, ThemeFade, ToastMotion, FADE_RATE, PULSE_RATE,
    TOAST_ACTION_HOLD,
};
use soundlink_core::protocol::{is_device_name_char, MAX_DEVICE_NAME_BYTES};
use soundlink_core::update::{Named, Status, Version, ISSUES_URL, NOTES_URL};

#[cfg(test)]
use soundlink_uicheck as seen;

use crate::config::{
    detect_windows_ui_lang, normalize_device_name, set_windows_startup, windows_prefers_dark, AppConfig, SavedPeer,
};
use crate::link::{links, Notice, Pairing};
use crate::net::{
    disconnect_all_sources, disconnect_source_by_ip, is_port_taken, list_connected_sources,
    list_discovered_phones, move_to_port, send_connect_invite, set_interface_broadcasts, set_pin, set_saved_peers,
    set_local_name, set_target_buffer_ms, toggle_source_mute, total_dropped_packets, ConnectedSourceInfo,
    DiscoveredPhone, STATE,
};
use crate::net_if::{query_local_network, HostNetworkInfo};
use crate::shortcut::{modifier_of, modifiers_label, Shortcut, VK_BACK, VK_DELETE, VK_ESCAPE};
use crate::update;
use crate::wasapi::{enumerate_output_devices, follow_outputs, play_on, probe_virtual_loopback, WasapiEndpoint};
use text_edit::{Cursor, Limits};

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
const SWP_NOSIZE: u32 = 0x0001;
const SWP_NOMOVE: u32 = 0x0002;
const SWP_NOACTIVATE: u32 = 0x0010;
const SWP_FRAMECHANGED: u32 = 0x0020;

const WM_CREATE: u32 = 0x0001;
const WM_DESTROY: u32 = 0x0002;
const WM_CLOSE: u32 = 0x0010;
const WM_PAINT: u32 = 0x000F;
const WM_ERASEBKGND: u32 = 0x0014;
const WM_NCCALCSIZE: u32 = 0x0083;
const WM_NCHITTEST: u32 = 0x0084;
const WM_NCACTIVATE: u32 = 0x0086;
const WM_NCLBUTTONDOWN: u32 = 0x00A1;
const WM_SYSCOMMAND: u32 = 0x0112;
const WM_TIMER: u32 = 0x0113;
const WM_CHAR: u32 = 0x0102;
const WM_KEYDOWN: u32 = 0x0100;
const WM_KEYUP: u32 = 0x0101;
const WM_SYSKEYDOWN: u32 = 0x0104;
const WM_SYSKEYUP: u32 = 0x0105;
const WM_SYSCHAR: u32 = 0x0106;
const WM_HOTKEY: u32 = 0x0312;
const VK_PROCESSKEY: usize = 0xE5;
const MAPVK_VSC_TO_VK: u32 = 1;
const MOD_NOREPEAT: u32 = 0x4000;
const HOTKEY_MUTE: i32 = 1;
const WM_SETTINGCHANGE: u32 = 0x001A;
const WM_SETFOCUS: u32 = 0x0007;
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
const WM_DEVICECHANGE: u32 = 0x0219;
const DBT_DEVNODES_CHANGED: usize = 0x0007;
const WM_EXITSIZEMOVE: u32 = 0x0232;
const WM_SETICON: u32 = 0x0080;
const WM_DPICHANGED: u32 = 0x02E0;
const WM_DISPLAYCHANGE: u32 = 0x007E;
const WM_APP: u32 = 0x8000;
const WM_TRAYICON: u32 = WM_APP + 1;
const WM_SHOW_EXISTING: u32 = WM_APP + 2;
const WM_FINISH_IME: u32 = WM_APP + 3;

const SC_MINIMIZE: usize = 0xF020;
const ASFW_ANY: u32 = u32::MAX;
const HTCLIENT: LRESULT = 1;
const HTCAPTION: LRESULT = 2;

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
const NIF_INFO: u32 = 0x0000_0010;
const NIIF_USER: u32 = 0x0000_0004;
const NIIF_NOSOUND: u32 = 0x0000_0010;
const NIIF_LARGE_ICON: u32 = 0x0000_0020;
const NIIF_RESPECT_QUIET_TIME: u32 = 0x0000_0080;
const NIN_BALLOONUSERCLICK: u32 = 0x0405;

const TPM_BOTTOMALIGN: u32 = 0x0020;
const TPM_LEFTALIGN: u32 = 0x0000;
const TPM_RETURNCMD: u32 = 0x0100;
const MF_STRING: u32 = 0x0000;
const MF_CHECKED: u32 = 0x0008;
const MF_SEPARATOR: u32 = 0x0800;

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
const IDC_IBEAM: *const u16 = 32513 as *const u16;
const CF_UNICODETEXT: u32 = 13;
const GMEM_MOVEABLE: u32 = 0x0002;

const ID_TRAY_SHOW: usize = 201;
const ID_TRAY_MUTE: usize = 202;
const ID_TRAY_QUIT: usize = 203;
const ID_TRAY_SETTINGS: usize = 204;
const ID_TRAY_DISCONNECT: usize = 205;
const TIMER_UI_REFRESH: usize = 1;
/// Runs once, a moment after Windows has reported the last of several changes.
const TIMER_OUTPUTS: usize = 2;
const OUTPUTS_SETTLE_MS: u32 = 400;
const MONITOR_DEFAULTTONEAREST: u32 = 2;
const TIMER_FAST_MS: u32 = 10;
const TIMER_IDLE_MS: u32 = 400;

const BASE_W: i32 = 620;
const BASE_H: i32 = 668;
const MIN_DPI: i32 = 72;

// Logical layout grid shared by every tab.
const CARD_L: i32 = 20;
const CARD_R: i32 = BASE_W - CARD_L;
const COL_L: i32 = CARD_L + space::CARD_PAD;
const COL_R: i32 = CARD_R - space::CARD_PAD;
/// Second column: everything that follows a 32 px leading control.
const COL_2: i32 = COL_L + 40;
const ROW_H: i32 = 40;
const SEG_W: i32 = 228;
/// Addresses of this computer that fit on their card.
const MAX_ADDRESSES: usize = 3;
/// Column of the descriptions that take the place of the controls.
const HELP_W: i32 = 336;
const HELP_LINE: i32 = 16;
const SLIDER_KNOB_R: i32 = 8;
const HEADER_H: i32 = 60;
/// Messages slide into the band below the cards.
const TOAST_Y: i32 = BASE_H - 34;
const TOAST_H: i32 = 30;
/// Rows of the device list. The first one takes an address, the others are devices.
const ENTRY_Y: i32 = 396;
const ENTRY_H: i32 = 48;
const ENTRY_PITCH: i32 = ENTRY_H + space::CONTROL_GAP;
const MAX_ENTRIES: usize = 3;
const BUFFER_PRESETS: [u32; 3] = [10, 25, 60];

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
}

#[repr(C)]
struct MONITORINFO {
    size: u32,
    monitor: RECT,
    work: RECT,
    flags: u32,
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
    dwState: u32,
    dwStateMask: u32,
    szInfo: [u16; 256],
    uVersion: u32,
    szInfoTitle: [u16; 64],
    dwInfoFlags: u32,
    guidItem: [u32; 4],
    hBalloonIcon: HICON,
}

#[repr(C)]
struct ICONINFO {
    fIcon: i32,
    xHotspot: u32,
    yHotspot: u32,
    hbmMask: HBITMAP,
    hbmColor: HBITMAP,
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
    fn ClientToScreen(hWnd: HWND, lpPoint: *mut POINT) -> i32;
    fn DestroyMenu(hMenu: HMENU) -> i32;
    fn SetMenuDefaultItem(hMenu: HMENU, uItem: u32, fByPos: u32) -> i32;
    fn GetCursorPos(lpPoint: *mut POINT) -> i32;
    fn OpenClipboard(hWndNewOwner: HWND) -> i32;
    fn EmptyClipboard() -> i32;
    fn SetClipboardData(uFormat: u32, hMem: *mut c_void) -> *mut c_void;
    fn GetClipboardData(uFormat: u32) -> *mut c_void;
    fn CloseClipboard() -> i32;
    fn GetKeyState(nVirtKey: i32) -> i16;
    fn MapVirtualKeyW(uCode: u32, uMapType: u32) -> u32;
    fn RegisterHotKey(hWnd: HWND, id: i32, fsModifiers: u32, vk: u32) -> i32;
    fn UnregisterHotKey(hWnd: HWND, id: i32) -> i32;
    fn GetForegroundWindow() -> HWND;
    fn CreateIconIndirect(piconinfo: *const ICONINFO) -> HICON;
    fn DestroyIcon(hIcon: HICON) -> i32;
    fn AllowSetForegroundWindow(dwProcessId: u32) -> i32;
    fn ScreenToClient(hWnd: HWND, lpPoint: *mut POINT) -> i32;
    fn GetWindowRect(hWnd: HWND, lpRect: *mut RECT) -> i32;
    fn MonitorFromWindow(hwnd: HWND, dwFlags: u32) -> *mut c_void;
    fn GetMonitorInfoW(hMonitor: *mut c_void, lpmi: *mut MONITORINFO) -> i32;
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
    fn GdiFlush() -> i32;
    fn DeleteObject(ho: HGDIOBJ) -> i32;
    fn BitBlt(hdc: HDC, x: i32, y: i32, cx: i32, cy: i32, hdcSrc: HDC, x1: i32, y1: i32, rop: u32) -> i32;
    fn SetBkMode(hdc: HDC, mode: i32) -> i32;
    fn IntersectClipRect(hdc: HDC, left: i32, top: i32, right: i32, bottom: i32) -> i32;
    fn SelectClipRgn(hdc: HDC, hrgn: *mut c_void) -> i32;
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
    fn ShellExecuteW(
        hwnd: HWND, lpOperation: *const u16, lpFile: *const u16, lpParameters: *const u16, lpDirectory: *const u16,
        nShowCmd: i32,
    ) -> isize;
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

static mut BACKBUF: BackBuffer = BackBuffer::EMPTY;

impl BackBuffer {
    const EMPTY: Self =
        Self { mem_dc: null_mut(), dib: null_mut(), old_obj: null_mut(), bits_ptr: null_mut(), w: 0, h: 0 };

    unsafe fn destroy(&mut self) {
        if !self.mem_dc.is_null() {
            if !self.old_obj.is_null() {
                SelectObject(self.mem_dc, self.old_obj);
            }
            if !self.dib.is_null() {
                DeleteObject(self.dib as HGDIOBJ);
            }
            DeleteDC(self.mem_dc);
        }
        *self = Self::EMPTY;
    }

    /// Makes the bitmap `w` x `h` pixels large. Its contents are undefined after a change.
    unsafe fn ensure(&mut self, hdc: HDC, w: i32, h: i32) -> bool {
        if !self.mem_dc.is_null() && !self.bits_ptr.is_null() && self.w == w && self.h == h {
            return true;
        }
        self.destroy();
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
        *self = Self { mem_dc, dib, old_obj, bits_ptr: bits_ptr as *mut u32, w, h };
        true
    }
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

    fn fill_rect_solid(&mut self, rc: Rect, color: Rgb) {
        let x0 = rc.x0.clamp(0, self.w);
        let x1 = rc.x1.clamp(0, self.w);
        let y0 = rc.y0.clamp(0, self.h);
        let y1 = rc.y1.clamp(0, self.h);
        let c = color.bgra();
        for y in y0..y1 {
            let off = (y * self.w) as usize;
            self.px[off + (x0 as usize)..off + (x1 as usize)].fill(c);
        }
    }

    fn round_rect_alpha(&mut self, rc: Rect, fill: Rgb, border: Rgb, rad: f32, opacity: f32) {
        if opacity <= 0.01 {
            return;
        }
        let x0 = rc.x0.clamp(0, self.w);
        let x1 = rc.x1.clamp(0, self.w);
        let y0 = rc.y0.clamp(0, self.h);
        let y1 = rc.y1.clamp(0, self.h);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let cx = (rc.x0 + rc.x1) as f32 * 0.5;
        let cy = (rc.y0 + rc.y1) as f32 * 0.5;
        let hx = ((rc.x1 - rc.x0) as f32 * 0.5).max(1.0);
        let hy = ((rc.y1 - rc.y0) as f32 * 0.5).max(1.0);
        let r = rad.min(hx).min(hy).max(1.0);
        let bx = hx - r;
        let by = hy - r;
        let has_border = border != fill;
        let fill_c = fill.bgra();
        let border_c = border.bgra();
        let op_u8 = (opacity.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;

        let cpad = (r.ceil() as i32) + 2;
        let mid_y0 = (rc.y0 + cpad).clamp(y0, y1);
        let mid_y1 = (rc.y1 - cpad).clamp(mid_y0, y1);
        let mid_x0 = (rc.x0 + cpad).clamp(x0, x1);
        let mid_x1 = (rc.x1 - cpad).clamp(mid_x0, x1);
        let edge_x0 = (rc.x0 + 2).clamp(x0, x1);
        let edge_x1 = (rc.x1 - 2).clamp(edge_x0, x1);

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
                    let top_or_bot = (y - rc.y0) < 2 || (rc.y1 - 1 - y) < 2;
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

    /// Icon whose `size` px box is centered on `(cx, cy)`, turned by `angle` radians.
    fn draw_icon(&mut self, cx: f32, cy: f32, size: f32, icon: Icon, color: Rgb, angle: f32) {
        let unit = 24.0 / size.max(1.0);
        let half = size * 0.5;
        let c = color.bgra();
        let (sin, cos) = angle.sin_cos();
        for y in ((cy - half).floor() as i32).max(0)..((cy + half).ceil() as i32).min(self.h) {
            let dy = (y as f32 + 0.5 - cy) * unit;
            let row = (y * self.w) as usize;
            for x in ((cx - half).floor() as i32).max(0)..((cx + half).ceil() as i32).min(self.w) {
                let dx = (x as f32 + 0.5 - cx) * unit;
                let d = icon_sdf(icon, 12.0 + dx * cos - dy * sin, 12.0 + dx * sin + dy * cos) / unit;
                if d < 0.5 {
                    let idx = row + (x as usize);
                    self.px[idx] = blend_bgra(self.px[idx], c, 0.5 - d);
                }
            }
        }
    }

    /// Brand badge: the same two colors and proportions as the tray, taskbar and launcher icons.
    fn draw_brand_badge(&mut self, rc: Rect) {
        let unit = BRAND_BOX / ((rc.x1 - rc.x0).max(1) as f32);
        for y in rc.y0.max(0)..rc.y1.min(self.h) {
            let uy = ((y - rc.y0) as f32 + 0.5) * unit;
            for x in rc.x0.max(0)..rc.x1.min(self.w) {
                let ux = ((x - rc.x0) as f32 + 0.5) * unit;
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

impl Canvas for DibCanvas<'_> {
    fn round_rect(&mut self, rc: Rect, fill: Rgb, border: Rgb, radius: f32, opacity: f32) {
        self.round_rect_alpha(rc, fill, border, radius, opacity);
    }

    fn circle(&mut self, cx: f32, cy: f32, r: f32, color: Rgb, opacity: f32) {
        self.circle_alpha(cx, cy, r, color, opacity);
    }
}

// ============================================================================
// UI State, Motion Engine, Theme Crossfader & Hit Actions
// ============================================================================

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Player,
    Audio,
    Network,
    Settings,
}

impl Tab {
    fn index(self) -> f32 {
        match self {
            Tab::Player => 0.0,
            Tab::Audio => 1.0,
            Tab::Network => 2.0,
            Tab::Settings => 3.0,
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
    /// Takes a key combination instead of text.
    Shortcut,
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
    ChooseDevice,
    OpenSoundCpl,
    ToggleMute,
    DisconnectAll,
    ToggleSourceMute(Ipv4Addr),
    DisconnectSource(Ipv4Addr),
    Drag(DragSlider),
    FocusField(TextField),
    ConnectManualIp,
    ConnectPeer(Ipv4Addr),
    ForgetPhone(Ipv4Addr),
    /// Shows other devices of a list that is longer than its card.
    TurnPage(i32),
    /// Takes back what the toast reports.
    Undo,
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
    /// Checks for a new version or installs the one that was found.
    Update,
    ToggleAutoUpdate,
    OpenPage(&'static str),
    ResetOptions,
    ToggleAutoReconnect,
    SetTheme(ThemeMode),
    SetLangPref(LangPref),
    CopyAdapterIp(Ipv4Addr),
    MinimizeWindow,
    CloseWindow,
    ToggleHelp(HelpCard),
    QuitApp,
}

/// Cards that explain their options.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum HelpCard {
    Output,
    Buffer,
    Processing,
    Test,
    General,
    Update,
    Network,
}

const HELP_CARDS: usize = 7;

/// What the button on the toast brings back.
enum Undo {
    Phone { at: usize, peer: SavedPeer, was_last: bool },
    Options(Box<AppConfig>),
}

/// What a card with a help button shows right now: its controls or their descriptions.
#[derive(Clone, Copy)]
struct Side {
    help: bool,
    opacity: f32,
}

struct HitZone {
    rect: Rect,
    action: HitAction,
}

struct MotionState {
    last_tick: Instant,
    theme: ThemeFade,
    page: PageMotion,
    /// Status dot, status text and stop button follow this one value.
    stage: Exchange<LinkState>,
    mute: Exchange<bool>,
    device: Exchange<usize>,
    entries: ListMotion<Ipv4Addr, MAX_ENTRIES>,
    muted_entries: ListMotion<Ipv4Addr, MAX_ENTRIES>,
    hover: Levels<HitAction, 8>,
    press: Levels<HitAction, 4>,
    grip: Levels<DragSlider, 3>,
    focus: Levels<TextField, 5>,
    copied: Levels<Ipv4Addr, 2>,
    toast: ToastMotion,
    meter: LevelMeter,
    tab_pill: Spring,
    mode_pill: Spring,
    lang_pill: Spring,
    denoise_pill: Spring,
    output_pill: Spring,
    preset_pill: Spring,
    preset_shown: f32,
    sw_kb_suppress: Spring,
    sw_limiter: Spring,
    sw_ac3: Spring,
    sw_boot: Spring,
    sw_min: Spring,
    sw_tray_close: Spring,
    sw_reconnect: Spring,
    sw_update: Spring,
    /// Everything on the update button follows this one value.
    update: Exchange<Status>,
    update_fill: Spring,
    help: [Spring; HELP_CARDS],
    vol_anim: Spring,
    buf_anim: Spring,
    gate_anim: Spring,
    refresh_spin: f32,
    copied_ip: Option<Ipv4Addr>,
    copied_hold_sec: f32,
    pulse_phase: f32,
    caret_phase: f32,
    fast_timer: bool,
    hidden_to_tray: bool,
    last_tray_sig: u32,
}

impl MotionState {
    fn new(cfg: &AppConfig, os_dark: bool) -> Self {
        let device = STATE.selected_device_idx.load(Ordering::Relaxed);
        let preset = BUFFER_PRESETS.iter().position(|&ms| ms == cfg.target_buffer_ms);
        let mut motion = Self {
            last_tick: Instant::now(),
            theme: ThemeFade::new(cfg.theme.colors(os_dark)),
            page: PageMotion::settled(),
            stage: Exchange::new(LinkState::Idle),
            mute: Exchange::new(false),
            device: Exchange::new(device),
            entries: ListMotion::new(),
            muted_entries: ListMotion::new(),
            hover: Levels::new(),
            press: Levels::new(),
            grip: Levels::new(),
            focus: Levels::new(),
            copied: Levels::new(),
            toast: ToastMotion::hidden(),
            meter: LevelMeter::default(),
            tab_pill: Spring::nav(0.0),
            mode_pill: Spring::control(0.0),
            lang_pill: Spring::control(0.0),
            denoise_pill: Spring::control(0.0),
            output_pill: Spring::control(0.0),
            preset_pill: Spring::control(preset.unwrap_or(1) as f32),
            preset_shown: preset.is_some() as u8 as f32,
            sw_kb_suppress: Spring::control(0.0),
            sw_limiter: Spring::control(0.0),
            sw_ac3: Spring::control(0.0),
            sw_boot: Spring::control(0.0),
            sw_min: Spring::control(0.0),
            sw_tray_close: Spring::control(0.0),
            sw_reconnect: Spring::control(0.0),
            sw_update: Spring::control(0.0),
            update: Exchange::new(Status::Unknown),
            update_fill: Spring::control(0.0),
            help: [Spring::control(0.0); HELP_CARDS],
            vol_anim: Spring::control(0.0),
            buf_anim: Spring::control(0.0),
            gate_anim: Spring::control(0.0),
            refresh_spin: 0.0,
            copied_ip: None,
            copied_hold_sec: 0.0,
            pulse_phase: 0.0,
            caret_phase: 0.0,
            fast_timer: false,
            hidden_to_tray: false,
            last_tray_sig: u32::MAX,
        };
        for (control, value) in motion.controls(cfg) {
            control.snap(value);
        }
        motion
    }

    /// Every control that shows an option, with its position.
    fn controls(&mut self, cfg: &AppConfig) -> [(&mut Spring, f32); 14] {
        let switch = |on: bool| on as u8 as f32;
        let lang = match cfg.lang {
            LangPref::Auto => 0.0,
            LangPref::Ko => 1.0,
            LangPref::En => 2.0,
        };
        [
            (&mut self.mode_pill, cfg.theme as u8 as f32),
            (&mut self.lang_pill, lang),
            (&mut self.denoise_pill, cfg.denoise_level.min(2) as f32),
            (&mut self.sw_kb_suppress, switch(cfg.keyboard_suppress)),
            (&mut self.sw_limiter, switch(cfg.soft_limiter)),
            (&mut self.sw_ac3, switch(cfg.use_iaudioclient3)),
            (&mut self.sw_boot, switch(cfg.start_on_boot)),
            (&mut self.sw_min, switch(cfg.start_minimized)),
            (&mut self.sw_tray_close, switch(cfg.minimize_to_tray_on_close)),
            (&mut self.sw_reconnect, switch(cfg.auto_reconnect)),
            (&mut self.sw_update, switch(cfg.auto_update)),
            (&mut self.vol_anim, cfg.gain_pct as f32 / 300.0),
            (&mut self.buf_anim, cfg.target_buffer_ms.saturating_sub(5) as f32 / 145.0),
            (&mut self.gate_anim, cfg.noise_gate_permille as f32 / 150.0),
        ]
    }
}

/// One line of the device list, connected or available.
struct DeviceEntry {
    ip: Ipv4Addr,
    name: String,
    transport: &'static str,
    status: String,
    connected: bool,
    muted: bool,
    ready: bool,
    /// Saved on this computer and not in use.
    removable: bool,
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
    /// Caret and selection of the focused field.
    cursor: Cursor,
    /// Where the mouse has been pressed on the focused field and where it has dragged to since. The next frame
    /// knows the text there.
    field_press: Option<i32>,
    field_drag: Option<i32>,
    selecting: bool,
    /// How far the text of the focused field has moved to the left.
    field_scroll: i32,
    /// Text the IME is still composing in the focused field.
    composition: String,
    /// Where the focused field draws its caret, for placing the IME candidate window.
    caret_pos: POINT,
    drop_ime_result: bool,
    high_surrogate: u16,
    /// Modifier keys held down while the shortcut field waits for a combination.
    held_mods: u32,
    /// Another program already has the shortcut.
    shortcut_taken: bool,
    port_taken: bool,
    /// First group of devices on the list that is shown.
    entry_page: usize,
    vol_rect: Rect,
    buf_rect: Rect,
    gate_rect: Rect,
    toast_msg: String,
    undo: Option<Undo>,
    update: Status,
    /// Invite that has not led to a connection yet.
    pairing: Option<(Ipv4Addr, Pairing)>,
    /// Latest description of the connected devices, kept while it fades out.
    link_line: String,
    probe_status: String,
    probe_ok: bool,
    last_recorded_clients: Vec<u32>,
    /// Id of the device that plays whenever it is there.
    chosen_output: String,
    anim: MotionState,
}

#[inline]
const fn scale_dpi(logical: i32, dpi: i32) -> i32 {
    (logical * dpi + 48) / 96
}

impl UiState {
    fn new(cfg: AppConfig, net_info: HostNetworkInfo, devices: Vec<WasapiEndpoint>, chosen_output: String) -> Self {
        let os_dark = windows_prefers_dark();
        Self {
            dpi: 96,
            os_lang: detect_windows_ui_lang(),
            os_dark,
            tab: Tab::Player,
            focus: TextField::None,
            dragging: DragSlider::None,
            hover_action: None,
            pressed_action: None,
            tracking_leave: false,
            net_info,
            devices,
            connected_cache: Vec::new(),
            phones_cache: list_discovered_phones(),
            hit_zones: Vec::with_capacity(48),
            ip_input: String::new(),
            port_input: cfg.port.to_string(),
            pin_input: if cfg.pin > 0 { cfg.pin.to_string() } else { String::new() },
            name_input: cfg.device_name.clone(),
            cursor: Cursor::default(),
            field_press: None,
            field_drag: None,
            selecting: false,
            field_scroll: 0,
            composition: String::new(),
            caret_pos: POINT { x: 0, y: 0 },
            drop_ime_result: false,
            high_surrogate: 0,
            held_mods: 0,
            shortcut_taken: false,
            port_taken: false,
            entry_page: 0,
            vol_rect: Rect::new(0, 0, 0, 0),
            buf_rect: Rect::new(0, 0, 0, 0),
            gate_rect: Rect::new(0, 0, 0, 0),
            toast_msg: String::new(),
            undo: None,
            update: Status::Unknown,
            pairing: None,
            link_line: String::new(),
            probe_status: String::new(),
            probe_ok: false,
            last_recorded_clients: Vec::new(),
            chosen_output,
            anim: MotionState::new(&cfg, os_dark),
            cfg,
        }
    }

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
        self.anim.theme.colors()
    }

    fn device_name(&self) -> &str {
        self.cfg.effective_name(&self.net_info.hostname)
    }

    /// Makes the fields show what is saved.
    fn reset_fields(&mut self) {
        self.port_input = self.cfg.port.to_string();
        self.pin_input = if self.cfg.pin > 0 { self.cfg.pin.to_string() } else { String::new() };
        self.name_input = self.cfg.device_name.clone();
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
        self.anim.theme.set(self.cfg.theme.colors(self.os_dark));
    }

    /// Saves the options and moves their controls along.
    fn save_options(&mut self) {
        for (control, value) in self.anim.controls(&self.cfg) {
            control.set_target(value);
        }
        self.cfg.save();
    }

    /// Text, caret and limits of the focused field.
    fn field(&mut self) -> Option<(&mut String, &mut Cursor, Limits)> {
        let digits = |max_bytes| Limits { allowed: |c| c.is_ascii_digit(), max_bytes };
        let (text, limits) = match self.focus {
            TextField::ConnectIp => {
                (&mut self.ip_input, Limits { allowed: |c| c.is_ascii_digit() || c == '.' || c == ':', max_bytes: 21 })
            }
            TextField::UdpPort => (&mut self.port_input, digits(5)),
            TextField::SecurityPin => (&mut self.pin_input, digits(8)),
            TextField::DeviceName => {
                (&mut self.name_input, Limits { allowed: is_device_name_char, max_bytes: MAX_DEVICE_NAME_BYTES })
            }
            TextField::Shortcut | TextField::None => return None,
        };
        Some((text, &mut self.cursor, limits))
    }

    fn focus_field(&mut self, field: TextField) {
        if self.focus != field {
            self.focus = field;
            self.field_scroll = 0;
            self.cursor = Cursor::default();
        }
        self.anim.caret_phase = 0.0;
    }

    fn choose_output(&mut self, index: usize) {
        let Some(device) = self.devices.get(index) else { return };
        STATE.selected_device_idx.store(index, Ordering::Relaxed);
        play_on(&device.id);
        self.chosen_output = device.id.clone();
        self.cfg.preferred_device_id = device.id.clone();
        self.cfg.save();
    }

    /// Takes the devices that Windows has now. Returns whether anything changed.
    fn take_outputs(&mut self, now: Vec<WasapiEndpoint>) -> bool {
        let playing = STATE.selected_device_idx.load(Ordering::Relaxed);
        let (devices, index) = follow_outputs(&self.devices, playing, now, &self.chosen_output);
        if devices == self.devices && index == playing {
            return false;
        }
        let usable = |d: &&WasapiEndpoint| d.connected;
        let before = self.devices.get(playing).filter(usable).map(|d| &d.id);
        if let Some(device) = devices.get(index).filter(usable).filter(|d| Some(&d.id) != before) {
            play_on(&device.id);
        }
        self.devices = devices;
        STATE.selected_device_idx.store(index, Ordering::Relaxed);
        true
    }

    /// Takes a saved phone off the list until the user undoes it.
    fn forget_phone(&mut self, ip: Ipv4Addr) {
        let Some(at) = self.cfg.saved_peers.iter().position(|p| p.ip == ip) else { return };
        let peer = self.cfg.saved_peers[at].clone();
        let was_last = self.cfg.last_phone_ip == ip.to_string();
        self.cfg.forget_peers(|saved| saved == ip);
        self.cfg.save();
        self.share_saved_phones();
        // It is saved again when it connects.
        self.last_recorded_clients.retain(|known| *known != u32::from(ip));
        self.show_undo(self.tr().toast_forgot_phone, Undo::Phone { at, peer, was_last });
    }

    fn remember_phone(&mut self, at: usize, peer: SavedPeer, was_last: bool) {
        if was_last {
            self.cfg.last_phone_ip = peer.ip.to_string();
        }
        if !self.cfg.saved_peers.iter().any(|p| p.ip == peer.ip) {
            self.cfg.saved_peers.insert(at.min(self.cfg.saved_peers.len()), peer);
        }
        self.cfg.save();
        self.share_saved_phones();
    }

    fn share_saved_phones(&mut self) {
        set_saved_peers(&self.cfg.saved_peers);
        self.phones_cache = list_discovered_phones();
    }

    /// The part of the device list that fits on its card, the number of this part and of all parts.
    fn shown_entries(&self) -> (Vec<DeviceEntry>, usize, usize) {
        let entries = self.device_entries();
        let pages = entries.len().div_ceil(MAX_ENTRIES).max(1);
        let page = self.entry_page.min(pages - 1);
        (entries.into_iter().skip(page * MAX_ENTRIES).take(MAX_ENTRIES).collect(), page, pages)
    }

    /// Connected devices first, then the ones that can be connected, the last used one at the top.
    fn device_entries(&self) -> Vec<DeviceEntry> {
        let tr = self.tr();
        let connected = self.connected_cache.iter().map(|c| DeviceEntry {
            ip: c.ip,
            name: c.name.clone(),
            transport: c.transport,
            status: link_stats(tr, c),
            connected: true,
            muted: c.muted,
            ready: true,
            removable: false,
        });
        let available = self.phones_cache.iter().filter(|p| !self.connected_cache.iter().any(|c| c.ip == p.ip));
        let mut available: Vec<_> = available.collect();
        let rank = |ip| self.cfg.saved_peers.iter().position(|p| p.ip == ip).unwrap_or(usize::MAX);
        available.sort_by_key(|p| (!p.app_ready, rank(p.ip)));
        let available = available.into_iter().map(|p| DeviceEntry {
            ip: p.ip,
            name: p.name.clone(),
            transport: p.transport,
            status: match self.pairing {
                Some((ip, Pairing::Waiting(code))) if ip == p.ip => format!("{} {}", tr.pair_code, code_text(code)),
                _ if p.outdated => tr.pc_badge_outdated.into(),
                _ if p.app_ready && !p.saved => tr.pc_badge_new.into(),
                _ if p.app_ready => tr.pc_badge_ready.into(),
                _ if p.saved => tr.pc_badge_saved.into(),
                _ => tr.pc_badge_recent.into(),
            },
            connected: false,
            muted: false,
            ready: p.app_ready,
            removable: p.saved && self.pairing.is_none_or(|(ip, _)| ip != p.ip),
        });
        connected.chain(available).collect()
    }

    fn update_link_line(&mut self) {
        self.link_line = match self.connected_cache.as_slice() {
            [] => return,
            [c] => format!("{} | {}", peer_title(&c.name, c.ip), link_stats(self.tr(), c)),
            many => {
                let names: Vec<String> =
                    many.iter().map(|c| if c.name.is_empty() { c.ip.to_string() } else { c.name.clone() }).collect();
                format!("{} ({}) | {}", self.tr().pc_connected_count, many.len(), names.join(" + "))
            }
        };
    }

    fn show_toast(&mut self, msg: impl Into<String>) {
        self.toast_msg = msg.into();
        self.undo = None;
        self.anim.toast.show();
    }

    /// Reports a change that the button on the toast takes back.
    fn show_undo(&mut self, msg: &str, undo: Undo) {
        self.toast_msg = msg.into();
        self.undo = Some(undo);
        self.anim.toast.show_for(TOAST_ACTION_HOLD);
    }

    /// Shows the progress of an invite. The code stays on the window, or on the screen while the window is
    /// hidden, until the user has compared it. Returns whether anything changed.
    unsafe fn follow_pairing(&mut self, pairing: Option<(Ipv4Addr, Pairing)>, notice: Option<Notice>) -> bool {
        let tr = self.tr();
        let before = core::mem::replace(&mut self.pairing, pairing);
        match (pairing, before) {
            (Some((_, Pairing::Waiting(code))), _) if self.anim.hidden_to_tray => osd::show(self, osd::Message::Code(code)),
            (Some((_, Pairing::Waiting(code))), _) => {
                self.show_toast(format!("{} {} | {}", tr.pair_code, code_text(code), tr.toast_pair_wait));
            }
            (None, Some((_, Pairing::Waiting(_)))) => self.anim.toast.hide(),
            _ => {}
        }
        match notice {
            Some(Notice::Denied) => self.show_toast(tr.toast_pair_denied),
            Some(Notice::NoAnswer) => self.show_toast(tr.toast_no_answer),
            Some(Notice::PinDiffers) => self.show_toast(tr.toast_pin_differs),
            None => {}
        }
        before != pairing || notice.is_some()
    }

    /// Shows where the search for a new version is, and tells once about each version. An automatic update
    /// behind a closed window tells when it is done. Returns whether anything changed.
    unsafe fn follow_update(&mut self, hwnd: HWND, status: Status) -> bool {
        let tr = self.tr();
        let changed = core::mem::replace(&mut self.update, status) != status;
        let hidden = self.anim.hidden_to_tray;
        let Status::Available(release) = status else { return changed };
        let version = release.version.to_string();
        if self.cfg.told_version != version && !(self.cfg.auto_update && hidden) {
            self.cfg.told_version = version;
            self.cfg.save();
            let found = Named(tr.update_found, release.version).to_string();
            if hidden { show_balloon(hwnd, &found, tr.update_where) } else { self.show_toast(found) }
        }
        changed
    }

    fn step_animations(&mut self) -> bool {
        let now = Instant::now();
        let dt = now.duration_since(self.anim.last_tick).as_secs_f32().clamp(0.001, 0.035);
        self.anim.last_tick = now;

        let muted = STATE.master_muted.load(Ordering::Relaxed);
        let state = match (self.connected_cache.is_empty(), muted) {
            (true, _) => LinkState::Idle,
            (_, true) => LinkState::Muted,
            _ => LinkState::Live,
        };
        let device = STATE.selected_device_idx.load(Ordering::Relaxed).min(self.devices.len().saturating_sub(1));
        let is_virtual = self.devices.get(device).is_some_and(|d| d.is_virtual);
        let target_ms = STATE.target_buffer_ms.load(Ordering::Relaxed);
        let preset = BUFFER_PRESETS.iter().position(|&ms| ms == target_ms);
        let (entries, ..) = self.shown_entries();
        let dragging = (self.dragging != DragSlider::None).then_some(self.dragging);
        let focus = (self.focus != TextField::None).then_some(self.focus);

        let a = &mut self.anim;
        a.output_pill.set_target(!is_virtual as u8 as f32);
        if let Some(index) = preset {
            a.preset_pill.set_target(index as f32);
        }
        a.copied_hold_sec = (a.copied_hold_sec - dt).max(0.0);
        if a.copied_hold_sec == 0.0 {
            a.copied_ip = None;
        }
        let mut active = a.theme.step(dt);
        active |= a.page.step(dt);
        active |= a.stage.step(state, dt);
        active |= a.mute.step(muted, dt);
        active |= a.device.step(device, dt);
        active |= a.entries.step(entries.iter().map(|e| (e.ip, e.connected)), dt);
        active |= a.muted_entries.step(entries.iter().map(|e| (e.ip, e.muted)), dt);
        active |= a.hover.step(self.hover_action, dt);
        active |= a.press.step(self.pressed_action, dt);
        active |= a.grip.step(dragging, dt);
        active |= a.focus.step(focus, dt);
        active |= a.copied.step(a.copied_ip, dt) | a.copied_ip.is_some();
        active |= a.toast.step(dt);
        if a.toast.position() == 0.0 {
            self.undo = None;
        }
        let (shown, moving) = approach(a.preset_shown, preset.is_some() as u8 as f32, FADE_RATE, dt);
        a.preset_shown = shown;
        active |= moving;
        for help in &mut a.help {
            active |= help.step(dt);
        }
        active |= a.update.step(self.update.phase(), dt) | self.update.is_busy();
        if self.update.is_filling() {
            a.update_fill.set_target(self.update.progress());
        } else if a.update.amount(Status::is_filling) == 0.0 {
            a.update_fill.snap(0.0);
        }
        for spring in [
            &mut a.tab_pill,
            &mut a.mode_pill,
            &mut a.lang_pill,
            &mut a.denoise_pill,
            &mut a.output_pill,
            &mut a.preset_pill,
            &mut a.sw_kb_suppress,
            &mut a.sw_limiter,
            &mut a.sw_ac3,
            &mut a.sw_boot,
            &mut a.sw_min,
            &mut a.sw_tray_close,
            &mut a.sw_reconnect,
            &mut a.sw_update,
            &mut a.update_fill,
            &mut a.vol_anim,
            &mut a.buf_anim,
            &mut a.gate_anim,
        ] {
            active |= spring.step(dt);
        }
        if a.refresh_spin > 0.01 {
            a.refresh_spin = (a.refresh_spin - dt * 11.0).max(0.0);
            active = true;
        }

        let peak = STATE.last_peak_permille.load(Ordering::Relaxed).min(1000) as f32 / 1000.0;
        active |= a.meter.step(if state == LinkState::Live { peak.powf(0.68) } else { 0.0 }, dt);
        if state != LinkState::Idle {
            a.pulse_phase = (a.pulse_phase + dt * PULSE_RATE) % core::f32::consts::TAU;
            active = true;
        }
        if focus.is_some() {
            a.caret_phase = (a.caret_phase + dt) % 1.0;
            active = true;
        }
        active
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
    SubBold,
}

impl Font {
    const ALL: [Self; 6] = [Self::Title, Self::H2, Self::Bold, Self::Body, Self::Sub, Self::SubBold];

    const fn px(self) -> i32 {
        match self {
            Self::Title => 20,
            Self::H2 => 15,
            Self::Bold | Self::Body => 13,
            Self::Sub | Self::SubBold => 12,
        }
    }

    const fn weight(self) -> i32 {
        match self {
            Self::Title | Self::H2 | Self::Bold | Self::SubBold => 600,
            Self::Body | Self::Sub => 400,
        }
    }
}

/// Fonts of a small segmented control: an idle entry and the chosen one.
const SMALL: [Font; 2] = [Font::Sub, Font::SubBold];

/// Per text style: the embedded typeface, then the system one for glyphs it lacks.
static mut FONTS: [[HFONT; 2]; Font::ALL.len()] = [[null_mut(); 2]; Font::ALL.len()];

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

unsafe fn draw_str(hdc: HDC, font: Font, color: Rgb, rc: Rect, text: &str, flags: u32) {
    let mut rc = RECT::new(rc.x0, rc.y0, rc.x1, rc.y1);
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
            if (MIN_DPI..=384).contains(&d) { return d; }
        }
    }
    96
}

/// Desktop without the taskbar on the monitor of `hwnd`.
unsafe fn work_area(hwnd: HWND) -> RECT {
    let mut info: MONITORINFO = core::mem::zeroed();
    info.size = core::mem::size_of::<MONITORINFO>() as u32;
    GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut info);
    info.work
}

/// Where a window of `size` goes: where it was, moved as little as needed to be fully visible, or the middle.
fn place_in(work: &RECT, size: (i32, i32), was: Option<(i32, i32)>) -> (i32, i32) {
    let place = |low: i32, high: i32, size: i32, was: Option<i32>| {
        was.unwrap_or((low + high - size) / 2).min(high - size).max(low)
    };
    (
        place(work.left, work.right, size.0, was.map(|(x, _)| x)),
        place(work.top, work.bottom, size.1, was.map(|(_, y)| y)),
    )
}

/// Shows a menu below `rc` and returns the index of the entry that the user picks. Windows sends messages meanwhile,
/// so the caller must not hold the state.
unsafe fn pick_from_menu(hwnd: HWND, rc: Rect, entries: &[&str], current: usize) -> Option<usize> {
    let menu = CreatePopupMenu();
    for (i, entry) in entries.iter().enumerate() {
        let checked = if i == current { MF_CHECKED } else { 0 };
        // Windows takes a single `&` as the mark of a shortcut.
        AppendMenuW(menu, MF_STRING | checked, i + 1, wide(&entry.replace('&', "&&")).as_ptr());
    }
    let mut at = POINT { x: rc.x0, y: rc.y1 };
    ClientToScreen(hwnd, &mut at);
    let picked = TrackPopupMenu(menu, TPM_LEFTALIGN | TPM_RETURNCMD, at.x, at.y, 0, hwnd, null());
    DestroyMenu(menu);
    (picked as usize).checked_sub(1)
}

/// Opens `url` in the browser. Windows can send messages meanwhile, so the caller must not hold the state.
unsafe fn open_page(hwnd: HWND, url: &str) {
    AllowSetForegroundWindow(ASFW_ANY);
    ShellExecuteW(hwnd, wide("open").as_ptr(), wide(url).as_ptr(), null(), null(), SW_SHOW);
}

/// Scale of the layout on a monitor with `dpi`: smaller when the window would not fit in the work area.
fn fitting_dpi(dpi: i32, work: &RECT) -> i32 {
    let fit = ((work.right - work.left) * 96 / BASE_W).min((work.bottom - work.top) * 96 / BASE_H);
    dpi.min(fit.max(MIN_DPI))
}

/// Gives the window the size of the layout, which its client area covers, and makes fonts of that size. Returns the
/// scale that fits on the monitor.
unsafe fn scale_window(hwnd: HWND, dpi: i32) -> i32 {
    let dpi = fitting_dpi(dpi, &work_area(hwnd));
    if let Ok(mut g) = UI.get().unwrap().lock() { g.dpi = dpi; }
    create_dpi_fonts(dpi);
    let flags = SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED;
    SetWindowPos(hwnd, null_mut(), 0, 0, scale_dpi(BASE_W, dpi), scale_dpi(BASE_H, dpi), flags);
    InvalidateRect(hwnd, null(), 0);
    dpi
}

/// Keeps the shadow that Windows draws around a framed window.
unsafe fn extend_window_shadow(hwnd: HWND) {
    if let Some(extend) = dll_export(c"dwmapi.dll", c"DwmExtendFrameIntoClientArea".as_ptr().cast()) {
        let extend: unsafe extern "system" fn(HWND, *const [i32; 4]) -> i32 = core::mem::transmute(extend);
        extend(hwnd, &[0, 0, 0, 1]);
    }
}

/// The header moves the window like a title bar, except where it has a control.
unsafe fn hit_test_header(hwnd: HWND, lparam: LPARAM) -> LRESULT {
    let mut pt = POINT { x: (lparam & 0xFFFF) as i16 as i32, y: ((lparam >> 16) & 0xFFFF) as i16 as i32 };
    ScreenToClient(hwnd, &mut pt);
    let Some(Ok(ui)) = UI.get().map(|m| m.try_lock()) else { return HTCLIENT; };
    let on_control = ui.hit_zones.iter().any(|z| z.rect.contains(pt.x, pt.y));
    if pt.y < scale_dpi(HEADER_H, ui.dpi) && !on_control { HTCAPTION } else { HTCLIENT }
}

/// Matches the window border and the tray menu to the current mode.
unsafe fn apply_window_theme(hwnd: HWND, th: ThemeColors, dark: bool) {
    if let Some(set_attr) = dll_export(c"dwmapi.dll", c"DwmSetWindowAttribute".as_ptr().cast()) {
        type FnDwmSetAttr = unsafe extern "system" fn(HWND, u32, *const c_void, u32) -> i32;
        let set_attr: FnDwmSetAttr = core::mem::transmute(set_attr);
        const DARK_MODE: u32 = 20;
        const CORNER_PREFERENCE: u32 = 33;
        const BORDER_COLOR: u32 = 34;
        // Windows 10 ignores the attributes it does not know.
        for (attr, value) in [
            (DARK_MODE, dark as u32),
            (CORNER_PREFERENCE, 2),
            (BORDER_COLOR, th.border.gdi()),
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

struct Painter<'a, 'b> {
    hdc: HDC,
    cv: &'a mut DibCanvas<'b>,
    ui: &'a mut UiState,
    tr: &'static Strings,
    th: ThemeColors,
    dpi: i32,
    /// Device pixel offset of the group being drawn.
    dx: i32,
    dy: i32,
}

impl Painter<'_, '_> {
    fn s(&self, v: i32) -> i32 {
        scale_dpi(v, self.dpi)
    }

    fn unit(&self) -> f32 {
        self.dpi as f32 / 96.0
    }

    /// Logical rectangle to device pixels, including the offset of the current group.
    fn rc(&self, x0: i32, y0: i32, x1: i32, y1: i32) -> Rect {
        Rect::new(self.s(x0), self.s(y0), self.s(x1), self.s(y1)).offset(self.dx, self.dy)
    }

    fn zone(&mut self, rect: Rect, action: HitAction) {
        self.ui.hit_zones.push(HitZone { rect, action });
    }

    /// Draws one group and fades it as a whole into the flat `backdrop` behind it.
    unsafe fn group(&mut self, rc: Rect, backdrop: Rgb, opacity: f32, draw: impl FnOnce(&mut Self)) {
        if opacity > 0.01 {
            draw(self);
            // GDI batches text, which has to reach the bitmap before the pixels above it change.
            GdiFlush();
            components::veil(self.cv, rc, backdrop, opacity);
        }
    }

    unsafe fn text(&mut self, rc: Rect, text: &str, font: Font, color: Rgb, align: u32) {
        #[cfg(test)]
        seen::text(rc, text, self.text_width(text, font), self.s(font.px()), match align {
            DT_CENTER => seen::Align::Center,
            DT_RIGHT => seen::Align::Right,
            _ => seen::Align::Left,
        });
        draw_str(self.hdc, font, color, rc, text, DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | align);
    }

    fn icon(&mut self, rc: Rect, size: i32, icon: Icon, color: Rgb) {
        let size = self.s(size);
        #[cfg(test)]
        seen::icon(rc, size);
        let (x, y) = ((rc.x0 + rc.x1 - size) / 2, (rc.y0 + rc.y1 - size) / 2);
        let half = size as f32 * 0.5;
        self.cv.draw_icon(x as f32 + half, y as f32 + half, size as f32, icon, color, 0.0);
    }

    fn fill(&mut self, rc: Rect, fill: Rgb, border: Rgb, rad: i32) {
        #[cfg(test)]
        seen::shape(rc);
        let rad = self.s(rad) as f32;
        self.cv.round_rect_alpha(rc, fill, border, rad, 1.0);
    }

    fn dot(&mut self, rc: Rect, r: f32, color: Rgb) {
        #[cfg(test)]
        seen::icon(rc, (r * 2.0 * self.unit()) as i32);
        let (cx, cy) = ((rc.x0 + rc.x1) as f32 * 0.5, (rc.y0 + rc.y1) as f32 * 0.5);
        self.cv.circle_alpha(cx, cy, r * self.unit(), color, 1.0);
    }

    /// Card with its title in the 28 px band that header buttons share.
    unsafe fn card(&mut self, y0: i32, y1: i32, title: &str) {
        let rc = self.rc(CARD_L, y0, CARD_R, y1);
        self.fill(rc, self.th.surface, self.th.surface, radius::LG);
        #[cfg(test)]
        seen::card(rc);
        if !title.is_empty() {
            let rc = self.rc(COL_L, y0 + 12, COL_R, y0 + 40);
            self.text(rc, title, Font::H2, self.th.text_primary, DT_LEFT);
        }
    }

    fn look(&self, tone: Tone, act: HitAction) -> Look {
        tone.look(&self.th, self.ui.anim.hover.get(act), self.ui.anim.press.get(act))
    }

    /// Look of a button that changes its role as `t` runs from 0 to 1.
    fn mix(&self, from: Tone, to: Tone, t: f32, act: HitAction) -> Look {
        self.look(from, act).lerp(self.look(to, act), t)
    }

    unsafe fn text_width(&self, text: &str, font: Font) -> i32 {
        let w: Vec<u16> = text.encode_utf16().collect();
        let mut size = POINT { x: 0, y: 0 };
        select_font(self.hdc, font, &w);
        GetTextExtentPoint32W(self.hdc, w.as_ptr(), w.len() as i32, &mut size);
        size.x
    }

    /// Icon and label centered together in `rc`.
    unsafe fn icon_label(&mut self, rc: Rect, icon: Option<Icon>, icon_size: i32, label: &str, font: Font, color: Rgb) {
        let text_w = if label.is_empty() { 0 } else { self.text_width(label, font) };
        let icon_w = if icon.is_some() { self.s(icon_size) } else { 0 };
        let gap = if icon.is_some() && text_w > 0 { self.s(6) } else { 0 };
        let mut x = (rc.x0 + rc.x1 - icon_w - gap - text_w) / 2;
        if let Some(icon) = icon {
            self.icon(Rect::new(x, rc.y0, x + icon_w, rc.y1), icon_size, icon, color);
            x += icon_w + gap;
        }
        if text_w > 0 {
            let slack = self.s(2);
            self.text(Rect::new(x, rc.y0, x + text_w + slack, rc.y1), label, font, color, DT_LEFT);
        }
    }

    /// Button whose icon and label fade together while its content changes.
    unsafe fn button(&mut self, rc: Rect, look: Look, opacity: f32, icon: Option<Icon>, label: &str, act: HitAction) {
        self.fill(rc, look.fill, look.border, radius::SM);
        #[cfg(test)]
        seen::button(rc);
        let inner = rc.inset(self.s(3));
        self.group(inner, look.fill, opacity, |p| {
            p.icon_label(rc, icon, icon_size::BUTTON, label, Font::Bold, look.ink);
        });
        self.zone(rc, act);
    }

    /// Installed version and what is known about newer ones, with the button that looks for them.
    unsafe fn update_row(&mut self, y: i32, side: Side) {
        let (tr, th, stage) = (self.tr, self.th, self.ui.anim.update);
        self.row(y, true, Topic { icon: Icon::Download, label: "", about: tr.about_update }, SEG_W, None, side);
        let right = COL_R - 8 - if side.help { HELP_W } else { SEG_W };
        let rc = self.rc(COL_L + 32, y + 4, right, y + 4 + HELP_LINE);
        self.text(rc, &Named(tr.version, Version::current()).to_string(), Font::Body, th.text_primary, DT_LEFT);
        let (shown, opacity) = stage.content(|s| s);
        let rc = self.rc(COL_L + 32, y + 4 + HELP_LINE, right, y + 4 + HELP_LINE * 2);
        self.group(rc, th.surface, opacity, |p| {
            p.text(rc, &shown.line(tr).to_string(), Font::Sub, shown.color(&th), DT_LEFT);
        });
        let rc = self.rc(COL_R - HELP_W, y + 4, COL_R, y + ROW_H - 4);
        self.side(side, rc, tr.about_update, |p| {
            let rc = p.rc(COL_R - SEG_W, y + 4, COL_R, y + ROW_H - 4);
            p.update_button(rc);
        });
    }

    /// Button that also shows its progress. A download fills it from the left.
    unsafe fn update_button(&mut self, rc: Rect) {
        let (th, act, stage) = (self.th, HitAction::Update, self.ui.anim.update);
        let (from, to, t) = stage.parts();
        let look = self.mix(from.tone(), to.tone(), t, act);
        self.fill(rc, look.fill, look.border, radius::SM);
        #[cfg(test)]
        seen::button(rc);
        let inner = rc.inset(self.s(3));
        let filling = stage.amount(Status::is_filling);
        let mut backdrop = look.fill;
        if filling > 0.0 {
            let fill = self.ui.anim.update_fill.value.clamp(0.0, 1.0);
            let w = (inner.w() as f32 * fill).round().max(self.s(8) as f32) as i32;
            let color = look.fill.lerp(th.accent_soft.lerp(th.accent_border, 0.5), filling);
            // Not recorded for the layout tests, because it passes below the label as it grows.
            let rad = self.s(radius::XS) as f32;
            self.cv.round_rect_alpha(Rect { x1: inner.x0 + w, ..inner }, color, color, rad, 1.0);
            if fill > 0.5 {
                backdrop = color;
            }
        }
        let (phase, opacity) = stage.content(|s| s);
        let shown = if phase == self.ui.update.phase() { self.ui.update } else { phase };
        self.group(inner.inset(self.s(1)), backdrop, opacity, |p| {
            p.icon_label(rc, Some(shown.icon()), icon_size::BUTTON, &shown.label(p.tr).to_string(), Font::Bold, look.ink);
        });
        self.zone(rc, act);
    }

    unsafe fn icon_button(&mut self, rc: Rect, tone: Tone, icon: Icon, act: HitAction) {
        self.button(rc, self.look(tone, act), 1.0, Some(icon), "", act);
    }

    /// Exclusive choice. `shown` fades the pill out while no entry is chosen.
    unsafe fn segmented(&mut self, rc: Rect, [idle, chosen]: [Font; 2], pill: f32, shown: f32, items: &[(Option<Icon>, &str, HitAction)]) {
        let th = self.th;
        self.fill(rc, th.subtle, th.subtle, radius::SM);
        let pad = self.s(3);
        let item_w = (rc.w() - pad * 2) / items.len() as i32;
        let item = |x: i32| Rect::new(rc.x0 + pad + x, rc.y0 + pad, rc.x0 + pad + x + item_w, rc.y1 - pad);
        let glide = (pill.clamp(0.0, items.len() as f32 - 1.0) * item_w as f32).round() as i32;
        let color = th.subtle.lerp(th.raised, shown);
        self.fill(item(glide), color, color, radius::XS);
        for (i, &(icon, label, act)) in items.iter().enumerate() {
            let rc = item(i as i32 * item_w);
            let on = selection(pill, i) * shown;
            let color = th.text_secondary.lerp(th.text_primary, self.ui.anim.hover.get(act)).lerp(th.accent_text, on);
            let font = if on > 0.5 { chosen } else { idle };
            self.icon_label(rc, icon, icon_size::SUB, label, font, color);
            self.zone(rc, act);
        }
    }

    /// Card with a help button after its title. The button swaps the controls for their descriptions.
    unsafe fn help_card(&mut self, y0: i32, y1: i32, title: &str, card: HelpCard) -> Side {
        self.card(y0, y1, title);
        let act = HitAction::ToggleHelp(card);
        let t = self.ui.anim.help[card as usize].value.clamp(0.0, 1.0);
        let touch = self.ui.anim.hover.get(act).max(self.ui.anim.press.get(act));
        let x = self.text_width(title, Font::H2) + self.s(2);
        let rc = self.rc(COL_L, y0 + 12, COL_L + 28, y0 + 40).offset(x, 0);
        let color = self.th.text_tertiary.lerp(self.th.text_primary, touch).lerp(self.th.accent, t);
        self.icon(rc, icon_size::BUTTON, Icon::Help, color);
        self.zone(rc, act);
        let (help, opacity) = swap(t);
        Side { help, opacity }
    }

    /// Draws `control`, or `about` in its place. An option without a description keeps its control.
    unsafe fn side(&mut self, side: Side, rc: Rect, about: &str, control: impl FnOnce(&mut Self)) {
        if about.is_empty() {
            return control(self);
        }
        self.group(rc, self.th.surface, side.opacity, |p| if side.help { p.about(rc, about) } else { control(p) });
    }

    /// Description of an option, vertically centered in `rc`.
    unsafe fn about(&mut self, rc: Rect, about: &str) {
        let pitch = self.s(HELP_LINE);
        let mut y = (rc.y0 + rc.y1 - pitch * about.lines().count() as i32) / 2;
        for line in about.lines() {
            self.text(Rect::new(rc.x0, y, rc.x1, y + pitch), line, Font::Sub, self.th.text_secondary, DT_LEFT);
            y += pitch;
        }
    }

    /// Segmented control filling the control column of the row at `y`.
    unsafe fn segmented_row(&mut self, y: i32, first: bool, topic: Topic, side: Side, pill: f32, items: [(&str, HitAction); 3]) {
        self.row(y, first, topic, SEG_W, None, side);
        let rc = self.rc(COL_R - HELP_W, y + 4, COL_R, y + ROW_H - 4);
        self.side(side, rc, topic.about, |p| {
            let rc = p.rc(COL_R - SEG_W, y + 4, COL_R, y + ROW_H - 4);
            p.segmented(rc, SMALL, pill, 1.0, &items.map(|(label, act)| (None, label, act)));
        });
    }

    /// Buttons that share the control column of the row at `y`.
    unsafe fn button_row<const N: usize>(&mut self, y: i32, topic: Topic, side: Side, buttons: [(&str, HitAction); N]) {
        self.row(y, false, topic, SEG_W, None, side);
        let rc = self.rc(COL_R - HELP_W, y + 4, COL_R, y + ROW_H - 4);
        self.side(side, rc, topic.about, |p| {
            let w = (SEG_W - (N as i32 - 1) * space::CONTROL_GAP) / N as i32;
            for (i, (label, act)) in buttons.into_iter().enumerate() {
                let x = COL_R - SEG_W + i as i32 * (w + space::CONTROL_GAP);
                let rc = p.rc(x, y + 4, x + w, y + ROW_H - 4);
                p.button(rc, p.look(Tone::Neutral, act), 1.0, None, label, act);
            }
        });
    }

    /// Text field filling the control column of the row at `y`. The whole row leads to the field.
    unsafe fn field_row(&mut self, y: i32, first: bool, topic: Topic, side: Side, which: TextField, value: &str, placeholder: &str) {
        self.row(y, first, topic, SEG_W, Some(HitAction::FocusField(which)), side);
        let rc = self.rc(COL_R - HELP_W, y + 4, COL_R, y + ROW_H - 4);
        self.side(side, rc, topic.about, |p| {
            let rc = p.rc(COL_R - SEG_W, y + 4, COL_R, y + ROW_H - 4);
            p.field(rc, which, value, placeholder);
        });
    }

    /// Row of a settings list: divider, icon in the first column, label in the second. The whole row is
    /// one target when it has an action. `control_w` is the width of the control in logical pixels.
    unsafe fn row(&mut self, y: i32, first: bool, topic: Topic, control_w: i32, act: Option<HitAction>, side: Side) {
        let th = self.th;
        let help = side.help && !topic.about.is_empty();
        let (control_w, act) = if help { (HELP_W, None) } else { (control_w, act) };
        let touch = act.map_or(0.0, |a| self.ui.anim.press.get(a).max(self.ui.anim.hover.get(a) * 0.45));
        if touch > 0.01 {
            let rc = self.rc(CARD_L + 6, y + 2, CARD_R - 6, y + ROW_H - 2);
            let color = th.surface.lerp(th.subtle, touch);
            self.fill(rc, color, color, radius::SM);
        }
        if !first {
            let line = self.rc(COL_L, y, COL_R, y);
            self.cv.fill_rect_solid(Rect { y1: line.y0 + 1, ..line }, th.divider);
        }
        let rc = self.rc(COL_L, y, COL_L + icon_size::ROW, y + ROW_H);
        self.icon(rc, icon_size::ROW, topic.icon, th.text_secondary);
        let rc = self.rc(COL_L + 32, y, COL_R - control_w - 8, y + ROW_H);
        self.text(rc, topic.label, Font::Body, th.text_primary, DT_LEFT);
        if let Some(act) = act {
            let rc = self.rc(CARD_L, y, CARD_R, y + ROW_H);
            self.zone(rc, act);
        }
    }

    unsafe fn toggle_row(&mut self, y: i32, first: bool, topic: Topic, pos: f32, act: HitAction, side: Side) {
        self.row(y, first, topic, 48, Some(act), side);
        let rc = self.rc(COL_R - HELP_W, y + 4, COL_R, y + ROW_H - 4);
        self.side(side, rc, topic.about, |p| {
            let rc = p.rc(COL_R - 48, y + 7, COL_R, y + ROW_H - 7);
            #[cfg(test)]
            seen::shape(rc);
            components::toggle(p.cv, rc, pos, p.ui.anim.hover.get(act), &p.th);
        });
    }

    /// Descriptions of controls that have no row of their own, 28 px each from `y`. Icons are centered in
    /// `icon_w` and labels start at `label_x`, the columns of the cards around them.
    unsafe fn topics(&mut self, y: i32, icon_w: i32, label_x: i32, topics: [Topic; 2]) {
        for (i, topic) in topics.into_iter().enumerate() {
            let y = y + i as i32 * 28;
            let rc = self.rc(COL_L, y, COL_L + icon_w, y + 28);
            self.icon(rc, icon_size::BUTTON, topic.icon, self.th.text_secondary);
            let rc = self.rc(label_x, y, COL_R - HELP_W - 8, y + 28);
            self.text(rc, topic.label, Font::Body, self.th.text_primary, DT_LEFT);
            let rc = self.rc(COL_R - HELP_W, y, COL_R, y + 28);
            self.about(rc, topic.about);
        }
    }

    fn slider(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, frac: f32, which: DragSlider) -> Rect {
        let travel = self.rc(x0 + SLIDER_KNOB_R, y0, x1 - SLIDER_KNOB_R, y1);
        let knob_r = SLIDER_KNOB_R as f32 * self.unit();
        #[cfg(test)]
        {
            let (mid, r) = ((travel.y0 + travel.y1) / 2, knob_r as i32);
            seen::shape(Rect::new(travel.x0 - r, mid - r, travel.x1 + r, mid + r));
        }
        components::slider(self.cv, travel, frac, knob_r, self.ui.anim.grip.get(which), &self.th);
        let rc = self.rc(x0, y0, x1, y1);
        self.zone(rc, HitAction::Drag(which));
        travel
    }

    unsafe fn field(&mut self, rc: Rect, which: TextField, value: &str, placeholder: &str) {
        let inner = Rect::new(rc.x0 + self.s(12), rc.y0, rc.x1 - self.s(10), rc.y1);
        self.field_in(rc, inner, which, value, placeholder);
    }

    /// Text field with its text in `inner`.
    unsafe fn field_in(&mut self, rc: Rect, inner: Rect, which: TextField, value: &str, placeholder: &str) {
        let th = self.th;
        let border = th.border.lerp(th.border_hover, self.ui.anim.hover.get(HitAction::FocusField(which)));
        self.fill(rc, th.well, border.lerp(th.accent, self.ui.anim.focus.get(which)), radius::SM);
        if self.ui.focus == which {
            self.focused_text(rc, inner, which, value, placeholder);
        } else if value.is_empty() {
            self.text(inner, placeholder, Font::Body, th.text_tertiary, DT_LEFT);
        } else {
            self.text(inner, value, Font::Body, th.text_primary, DT_LEFT);
        }
        self.zone(Rect { x1: inner.x1 + self.s(10), ..rc }, HitAction::FocusField(which));
    }

    /// Text with its caret and selection. Long text moves so that the caret stays visible.
    unsafe fn focused_text(&mut self, rc: Rect, inner: Rect, which: TextField, value: &str, placeholder: &str) {
        let th = self.th;
        let width = |p: &Self, text: &str| p.text_width(text, Font::Body);
        if which == TextField::Shortcut {
            self.ui.cursor.move_to(value.len(), false);
        } else {
            for (x, drag) in [(self.ui.field_press.take(), false), (self.ui.field_drag.take(), true)] {
                let Some(x) = x else { continue };
                let x = x - inner.x0 + self.ui.field_scroll;
                let ends = value.char_indices().map(|(at, _)| at).chain([value.len()]);
                let nearest = ends.min_by_key(|at| (width(self, &value[..*at]) - x).abs());
                self.ui.cursor.move_to(nearest.unwrap_or(0), drag);
            }
        }
        let cursor = self.ui.cursor;
        let mut shown = value.to_string();
        shown.insert_str(cursor.caret, &self.ui.composition);

        let caret_w = self.s(1).max(1);
        let room = inner.w() - caret_w * 2;
        let (caret, full) = (width(self, &shown[..cursor.caret + self.ui.composition.len()]), width(self, &shown));
        let scroll = self.ui.field_scroll.clamp(caret - room, caret).min(full - room).max(0);
        self.ui.field_scroll = scroll;
        let (x0, mid) = (inner.x0 - scroll, (rc.y0 + rc.y1) / 2);

        // Shapes go to the bitmap at once and text when GDI likes, so the text has to come last.
        let selection = cursor.selection();
        if !selection.is_empty() {
            let (from, to) = (x0 + width(self, &shown[..selection.start]), x0 + width(self, &shown[..selection.end]));
            let (from, to, half) = (from.max(inner.x0), to.min(inner.x1), self.s(10));
            self.cv.fill_rect_solid(Rect::new(from, mid - half, to, mid + half), th.accent_border);
        }
        let caret_x = x0 + caret + caret_w;
        if self.ui.anim.caret_phase < 0.55 {
            let half = self.s(8);
            self.cv.fill_rect_solid(Rect::new(caret_x, mid - half, caret_x + caret_w, mid + half), th.accent);
        }
        self.ui.caret_pos = POINT { x: caret_x, y: rc.y0 };
        if shown.is_empty() {
            return self.text(inner, placeholder, Font::Body, th.text_tertiary, DT_LEFT);
        }
        #[cfg(test)]
        seen::text(inner, &shown, full.min(inner.w()), self.s(Font::Body.px()), seen::Align::Left);
        IntersectClipRect(self.hdc, inner.x0, rc.y0, inner.x1, rc.y1);
        let line = Rect::new(x0, rc.y0, x0 + full + caret_w, rc.y1);
        draw_str(self.hdc, Font::Body, th.text_primary, line, &shown, DT_SINGLELINE | DT_VCENTER | DT_LEFT);
        SelectClipRgn(self.hdc, null_mut());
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
        if !ui.last_recorded_clients.contains(&ip_u32) && !ui.net_info.is_own(src.ip) {
            ui.last_recorded_clients.push(ip_u32);
            ui.cfg.remember_peer(src.ip, &src.name);
            set_saved_peers(&ui.cfg.saved_peers);
        }
    }

    let th = ui.active_colors();
    let (dpi, page) = (ui.dpi, ui.anim.page);
    cv.clear(th.canvas);
    SetBkMode(hdc, TRANSPARENT);

    let mut p = Painter { hdc, cv, tr: ui.tr(), ui, th, dpi, dx: 0, dy: 0 };
    p.header();
    let rc = p.rc(0, HEADER_H, BASE_W, TOAST_Y);
    p.dx = (page.shift() * p.unit()).round() as i32;
    p.group(rc, th.canvas, page.opacity(), |p| match p.ui.tab {
        Tab::Player => p.player_tab(),
        Tab::Audio => p.audio_tab(),
        Tab::Network => p.network_tab(),
        Tab::Settings => p.settings_tab(),
    });
    p.dx = 0;
    p.toast();
}

impl Painter<'_, '_> {
    unsafe fn header(&mut self) {
        let (th, tr) = (self.th, self.tr);
        let bar = self.rc(0, 0, BASE_W, HEADER_H);
        self.cv.fill_rect_solid(bar, th.chrome);
        self.cv.fill_rect_solid(Rect { y0: bar.y1 - 1, ..bar }, th.border);
        let badge = self.rc(CARD_L, 13, CARD_L + 34, 47);
        #[cfg(test)]
        seen::shape(badge);
        self.cv.draw_brand_badge(badge);
        let rc = self.rc(CARD_L + 44, 13, 220, 47);
        self.text(rc, "Soundlink", Font::Title, th.text_primary, DT_LEFT);

        let (minimize, close) = (HitAction::MinimizeWindow, HitAction::CloseWindow);
        let rc = self.rc(CARD_R - 34, 13, CARD_R, 47);
        let look = self.mix(Tone::Ghost, Tone::Danger, self.ui.anim.hover.get(close), close);
        self.button(rc, look, 1.0, Some(Icon::Close), "", close);
        let rc = self.rc(CARD_R - 72, 13, CARD_R - 38, 47);
        self.icon_button(rc, Tone::Ghost, Icon::Minimize, minimize);

        let (pill, relabel) = (self.ui.anim.tab_pill.value, self.ui.anim.page.chrome_opacity());
        let rc = self.rc(CARD_R - 80 - 312, 13, CARD_R - 80, 47);
        let tabs = [
            (Tab::Player, tr.tab_connect),
            (Tab::Audio, tr.tab_audio),
            (Tab::Network, tr.pc_net_sec),
            (Tab::Settings, tr.tab_settings),
        ];
        let tabs = tabs.map(|(tab, label)| (None, label, HitAction::SwitchTab(tab)));
        self.group(rc, th.chrome, relabel, |p| p.segmented(rc, [Font::Body, Font::Bold], pill, 1.0, &tabs));

        // A new version waits in the settings.
        let waiting = self.ui.anim.update.amount(|s| s.ready().is_some());
        if waiting > 0.0 {
            let item_w = (rc.w() - self.s(6)) / 4;
            let x = rc.x1 - self.s(3) - item_w / 2 + self.text_width(tr.tab_settings, Font::Bold) / 2 + self.s(5);
            let y = rc.y0 + self.s(12);
            self.cv.circle_alpha(x as f32, y as f32, 2.5 * self.unit(), th.accent, waiting);
        }
    }

    /// Message that slides out from behind the bottom edge of the window, with a button to take the change back.
    unsafe fn toast(&mut self) {
        let th = self.th;
        let t = self.ui.anim.toast.position();
        if t == 0.0 {
            return;
        }
        let slide = ((1.0 - t) * self.s(BASE_H - TOAST_Y) as f32).round() as i32;
        let rc = self.rc(CARD_L, TOAST_Y, CARD_R, TOAST_Y + TOAST_H).offset(0, slide);
        #[cfg(test)]
        seen::layer();
        GdiFlush();
        // Dark on light and light on dark, so that it stands out.
        let (fill, ink) = (th.text_primary, th.surface);
        self.fill(rc, fill, fill, radius::SM);
        let msg = self.ui.toast_msg.clone();
        if self.ui.undo.is_none() {
            return self.text(rc, &msg, Font::Bold, ink, DT_CENTER);
        }
        let act = HitAction::Undo;
        let w = self.text_width(self.tr.btn_undo, Font::Bold) + self.s(icon_size::BUTTON + 6 + 24);
        let (edge, pad) = (self.s(4), self.s(space::CARD_PAD));
        let button = Rect::new(rc.x1 - edge - w, rc.y0 + edge, rc.x1 - edge, rc.y1 - edge);
        self.text(Rect { x0: rc.x0 + pad, x1: button.x0 - pad, ..rc }, &msg, Font::Bold, ink, DT_LEFT);
        let tint = fill.lerp(ink, 0.16 + 0.10 * self.ui.anim.hover.get(act) + 0.08 * self.ui.anim.press.get(act));
        self.button(button, Look { fill: tint, border: tint, ink }, 1.0, Some(Icon::Undo), self.tr.btn_undo, act);
    }

    unsafe fn player_tab(&mut self) {
        let (tr, th) = (self.tr, self.th);

        // Output
        let side = self.help_card(74, 188, tr.pc_audio_output, HelpCard::Output);
        let rc = self.rc(COL_R - 256, 86, COL_R - 40, 114);
        let pill = self.ui.anim.output_pill.value;
        self.segmented(rc, SMALL, pill, 1.0, &[
            (Some(Icon::Mic), tr.pc_virtual_mic, HitAction::SelectVirtualMicMode),
            (Some(Icon::Speaker), tr.pc_speakers, HitAction::SelectSpeakerMode),
        ]);
        let rc = self.rc(COL_R - 32, 86, COL_R, 114);
        self.icon_button(rc, Tone::Neutral, Icon::Sliders, HitAction::OpenSoundCpl);

        let rc = self.rc(COL_L, 120, COL_R, 184);
        self.group(rc, th.surface, side.opacity, |p| if side.help {
            p.topics(122, 32, COL_2, [
                Topic { icon: Icon::Mic, label: tr.pc_virtual_mic, about: tr.about_virtual_mic },
                Topic { icon: Icon::Speaker, label: tr.pc_speakers, about: tr.about_speakers },
            ]);
        } else {
            p.output_device();
        });

        self.mixer_card();

        // Devices
        self.card(348, 628, tr.pc_connect_phone);
        let rc = self.rc(COL_R - 32, 360, COL_R, 388);
        let look = self.look(Tone::Neutral, HitAction::RefreshDevices);
        self.fill(rc, look.fill, look.border, radius::SM);
        let (cx, cy) = ((rc.x0 + rc.x1) as f32 * 0.5, (rc.y0 + rc.y1) as f32 * 0.5);
        let size = self.s(icon_size::BUTTON) as f32;
        #[cfg(test)]
        seen::icon(rc, size as i32);
        self.cv.draw_icon(cx, cy, size, Icon::Refresh, look.ink, self.ui.anim.refresh_spin);
        self.zone(rc, HitAction::RefreshDevices);

        let (entries, page, pages) = self.ui.shown_entries();
        if pages > 1 {
            for (x, delta, icon) in [(COL_R - 112, -1, Icon::Previous), (COL_R - 72, 1, Icon::Next)] {
                let rc = self.rc(x, 360, x + 32, 388);
                self.icon_button(rc, Tone::Neutral, icon, HitAction::TurnPage(delta));
            }
            let rc = self.rc(COL_R - 176, 360, COL_R - 120, 388);
            self.text(rc, &format!("{} / {pages}", page + 1), Font::Sub, th.text_secondary, DT_RIGHT);
        }

        let ip_input = self.ui.ip_input.clone();
        let rc = self.rc(COL_L, ENTRY_Y, COL_R, ENTRY_Y + ENTRY_H);
        let inner = self.rc(COL_2, ENTRY_Y, COL_R - 98, ENTRY_Y + ENTRY_H);
        self.field_in(rc, inner, TextField::ConnectIp, &ip_input, tr.pc_ip_placeholder);
        self.entry_icon(ENTRY_Y, th.text_tertiary);
        let rc = self.entry_controls(ENTRY_Y);
        let act = HitAction::ConnectManualIp;
        // Blue as soon as there is something to connect to.
        let filled = if ip_input.is_empty() { self.ui.anim.focus.get(TextField::ConnectIp) } else { 1.0 };
        self.button(rc, self.mix(Tone::Neutral, Tone::Primary, filled, act), 1.0, None, tr.btn_connect, act);

        for entry in entries {
            let Some((row, opacity, on)) = self.ui.anim.entries.row(entry.ip) else { continue };
            let muted = self.ui.anim.muted_entries.row(entry.ip).map_or(0.0, |(_, _, on)| on);
            let top = self.dy;
            self.dy += (row * ENTRY_PITCH as f32 * self.unit()).round() as i32;
            let y = ENTRY_Y + ENTRY_PITCH;
            let rc = self.rc(COL_L, y, COL_R, y + ENTRY_H);
            self.group(rc, th.surface, opacity, |p| p.device_row(y, &entry, on, muted));
            self.dy = top;
        }
        let hint = 1.0 - self.ui.anim.entries.len();
        let rc = self.rc(COL_L, 508, COL_R, 554);
        self.group(rc, th.surface, hint, |p| {
            let rc = p.rc(COL_L, 508, COL_R, 532);
            p.text(rc, tr.pc_listening_lan, Font::Body, th.text_secondary, DT_CENTER);
            let rc = p.rc(COL_L, 532, COL_R, 554);
            p.text(rc, tr.pc_add_device_hint, Font::Sub, th.text_tertiary, DT_CENTER);
        });
    }

    /// Chosen output, which opens the list of all of them. Name, icon and status change together.
    unsafe fn output_device(&mut self) {
        let (tr, th) = (self.tr, self.th);
        let device = self.ui.anim.device;
        let devices = self.ui.devices.clone();
        let (index, opacity) = device.content(|i| i);
        let shown = devices.get(index);
        let act = HitAction::ChooseDevice;
        let touch = self.ui.anim.hover.get(act).max(self.ui.anim.press.get(act));
        let box_rc = self.rc(COL_L, 124, COL_R, 156);
        let fill = th.well.lerp(th.subtle, touch);
        self.fill(box_rc, fill, th.border.lerp(th.border_hover, touch), radius::SM);
        let rc = self.rc(COL_R - 36, 124, COL_R - 8, 156);
        self.icon(rc, icon_size::BUTTON, Icon::Unfold, th.text_secondary.lerp(th.text_primary, touch));
        let name = shown.map_or(tr.pc_no_device, |d| d.name.as_str());
        let icon = if shown.is_some_and(|d| d.is_virtual) { Icon::Mic } else { Icon::Speaker };
        let rc = self.rc(COL_L + 5, 128, COL_R - 40, 152);
        self.group(rc, fill, opacity, |p| {
            let rc = p.rc(COL_L + 5, 124, COL_L + 35, 156);
            p.icon(rc, icon_size::ROW, icon, th.text_secondary);
            let rc = p.rc(COL_2, 128, COL_R - 40, 152);
            p.text(rc, name, Font::Body, th.text_primary, DT_LEFT);
        });
        self.zone(box_rc, act);

        let status = match shown {
            Some(WasapiEndpoint { connected: false, .. }) => tr.pc_output_missing.to_string(),
            Some(WasapiEndpoint { paired_mic_name: Some(mic), .. }) => format!("{} {mic}", tr.pc_active_mic_prefix),
            _ => tr.pc_monitor_hint.to_string(),
        };
        let ready = device.amount(|i| devices.get(i).is_some_and(|d| d.is_virtual && d.connected));
        let rc = self.rc(COL_L + 5, 162, COL_L + 35, 180);
        self.dot(rc, 3.0, th.warn.lerp(th.accent, ready));
        let rc = self.rc(COL_2, 162, COL_R, 180);
        self.group(rc, th.surface, opacity, |p| {
            p.text(rc, &status, Font::Sub, th.warn.lerp(th.accent_text, ready), DT_LEFT);
        });
    }

    /// Link status, level and volume. The status dot, text and stop button follow `anim.stage`.
    unsafe fn mixer_card(&mut self) {
        let th = self.th;
        self.card(200, 336, "");
        let stage = self.ui.anim.stage;
        let live = stage.amount(|s| s != LinkState::Idle);
        let pulse = live * (0.5 + 0.5 * self.ui.anim.pulse_phase.sin());
        let rc = self.rc(COL_L, 212, COL_L + 32, 240);
        self.dot(rc, 8.0 + pulse * 3.0, stage.blend(|s| s.colors(&th).soft));
        self.dot(rc, 4.0, stage.blend(|s| s.colors(&th).fill));

        self.ui.update_link_line();
        let (linked, opacity) = stage.content(|s| s != LinkState::Idle);
        let line = if linked {
            self.ui.link_line.clone()
        } else {
            let ip = self.ui.net_info.interfaces.first().map_or(Ipv4Addr::UNSPECIFIED, |i| i.ip);
            format!("{} | {ip}:{}", self.ui.device_name(), STATE.port.load(Ordering::Relaxed))
        };
        let rc = self.rc(COL_2, 212, COL_R, 240);
        self.group(rc, th.surface, opacity, |p| {
            let rc = p.rc(COL_2, 212, COL_R - if linked { 40 } else { 0 }, 240);
            p.text(rc, &line, Font::Bold, th.text_primary, DT_LEFT);
            if linked {
                let rc = p.rc(COL_R - 32, 212, COL_R, 240);
                p.icon_button(rc, Tone::Danger, Icon::Stop, HitAction::DisconnectAll);
            }
        });

        let rc = self.rc(COL_L, 257, COL_R, 271);
        #[cfg(test)]
        seen::shape(rc);
        components::level_meter(self.cv, rc, 48, &self.ui.anim.meter, self.unit(), &th);

        let rc = self.rc(COL_L, 288, COL_L + 32, 320);
        let mute = self.ui.anim.mute;
        let (icon, opacity) = mute.content(|m| if m { Icon::MicMuted } else { Icon::Mic });
        let look = self.mix(Tone::Neutral, Tone::Warn, mute.amount(|m| m), HitAction::ToggleMute);
        self.button(rc, look, opacity, Some(icon), "", HitAction::ToggleMute);
        let frac = self.ui.anim.vol_anim.value;
        self.ui.vol_rect = self.slider(COL_2, 288, COL_R - 156, 320, frac, DragSlider::Volume);
        let gain = STATE.gain_pct.load(Ordering::Relaxed);
        let rc = self.rc(COL_R - 148, 288, COL_R - 104, 320);
        self.text(rc, &format!("{gain}%"), Font::Bold, th.text_primary, DT_RIGHT);
        let lost = total_dropped_packets().min(9_999);
        let target_ms = STATE.target_buffer_ms.load(Ordering::Relaxed);
        let badge = if linked && lost > 0 { format!("{target_ms} ms | -{lost}") } else { format!("{target_ms} ms") };
        let rc = self.rc(COL_R - 96, 292, COL_R, 316);
        self.fill(rc, th.well, th.well, radius::XS);
        self.text(rc, &badge, Font::Sub, th.text_secondary, DT_CENTER);
    }

    fn entry_icon(&mut self, y: i32, color: Rgb) {
        let rc = self.rc(COL_L + 5, y, COL_L + 35, y + ENTRY_H);
        self.icon(rc, icon_size::ENTRY, Icon::Phone, color);
    }

    /// Where every row of the device list has its buttons.
    fn entry_controls(&self, y: i32) -> Rect {
        self.rc(COL_R - 88, y + 8, COL_R - 8, y + ENTRY_H - 8)
    }

    /// Entry of the device list. `on` runs to 1 as the device connects and `muted` as it is muted.
    unsafe fn device_row(&mut self, y: i32, entry: &DeviceEntry, on: f32, muted: f32) {
        let (tr, th) = (self.tr, self.th);
        let state = |live: Rgb, warn: Rgb| live.lerp(warn, muted);
        let rc = self.rc(COL_L, y, COL_R, y + ENTRY_H);
        let fill = th.well.lerp(state(th.live_soft, th.warn_soft), on);
        self.fill(rc, fill, fill.lerp(state(th.live_border, th.warn_border), on), radius::SM);
        let idle = if entry.ready { th.accent } else { th.text_tertiary };
        self.entry_icon(y, idle.lerp(state(th.live_text, th.warn), on));
        let controls_x = COL_R - if entry.removable { 128 } else { 88 };
        let rc = self.rc(COL_2, y + 5, controls_x - 8, y + 25);
        let ip = entry.ip.to_string();
        let (title, line) = match entry.name.is_empty() {
            true => (&ip, entry.status.clone()),
            false => (&entry.name, format!("{ip} | {}", entry.status)),
        };
        self.text(rc, title, Font::Bold, th.text_primary, DT_LEFT);
        let idle = if entry.ready { th.accent_text } else { th.text_secondary };
        let sub_color = idle.lerp(state(th.live_text, th.warn), on);
        let rc = self.rc(COL_2, y + 25, COL_2 + 14, y + 43);
        self.icon(rc, icon_size::SUB, transport_icon(entry.transport), sub_color);
        let rc = self.rc(COL_2 + 20, y + 25, controls_x - 8, y + 43);
        self.text(rc, &line, Font::Sub, sub_color, DT_LEFT);

        // The controls of the new state fade in while the colors move over.
        let rc = self.rc(controls_x, y + 8, COL_R - 8, y + ENTRY_H - 8);
        self.group(rc, fill, if entry.connected { on } else { 1.0 - on }, |p| {
            if entry.connected {
                let rc = p.rc(COL_R - 80, y + 8, COL_R - 48, y + 40);
                let act = HitAction::ToggleSourceMute(entry.ip);
                let (off, opacity) = swap(muted);
                let icon = if off { Icon::MicMuted } else { Icon::Mic };
                p.button(rc, p.mix(Tone::Neutral, Tone::Warn, muted, act), opacity, Some(icon), "", act);
                let rc = p.rc(COL_R - 40, y + 8, COL_R - 8, y + 40);
                p.icon_button(rc, Tone::Danger, Icon::Stop, HitAction::DisconnectSource(entry.ip));
            } else {
                let (act, rc) = (HitAction::ConnectPeer(entry.ip), p.entry_controls(y));
                let tone = if entry.ready { Tone::Primary } else { Tone::Neutral };
                p.button(rc, p.look(tone, act), 1.0, None, tr.btn_connect, act);
                if entry.removable {
                    let act = HitAction::ForgetPhone(entry.ip);
                    let rc = p.rc(controls_x, y + 8, controls_x + 32, y + 40);
                    let look = p.mix(Tone::Quiet, Tone::Danger, p.ui.anim.hover.get(act), act);
                    p.button(rc, look, 1.0, Some(Icon::Trash), "", act);
                }
            }
        });
    }

    unsafe fn audio_tab(&mut self) {
        let (tr, th) = (self.tr, self.th);

        // Buffer
        let side = self.help_card(74, 218, tr.pc_latency_title, HelpCard::Buffer);
        let target_ms = STATE.target_buffer_ms.load(Ordering::Relaxed);
        let rc = self.rc(COL_L, 86, COL_R, 114);
        self.text(rc, &format!("{target_ms} ms"), Font::Bold, th.accent_text, DT_RIGHT);
        let rc = self.rc(COL_L, 122, COL_R, 154);
        let labels = [tr.pc_preset_low, tr.pc_preset_balanced, tr.pc_preset_safe];
        let presets: [_; 3] = core::array::from_fn(|i| (None, labels[i], HitAction::SetBufferPreset(BUFFER_PRESETS[i])));
        let (pill, shown) = (self.ui.anim.preset_pill.value, self.ui.anim.preset_shown);
        let area = if side.help { self.rc(COL_L, 120, COL_R, 156) } else { rc };
        self.group(area, th.surface, side.opacity, |p| if side.help {
            p.about(area, tr.about_buffer);
        } else {
            p.segmented(rc, SMALL, pill, shown, &presets);
        });
        let frac = self.ui.anim.buf_anim.value;
        self.ui.buf_rect = self.slider(COL_L, 162, COL_R, 186, frac, DragSlider::BufferMs);
        let rc = self.rc(COL_L, 186, COL_R, 204);
        self.text(rc, "5 ms", Font::Sub, th.text_tertiary, DT_LEFT);
        self.text(rc, "150 ms", Font::Sub, th.text_tertiary, DT_RIGHT);

        // Processing
        let side = self.help_card(230, 510, tr.pc_audio_proc, HelpCard::Processing);
        let topic = |icon, label, about| Topic { icon, label, about };
        let pill = self.ui.anim.denoise_pill.value;
        let denoise = topic(Icon::WaveFilter, tr.pc_env_denoise, tr.about_denoise);
        self.segmented_row(274, true, denoise, side, pill, [
            (tr.label_off, HitAction::SetDenoiseLevel(0)),
            (tr.pc_denoise_bal, HitAction::SetDenoiseLevel(1)),
            (tr.pc_denoise_strong, HitAction::SetDenoiseLevel(2)),
        ]);
        let pos = self.ui.anim.sw_kb_suppress.value;
        let keyboard = topic(Icon::Keyboard, tr.pc_kb_suppress, tr.about_keyboard);
        self.toggle_row(314, false, keyboard, pos, HitAction::ToggleKeyboardSuppress, side);

        let gate = STATE.noise_gate_permille.load(Ordering::Relaxed);
        let frac = self.ui.anim.gate_anim.value;
        let on = (frac * 20.0).clamp(0.0, 1.0);
        self.row(354, false, topic(Icon::Gate, tr.pc_noise_gate, tr.about_gate), 60, None, side);
        let value = if gate == 0 { tr.label_off.to_string() } else { format!("{:.1}%", gate as f32 * 0.1) };
        let rc = self.rc(COL_R - HELP_W, 356, COL_R, 392);
        self.side(side, rc, tr.about_gate, |p| {
            p.text(rc, &value, Font::Bold, th.text_tertiary.lerp(th.accent_text, on), DT_RIGHT);
        });
        self.ui.gate_rect = self.slider(COL_L, 388, COL_R, 412, frac, DragSlider::NoiseGate);

        let pos = self.ui.anim.sw_limiter.value;
        let peak = topic(Icon::Limiter, tr.pc_peak_protect, tr.about_peak);
        self.toggle_row(422, false, peak, pos, HitAction::ToggleSoftLimiter, side);
        let pos = self.ui.anim.sw_ac3.value;
        let low_latency = topic(Icon::Bolt, tr.pc_low_lat_mode, tr.about_low_latency);
        self.toggle_row(462, false, low_latency, pos, HitAction::ToggleIAudioClient3, side);

        // Loopback test
        let side = self.help_card(522, 628, tr.pc_mic_test, HelpCard::Test);
        let rc = self.rc(COL_L, 564, COL_R, 624);
        self.group(rc, th.surface, side.opacity, |p| if side.help {
            p.topics(565, icon_size::ROW, COL_L + 32, [
                topic(Icon::Play, tr.pc_run_test, tr.about_test),
                topic(Icon::Sliders, tr.pc_sound_settings, tr.about_sound_settings),
            ]);
        } else {
            p.loopback_test();
        });
    }

    unsafe fn loopback_test(&mut self) {
        let (tr, th) = (self.tr, self.th);
        let rc = self.rc(COL_L, 580, COL_L + 148, 612);
        let act = HitAction::RunLoopbackProbe;
        self.button(rc, self.look(Tone::Primary, act), 1.0, Some(Icon::Play), tr.pc_run_test, act);
        let rc = self.rc(COL_L + 156, 580, COL_L + 188, 612);
        self.icon_button(rc, Tone::Neutral, Icon::Sliders, HitAction::OpenSoundCpl);
        let (msg, color) = if self.ui.probe_status.is_empty() {
            (tr.pc_test_hint.to_string(), th.text_tertiary)
        } else {
            (self.ui.probe_status.clone(), if self.ui.probe_ok { th.live_text } else { th.warn })
        };
        let rc = self.rc(COL_L + 200, 580, COL_R, 612);
        self.text(rc, &msg, Font::Sub, color, DT_LEFT);
    }

    unsafe fn settings_tab(&mut self) {
        let tr = self.tr;

        // General
        let side = self.help_card(74, 446, tr.pc_general, HelpCard::General);
        let topic = |icon, label, about| Topic { icon, label, about };
        let rc = self.rc(COL_R - 32, 86, COL_R, 114);
        let quit = HitAction::QuitApp;
        let look = self.mix(Tone::Neutral, Tone::Danger, self.ui.anim.hover.get(quit), quit);
        self.button(rc, look, 1.0, Some(Icon::Power), "", quit);

        let (name, host) = (self.ui.name_input.clone(), self.ui.net_info.hostname.clone());
        self.field_row(118, true, topic(Icon::Monitor, tr.pc_device_name, tr.about_name), side, TextField::DeviceName, &name, &host);

        let a = &self.ui.anim;
        let toggles = [
            (topic(Icon::AutoStart, tr.pc_startup, tr.about_startup), a.sw_boot.value, HitAction::ToggleStartOnBoot),
            (topic(Icon::TrayDock, tr.pc_start_min, tr.about_start_min), a.sw_min.value, HitAction::ToggleStartMinimized),
            (topic(Icon::WindowClose, tr.pc_tray_close, tr.about_tray_close), a.sw_tray_close.value, HitAction::ToggleTrayOnClose),
        ];
        for (i, (topic, pos, act)) in toggles.into_iter().enumerate() {
            self.toggle_row(158 + i as i32 * ROW_H, false, topic, pos, act, side);
        }

        let focused = self.ui.focus == TextField::Shortcut;
        let (value, placeholder) = match self.ui.cfg.mute_shortcut {
            _ if focused => (modifiers_label(self.ui.held_mods), tr.pc_press_keys),
            Some(keys) if self.ui.shortcut_taken => (format!("{keys} | {}", tr.pc_shortcut_taken), ""),
            Some(keys) => (keys.to_string(), ""),
            None => (String::new(), tr.label_off),
        };
        let shortcut = topic(Icon::MicMuted, tr.pc_mute_shortcut, tr.about_shortcut);
        self.field_row(278, false, shortcut, side, TextField::Shortcut, &value, placeholder);

        let pill = self.ui.anim.mode_pill.value;
        self.segmented_row(318, false, topic(Icon::Theme, tr.theme_section, ""), side, pill, [
            (tr.lang_auto, HitAction::SetTheme(ThemeMode::Auto)),
            (tr.theme_light, HitAction::SetTheme(ThemeMode::Light)),
            (tr.theme_dark, HitAction::SetTheme(ThemeMode::Dark)),
        ]);
        let pill = self.ui.anim.lang_pill.value;
        self.segmented_row(358, false, topic(Icon::Globe, tr.lang_section, ""), side, pill, [
            (tr.lang_auto, HitAction::SetLangPref(LangPref::Auto)),
            (tr.lang_ko, HitAction::SetLangPref(LangPref::Ko)),
            (tr.lang_en, HitAction::SetLangPref(LangPref::En)),
        ]);

        self.button_row(398, topic(Icon::Undo, tr.reset_title, tr.about_reset_pc), side, [(tr.reset_button, HitAction::ResetOptions)]);

        // About and updates
        let side = self.help_card(458, 630, tr.update_title, HelpCard::Update);
        self.update_row(502, side);
        let pos = self.ui.anim.sw_update.value;
        let auto = topic(Icon::Refresh, tr.update_auto, tr.about_auto_pc);
        self.toggle_row(542, false, auto, pos, HitAction::ToggleAutoUpdate, side);
        self.button_row(582, topic(Icon::Link, "GitHub", tr.about_links), side, [
            (tr.link_notes, HitAction::OpenPage(NOTES_URL)),
            (tr.link_report, HitAction::OpenPage(ISSUES_URL)),
        ]);
    }

    unsafe fn network_tab(&mut self) {
        let (tr, th) = (self.tr, self.th);
        let topic = |icon, label, about| Topic { icon, label, about };

        let side = self.help_card(74, 246, tr.pc_net_sec, HelpCard::Network);
        let pos = self.ui.anim.sw_reconnect.value;
        let reconnect = topic(Icon::Reconnect, tr.pc_auto_reconn, tr.about_reconnect);
        self.toggle_row(118, true, reconnect, pos, HitAction::ToggleAutoReconnect, side);
        let (mut port, pin) = (self.ui.port_input.clone(), self.ui.pin_input.clone());
        if self.ui.port_taken && self.ui.focus != TextField::UdpPort {
            port = format!("{port} | {}", tr.pc_shortcut_taken);
        }
        self.field_row(158, false, topic(Icon::Hash, tr.pc_port, tr.about_port), side, TextField::UdpPort, &port, "48765");
        self.field_row(198, false, topic(Icon::PinLock, tr.pc_pin_opt, tr.about_pin), side, TextField::SecurityPin, &pin, tr.label_off);

        // Addresses of this computer
        let interfaces: Vec<_> = self.ui.net_info.interfaces.iter().take(MAX_ADDRESSES).cloned().collect();
        let rows = interfaces.len().max(1) as i32;
        self.card(258, 302 + rows * 48 + 8, tr.mob_this_phone_ip);
        if interfaces.is_empty() {
            let rc = self.rc(COL_L, 302, COL_R, 342);
            self.text(rc, tr.mob_no_network, Font::Body, th.text_secondary, DT_LEFT);
        }
        let port = STATE.port.load(Ordering::Relaxed);
        for (i, iface) in interfaces.iter().enumerate() {
            let y = 302 + i as i32 * 48;
            let rc = self.rc(COL_L, y, COL_R, y + ROW_H);
            self.fill(rc, th.well, th.well, radius::SM);
            let rc = self.rc(COL_L + 5, y, COL_L + 35, y + ROW_H);
            self.icon(rc, icon_size::ROW, transport_icon(iface.kind), th.text_secondary);
            let rc = self.rc(COL_2, y, COL_R - SEG_W - 8, y + ROW_H);
            self.text(rc, &format!("{}:{port}", iface.ip), Font::Bold, th.text_primary, DT_LEFT);
            let rc = self.rc(COL_R - SEG_W, y, COL_R - 48, y + ROW_H);
            self.text(rc, &iface.adapter_name, Font::Sub, th.text_secondary, DT_LEFT);
            let act = HitAction::CopyAdapterIp(iface.ip);
            let copied = self.ui.anim.copied.get(iface.ip);
            let (done, opacity) = swap(copied);
            let rc = self.rc(COL_R - 40, y + 4, COL_R - 8, y + ROW_H - 4);
            let icon = if done { Icon::Check } else { Icon::Copy };
            self.button(rc, self.mix(Tone::Quiet, Tone::Live, copied, act), opacity, Some(icon), "", act);
        }
    }
}

fn link_stats(tr: &Strings, c: &ConnectedSourceInfo) -> String {
    let khz = c.sample_rate / 1000;
    match c.delay_us {
        0 => format!("{khz} kHz"),
        us => format!("{khz} kHz | {} {} ms", tr.delay, us.div_ceil(1000)),
    }
}

fn apply_slider_drag(ui: &mut UiState, which: DragSlider, x: i32) {
    match which {
        DragSlider::Volume => {
            let span = ui.vol_rect.w().max(1);
            let rel = (x - ui.vol_rect.x0).clamp(0, span);
            let pct = (((rel as u32) * 300) / (span as u32)).clamp(10, 300);
            STATE.gain_pct.store(pct, Ordering::Relaxed);
            ui.cfg.gain_pct = pct;
            ui.anim.vol_anim.snap(pct as f32 / 300.0);
        }
        DragSlider::BufferMs => {
            let span = ui.buf_rect.w().max(1);
            let rel = (x - ui.buf_rect.x0).clamp(0, span);
            let ms = 5 + (((rel as u32) * 145) / (span as u32));
            let snapped = ((ms + 2) / 5) * 5;
            set_target_buffer_ms(snapped);
            ui.cfg.target_buffer_ms = snapped;
            ui.anim.buf_anim.snap(snapped.saturating_sub(5) as f32 / 145.0);
        }
        DragSlider::NoiseGate => {
            let span = ui.gate_rect.w().max(1);
            let rel = (x - ui.gate_rect.x0).clamp(0, span);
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
            let port = ui.port_input.parse::<u16>().unwrap_or(0);
            if port > 0 && port != ui.cfg.port {
                if move_to_port(port) {
                    ui.cfg.port = port;
                    ui.cfg.save();
                    ui.show_toast(tr.toast_saved_port);
                } else {
                    ui.show_toast(tr.toast_port_taken.replace("{}", &port.to_string()));
                }
            }
        }
        TextField::SecurityPin => {
            let pin = ui.pin_input.parse::<u32>().unwrap_or(0);
            if pin != ui.cfg.pin {
                ui.cfg.pin = pin;
                set_pin(pin);
                ui.cfg.save();
                ui.show_toast(tr.toast_saved_net);
            }
        }
        TextField::DeviceName => {
            let mut typed = core::mem::take(&mut ui.name_input);
            typed.insert_str(ui.cursor.caret, &core::mem::take(&mut ui.composition));
            let name = normalize_device_name(&typed);
            let name = if name == ui.net_info.hostname { String::new() } else { name };
            if ui.cfg.device_name != name {
                ui.cfg.device_name = name;
                ui.cfg.save();
                set_local_name(ui.device_name());
                ui.show_toast(tr.toast_name_saved);
            }
        }
        TextField::ConnectIp | TextField::Shortcut | TextField::None => {}
    }
    ui.reset_fields();
}

fn connect_manual_ip(ui: &mut UiState) {
    let tr = ui.tr();
    let ip = ui.ip_input.split(':').next().unwrap_or("").parse::<Ipv4Addr>();
    let Some(ip) = ip.ok().filter(|ip| !ui.net_info.is_own(*ip)) else {
        ui.show_toast(tr.toast_invalid_ip);
        return;
    };
    ui.cfg.remember_peer(ip, "");
    ui.share_saved_phones();
    ui.ip_input.clear();
    send_connect_invite(ip, false);
    ui.show_toast(format!("{} ({ip})", tr.toast_invited));
}

/// Puts the options of `options` in the place of the current ones.
unsafe fn apply_options(hwnd: HWND, ui: &mut UiState, options: &AppConfig) {
    let before = core::mem::replace(&mut ui.cfg, AppConfig::default());
    ui.cfg = before.with_options(options);
    let cfg = &mut ui.cfg;
    if cfg.port != before.port && !move_to_port(cfg.port) {
        cfg.port = before.port;
    }
    let startup = |cfg: &AppConfig| (cfg.start_on_boot, cfg.start_minimized);
    if startup(cfg) != startup(&before) && set_windows_startup(cfg.start_on_boot, cfg.start_minimized).is_err() {
        cfg.start_on_boot = before.start_on_boot;
    }
    if cfg.pin != before.pin {
        set_pin(cfg.pin);
    }
    cfg.apply_sound();
    if cfg.use_iaudioclient3 != before.use_iaudioclient3 {
        STATE.device_switch_seq.fetch_add(1, Ordering::Release);
    }
    if cfg.lang != before.lang {
        ui.anim.page.relabel();
    }
    ui.refresh_palette();
    apply_window_theme(hwnd, ui.anim.theme.target(), ui.cfg.theme.is_dark(ui.os_dark));
    register_shortcut(hwnd, ui);
    ui.reset_fields();
    ui.save_options();
}

/// Handles a key for the caret, the selection or the clipboard. Returns whether the field changed.
unsafe fn take_edit_key(hwnd: HWND, key: usize) -> bool {
    const VK_SHIFT: i32 = 0x10;
    const VK_CONTROL: i32 = 0x11;
    const VK_MENU: i32 = 0x12;
    let held = |key| GetKeyState(key) < 0;
    // AltGr arrives as Ctrl and Alt, and types a letter.
    let command = u8::try_from(key).ok().filter(|_| held(VK_CONTROL) && !held(VK_MENU));
    let state = || UI.get().unwrap().lock().unwrap_or_else(|e| e.into_inner());
    if state().field().is_none() {
        return false;
    }
    // The clipboard waits for other programs, and Windows can call this window meanwhile. So the state is free then.
    let pasted = command.filter(|c| *c == b'V').and_then(|_| paste_from_clipboard(hwnd));
    let mut copied = None;
    {
        let mut ui = state();
        let Some((text, cursor, limits)) = ui.field() else { return false };
        match command {
            Some(b'A') => *cursor = Cursor::all(text),
            Some(b'C' | b'X') if cursor.selection().is_empty() => return false,
            Some(b'C') => copied = Some(text[cursor.selection()].to_string()),
            Some(b'X') => {
                copied = Some(text[cursor.selection()].to_string());
                cursor.delete(text);
            }
            Some(b'V') => {
                if !pasted.is_some_and(|pasted| cursor.insert(text, &pasted, limits)) {
                    return false;
                }
            }
            _ if cursor.key(text, key, held(VK_SHIFT)) => {}
            _ => return false,
        }
        ui.anim.caret_phase = 0.0;
    }
    if let Some(text) = copied {
        copy_to_clipboard(hwnd, &text);
    }
    true
}

/// Saves the focused field and leaves it. An IME composition in progress counts as typed text.
unsafe fn leave_text_field(hwnd: HWND, ui: &mut UiState) {
    if ui.focus == TextField::None {
        return;
    }
    commit_text_field(ui);
    let took_keys = ui.focus == TextField::Shortcut;
    ui.focus = TextField::None;
    if took_keys {
        register_shortcut(hwnd, ui);
    }
    ui.composition.clear();
    // The commit above already took the text, so the result string must not arrive again.
    ui.drop_ime_result = Imm::with(hwnd, |imm, himc| !imm.composition(himc).is_empty()).unwrap_or(false);
    if ui.drop_ime_result {
        PostMessageW(hwnd, WM_FINISH_IME, 0, 0);
    }
}

/// Six digits in the groups that both screens show.
fn code_text(code: u32) -> String {
    format!("{:03} {:03}", code / 1000, code % 1000)
}

/// Asks Windows for the shortcut, which fails when another program already has it.
unsafe fn register_shortcut(hwnd: HWND, ui: &mut UiState) -> bool {
    UnregisterHotKey(hwnd, HOTKEY_MUTE);
    let taken = ui.cfg.mute_shortcut.is_some_and(|s| RegisterHotKey(hwnd, HOTKEY_MUTE, s.mods | MOD_NOREPEAT, s.key) == 0);
    ui.shortcut_taken = taken;
    !taken
}

/// Handles a key while the shortcut field waits. Returns whether the field changed.
unsafe fn take_shortcut_key(hwnd: HWND, ui: &mut UiState, key: u32, down: bool) -> bool {
    if let Some(bit) = modifier_of(key) {
        ui.held_mods = if down { ui.held_mods | bit } else { ui.held_mods & !bit };
        return true;
    }
    let tr = ui.tr();
    let chosen = match key {
        _ if !down => return false,
        VK_ESCAPE => ui.cfg.mute_shortcut,
        VK_BACK | VK_DELETE if ui.held_mods == 0 => None,
        _ => match Shortcut::new(ui.held_mods, key) {
            Some(shortcut) => Some(shortcut),
            None => return false,
        },
    };
    let before = core::mem::replace(&mut ui.cfg.mute_shortcut, chosen);
    ui.focus = TextField::None;
    if !register_shortcut(hwnd, ui) && chosen != before {
        ui.cfg.mute_shortcut = before;
        register_shortcut(hwnd, ui);
        ui.show_toast(tr.toast_shortcut_taken);
    } else if chosen != before {
        ui.cfg.save();
        ui.show_toast(tr.toast_shortcut_saved);
    }
    true
}

unsafe fn toggle_mute(hwnd: HWND, ui: &mut UiState) {
    let next = !STATE.master_muted.load(Ordering::Relaxed);
    STATE.master_muted.store(next, Ordering::Relaxed);
    update_tray(hwnd, ui);
}

unsafe fn handle_mouse_down(hwnd: HWND, x: i32, y: i32) {
    let mut ui = UI.get().unwrap().lock().unwrap_or_else(|e| e.into_inner());
    let action_opt = ui.hit_zones.iter().find(|z| z.rect.contains(x, y)).map(|z| z.action);
    let prev_focus = ui.focus;

    if prev_focus != TextField::None && !matches!(action_opt, Some(HitAction::FocusField(f)) if f == prev_focus) {
        // What the field reports must not take the button away from under the pointer.
        let offer = ui.undo.take_if(|_| action_opt == Some(HitAction::Undo)).map(|undo| (ui.toast_msg.clone(), undo));
        leave_text_field(hwnd, &mut ui);
        if let Some((msg, undo)) = offer {
            ui.show_undo(&msg, undo);
        }
    }

    match action_opt {
        Some(HitAction::Drag(which)) => {
            ui.dragging = which;
            ui.pressed_action = None;
            apply_slider_drag(&mut ui, which, x);
            sync_timer_rate(hwnd, &mut ui, true);
            drop(ui);
            SetCapture(hwnd);
            InvalidateRect(hwnd, null(), 0);
        }
        Some(HitAction::FocusField(f)) => {
            ui.focus_field(f);
            if ui.composition.is_empty() {
                ui.field_press = Some(x);
                ui.field_drag = None;
                ui.selecting = true;
            } else {
                PostMessageW(hwnd, WM_FINISH_IME, 0, 0);
            }
            if f == TextField::Shortcut {
                // The keys go to the field, not to the action they stand for.
                UnregisterHotKey(hwnd, HOTKEY_MUTE);
                ui.held_mods = 0;
            }
            ui.pressed_action = None;
            sync_timer_rate(hwnd, &mut ui, true);
            drop(ui);
            SetCapture(hwnd);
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
        ui.selecting = false;
        let wd = ui.dragging != DragSlider::None;
        if wd {
            ui.dragging = DragSlider::None;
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
                let moved = t.index() - ui.tab.index();
                ui.anim.page.enter(moved);
                ui.tab = t;
                ui.anim.tab_pill.set_target(t.index());
                ui.anim.help = [Spring::control(0.0); HELP_CARDS];
            }
        }
        HitAction::ToggleHelp(card) => {
            let help = &mut ui.anim.help[card as usize];
            help.set_target(1.0 - help.target);
        }
        HitAction::SelectVirtualMicMode => {
            match ui.devices.iter().position(|d| d.is_virtual) {
                Some(index) => ui.choose_output(index),
                None => ui.show_toast(tr.toast_no_vmic),
            }
        }
        HitAction::SelectSpeakerMode => {
            if let Some(index) = ui.devices.iter().position(|d| !d.is_virtual) {
                ui.choose_output(index);
            }
        }
        HitAction::ChooseDevice => {
            let zone = ui.hit_zones.iter().find(|z| z.action == pressed).map(|z| z.rect);
            let (devices, current) = (ui.devices.clone(), STATE.selected_device_idx.load(Ordering::Relaxed));
            sync_timer_rate(hwnd, &mut ui, true);
            drop(ui);
            let names: Vec<_> = devices.iter().map(|d| d.name.as_str()).collect();
            if let Some(index) = zone.and_then(|rc| pick_from_menu(hwnd, rc, &names, current)) {
                let mut ui = UI.get().unwrap().lock().unwrap_or_else(|e| e.into_inner());
                // Windows may have added or removed devices while the menu was open.
                if let Some(index) = ui.devices.iter().position(|d| d.id == devices[index].id) {
                    ui.choose_output(index);
                }
                sync_timer_rate(hwnd, &mut ui, true);
            }
            InvalidateRect(hwnd, null(), 0);
            return;
        }
        HitAction::OpenSoundCpl => {
            // The console of this process is closed, so its handles must not be inherited.
            let mut cmd = Command::new("control.exe");
            cmd.args(["mmsys.cpl", ",1"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
            AllowSetForegroundWindow(ASFW_ANY);
            if cmd.spawn().is_err() {
                ui.show_toast(tr.toast_no_sound_settings);
            }
        }
        HitAction::ToggleMute => {
            toggle_mute(hwnd, &mut ui);
        }
        HitAction::DisconnectAll => {
            disconnect_all_sources();
            ui.connected_cache.clear();
            update_tray(hwnd, &mut ui);
        }
        HitAction::ToggleSourceMute(ip) => {
            toggle_source_mute(ip);
        }
        HitAction::DisconnectSource(ip) => {
            disconnect_source_by_ip(ip);
            update_tray(hwnd, &mut ui);
        }
        HitAction::ConnectManualIp => {
            connect_manual_ip(&mut ui);
        }
        HitAction::ConnectPeer(ip) => {
            let name = ui.phones_cache.iter().find(|p| p.ip == ip).map(|p| p.name.clone()).unwrap_or_default();
            ui.cfg.remember_peer(ip, &name);
            ui.share_saved_phones();
            send_connect_invite(ip, false);
            ui.show_toast(format!("{} ({ip})", tr.toast_invited));
        }
        HitAction::ForgetPhone(ip) => ui.forget_phone(ip),
        HitAction::TurnPage(delta) => {
            let (_, page, pages) = ui.shown_entries();
            ui.entry_page = (page as i32 + delta).rem_euclid(pages as i32) as usize;
        }
        HitAction::Undo => {
            match ui.undo.take() {
                Some(Undo::Phone { at, peer, was_last }) => ui.remember_phone(at, peer, was_last),
                Some(Undo::Options(options)) => apply_options(hwnd, &mut ui, &options),
                None => {}
            }
            ui.anim.toast.hide();
        }
        HitAction::ResetOptions => {
            let before = ui.cfg.clone();
            apply_options(hwnd, &mut ui, &AppConfig::default());
            let done = ui.tr().toast_reset;
            ui.show_undo(done, Undo::Options(Box::new(before)));
        }
        HitAction::OpenPage(url) => {
            sync_timer_rate(hwnd, &mut ui, true);
            drop(ui);
            open_page(hwnd, url);
            InvalidateRect(hwnd, null(), 0);
            return;
        }
        HitAction::RefreshDevices => {
            SetTimer(hwnd, TIMER_OUTPUTS, 1, null());
            let fresh = query_local_network();
            set_interface_broadcasts(&fresh.interfaces);
            ui.net_info = fresh;
            ui.phones_cache = list_discovered_phones();
            ui.anim.refresh_spin = core::f32::consts::TAU;
        }
        HitAction::SetBufferPreset(ms) => {
            set_target_buffer_ms(ms);
            ui.cfg.target_buffer_ms = ms;
            ui.save_options();
        }
        HitAction::SetDenoiseLevel(lvl) => {
            let v = lvl.min(2);
            ui.cfg.denoise_level = v;
            STATE.denoise_level.store(v, Ordering::Relaxed);
            ui.save_options();
        }
        HitAction::ToggleKeyboardSuppress => {
            let next = !ui.cfg.keyboard_suppress;
            ui.cfg.keyboard_suppress = next;
            STATE.keyboard_suppress.store(next, Ordering::Relaxed);
            ui.save_options();
        }
        HitAction::ToggleSoftLimiter => {
            let next = !ui.cfg.soft_limiter;
            ui.cfg.soft_limiter = next;
            STATE.soft_limiter.store(next, Ordering::Relaxed);
            ui.save_options();
        }
        HitAction::ToggleIAudioClient3 => {
            let next = !ui.cfg.use_iaudioclient3;
            ui.cfg.use_iaudioclient3 = next;
            STATE.use_iaudioclient3.store(next, Ordering::Relaxed);
            STATE.device_switch_seq.fetch_add(1, Ordering::Release);
            ui.save_options();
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
                    ui.save_options();
                }
                Err(e) => ui.show_toast(e),
            }
        }
        HitAction::ToggleStartMinimized => {
            let next = !ui.cfg.start_minimized;
            ui.cfg.start_minimized = next;
            if ui.cfg.start_on_boot { let _ = set_windows_startup(true, next); }
            ui.save_options();
        }
        HitAction::ToggleTrayOnClose => {
            ui.cfg.minimize_to_tray_on_close ^= true;
            ui.save_options();
        }
        HitAction::ToggleAutoReconnect => {
            ui.cfg.auto_reconnect ^= true;
            ui.save_options();
        }
        HitAction::SetTheme(mode) => {
            if ui.cfg.theme != mode {
                ui.cfg.theme = mode;
                ui.refresh_palette();
                ui.save_options();
                apply_window_theme(hwnd, ui.anim.theme.target(), mode.is_dark(ui.os_dark));
            }
        }
        HitAction::SetLangPref(pref) => {
            if ui.cfg.lang != pref {
                ui.cfg.lang = pref;
                ui.anim.page.relabel();
                ui.save_options();
            }
        }
        HitAction::Update => update::press(),
        HitAction::ToggleAutoUpdate => {
            ui.cfg.auto_update ^= true;
            ui.save_options();
        }
        HitAction::CopyAdapterIp(ip) => {
            let port = STATE.port.load(Ordering::Relaxed);
            let txt = format!("{ip}:{port}");
            ui.anim.copied_ip = Some(ip);
            ui.anim.copied_hold_sec = 1.6;
            sync_timer_rate(hwnd, &mut ui, true);
            drop(ui);
            copy_to_clipboard(hwnd, &txt);
            InvalidateRect(hwnd, null(), 0);
            return;
        }
        // Same messages as the system menu and Alt+F4, so the tray setting applies to all of them.
        HitAction::MinimizeWindow | HitAction::CloseWindow => {
            ui.hover_action = None;
            drop(ui);
            let close = pressed == HitAction::CloseWindow;
            let (msg, param) = if close { (WM_CLOSE, 0) } else { (WM_SYSCOMMAND, SC_MINIMIZE) };
            PostMessageW(hwnd, msg, param, 0);
            InvalidateRect(hwnd, null(), 0);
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

/// The app icon in gray, which the tray shows while the sound is muted.
unsafe fn muted_icon(size: i32) -> HICON {
    static mut CACHE: (i32, HICON) = (0, null_mut());
    if CACHE.0 == size {
        return CACHE.1;
    }
    if !CACHE.1.is_null() {
        DestroyIcon(CACHE.1);
    }
    let (mut color, mut mask) = (BackBuffer::EMPTY, BackBuffer::EMPTY);
    let mut icon = null_mut();
    if color.ensure(null_mut(), size, size) && mask.ensure(null_mut(), size, size) {
        let px = core::slice::from_raw_parts_mut(color.bits_ptr, (size * size) as usize);
        rasterize_badge(px, size as usize, BRAND_MUTED);
        core::ptr::write_bytes(mask.bits_ptr, 0, (size * size) as usize);
        GdiFlush();
        icon = CreateIconIndirect(&ICONINFO { fIcon: 1, xHotspot: 0, yHotspot: 0, hbmMask: mask.dib, hbmColor: color.dib });
    }
    color.destroy();
    mask.destroy();
    CACHE = (size, icon);
    icon
}

/// Draws the brand badge on `bg` with transparent corners, 4 x 4 samples per pixel like the icon file.
fn rasterize_badge(px: &mut [u32], size: usize, bg: Rgb) {
    const SS: usize = 4;
    let scale = BRAND_BOX / size as f32;
    for (i, p) in px.iter_mut().enumerate() {
        let (mut inside, mut mark) = (0u32, 0u32);
        for s in 0..SS * SS {
            let at = |cell: usize, sub: usize| (cell as f32 + (sub as f32 + 0.5) / SS as f32) * scale;
            let (x, y) = (at(i % size, s % SS), at(i / size, s / SS));
            if brand_badge_sdf(x, y) <= 0.0 {
                inside += 1;
                mark += (brand_mark_sdf(x, y) <= 0.0) as u32;
            }
        }
        let color = bg.lerp(BRAND_FG, mark as f32 / inside.max(1) as f32);
        *p = color.bgra() & 0x00FF_FFFF | (inside * 255 / (SS * SS) as u32) << 24;
    }
}

unsafe fn build_tray_data(hwnd: HWND, tip_text: &str) -> NOTIFYICONDATAW {
    let hinst = GetModuleHandleW(null());
    let size = icon_px(SM_CXSMICON, query_window_dpi(hwnd));
    let muted = STATE.master_muted.load(Ordering::Relaxed).then(|| muted_icon(size)).filter(|i| !i.is_null());
    let mut nid: NOTIFYICONDATAW = core::mem::zeroed();
    nid.cbSize = core::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = 1;
    nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    nid.uCallbackMessage = WM_TRAYICON;
    nid.hIcon = muted.unwrap_or_else(|| load_app_icon(hinst, size));
    let tip = wide(tip_text);
    let n = tip.len().min(nid.szTip.len());
    nid.szTip[..n].copy_from_slice(&tip[..n]);
    nid
}

/// Silent notification of Windows. A click on it opens the settings.
unsafe fn show_balloon(hwnd: HWND, title: &str, text: &str) {
    fn put(field: &mut [u16], text: &str) {
        let last = field.len() - 1;
        field[..last].iter_mut().zip(text.encode_utf16()).for_each(|(to, unit)| *to = unit);
    }
    let mut nid: NOTIFYICONDATAW = core::mem::zeroed();
    nid.cbSize = core::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = 1;
    nid.uFlags = NIF_INFO;
    nid.dwInfoFlags = NIIF_USER | NIIF_LARGE_ICON | NIIF_NOSOUND | NIIF_RESPECT_QUIET_TIME;
    nid.hBalloonIcon = load_app_icon(GetModuleHandleW(null()), icon_px(SM_CXICON, query_window_dpi(hwnd)));
    put(&mut nid.szInfoTitle, title);
    put(&mut nid.szInfo, text);
    Shell_NotifyIconW(NIM_MODIFY, &nid);
}

unsafe fn add_tray_icon(hwnd: HWND) {
    let nid = build_tray_data(hwnd, "Soundlink");
    Shell_NotifyIconW(NIM_ADD, &nid);
}

unsafe fn update_tray(hwnd: HWND, ui: &mut UiState) {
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
        g.anim.page.enter(0.0);
        g.anim.last_tick = Instant::now();
    }
    set_hires_timer(true);
    ShowWindow(hwnd, SW_SHOW);
    ShowWindow(hwnd, SW_RESTORE);
    SetForegroundWindow(hwnd);
    SetTimer(hwnd, TIMER_UI_REFRESH, TIMER_FAST_MS, null());
    InvalidateRect(hwnd, null(), 0);
}

unsafe fn show_settings(hwnd: HWND) {
    if let Ok(mut g) = UI.get().unwrap().lock() {
        g.tab = Tab::Settings;
        g.anim.tab_pill.snap(Tab::Settings.index());
    }
    show_from_tray(hwnd);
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
    for font in Font::ALL {
        let (px, weight) = (scale_dpi(font.px(), dpi), font.weight());
        let make = |face: &[u16]| CreateFontW(-px, 0, 0, 0, weight, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr());
        FONTS[font as usize] = [make(&faces[(weight == 600) as usize]), make(&faces[2])];
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if WM_TASKBAR_CREATED != 0 && msg == WM_TASKBAR_CREATED {
        add_tray_icon(hwnd);
        if let Ok(mut g) = UI.get().unwrap().lock() {
            g.anim.last_tray_sig = u32::MAX;
            update_tray(hwnd, &mut g);
        }
        return 0;
    }

    match msg {
        WM_CREATE => {
            WM_TASKBAR_CREATED = RegisterWindowMessageW(wide("TaskbarCreated").as_ptr());
            let dpi = query_window_dpi(hwnd);
            if let Ok(mut g) = UI.get().unwrap().lock() { g.anim.fast_timer = false; }
            set_window_icons(hwnd, dpi);
            scale_window(hwnd, dpi);
            add_tray_icon(hwnd);
            if let Ok(mut g) = UI.get().unwrap().lock() { register_shortcut(hwnd, &mut g); }
            SetTimer(hwnd, TIMER_UI_REFRESH, TIMER_IDLE_MS, null());
            0
        }
        WM_DPICHANGED => {
            let new_dpi = (wparam & 0xFFFF) as i32;
            if (MIN_DPI..=384).contains(&new_dpi) {
                set_window_icons(hwnd, new_dpi);
                scale_window(hwnd, new_dpi);
                if let Ok(mut g) = UI.get().unwrap().lock() {
                    g.anim.last_tray_sig = u32::MAX;
                    update_tray(hwnd, &mut g);
                }
            }
            0
        }
        // The resolution can change while the scale that Windows asks for stays the same.
        WM_DISPLAYCHANGE => {
            scale_window(hwnd, query_window_dpi(hwnd));
            0
        }
        WM_ERASEBKGND => 1,
        WM_NCCALCSIZE => 0,
        // -1 keeps Windows from drawing its own title bar over the header.
        WM_NCACTIVATE => DefWindowProcW(hwnd, msg, wparam, -1),
        WM_NCHITTEST => hit_test_header(hwnd, lparam),
        WM_NCLBUTTONDOWN => {
            if let Ok(mut g) = UI.get().unwrap().lock() { leave_text_field(hwnd, &mut g); }
            InvalidateRect(hwnd, null(), 0);
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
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
        // Sent once for every part of a device that comes or goes.
        WM_DEVICECHANGE => {
            if wparam == DBT_DEVNODES_CHANGED {
                SetTimer(hwnd, TIMER_OUTPUTS, OUTPUTS_SETTLE_MS, null());
            }
            1
        }
        // Devices can also be turned on and off in the sound settings of Windows.
        WM_SETFOCUS => {
            SetTimer(hwnd, TIMER_OUTPUTS, OUTPUTS_SETTLE_MS, null());
            0
        }
        WM_EXITSIZEMOVE => {
            let mut rc = RECT::new(0, 0, 0, 0);
            if GetWindowRect(hwnd, &mut rc) != 0 {
                if let Ok(mut g) = UI.get().unwrap().lock() {
                    g.cfg.window = Some((rc.left, rc.top));
                    g.cfg.save();
                }
            }
            0
        }
        WM_TIMER if wparam == TIMER_OUTPUTS => {
            KillTimer(hwnd, TIMER_OUTPUTS);
            let outputs = enumerate_output_devices();
            if UI.get().unwrap().lock().is_ok_and(|mut g| g.take_outputs(outputs)) {
                InvalidateRect(hwnd, null(), 0);
            }
            0
        }
        WM_TIMER => {
            if wparam == TIMER_UI_REFRESH {
                let mut need_paint = false;
                if let Ok(mut g) = UI.get().unwrap().lock() {
                    let fresh_conn = list_connected_sources();
                    let conn_changed = fresh_conn.len() != g.connected_cache.len()
                        || fresh_conn.iter().zip(g.connected_cache.iter()).any(|(a, b)| a.ip != b.ip || a.muted != b.muted || a.mode != b.mode || a.name != b.name);
                    g.connected_cache = fresh_conn;
                    update_tray(hwnd, &mut g);
                    let fresh_phones = list_discovered_phones();
                    let mut renamed = false;
                    for p in fresh_phones.iter().filter(|p| p.app_ready) {
                        renamed |= g.cfg.rename_peer(p.ip, &p.name);
                    }
                    if renamed { g.cfg.save(); }
                    let (pairing, notice) = { let mut l = links(); (l.pairing(), l.take_notice()) };
                    let paired = g.follow_pairing(pairing, notice);
                    update::follow(g.cfg.auto_update, g.anim.hidden_to_tray, !g.connected_cache.is_empty());
                    let updated = g.follow_update(hwnd, update::status());
                    let port_taken = is_port_taken();
                    if port_taken && !g.port_taken {
                        let text = g.tr().toast_port_taken.replace("{}", &g.cfg.port.to_string());
                        g.show_toast(text);
                    }
                    g.port_taken = port_taken;
                    if !g.anim.hidden_to_tray {
                        let active = g.step_animations();
                        if fresh_phones.len() != g.phones_cache.len()
                            || fresh_phones.iter().zip(g.phones_cache.iter()).any(|(a, b)| {
                                (a.ip, a.app_ready, a.saved, a.outdated, &a.name) != (b.ip, b.app_ready, b.saved, b.outdated, &b.name)
                            })
                        {
                            g.phones_cache = fresh_phones;
                            need_paint = true;
                        }
                        sync_timer_rate(hwnd, &mut g, active);
                        if active || conn_changed || paired || updated { need_paint = true; }
                    }
                }
                if need_paint { InvalidateRect(hwnd, null(), 0); }
                if update::is_replaced() {
                    DestroyWindow(hwnd);
                }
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

            let buffer = &mut *core::ptr::addr_of_mut!(BACKBUF);
            if buffer.ensure(hdc, cw, ch) {
                let slice = core::slice::from_raw_parts_mut(buffer.bits_ptr, (cw as usize) * (ch as usize));
                let mut cv = DibCanvas { px: slice, w: cw, h: ch };
                render_frame(buffer.mem_dc, &mut cv);
                BitBlt(hdc, 0, 0, cw, ch, buffer.mem_dc, 0, 0, SRCCOPY);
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
            let mut shape = IDC_ARROW;
            let mut redrawn = false;
            let mut need_track = false;
            if let Ok(mut g) = UI.get().unwrap().lock() {
                let next_act = g.hit_zones.iter().find(|z| z.rect.contains(x, y)).map(|z| z.action);
                shape = match next_act {
                    Some(HitAction::FocusField(field)) if field != TextField::Shortcut => IDC_IBEAM,
                    Some(_) => IDC_HAND,
                    None => IDC_ARROW,
                };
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
                if g.selecting && (wparam & 1) != 0 {
                    g.field_drag = Some(x);
                    redrawn = true;
                }
            }
            if need_track {
                let mut tme = TRACKMOUSEEVENT { cbSize: core::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                TrackMouseEvent(&mut tme);
            }
            if redrawn { InvalidateRect(hwnd, null(), 0); }
            SetCursor(LoadCursorW(null_mut(), shape));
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
                g.selecting = false;
                if g.dragging != DragSlider::None {
                    g.dragging = DragSlider::None;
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
        WM_HOTKEY => {
            if let Ok(mut g) = UI.get().unwrap().lock() {
                toggle_mute(hwnd, &mut g);
                if g.anim.hidden_to_tray || GetForegroundWindow() != hwnd {
                    let muted = STATE.master_muted.load(Ordering::Relaxed);
                    osd::show(&mut g, osd::Message::Muted(muted));
                } else {
                    sync_timer_rate(hwnd, &mut g, true);
                }
            }
            0
        }
        WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP if UI.get().unwrap().lock().is_ok_and(|g| g.focus == TextField::Shortcut) => {
            let down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
            // An input method hides the key behind its own code, but the scan code stays.
            let key = if wparam == VK_PROCESSKEY { MapVirtualKeyW((lparam >> 16) as u32 & 0xFF, MAPVK_VSC_TO_VK) } else { wparam as u32 };
            if let Ok(mut g) = UI.get().unwrap().lock() {
                if take_shortcut_key(hwnd, &mut g, key, down) {
                    sync_timer_rate(hwnd, &mut g, true);
                    InvalidateRect(hwnd, null(), 0);
                }
            }
            0
        }
        // Alt with a letter looks for a menu and beeps when there is none.
        WM_SYSCHAR if UI.get().unwrap().lock().is_ok_and(|g| g.focus == TextField::Shortcut) => 0,
        WM_KEYDOWN => {
            if take_edit_key(hwnd, wparam) {
                InvalidateRect(hwnd, null(), 0);
            }
            0
        }
        WM_CHAR => {
            let ch_u32 = wparam as u32;
            let mut dirty = false;
            if let Ok(mut g) = UI.get().unwrap().lock() {
                if !matches!(g.focus, TextField::None | TextField::Shortcut) {
                    g.anim.caret_phase = 0.0;
                    match ch_u32 {
                        8 => {
                            if let Some((text, cursor, _)) = g.field() { cursor.backspace(text); }
                            dirty = true;
                        }
                        13 => {
                            if g.focus == TextField::ConnectIp {
                                connect_manual_ip(&mut g);
                                g.focus = TextField::None;
                            } else {
                                leave_text_field(hwnd, &mut g);
                            }
                            sync_timer_rate(hwnd, &mut g, true);
                            dirty = true;
                        }
                        27 => {
                            g.reset_fields();
                            g.composition.clear();
                            g.focus = TextField::None;
                            dirty = true;
                        }
                        _ => {
                            if let Some(c) = g.decode_utf16(ch_u32 as u16) {
                                if let Some((text, cursor, limits)) = g.field() {
                                    dirty = cursor.insert(text, c.encode_utf8(&mut [0; 4]), limits);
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
        WM_IME_STARTCOMPOSITION => {
            if let Ok(mut g) = UI.get().unwrap().lock() {
                if let (TextField::DeviceName, Some((text, cursor, _))) = (g.focus, g.field()) { cursor.delete(text); }
            }
            0
        }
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
                    apply_window_theme(hwnd, g.anim.theme.target(), g.cfg.theme.is_dark(dark));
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
            } else if ev == NIN_BALLOONUSERCLICK {
                show_settings(hwnd);
            } else if ev == WM_RBUTTONUP {
                let tr = UI.get().and_then(|m| m.lock().ok()).map(|g| g.tr()).unwrap_or(strings(Lang::En));
                let mut pt = POINT { x: 0, y: 0 };
                GetCursorPos(&mut pt);
                let menu = CreatePopupMenu();
                AppendMenuW(menu, MF_STRING, ID_TRAY_SHOW, wide(tr.pc_tray_open).as_ptr());
                // In bold, because a click on the icon does the same.
                SetMenuDefaultItem(menu, ID_TRAY_SHOW as u32, 0);
                AppendMenuW(menu, MF_STRING, ID_TRAY_SETTINGS, wide(tr.tab_settings).as_ptr());
                AppendMenuW(menu, MF_SEPARATOR, 0, null());
                let m_txt = if STATE.master_muted.load(Ordering::Relaxed) { tr.btn_unmute } else { tr.btn_mute };
                let keys = UI.get().and_then(|m| m.lock().ok()).and_then(|g| g.cfg.mute_shortcut.filter(|_| !g.shortcut_taken));
                // Windows puts what follows the tab in the column for shortcuts.
                let m_txt = keys.map_or(m_txt.to_string(), |keys| format!("{m_txt}\t{keys}"));
                AppendMenuW(menu, MF_STRING, ID_TRAY_MUTE, wide(&m_txt).as_ptr());
                if !list_connected_sources().is_empty() {
                    AppendMenuW(menu, MF_STRING, ID_TRAY_DISCONNECT, wide(tr.pc_tray_disconnect).as_ptr());
                }
                AppendMenuW(menu, MF_SEPARATOR, 0, null());
                AppendMenuW(menu, MF_STRING, ID_TRAY_QUIT, wide(tr.btn_quit).as_ptr());
                SetForegroundWindow(hwnd);
                let cmd = TrackPopupMenu(menu, TPM_BOTTOMALIGN | TPM_LEFTALIGN | TPM_RETURNCMD, pt.x, pt.y, 0, hwnd, null()) as usize;
                DestroyMenu(menu);
                match cmd {
                    ID_TRAY_SHOW => show_from_tray(hwnd),
                    ID_TRAY_SETTINGS => show_settings(hwnd),
                    ID_TRAY_DISCONNECT => disconnect_all_sources(),
                    ID_TRAY_MUTE => {
                        if let Ok(mut g) = UI.get().unwrap().lock() { toggle_mute(hwnd, &mut g); }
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
            (*core::ptr::addr_of_mut!(BACKBUF)).destroy();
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

pub fn run_win32_gui(
    cfg: AppConfig, net_info: HostNetworkInfo, devices: Vec<WasapiEndpoint>, chosen_output: String, force_minimized: bool,
    updated: bool,
) {
    // After an update the window comes back as it was.
    let start_min = force_minimized || cfg.start_minimized && !updated;
    let ui = UiState::new(cfg, net_info, devices, chosen_output);
    let (init_colors, is_dark) = (ui.active_colors(), ui.cfg.theme.is_dark(ui.os_dark));
    let was = ui.cfg.window;
    let (x, y) = was.unwrap_or_default();
    let _ = UI.set(Mutex::new(ui));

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
            x,
            y,
            BASE_W,
            BASE_H,
            null_mut(),
            null_mut(),
            hinst,
            null_mut(),
        );
        if hwnd.is_null() { return; }
        extend_window_shadow(hwnd);
        let dpi = scale_window(hwnd, query_window_dpi(hwnd));
        let (x, y) = place_in(&work_area(hwnd), (scale_dpi(BASE_W, dpi), scale_dpi(BASE_H, dpi)), was);
        SetWindowPos(hwnd, null_mut(), x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        apply_window_theme(hwnd, init_colors, is_dark);

        if start_min { hide_to_tray(hwnd); } else { ShowWindow(hwnd, SW_SHOW); }
        if updated {
            if let Ok(mut g) = UI.get().unwrap().lock() {
                let done = Named(g.tr().update_done, Version::current()).to_string();
                if start_min { show_balloon(hwnd, "Soundlink", &done) } else { g.show_toast(done) }
            }
        }

        let mut msg: MSG = core::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
