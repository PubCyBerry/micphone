//! AudioRelay-inspired custom-drawn modern dark Win32 UI + System Tray (`Shell_NotifyIconW`).
//!
//! - Pure double-buffered Win32 GDI (`CreateCompatibleDC` + `RoundRect` + `CreateFontW` Segoe UI)
//! - Zero external UI frameworks, ~2 MB total RSS memory, 0.00% GUI CPU when minimized to tray
//! - Two tabs matching AudioRelay's workflow:
//!   1. `Player`: Output Mode (`Virtual Mic` vs `Speakers / Listen`), Active Stream & VU meter,
//!      Volume bar, and `Servers (Phones)` list with 1-click `Connect` over Tailscale/LAN/USB
//!   2. `Settings`: Latency / Buffer presets (`Low 10ms`, `Normal 25ms`, `Safe 60ms`), Network IPs,
//!      `Windows Sound Settings` shortcut (`mmsys.cpl`), and live WASAPI Virtual Mic Loopback Test

#![allow(non_snake_case, non_camel_case_types)]

use core::ffi::c_void;
use core::ptr::{null, null_mut};
use std::net::Ipv4Addr;
use std::process::Command;
use std::sync::atomic::Ordering;
use std::sync::{Mutex, OnceLock};

use crate::net::{
    client_connected, disconnect_active_client, list_discovered_phones, seed_tailscale_peers,
    send_connect_invite, set_target_buffer_ms, DiscoveredPhone, JITTER_RING, SAMPLE_RATE, STATE,
};
use crate::tailscale::{query_tailscale, TailscaleInfo};
use crate::wasapi::{probe_virtual_loopback, WasapiEndpoint};

type HWND = *mut c_void;
type HMENU = *mut c_void;
type HICON = *mut c_void;
type HBRUSH = *mut c_void;
type HPEN = *mut c_void;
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

const WM_CREATE: u32 = 0x0001;
const WM_DESTROY: u32 = 0x0002;
const WM_CLOSE: u32 = 0x0010;
const WM_PAINT: u32 = 0x000F;
const WM_ERASEBKGND: u32 = 0x0014;
const WM_TIMER: u32 = 0x0113;
const WM_LBUTTONDOWN: u32 = 0x0201;
const WM_MOUSEMOVE: u32 = 0x0200;
const WM_APP: u32 = 0x8000;
const WM_TRAYICON: u32 = WM_APP + 1;
const WM_SHOW_EXISTING: u32 = WM_APP + 2;
const WM_LBUTTONUP: u32 = 0x0202;
const WM_RBUTTONUP: u32 = 0x0205;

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
const PS_SOLID: i32 = 0;
const SRCCOPY: u32 = 0x00CC_0020;
const DT_SINGLELINE: u32 = 0x0020;
const DT_VCENTER: u32 = 0x0004;
const DT_CENTER: u32 = 0x0001;
const DT_LEFT: u32 = 0x0000;
const DT_RIGHT: u32 = 0x0002;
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

const WIN_W: i32 = 560;
const WIN_H: i32 = 540;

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
    fn FillRect(hDC: HDC, lprc: *const RECT, hbr: HBRUSH) -> i32;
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
    fn CloseClipboard() -> i32;
}

#[link(name = "gdi32")]
extern "system" {
    fn CreateSolidBrush(color: u32) -> HBRUSH;
    fn CreatePen(iStyle: i32, cWidth: i32, color: u32) -> HPEN;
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
    fn CreateCompatibleBitmap(hdc: HDC, cx: i32, cy: i32) -> HBITMAP;
    fn SelectObject(hdc: HDC, h: HGDIOBJ) -> HGDIOBJ;
    fn DeleteDC(hdc: HDC) -> i32;
    fn DeleteObject(ho: HGDIOBJ) -> i32;
    fn BitBlt(hdc: HDC, x: i32, y: i32, cx: i32, cy: i32, hdcSrc: HDC, x1: i32, y1: i32, rop: u32) -> i32;
    fn RoundRect(hdc: HDC, left: i32, top: i32, right: i32, bottom: i32, width: i32, height: i32) -> i32;
    fn SetBkMode(hdc: HDC, mode: i32) -> i32;
    fn SetTextColor(hdc: HDC, color: u32) -> u32;
}

#[link(name = "shell32")]
extern "system" {
    fn Shell_NotifyIconW(dwMessage: u32, lpData: *const NOTIFYICONDATAW) -> i32;
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Player,
    Settings,
}

#[derive(Clone, Copy)]
enum HitAction {
    SwitchTab(Tab),
    SelectVirtualMicMode,
    SelectSpeakerListenMode,
    CycleDevice(i32),
    OpenWindowsSoundCpl,
    ToggleMute,
    DisconnectClient,
    SetVolumeSlider,
    ConnectPhone(Ipv4Addr),
    RefreshPeers,
    CopyAddress,
    SetBufferPreset(u32),
    AdjustBuffer(i32),
    RunLoopbackProbe,
    HideToTray,
    QuitApp,
}

struct HitZone {
    rect: RECT,
    action: HitAction,
}

struct UiState {
    tab: Tab,
    ts_info: TailscaleInfo,
    devices: Vec<WasapiEndpoint>,
    phones_cache: Vec<DiscoveredPhone>,
    hit_zones: Vec<HitZone>,
    toast_msg: String,
    toast_ticks: u32,
    probe_status: String,
    dragging_volume: bool,
    vol_bar_rect: RECT,
}

static UI: OnceLock<Mutex<UiState>> = OnceLock::new();

static mut FONT_TITLE: HFONT = null_mut();
static mut FONT_SUB: HFONT = null_mut();
static mut FONT_BODY: HFONT = null_mut();
static mut FONT_BOLD: HFONT = null_mut();

#[inline]
const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

const COL_BG: u32 = rgb(11, 16, 27);
const COL_NAV: u32 = rgb(16, 23, 38);
const COL_CARD: u32 = rgb(20, 29, 47);
const COL_CARD_BORDER: u32 = rgb(38, 52, 79);
const COL_BTN: u32 = rgb(30, 42, 66);
const COL_ACCENT: u32 = rgb(16, 185, 129);
const COL_ACCENT_DARK: u32 = rgb(6, 95, 70);
const COL_BLUE: u32 = rgb(14, 165, 233);
const COL_WARN: u32 = rgb(245, 158, 11);
const COL_DANGER: u32 = rgb(220, 38, 38);
const COL_TEXT: u32 = rgb(241, 245, 249);
const COL_MUTED: u32 = rgb(148, 163, 184);

fn wide(s: &str) -> Vec<u16> {
    let mut v: Vec<u16> = s.encode_utf16().collect();
    v.push(0);
    v
}

unsafe fn draw_round_box(hdc: HDC, rc: RECT, fill: u32, border: u32, radius: i32) {
    let br = CreateSolidBrush(fill);
    let pen = CreatePen(PS_SOLID, 1, border);
    let old_br = SelectObject(hdc, br as HGDIOBJ);
    let old_pen = SelectObject(hdc, pen as HGDIOBJ);
    RoundRect(hdc, rc.left, rc.top, rc.right, rc.bottom, radius, radius);
    SelectObject(hdc, old_br);
    SelectObject(hdc, old_pen);
    DeleteObject(br as HGDIOBJ);
    DeleteObject(pen as HGDIOBJ);
}

unsafe fn draw_str(hdc: HDC, font: HFONT, color: u32, mut rc: RECT, text: &str, flags: u32) {
    SelectObject(hdc, font as HGDIOBJ);
    SetTextColor(hdc, color);
    let w: Vec<u16> = text.encode_utf16().collect();
    if !w.is_empty() {
        DrawTextW(hdc, w.as_ptr(), w.len() as i32, &mut rc, flags);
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

unsafe fn render_ui(hdc: HDC, client_rc: RECT) {
    let mut guard = match UI.get().unwrap().lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    guard.hit_zones.clear();

    // Background fill
    let bg_br = CreateSolidBrush(COL_BG);
    FillRect(hdc, &client_rc, bg_br);
    DeleteObject(bg_br as HGDIOBJ);
    SetBkMode(hdc, TRANSPARENT);

    let w = client_rc.right;

    // Top AudioRelay-style header + navigation tabs
    let nav_rc = RECT::new(0, 0, w, 58);
    let nav_br = CreateSolidBrush(COL_NAV);
    FillRect(hdc, &nav_rc, nav_br);
    DeleteObject(nav_br as HGDIOBJ);

    let logo_rc = RECT::new(18, 13, 50, 45);
    draw_round_box(hdc, logo_rc, COL_ACCENT, COL_ACCENT, 10);
    draw_str(hdc, FONT_TITLE, COL_BG, logo_rc, "M", DT_SINGLELINE | DT_CENTER | DT_VCENTER);
    draw_str(hdc, FONT_TITLE, COL_TEXT, RECT::new(60, 10, 230, 32), "MicPhone", DT_SINGLELINE | DT_LEFT);
    draw_str(
        hdc,
        FONT_SUB,
        COL_MUTED,
        RECT::new(60, 31, 250, 48),
        "Tailscale AudioRelay",
        DT_SINGLELINE | DT_LEFT,
    );

    let tab_player_rc = RECT::new(w - 290, 13, w - 188, 45);
    let tab_settings_rc = RECT::new(w - 180, 13, w - 82, 45);
    let tray_btn_rc = RECT::new(w - 74, 13, w - 16, 45);

    let is_player = guard.tab == Tab::Player;
    draw_round_box(
        hdc,
        tab_player_rc,
        if is_player { COL_ACCENT_DARK } else { COL_BTN },
        if is_player { COL_ACCENT } else { COL_CARD_BORDER },
        10,
    );
    draw_str(
        hdc,
        FONT_BOLD,
        COL_TEXT,
        tab_player_rc,
        "Player",
        DT_SINGLELINE | DT_CENTER | DT_VCENTER,
    );

    draw_round_box(
        hdc,
        tab_settings_rc,
        if !is_player { COL_ACCENT_DARK } else { COL_BTN },
        if !is_player { COL_ACCENT } else { COL_CARD_BORDER },
        10,
    );
    draw_str(
        hdc,
        FONT_BOLD,
        COL_TEXT,
        tab_settings_rc,
        "Settings",
        DT_SINGLELINE | DT_CENTER | DT_VCENTER,
    );

    draw_round_box(hdc, tray_btn_rc, COL_BTN, COL_CARD_BORDER, 10);
    draw_str(hdc, FONT_SUB, COL_MUTED, tray_btn_rc, "Tray", DT_SINGLELINE | DT_CENTER | DT_VCENTER);

    guard.hit_zones.push(HitZone {
        rect: tab_player_rc,
        action: HitAction::SwitchTab(Tab::Player),
    });
    guard.hit_zones.push(HitZone {
        rect: tab_settings_rc,
        action: HitAction::SwitchTab(Tab::Settings),
    });
    guard.hit_zones.push(HitZone {
        rect: tray_btn_rc,
        action: HitAction::HideToTray,
    });

    if guard.tab == Tab::Player {
        render_player_tab(hdc, &mut guard, w);
    } else {
        render_settings_tab(hdc, &mut guard, w);
    }

    if guard.toast_ticks > 0 && !guard.toast_msg.is_empty() {
        let tr = RECT::new(16, client_rc.bottom - 36, w - 16, client_rc.bottom - 10);
        draw_round_box(hdc, tr, COL_ACCENT_DARK, COL_ACCENT, 8);
        draw_str(
            hdc,
            FONT_SUB,
            COL_TEXT,
            tr,
            &guard.toast_msg,
            DT_SINGLELINE | DT_CENTER | DT_VCENTER,
        );
    }
}

unsafe fn render_player_tab(hdc: HDC, ui: &mut UiState, w: i32) {
    // 1. Audio Output Mode Card (AudioRelay: Virtual Mic vs Speakers/Listen)
    let out_card = RECT::new(16, 70, w - 16, 178);
    draw_round_box(hdc, out_card, COL_CARD, COL_CARD_BORDER, 14);
    draw_str(
        hdc,
        FONT_BOLD,
        COL_TEXT,
        RECT::new(30, 80, 260, 100),
        "Audio Output Mode",
        DT_SINGLELINE | DT_LEFT,
    );

    let sel_idx = STATE
        .selected_device_idx
        .load(Ordering::Relaxed)
        .min(ui.devices.len().saturating_sub(1));
    let cur_dev = ui.devices.get(sel_idx).cloned();
    let cur_is_virtual = cur_dev.as_ref().map(|d| d.is_virtual).unwrap_or(false);

    let btn_vmic = RECT::new(w - 280, 77, w - 184, 103);
    let btn_spk = RECT::new(w - 178, 77, w - 82, 103);
    let btn_cpl = RECT::new(w - 76, 77, w - 28, 103);

    draw_round_box(
        hdc,
        btn_vmic,
        if cur_is_virtual { COL_ACCENT_DARK } else { COL_BTN },
        if cur_is_virtual { COL_ACCENT } else { COL_CARD_BORDER },
        8,
    );
    draw_str(hdc, FONT_SUB, COL_TEXT, btn_vmic, "Virtual Mic", DT_SINGLELINE | DT_CENTER | DT_VCENTER);

    draw_round_box(
        hdc,
        btn_spk,
        if !cur_is_virtual { rgb(12, 74, 110) } else { COL_BTN },
        if !cur_is_virtual { COL_BLUE } else { COL_CARD_BORDER },
        8,
    );
    draw_str(hdc, FONT_SUB, COL_TEXT, btn_spk, "Speakers", DT_SINGLELINE | DT_CENTER | DT_VCENTER);

    draw_round_box(hdc, btn_cpl, COL_BTN, COL_CARD_BORDER, 8);
    draw_str(hdc, FONT_SUB, COL_MUTED, btn_cpl, "CPL", DT_SINGLELINE | DT_CENTER | DT_VCENTER);

    ui.hit_zones.push(HitZone {
        rect: btn_vmic,
        action: HitAction::SelectVirtualMicMode,
    });
    ui.hit_zones.push(HitZone {
        rect: btn_spk,
        action: HitAction::SelectSpeakerListenMode,
    });
    ui.hit_zones.push(HitZone {
        rect: btn_cpl,
        action: HitAction::OpenWindowsSoundCpl,
    });

    // Device picker row [<] [ Device Name ] [>]
    let prev_rc = RECT::new(30, 111, 60, 139);
    let dev_box = RECT::new(66, 111, w - 66, 139);
    let next_rc = RECT::new(w - 60, 111, w - 30, 139);
    draw_round_box(hdc, prev_rc, COL_BTN, COL_CARD_BORDER, 8);
    draw_str(hdc, FONT_BOLD, COL_TEXT, prev_rc, "<", DT_SINGLELINE | DT_CENTER | DT_VCENTER);
    draw_round_box(hdc, dev_box, COL_NAV, COL_CARD_BORDER, 8);
    let dev_title = cur_dev
        .as_ref()
        .map(|d| d.name.as_str())
        .unwrap_or("No output device");
    draw_str(
        hdc,
        FONT_BODY,
        COL_TEXT,
        RECT::new(dev_box.left + 10, dev_box.top, dev_box.right - 10, dev_box.bottom),
        dev_title,
        DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
    );
    draw_round_box(hdc, next_rc, COL_BTN, COL_CARD_BORDER, 8);
    draw_str(hdc, FONT_BOLD, COL_TEXT, next_rc, ">", DT_SINGLELINE | DT_CENTER | DT_VCENTER);

    ui.hit_zones.push(HitZone {
        rect: prev_rc,
        action: HitAction::CycleDevice(-1),
    });
    ui.hit_zones.push(HitZone {
        rect: next_rc,
        action: HitAction::CycleDevice(1),
    });

    let mic_hint = match cur_dev.and_then(|d| d.paired_mic_name) {
        Some(m) => format!("Discord / Zoom / Windows 입력 마이크:  {m}"),
        None => String::from("Listen mode (PC Speakers) — switch to Virtual Mic to use in Discord/Zoom"),
    };
    draw_str(
        hdc,
        FONT_SUB,
        if cur_is_virtual { COL_ACCENT } else { COL_BLUE },
        RECT::new(30, 147, w - 30, 170),
        &mic_hint,
        DT_SINGLELINE | DT_LEFT | DT_END_ELLIPSIS,
    );

    // 2. Active Session / Stream Card
    let stream_card = RECT::new(16, 188, w - 16, 326);
    draw_round_box(hdc, stream_card, COL_CARD, COL_CARD_BORDER, 14);

    let conn = client_connected();
    let muted = JITTER_RING.is_muted();
    if let Some((ip, _cport, cname, transport)) = &conn {
        let mode_str = match STATE.client_mode.load(Ordering::Relaxed) {
            1 => "48kHz PCM",
            2 => "24kHz ADPCM Eco",
            3 => "DTX Power-Save",
            4 => "Phone Muted",
            _ => "Connected",
        };
        let rtt_ms = (STATE.client_rtt_us.load(Ordering::Relaxed) as f32) / 1000.0;
        let hdr = if rtt_ms > 0.0 {
            format!("{cname} ({ip}) · {transport} · {mode_str} · {rtt_ms:.1} ms")
        } else {
            format!("{cname} ({ip}) · {transport} · {mode_str}")
        };
        draw_str(
            hdc,
            FONT_BOLD,
            COL_ACCENT,
            RECT::new(30, 198, w - 160, 220),
            &hdr,
            DT_SINGLELINE | DT_LEFT | DT_END_ELLIPSIS,
        );

        let stop_rc = RECT::new(w - 94, 196, w - 30, 222);
        draw_round_box(hdc, stop_rc, rgb(127, 29, 29), COL_DANGER, 8);
        draw_str(hdc, FONT_SUB, COL_TEXT, stop_rc, "Stop", DT_SINGLELINE | DT_CENTER | DT_VCENTER);
        ui.hit_zones.push(HitZone {
            rect: stop_rc,
            action: HitAction::DisconnectClient,
        });
    } else {
        let ts_ip = ui
            .ts_info
            .local_ip
            .map(|i| i.to_string())
            .unwrap_or_else(|| String::from("0.0.0.0"));
        let port = STATE.port.load(Ordering::Relaxed);
        let idle_txt = format!("Ready — Listening on {ts_ip}:{port}");
        draw_str(
            hdc,
            FONT_BOLD,
            COL_TEXT,
            RECT::new(30, 198, w - 110, 220),
            &idle_txt,
            DT_SINGLELINE | DT_LEFT,
        );
        let copy_rc = RECT::new(w - 98, 196, w - 30, 222);
        draw_round_box(hdc, copy_rc, COL_BTN, COL_CARD_BORDER, 8);
        draw_str(hdc, FONT_SUB, COL_TEXT, copy_rc, "Copy IP", DT_SINGLELINE | DT_CENTER | DT_VCENTER);
        ui.hit_zones.push(HitZone {
            rect: copy_rc,
            action: HitAction::CopyAddress,
        });
    }

    // Segmented VU Meter Bar
    let vu_box = RECT::new(30, 230, w - 30, 256);
    draw_round_box(hdc, vu_box, COL_NAV, COL_CARD_BORDER, 8);
    let permille = if muted {
        0
    } else {
        STATE.last_peak_permille.load(Ordering::Relaxed).min(1000)
    };
    let segs = 32;
    let inner_w = vu_box.right - vu_box.left - 12;
    let seg_w = (inner_w / segs) - 3;
    let lit = ((permille * (segs as u32)) / 1000) as i32;
    for s in 0..segs {
        let sx = vu_box.left + 6 + s * (seg_w + 3);
        let sr = RECT::new(sx, vu_box.top + 5, sx + seg_w, vu_box.bottom - 5);
        let col = if s >= lit {
            rgb(26, 36, 56)
        } else if s > 27 {
            COL_DANGER
        } else if s > 21 {
            COL_WARN
        } else {
            COL_ACCENT
        };
        let br = CreateSolidBrush(col);
        FillRect(hdc, &sr, br);
        DeleteObject(br as HGDIOBJ);
    }

    // Volume slider + Mute button + live stats
    let mute_rc = RECT::new(30, 268, 102, 296);
    draw_round_box(
        hdc,
        mute_rc,
        if muted { rgb(120, 53, 15) } else { COL_BTN },
        if muted { COL_WARN } else { COL_CARD_BORDER },
        8,
    );
    draw_str(
        hdc,
        FONT_BOLD,
        COL_TEXT,
        mute_rc,
        if muted { "Unmute" } else { "Mute" },
        DT_SINGLELINE | DT_CENTER | DT_VCENTER,
    );
    ui.hit_zones.push(HitZone {
        rect: mute_rc,
        action: HitAction::ToggleMute,
    });

    let gain_pct = STATE.gain_pct.load(Ordering::Relaxed);
    draw_str(
        hdc,
        FONT_SUB,
        COL_MUTED,
        RECT::new(114, 272, 166, 294),
        "Volume",
        DT_SINGLELINE | DT_LEFT,
    );
    let vol_rc = RECT::new(170, 276, w - 84, 288);
    ui.vol_bar_rect = RECT::new(vol_rc.left, vol_rc.top - 8, vol_rc.right, vol_rc.bottom + 8);
    draw_round_box(hdc, vol_rc, COL_NAV, COL_CARD_BORDER, 6);
    let fill_w = (((vol_rc.right - vol_rc.left) as u32) * gain_pct.min(300)) / 300;
    if fill_w > 4 {
        let vf = RECT::new(vol_rc.left, vol_rc.top, vol_rc.left + (fill_w as i32), vol_rc.bottom);
        draw_round_box(hdc, vf, COL_ACCENT, COL_ACCENT, 6);
    }
    ui.hit_zones.push(HitZone {
        rect: ui.vol_bar_rect,
        action: HitAction::SetVolumeSlider,
    });
    draw_str(
        hdc,
        FONT_BOLD,
        COL_TEXT,
        RECT::new(w - 78, 270, w - 30, 294),
        &format!("{gain_pct}%"),
        DT_SINGLELINE | DT_RIGHT | DT_VCENTER,
    );

    let buf_ms = (JITTER_RING.buffered_samples() * 1000) / (SAMPLE_RATE as usize);
    let target_ms = STATE.target_buffer_ms.load(Ordering::Relaxed);
    let rx = JITTER_RING.packets_received.load(Ordering::Relaxed);
    let lost = JITTER_RING.packets_lost.load(Ordering::Relaxed);
    let under = JITTER_RING.underruns.load(Ordering::Relaxed);
    draw_str(
        hdc,
        FONT_SUB,
        COL_MUTED,
        RECT::new(30, 302, w - 30, 320),
        &format!("Buffer: {buf_ms} / {target_ms} ms    |    Packets: {rx}    |    Lost: {lost}    |    Underruns: {under}"),
        DT_SINGLELINE | DT_LEFT,
    );

    // 3. AudioRelay-style Servers / Phones Card
    let srv_card = RECT::new(16, 336, w - 16, 488);
    draw_round_box(hdc, srv_card, COL_CARD, COL_CARD_BORDER, 14);
    draw_str(
        hdc,
        FONT_BOLD,
        COL_TEXT,
        RECT::new(30, 346, 300, 368),
        "Servers (Tailscale & LAN Phones)",
        DT_SINGLELINE | DT_LEFT,
    );

    let ref_rc = RECT::new(w - 98, 344, w - 30, 370);
    draw_round_box(hdc, ref_rc, COL_BTN, COL_CARD_BORDER, 8);
    draw_str(hdc, FONT_SUB, COL_TEXT, ref_rc, "Refresh", DT_SINGLELINE | DT_CENTER | DT_VCENTER);
    ui.hit_zones.push(HitZone {
        rect: ref_rc,
        action: HitAction::RefreshPeers,
    });

    if ui.phones_cache.is_empty() {
        draw_str(
            hdc,
            FONT_BODY,
            COL_MUTED,
            RECT::new(30, 386, w - 30, 430),
            "Open MicPhone on your phone (connected via Tailscale, Wi-Fi, or USB).",
            DT_SINGLELINE | DT_LEFT,
        );
    } else {
        for (idx, p) in ui.phones_cache.clone().iter().take(2).enumerate() {
            let ry = 378 + (idx as i32) * 50;
            let row = RECT::new(28, ry, w - 28, ry + 42);
            draw_round_box(hdc, row, COL_NAV, COL_CARD_BORDER, 10);

            let badge = if p.app_ready {
                "App Ready"
            } else if p.peer_online {
                "Tailscale Online"
            } else {
                "Offline"
            };
            let title = format!("{}   ·   {}   ({})", p.name, p.ip, p.transport);
            draw_str(
                hdc,
                FONT_BOLD,
                COL_TEXT,
                RECT::new(row.left + 12, row.top + 4, row.right - 108, row.top + 23),
                &title,
                DT_SINGLELINE | DT_LEFT | DT_END_ELLIPSIS,
            );
            draw_str(
                hdc,
                FONT_SUB,
                if p.app_ready { COL_ACCENT } else { COL_MUTED },
                RECT::new(row.left + 12, row.top + 22, row.right - 108, row.bottom - 3),
                badge,
                DT_SINGLELINE | DT_LEFT,
            );

            let cbtn = RECT::new(row.right - 92, row.top + 7, row.right - 10, row.bottom - 7);
            let is_cur = conn.as_ref().map(|c| c.0 == p.ip).unwrap_or(false);
            draw_round_box(
                hdc,
                cbtn,
                if is_cur { COL_ACCENT_DARK } else { COL_ACCENT },
                COL_ACCENT,
                8,
            );
            draw_str(
                hdc,
                FONT_BOLD,
                if is_cur { COL_TEXT } else { COL_BG },
                cbtn,
                if is_cur { "Active" } else { "Connect" },
                DT_SINGLELINE | DT_CENTER | DT_VCENTER,
            );
            if !is_cur {
                ui.hit_zones.push(HitZone {
                    rect: cbtn,
                    action: HitAction::ConnectPhone(p.ip),
                });
            }
        }
    }
}

unsafe fn render_settings_tab(hdc: HDC, ui: &mut UiState, w: i32) {
    // 1. Buffer & Latency Presets Card (AudioRelay Pro feature built-in free!)
    let lat_card = RECT::new(16, 70, w - 16, 198);
    draw_round_box(hdc, lat_card, COL_CARD, COL_CARD_BORDER, 14);
    let target_ms = STATE.target_buffer_ms.load(Ordering::Relaxed);
    draw_str(
        hdc,
        FONT_BOLD,
        COL_TEXT,
        RECT::new(30, 82, 340, 104),
        &format!("Audio Buffer & Latency   ({target_ms} ms)"),
        DT_SINGLELINE | DT_LEFT,
    );

    let presets: [(u32, &str); 3] = [
        (10, "Low (10 ms)"),
        (25, "Normal (25 ms)"),
        (60, "Safe (60 ms)"),
    ];
    for (i, (ms, label)) in presets.iter().enumerate() {
        let bx = 30 + (i as i32) * 162;
        let rc = RECT::new(bx, 112, bx + 150, 144);
        let active = target_ms == *ms;
        draw_round_box(
            hdc,
            rc,
            if active { COL_ACCENT_DARK } else { COL_BTN },
            if active { COL_ACCENT } else { COL_CARD_BORDER },
            8,
        );
        draw_str(hdc, FONT_BOLD, COL_TEXT, rc, label, DT_SINGLELINE | DT_CENTER | DT_VCENTER);
        ui.hit_zones.push(HitZone {
            rect: rc,
            action: HitAction::SetBufferPreset(*ms),
        });
    }

    let b_minus = RECT::new(30, 154, 120, 182);
    let b_plus = RECT::new(130, 154, 220, 182);
    draw_round_box(hdc, b_minus, COL_BTN, COL_CARD_BORDER, 8);
    draw_str(hdc, FONT_SUB, COL_TEXT, b_minus, "- 5 ms", DT_SINGLELINE | DT_CENTER | DT_VCENTER);
    draw_round_box(hdc, b_plus, COL_BTN, COL_CARD_BORDER, 8);
    draw_str(hdc, FONT_SUB, COL_TEXT, b_plus, "+ 5 ms", DT_SINGLELINE | DT_CENTER | DT_VCENTER);
    ui.hit_zones.push(HitZone {
        rect: b_minus,
        action: HitAction::AdjustBuffer(-5),
    });
    ui.hit_zones.push(HitZone {
        rect: b_plus,
        action: HitAction::AdjustBuffer(5),
    });
    draw_str(
        hdc,
        FONT_SUB,
        COL_MUTED,
        RECT::new(234, 158, w - 30, 180),
        "Lower = less delay; Higher = absorbs weak 5G jitter",
        DT_SINGLELINE | DT_LEFT,
    );

    // 2. Network & Addresses Card
    let net_card = RECT::new(16, 210, w - 16, 336);
    draw_round_box(hdc, net_card, COL_CARD, COL_CARD_BORDER, 14);
    draw_str(
        hdc,
        FONT_BOLD,
        COL_TEXT,
        RECT::new(30, 222, 320, 244),
        "PC Network Addresses (UDP)",
        DT_SINGLELINE | DT_LEFT,
    );
    let port = STATE.port.load(Ordering::Relaxed);
    let pin = STATE.pin.load(Ordering::Relaxed);
    let ts_txt = match ui.ts_info.local_ip {
        Some(ip) => format!("Tailscale IP:    {ip}:{port}   (Host: {})", ui.ts_info.hostname),
        None => String::from("Tailscale IP:    Not connected"),
    };
    let lan_txt = match ui.ts_info.lan_ip {
        Some(ip) => format!("Wi-Fi / LAN IP:  {ip}:{port}"),
        None => String::from("Wi-Fi / LAN IP:  --"),
    };
    let pin_txt = if pin > 0 {
        format!("Security PIN:    {pin}")
    } else {
        String::from("Security PIN:    Disabled (Protected by Tailscale WireGuard)")
    };
    draw_str(hdc, FONT_BODY, COL_ACCENT, RECT::new(30, 250, w - 120, 272), &ts_txt, DT_SINGLELINE | DT_LEFT);
    draw_str(hdc, FONT_BODY, COL_TEXT, RECT::new(30, 276, w - 120, 298), &lan_txt, DT_SINGLELINE | DT_LEFT);
    draw_str(hdc, FONT_SUB, COL_MUTED, RECT::new(30, 302, w - 120, 324), &pin_txt, DT_SINGLELINE | DT_LEFT);

    let cp_btn = RECT::new(w - 116, 248, w - 30, 282);
    draw_round_box(hdc, cp_btn, COL_BTN, COL_CARD_BORDER, 8);
    draw_str(hdc, FONT_SUB, COL_TEXT, cp_btn, "Copy IP", DT_SINGLELINE | DT_CENTER | DT_VCENTER);
    ui.hit_zones.push(HitZone {
        rect: cp_btn,
        action: HitAction::CopyAddress,
    });

    // 3. Virtual Mic Diagnostics & App Actions Card
    let diag_card = RECT::new(16, 348, w - 16, 484);
    draw_round_box(hdc, diag_card, COL_CARD, COL_CARD_BORDER, 14);
    draw_str(
        hdc,
        FONT_BOLD,
        COL_TEXT,
        RECT::new(30, 360, 380, 382),
        "Virtual Microphone & Engine",
        DT_SINGLELINE | DT_LEFT,
    );
    draw_str(
        hdc,
        FONT_SUB,
        COL_MUTED,
        RECT::new(30, 384, w - 30, 404),
        "Engine: Zero-Dep Rust + x86_64 SSE2 Assembly + Event-Driven WASAPI Pro Audio",
        DT_SINGLELINE | DT_LEFT,
    );

    let probe_rc = RECT::new(30, 414, 210, 446);
    let cpl2_rc = RECT::new(220, 414, 390, 446);
    let quit_rc = RECT::new(w - 120, 414, w - 30, 446);
    draw_round_box(hdc, probe_rc, COL_ACCENT_DARK, COL_ACCENT, 8);
    draw_str(hdc, FONT_BOLD, COL_TEXT, probe_rc, "Test Virtual Mic", DT_SINGLELINE | DT_CENTER | DT_VCENTER);
    draw_round_box(hdc, cpl2_rc, COL_BTN, COL_CARD_BORDER, 8);
    draw_str(hdc, FONT_SUB, COL_TEXT, cpl2_rc, "Windows Recording CPL", DT_SINGLELINE | DT_CENTER | DT_VCENTER);
    draw_round_box(hdc, quit_rc, rgb(127, 29, 29), COL_DANGER, 8);
    draw_str(hdc, FONT_BOLD, COL_TEXT, quit_rc, "Quit App", DT_SINGLELINE | DT_CENTER | DT_VCENTER);

    ui.hit_zones.push(HitZone {
        rect: probe_rc,
        action: HitAction::RunLoopbackProbe,
    });
    ui.hit_zones.push(HitZone {
        rect: cpl2_rc,
        action: HitAction::OpenWindowsSoundCpl,
    });
    ui.hit_zones.push(HitZone {
        rect: quit_rc,
        action: HitAction::QuitApp,
    });

    if !ui.probe_status.is_empty() {
        draw_str(
            hdc,
            FONT_SUB,
            COL_ACCENT,
            RECT::new(30, 454, w - 30, 476),
            &ui.probe_status,
            DT_SINGLELINE | DT_LEFT | DT_END_ELLIPSIS,
        );
    }
}

unsafe fn set_volume_from_mouse(x: i32, vol_rc: RECT) {
    let span = (vol_rc.right - vol_rc.left).max(1);
    let rel = (x - vol_rc.left).clamp(0, span);
    let pct = (((rel as u32) * 300) / (span as u32)).clamp(10, 300);
    STATE.gain_pct.store(pct, Ordering::Relaxed);
}

unsafe fn handle_click(hwnd: HWND, x: i32, y: i32) {
    let (action_opt, vol_rc) = {
        let guard = match UI.get().unwrap().lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        let found = guard
            .hit_zones
            .iter()
            .find(|z| z.rect.contains(x, y))
            .map(|z| z.action);
        (found, guard.vol_bar_rect)
    };

    let Some(action) = action_opt else {
        return;
    };

    let mut guard = match UI.get().unwrap().lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };

    match action {
        HitAction::SwitchTab(t) => guard.tab = t,
        HitAction::SelectVirtualMicMode => {
            if let Some((idx, _)) = guard.devices.iter().enumerate().find(|(_, d)| d.is_virtual) {
                STATE.selected_device_idx.store(idx, Ordering::Relaxed);
                STATE.device_switch_seq.fetch_add(1, Ordering::Release);
                guard.toast_msg = String::from("Switched output to Virtual Microphone");
                guard.toast_ticks = 18;
            } else {
                guard.toast_msg = String::from("No virtual audio cable installed (install VB-CABLE)");
                guard.toast_ticks = 25;
            }
        }
        HitAction::SelectSpeakerListenMode => {
            if let Some((idx, d)) = guard.devices.iter().enumerate().find(|(_, d)| !d.is_virtual) {
                STATE.selected_device_idx.store(idx, Ordering::Relaxed);
                STATE.device_switch_seq.fetch_add(1, Ordering::Release);
                guard.toast_msg = format!("Listening on {}", d.name);
                guard.toast_ticks = 18;
            }
        }
        HitAction::CycleDevice(delta) => {
            let n = guard.devices.len();
            if n > 0 {
                let cur = STATE.selected_device_idx.load(Ordering::Relaxed) as isize;
                let next = (cur + (delta as isize)).rem_euclid(n as isize) as usize;
                STATE.selected_device_idx.store(next, Ordering::Relaxed);
                STATE.device_switch_seq.fetch_add(1, Ordering::Release);
            }
        }
        HitAction::OpenWindowsSoundCpl => {
            let _ = Command::new("control.exe")
                .args(["mmsys.cpl", ",1"])
                .spawn();
        }
        HitAction::ToggleMute => {
            JITTER_RING.set_muted(!JITTER_RING.is_muted());
        }
        HitAction::DisconnectClient => {
            disconnect_active_client();
            guard.toast_msg = String::from("Disconnected phone stream");
            guard.toast_ticks = 15;
        }
        HitAction::SetVolumeSlider => {
            guard.dragging_volume = true;
            set_volume_from_mouse(x, vol_rc);
        }
        HitAction::ConnectPhone(ip) => {
            let host = guard.ts_info.hostname.clone();
            send_connect_invite(ip, &host);
            guard.toast_msg = format!("Sent connection invite to {ip}...");
            guard.toast_ticks = 22;
        }
        HitAction::RefreshPeers => {
            let fresh = query_tailscale();
            seed_tailscale_peers(&fresh.peers);
            guard.ts_info = fresh;
            guard.phones_cache = list_discovered_phones();
            guard.toast_msg = String::from("Refreshed Tailscale & LAN devices");
            guard.toast_ticks = 14;
        }
        HitAction::CopyAddress => {
            let port = STATE.port.load(Ordering::Relaxed);
            let addr = match guard.ts_info.local_ip.or(guard.ts_info.lan_ip) {
                Some(ip) => format!("{ip}:{port}"),
                None => format!("127.0.0.1:{port}"),
            };
            copy_to_clipboard(hwnd, &addr);
            guard.toast_msg = format!("Copied {addr} to clipboard");
            guard.toast_ticks = 18;
        }
        HitAction::SetBufferPreset(ms) => {
            set_target_buffer_ms(ms);
        }
        HitAction::AdjustBuffer(delta) => {
            let cur = STATE.target_buffer_ms.load(Ordering::Relaxed) as i32;
            set_target_buffer_ms((cur + delta).clamp(10, 150) as u32);
        }
        HitAction::RunLoopbackProbe => {
            let idx = STATE
                .selected_device_idx
                .load(Ordering::Relaxed)
                .min(guard.devices.len().saturating_sub(1));
            if let Some(dev) = guard.devices.get(idx).cloned() {
                if let (Some(mid), Some(mname)) = (dev.paired_mic_id, dev.paired_mic_name) {
                    drop(guard);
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
                    guard.probe_status = String::from("Select a Virtual Mic output first to test loopback.");
                }
            }
        }
        HitAction::HideToTray => {
            drop(guard);
            hide_to_tray(hwnd);
            return;
        }
        HitAction::QuitApp => {
            drop(guard);
            DestroyWindow(hwnd);
            return;
        }
    }

    drop(guard);
    InvalidateRect(hwnd, null(), 0);
}

unsafe fn add_tray_icon(hwnd: HWND) {
    let mut nid: NOTIFYICONDATAW = core::mem::zeroed();
    nid.cbSize = core::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = 1;
    nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    nid.uCallbackMessage = WM_TRAYICON;
    nid.hIcon = LoadIconW(null_mut(), IDI_APPLICATION);
    let tip = wide("MicPhone Receiver (Tailscale AudioRelay)");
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
    SetTimer(hwnd, TIMER_UI_REFRESH, 75, null());
    InvalidateRect(hwnd, null(), 0);
}

unsafe fn hide_to_tray(hwnd: HWND) {
    KillTimer(hwnd, TIMER_UI_REFRESH);
    ShowWindow(hwnd, SW_HIDE);
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_CREATE => {
            let face = wide("Segoe UI");
            FONT_TITLE = CreateFontW(-19, 0, 0, 0, 700, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr());
            FONT_BOLD = CreateFontW(-14, 0, 0, 0, 600, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr());
            FONT_BODY = CreateFontW(-14, 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr());
            FONT_SUB = CreateFontW(-12, 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr());
            add_tray_icon(hwnd);
            SetTimer(hwnd, TIMER_UI_REFRESH, 75, null());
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
            let mut rc = RECT::new(0, 0, WIN_W, WIN_H);
            GetClientRect(hwnd, &mut rc);
            let cw = rc.right - rc.left;
            let ch = rc.bottom - rc.top;

            // Double-buffered GDI paint -> zero flicker!
            let mem_dc = CreateCompatibleDC(hdc);
            let mem_bmp = CreateCompatibleBitmap(hdc, cw, ch);
            let old_bmp = SelectObject(mem_dc, mem_bmp as HGDIOBJ);

            render_ui(mem_dc, rc);
            BitBlt(hdc, 0, 0, cw, ch, mem_dc, 0, 0, SRCCOPY);

            SelectObject(mem_dc, old_bmp);
            DeleteObject(mem_bmp as HGDIOBJ);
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
            let mut dragging = false;
            let mut vol_rc = RECT::new(0, 0, 0, 0);
            if let Ok(g) = UI.get().unwrap().lock() {
                over_zone = g.hit_zones.iter().any(|z| z.rect.contains(x, y));
                dragging = g.dragging_volume && (wparam & 1) != 0;
                vol_rc = g.vol_bar_rect;
            }
            if dragging {
                set_volume_from_mouse(x, vol_rc);
                InvalidateRect(hwnd, null(), 0);
            }
            SetCursor(LoadCursorW(
                null_mut(),
                if over_zone { IDC_HAND } else { IDC_ARROW },
            ));
            0
        }
        WM_LBUTTONUP => {
            if let Ok(mut g) = UI.get().unwrap().lock() {
                g.dragging_volume = false;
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
            hide_to_tray(hwnd);
            0
        }
        WM_SHOW_EXISTING => {
            show_from_tray(hwnd);
            0
        }
        WM_DESTROY => {
            KillTimer(hwnd, TIMER_UI_REFRESH);
            remove_tray_icon(hwnd);
            for f in [FONT_TITLE, FONT_BOLD, FONT_BODY, FONT_SUB] {
                if !f.is_null() {
                    DeleteObject(f as HGDIOBJ);
                }
            }
            STATE.running.store(false, Ordering::Release);
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn enable_win10_per_monitor_dpi_v2() {
    let u32_mod = LoadLibraryA(b"user32.dll\0".as_ptr());
    if !u32_mod.is_null() {
        let p = GetProcAddress(u32_mod, b"SetProcessDpiAwarenessContext\0".as_ptr());
        if !p.is_null() {
            type FnSetDpiCtx = unsafe extern "system" fn(isize) -> i32;
            let f: FnSetDpiCtx = core::mem::transmute(p);
            // DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2 = -4 (Windows 10 1703+)
            let _ = f(-4);
        }
    }
}

unsafe fn apply_win10_dark_frame_and_corners(hwnd: HWND) {
    let dwm = LoadLibraryA(b"dwmapi.dll\0".as_ptr());
    if !dwm.is_null() {
        let p = GetProcAddress(dwm, b"DwmSetWindowAttribute\0".as_ptr());
        if !p.is_null() {
            type FnDwmSetAttr = unsafe extern "system" fn(HWND, u32, *const c_void, u32) -> i32;
            let set_attr: FnDwmSetAttr = core::mem::transmute(p);
            let dark_on: i32 = 1;
            // DWMWA_USE_IMMERSIVE_DARK_MODE = 20 (Windows 10 2004+ & Windows 11)
            let _ = set_attr(hwnd, 20, (&dark_on as *const i32).cast(), 4);
            // DWMWA_WINDOW_CORNER_PREFERENCE = 33, DWMWCP_ROUND = 2 (Windows 11 graceful no-op on Win10)
            let round_pref: i32 = 2;
            let _ = set_attr(hwnd, 33, (&round_pref as *const i32).cast(), 4);
        }
    }
}

pub fn focus_existing_instance() -> bool {
    unsafe {
        let cls = wide("MicPhoneNativeWin32ClassV2");
        let existing = FindWindowW(cls.as_ptr(), null());
        if !existing.is_null() {
            PostMessageW(existing, WM_SHOW_EXISTING, 0, 0);
            SetForegroundWindow(existing);
            return true;
        }
        false
    }
}

pub fn run_win32_gui(ts_info: TailscaleInfo, devices: Vec<WasapiEndpoint>, start_minimized: bool) {
    seed_tailscale_peers(&ts_info.peers);
    let initial_phones = list_discovered_phones();
    let _ = UI.set(Mutex::new(UiState {
        tab: Tab::Player,
        ts_info,
        devices,
        phones_cache: initial_phones,
        hit_zones: Vec::with_capacity(24),
        toast_msg: String::new(),
        toast_ticks: 0,
        probe_status: String::new(),
        dragging_volume: false,
        vol_bar_rect: RECT::new(0, 0, 0, 0),
    }));

    unsafe {
        let _ = FreeConsole();
        enable_win10_per_monitor_dpi_v2();
        let hinst = GetModuleHandleW(null());
        let cls_name = wide("MicPhoneNativeWin32ClassV2");

        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: wnd_proc,
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: LoadIconW(null_mut(), IDI_APPLICATION),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: null_mut(),
            lpszMenuName: null(),
            lpszClassName: cls_name.as_ptr(),
        };
        RegisterClassW(&wc);

        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        let hwnd = CreateWindowExW(
            0,
            cls_name.as_ptr(),
            wide("MicPhone — Tailscale Wireless Mic").as_ptr(),
            style,
            160,
            130,
            WIN_W,
            WIN_H,
            null_mut(),
            null_mut(),
            hinst,
            null_mut(),
        );
        if hwnd.is_null() {
            return;
        }
        apply_win10_dark_frame_and_corners(hwnd);

        if start_minimized {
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
