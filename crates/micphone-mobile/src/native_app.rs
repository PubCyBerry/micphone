//! 100% Pure Rust + AArch64 NEON Modern AudioRelay-Style `ANativeActivity` for Android 13+ (`arm64-v8a`).
//!
//! - Zero Java, zero Kotlin, zero C/C++, zero `classes.dex` (`android:hasCode="false"`)
//! - Real anti-aliased Android Roboto typography via our zero-dep TrueType rasterizer (`ttf.rs`)
//! - Smooth SDF anti-aliased cards, pill toggle switches, touch-draggable sliders, and 3-tab bottom bar
//! - Pure IP-based universal networking (Wi-Fi LAN, USB Tethering, VPN/Tailscale, or any IPv4)
//! - Kernel `epoll`-backed `ALooper_pollOnce(-1)` when screen is OFF -> 0.00% UI CPU

#![cfg(target_os = "android")]
#![allow(non_camel_case_types, non_snake_case)]

use core::ffi::c_void;
use core::ptr::{null, null_mut};
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Condvar, Mutex, OnceLock};
use std::thread;

use crate::font_renderer::{rgba, FrameCanvas, UiRect};
use crate::ttf::TtfFont;
use crate::{
    poll_discovery_internal, read_telemetry_internal, set_dtx_enabled_internal,
    set_gain_and_gate_internal, set_muted_internal, start_discovery_internal, start_engine,
    stop_discovery_internal, stop_engine, PowerMode, SHARED,
};

// ============================================================================
// Raw Android NDK C FFI (`libandroid.so` + `libc.so`)
// ============================================================================

type jobject = *mut c_void;
type jclass = *mut c_void;
type jstring = *mut c_void;
type jobjectArray = *mut c_void;
type jmethodID = *mut c_void;
type JNIEnv = *const *const usize;
type JavaVM = *const *const usize;

#[repr(C)]
#[derive(Clone, Copy)]
union jvalue {
    z: u8,
    b: i8,
    c: u16,
    s: i16,
    i: i32,
    j: i64,
    f: f32,
    d: f64,
    l: jobject,
}

#[repr(C)]
pub struct ARect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[repr(C)]
pub struct ANativeActivity {
    pub callbacks: *mut ANativeActivityCallbacks,
    pub vm: *mut JavaVM,
    pub env: *mut JNIEnv,
    pub clazz: jobject,
    pub internal_data_path: *const u8,
    pub external_data_path: *const u8,
    pub sdk_version: i32,
    pub instance: *mut c_void,
    pub asset_manager: *mut c_void,
    pub obb_path: *const u8,
}

#[repr(C)]
pub struct ANativeActivityCallbacks {
    pub onStart: Option<unsafe extern "C" fn(*mut ANativeActivity)>,
    pub onResume: Option<unsafe extern "C" fn(*mut ANativeActivity)>,
    pub onSaveInstanceState: Option<unsafe extern "C" fn(*mut ANativeActivity, *mut usize) -> *mut c_void>,
    pub onPause: Option<unsafe extern "C" fn(*mut ANativeActivity)>,
    pub onStop: Option<unsafe extern "C" fn(*mut ANativeActivity)>,
    pub onDestroy: Option<unsafe extern "C" fn(*mut ANativeActivity)>,
    pub onWindowFocusChanged: Option<unsafe extern "C" fn(*mut ANativeActivity, i32)>,
    pub onNativeWindowCreated: Option<unsafe extern "C" fn(*mut ANativeActivity, *mut ANativeWindow)>,
    pub onNativeWindowResized: Option<unsafe extern "C" fn(*mut ANativeActivity, *mut ANativeWindow)>,
    pub onNativeWindowRedrawNeeded: Option<unsafe extern "C" fn(*mut ANativeActivity, *mut ANativeWindow)>,
    pub onNativeWindowDestroyed: Option<unsafe extern "C" fn(*mut ANativeActivity, *mut ANativeWindow)>,
    pub onInputQueueCreated: Option<unsafe extern "C" fn(*mut ANativeActivity, *mut AInputQueue)>,
    pub onInputQueueDestroyed: Option<unsafe extern "C" fn(*mut ANativeActivity, *mut AInputQueue)>,
    pub onContentRectChanged: Option<unsafe extern "C" fn(*mut ANativeActivity, *const ARect)>,
    pub onConfigurationChanged: Option<unsafe extern "C" fn(*mut ANativeActivity)>,
    pub onLowMemory: Option<unsafe extern "C" fn(*mut ANativeActivity)>,
}

pub type ANativeWindow = c_void;
pub type AInputQueue = c_void;
pub type AInputEvent = c_void;
pub type ALooper = c_void;

#[repr(C)]
struct ANativeWindow_Buffer {
    width: i32,
    height: i32,
    stride: i32,
    format: i32,
    bits: *mut c_void,
    reserved: [u32; 6],
}

const WINDOW_FORMAT_RGBA_8888: i32 = 1;
const ALOOPER_PREPARE_ALLOW_NON_CALLBACKS: i32 = 1;
const AINPUT_EVENT_TYPE_MOTION: i32 = 2;
const AMOTION_EVENT_ACTION_MASK: i32 = 0xFF;
const AMOTION_EVENT_ACTION_DOWN: i32 = 0;
const AMOTION_EVENT_ACTION_UP: i32 = 1;
const AMOTION_EVENT_ACTION_MOVE: i32 = 2;

const IDENT_PIPE: i32 = 1;
const IDENT_INPUT: i32 = 2;

#[link(name = "android")]
extern "C" {
    fn ANativeWindow_acquire(window: *mut ANativeWindow);
    fn ANativeWindow_release(window: *mut ANativeWindow);
    fn ANativeWindow_setBuffersGeometry(
        window: *mut ANativeWindow,
        width: i32,
        height: i32,
        format: i32,
    ) -> i32;
    fn ANativeWindow_lock(
        window: *mut ANativeWindow,
        out_buffer: *mut ANativeWindow_Buffer,
        in_out_dirty_bounds: *mut ARect,
    ) -> i32;
    fn ANativeWindow_unlockAndPost(window: *mut ANativeWindow) -> i32;

    fn ALooper_prepare(opts: i32) -> *mut ALooper;
    fn ALooper_addFd(
        looper: *mut ALooper,
        fd: i32,
        ident: i32,
        events: i32,
        callback: *const c_void,
        data: *mut c_void,
    ) -> i32;
    fn ALooper_pollOnce(
        timeout_millis: i32,
        out_fd: *mut i32,
        out_events: *mut i32,
        out_data: *mut *mut c_void,
    ) -> i32;

    fn AInputQueue_attachLooper(
        queue: *mut AInputQueue,
        looper: *mut ALooper,
        ident: i32,
        callback: *const c_void,
        data: *mut c_void,
    );
    fn AInputQueue_detachLooper(queue: *mut AInputQueue);
    fn AInputQueue_getEvent(queue: *mut AInputQueue, out_event: *mut *mut AInputEvent) -> i32;
    fn AInputQueue_preDispatchEvent(queue: *mut AInputQueue, event: *mut AInputEvent) -> i32;
    fn AInputQueue_finishEvent(queue: *mut AInputQueue, event: *mut AInputEvent, handled: i32);
    fn AInputEvent_getType(event: *const AInputEvent) -> i32;
    fn AMotionEvent_getAction(event: *const AInputEvent) -> i32;
    fn AMotionEvent_getX(event: *const AInputEvent, pointer_index: usize) -> f32;
    fn AMotionEvent_getY(event: *const AInputEvent, pointer_index: usize) -> f32;
}

#[repr(C)]
struct sockaddr {
    sa_family: u16,
    sa_data: [u8; 14],
}

#[repr(C)]
struct sockaddr_in {
    sin_family: u16,
    sin_port: u16,
    sin_addr: u32,
    sin_zero: [u8; 8],
}

#[repr(C)]
struct ifaddrs {
    ifa_next: *mut ifaddrs,
    ifa_name: *const u8,
    ifa_flags: u32,
    ifa_addr: *const sockaddr,
    ifa_netmask: *const sockaddr,
    ifa_ifu: *const sockaddr,
    ifa_data: *mut c_void,
}

extern "C" {
    fn pipe(fds: *mut i32) -> i32;
    fn read(fd: i32, buf: *mut c_void, count: usize) -> isize;
    fn write(fd: i32, buf: *const c_void, count: usize) -> isize;
    fn getifaddrs(ifap: *mut *mut ifaddrs) -> i32;
    fn freeifaddrs(ifa: *mut ifaddrs);
}

// ============================================================================
// Minimal Raw C JNI OS Service Bridge (Zero Java Files!)
// ============================================================================

struct OsBridge {
    vm: usize,
    activity_global: Mutex<usize>,
    wakelock_global: Mutex<usize>,
}

static OS_BRIDGE: OnceLock<OsBridge> = OnceLock::new();

unsafe fn attach_jni(vm_ptr: *mut JavaVM) -> Option<*mut JNIEnv> {
    if vm_ptr.is_null() {
        return None;
    }
    let fns = *vm_ptr;
    let attach: unsafe extern "C" fn(*mut JavaVM, *mut *mut JNIEnv, *mut c_void) -> i32 =
        core::mem::transmute(*fns.add(4));
    let mut env: *mut JNIEnv = null_mut();
    if attach(vm_ptr, &mut env, null_mut()) == 0 && !env.is_null() {
        Some(env)
    } else {
        None
    }
}

unsafe fn jni_clear_exc(env: *mut JNIEnv) -> bool {
    let fns = *env;
    let exc_occ: unsafe extern "C" fn(*mut JNIEnv) -> jobject = core::mem::transmute(*fns.add(15));
    let exc_clr: unsafe extern "C" fn(*mut JNIEnv) = core::mem::transmute(*fns.add(17));
    if !exc_occ(env).is_null() {
        exc_clr(env);
        true
    } else {
        false
    }
}

unsafe fn jni_find_class(env: *mut JNIEnv, name: &[u8]) -> jclass {
    let fns = *env;
    let f: unsafe extern "C" fn(*mut JNIEnv, *const u8) -> jclass =
        core::mem::transmute(*fns.add(6));
    let cls = f(env, name.as_ptr());
    if jni_clear_exc(env) { null_mut() } else { cls }
}

unsafe fn jni_get_method(env: *mut JNIEnv, cls: jclass, name: &[u8], sig: &[u8]) -> jmethodID {
    let fns = *env;
    let f: unsafe extern "C" fn(*mut JNIEnv, jclass, *const u8, *const u8) -> jmethodID =
        core::mem::transmute(*fns.add(33));
    let m = f(env, cls, name.as_ptr(), sig.as_ptr());
    if jni_clear_exc(env) { null_mut() } else { m }
}

unsafe fn jni_get_static_method(env: *mut JNIEnv, cls: jclass, name: &[u8], sig: &[u8]) -> jmethodID {
    let fns = *env;
    let f: unsafe extern "C" fn(*mut JNIEnv, jclass, *const u8, *const u8) -> jmethodID =
        core::mem::transmute(*fns.add(113));
    let m = f(env, cls, name.as_ptr(), sig.as_ptr());
    if jni_clear_exc(env) { null_mut() } else { m }
}

unsafe fn jni_new_str(env: *mut JNIEnv, utf8_nul: &[u8]) -> jstring {
    let fns = *env;
    let f: unsafe extern "C" fn(*mut JNIEnv, *const u8) -> jstring =
        core::mem::transmute(*fns.add(167));
    f(env, utf8_nul.as_ptr())
}

unsafe fn jni_new_global(env: *mut JNIEnv, obj: jobject) -> jobject {
    let fns = *env;
    let f: unsafe extern "C" fn(*mut JNIEnv, jobject) -> jobject =
        core::mem::transmute(*fns.add(21));
    f(env, obj)
}

unsafe fn jni_del_global(env: *mut JNIEnv, obj: jobject) {
    if !obj.is_null() {
        let fns = *env;
        let f: unsafe extern "C" fn(*mut JNIEnv, jobject) = core::mem::transmute(*fns.add(22));
        f(env, obj);
    }
}

unsafe fn jni_del_local(env: *mut JNIEnv, obj: jobject) {
    if !obj.is_null() {
        let fns = *env;
        let f: unsafe extern "C" fn(*mut JNIEnv, jobject) = core::mem::transmute(*fns.add(23));
        f(env, obj);
    }
}

fn current_activity_global() -> Option<(usize, jobject)> {
    let br = OS_BRIDGE.get()?;
    let act = *br.activity_global.lock().unwrap_or_else(|e| e.into_inner()) as jobject;
    if act.is_null() { None } else { Some((br.vm, act)) }
}

unsafe fn os_ensure_mic_permission() -> bool {
    let Some((vm, act)) = current_activity_global() else { return false; };
    let Some(env) = attach_jni(vm as *mut JavaVM) else { return false; };
    let act_cls = jni_find_class(env, b"android/app/Activity\0");
    if act_cls.is_null() { return false; }

    let check_m = jni_get_method(env, act_cls, b"checkSelfPermission\0", b"(Ljava/lang/String;)I\0");
    let perm_str = jni_new_str(env, b"android.permission.RECORD_AUDIO\0");
    let call_int: unsafe extern "C" fn(*mut JNIEnv, jobject, jmethodID, *const jvalue) -> i32 =
        core::mem::transmute(*(*env).add(51));
    let granted = call_int(env, act, check_m, [jvalue { l: perm_str }].as_ptr()) == 0;
    let _ = jni_clear_exc(env);

    if !granted {
        let str_cls = jni_find_class(env, b"java/lang/String\0");
        let new_arr: unsafe extern "C" fn(*mut JNIEnv, i32, jclass, jobject) -> jobjectArray =
            core::mem::transmute(*(*env).add(172));
        let arr = new_arr(env, 1, str_cls, perm_str);
        let req_m = jni_get_method(env, act_cls, b"requestPermissions\0", b"([Ljava/lang/String;I)V\0");
        let call_void: unsafe extern "C" fn(*mut JNIEnv, jobject, jmethodID, *const jvalue) =
            core::mem::transmute(*(*env).add(63));
        call_void(env, act, req_m, [jvalue { l: arr }, jvalue { i: 100 }].as_ptr());
        let _ = jni_clear_exc(env);
        jni_del_local(env, arr);
        jni_del_local(env, str_cls);
    }

    jni_del_local(env, perm_str);
    jni_del_local(env, act_cls);
    granted
}

unsafe fn os_set_wakelock(acquire: bool) {
    let Some(br) = OS_BRIDGE.get() else { return; };
    let Some(env) = attach_jni(br.vm as *mut JavaVM) else { return; };
    let mut wl_guard = br.wakelock_global.lock().unwrap_or_else(|e| e.into_inner());

    if *wl_guard == 0 && acquire {
        let act = *br.activity_global.lock().unwrap_or_else(|e| e.into_inner()) as jobject;
        if act.is_null() { return; }
        let act_cls = jni_find_class(env, b"android/app/Activity\0");
        let get_sys = jni_get_method(env, act_cls, b"getSystemService\0", b"(Ljava/lang/String;)Ljava/lang/Object;\0");
        let pwr_str = jni_new_str(env, b"power\0");
        let call_obj: unsafe extern "C" fn(*mut JNIEnv, jobject, jmethodID, *const jvalue) -> jobject =
            core::mem::transmute(*(*env).add(36));
        let pm = call_obj(env, act, get_sys, [jvalue { l: pwr_str }].as_ptr());
        let _ = jni_clear_exc(env);
        if !pm.is_null() {
            let pm_cls = jni_find_class(env, b"android/os/PowerManager\0");
            let new_wl = jni_get_method(env, pm_cls, b"newWakeLock\0", b"(ILjava/lang/String;)Landroid/os/PowerManager$WakeLock;\0");
            let tag = jni_new_str(env, b"MicPhone::NativeAudioLock\0");
            let wl = call_obj(env, pm, new_wl, [jvalue { i: 1 }, jvalue { l: tag }].as_ptr());
            let _ = jni_clear_exc(env);
            if !wl.is_null() {
                *wl_guard = jni_new_global(env, wl) as usize;
                jni_del_local(env, wl);
            }
            jni_del_local(env, tag);
            jni_del_local(env, pm_cls);
            jni_del_local(env, pm);
        }
        jni_del_local(env, pwr_str);
        jni_del_local(env, act_cls);
    }

    if *wl_guard != 0 {
        let wl_obj = *wl_guard as jobject;
        let wl_cls = jni_find_class(env, b"android/os/PowerManager$WakeLock\0");
        let is_held_m = jni_get_method(env, wl_cls, b"isHeld\0", b"()Z\0");
        let call_bool: unsafe extern "C" fn(*mut JNIEnv, jobject, jmethodID, *const jvalue) -> u8 =
            core::mem::transmute(*(*env).add(39));
        let held = call_bool(env, wl_obj, is_held_m, null()) != 0;
        let call_void: unsafe extern "C" fn(*mut JNIEnv, jobject, jmethodID, *const jvalue) =
            core::mem::transmute(*(*env).add(63));
        if acquire && !held {
            let acq_m = jni_get_method(env, wl_cls, b"acquire\0", b"()V\0");
            call_void(env, wl_obj, acq_m, null());
        } else if !acquire && held {
            let rel_m = jni_get_method(env, wl_cls, b"release\0", b"()V\0");
            call_void(env, wl_obj, rel_m, null());
        }
        let _ = jni_clear_exc(env);
        jni_del_local(env, wl_cls);
    }
}

unsafe fn os_is_battery_unrestricted() -> bool {
    let Some((vm, act)) = current_activity_global() else { return false; };
    let Some(env) = attach_jni(vm as *mut JavaVM) else { return false; };
    let act_cls = jni_find_class(env, b"android/app/Activity\0");
    let get_sys = jni_get_method(env, act_cls, b"getSystemService\0", b"(Ljava/lang/String;)Ljava/lang/Object;\0");
    let pwr_str = jni_new_str(env, b"power\0");
    let call_obj: unsafe extern "C" fn(*mut JNIEnv, jobject, jmethodID, *const jvalue) -> jobject =
        core::mem::transmute(*(*env).add(36));
    let pm = call_obj(env, act, get_sys, [jvalue { l: pwr_str }].as_ptr());
    let mut unrestricted = false;
    if !pm.is_null() {
        let pm_cls = jni_find_class(env, b"android/os/PowerManager\0");
        let ign_m = jni_get_method(env, pm_cls, b"isIgnoringBatteryOptimizations\0", b"(Ljava/lang/String;)Z\0");
        let pkg = jni_new_str(env, b"com.micphone.app\0");
        let call_bool: unsafe extern "C" fn(*mut JNIEnv, jobject, jmethodID, *const jvalue) -> u8 =
            core::mem::transmute(*(*env).add(39));
        unrestricted = call_bool(env, pm, ign_m, [jvalue { l: pkg }].as_ptr()) != 0;
        let _ = jni_clear_exc(env);
        jni_del_local(env, pkg);
        jni_del_local(env, pm_cls);
        jni_del_local(env, pm);
    }
    jni_del_local(env, pwr_str);
    jni_del_local(env, act_cls);
    unrestricted
}

unsafe fn os_request_unrestricted_battery() {
    let Some((vm, act)) = current_activity_global() else { return; };
    let Some(env) = attach_jni(vm as *mut JavaVM) else { return; };
    let uri_cls = jni_find_class(env, b"android/net/Uri\0");
    let parse_m = jni_get_static_method(env, uri_cls, b"parse\0", b"(Ljava/lang/String;)Landroid/net/Uri;\0");
    let uri_str = jni_new_str(env, b"package:com.micphone.app\0");
    let call_static_obj: unsafe extern "C" fn(*mut JNIEnv, jclass, jmethodID, *const jvalue) -> jobject =
        core::mem::transmute(*(*env).add(116));
    let uri_obj = call_static_obj(env, uri_cls, parse_m, [jvalue { l: uri_str }].as_ptr());

    let intent_cls = jni_find_class(env, b"android/content/Intent\0");
    let ctor = jni_get_method(env, intent_cls, b"<init>\0", b"(Ljava/lang/String;Landroid/net/Uri;)V\0");
    let action_str = jni_new_str(env, b"android.settings.REQUEST_IGNORE_BATTERY_OPTIMIZATIONS\0");
    let new_obj: unsafe extern "C" fn(*mut JNIEnv, jclass, jmethodID, *const jvalue) -> jobject =
        core::mem::transmute(*(*env).add(30));
    let intent = new_obj(env, intent_cls, ctor, [jvalue { l: action_str }, jvalue { l: uri_obj }].as_ptr());
    if !intent.is_null() {
        let act_cls = jni_find_class(env, b"android/app/Activity\0");
        let start_m = jni_get_method(env, act_cls, b"startActivity\0", b"(Landroid/content/Intent;)V\0");
        let call_void: unsafe extern "C" fn(*mut JNIEnv, jobject, jmethodID, *const jvalue) =
            core::mem::transmute(*(*env).add(63));
        call_void(env, act, start_m, [jvalue { l: intent }].as_ptr());
        let _ = jni_clear_exc(env);
        jni_del_local(env, act_cls);
        jni_del_local(env, intent);
    }
    jni_del_local(env, action_str);
    jni_del_local(env, intent_cls);
    jni_del_local(env, uri_obj);
    jni_del_local(env, uri_str);
    jni_del_local(env, uri_cls);
}

// ============================================================================
// Pure POSIX `getifaddrs()` Multi-Interface IPv4 Discovery (Zero VPN Coupling!)
// ============================================================================

fn detect_phone_ips() -> Vec<(&'static str, Ipv4Addr)> {
    let mut list = Vec::new();
    unsafe {
        let mut head: *mut ifaddrs = null_mut();
        if getifaddrs(&mut head) == 0 && !head.is_null() {
            let mut cur = head;
            while !cur.is_null() {
                let addr = (*cur).ifa_addr;
                if !addr.is_null()
                    && (*addr).sa_family == 2
                    && ((*cur).ifa_flags & 1) != 0
                    && ((*cur).ifa_flags & 8) == 0
                {
                    let sin = &*(addr as *const sockaddr_in);
                    let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr));
                    let oct = ip.octets();
                    let kind = if oct[0] == 100 && (64..=127).contains(&oct[1]) {
                        Some("VPN")
                    } else if oct[0] == 192 && oct[1] == 168 && (oct[2] == 42 || oct[2] == 43) {
                        Some("USB")
                    } else if (oct[0] == 192 && oct[1] == 168)
                        || oct[0] == 10
                        || (oct[0] == 172 && (16..=31).contains(&oct[1]))
                    {
                        Some("Wi-Fi")
                    } else {
                        None
                    };
                    if let Some(k) = kind {
                        if !list.iter().any(|(_, existing)| *existing == ip) {
                            list.push((k, ip));
                        }
                    }
                }
                cur = (*cur).ifa_next;
            }
            freeifaddrs(head);
        }
    }
    list.sort_by_key(|(k, _)| match *k {
        "Wi-Fi" => 0,
        "USB" => 1,
        "VPN" => 2,
        _ => 3,
    });
    list
}

// ============================================================================
// Modern AudioRelay-Inspired Palette (Charcoal + Electric Indigo + Mint)
// ============================================================================

const C_BG: u32 = rgba(16, 18, 24);          // #101218
const C_NAV: u32 = rgba(22, 25, 34);         // #161922
const C_CARD: u32 = rgba(28, 32, 43);        // #1C202B
const C_SURFACE: u32 = rgba(37, 42, 56);     // #252A38
const C_BORDER: u32 = rgba(46, 52, 70);      // #2E3446
const C_DIVIDER: u32 = rgba(38, 44, 59);     // #262C3B
const C_INDIGO: u32 = rgba(76, 110, 245);    // #4C6EF5
const C_INDIGO_DIM: u32 = rgba(34, 47, 98);  // #222F62
const C_INDIGO_GLOW: u32 = rgba(26, 35, 72); // #1A2348
const C_MINT: u32 = rgba(32, 201, 151);      // #20C997
const C_MINT_DIM: u32 = rgba(20, 58, 50);
const C_AMBER: u32 = rgba(250, 176, 5);
const C_AMBER_DIM: u32 = rgba(82, 58, 16);
const C_CORAL: u32 = rgba(250, 82, 82);
const C_CORAL_DIM: u32 = rgba(92, 31, 36);
const C_TEXT: u32 = rgba(248, 250, 252);     // #F8FAFC
const C_MUTED: u32 = rgba(148, 157, 176);    // #949DB0

// ============================================================================
// Lifecycle Pipe & Synchronized Handshake
// ============================================================================

#[repr(u8)]
#[derive(Clone, Copy)]
enum AppCmd {
    Start = 1,
    Stop = 2,
    Destroy = 3,
    WindowReady = 4,
    WindowLost = 5,
    InputReady = 6,
    InputLost = 7,
    Redraw = 8,
}

struct BridgeHandles {
    cmd_write_fd: i32,
    pending_window: Mutex<usize>,
    pending_input: Mutex<usize>,
    sync_lock: Mutex<u64>,
    sync_cv: Condvar,
    data_dir: PathBuf,
}

static HANDLES: OnceLock<BridgeHandles> = OnceLock::new();

fn post_cmd(cmd: AppCmd) {
    if let Some(h) = HANDLES.get() {
        let b = [cmd as u8];
        unsafe {
            let _ = write(h.cmd_write_fd, b.as_ptr().cast(), 1);
        }
    }
}

fn post_cmd_and_wait(cmd: AppCmd) {
    if let Some(h) = HANDLES.get() {
        let g = h.sync_lock.lock().unwrap_or_else(|e| e.into_inner());
        let before = *g;
        let b = [cmd as u8];
        unsafe {
            let _ = write(h.cmd_write_fd, b.as_ptr().cast(), 1);
        }
        let _ = h
            .sync_cv
            .wait_timeout_while(g, std::time::Duration::from_millis(500), |seq| *seq == before);
    }
}

fn signal_sync_ack() {
    if let Some(h) = HANDLES.get() {
        let mut g = h.sync_lock.lock().unwrap_or_else(|e| e.into_inner());
        *g = g.wrapping_add(1);
        h.sync_cv.notify_all();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MobileTab {
    Connect,
    Audio,
    Settings,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum KeypadTarget {
    None,
    PcAddr,
    Pin,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DragSlider {
    None,
    Volume,
    Gate,
}

#[derive(Clone, Copy)]
enum TouchAction {
    Tab(MobileTab),
    ToggleStream,
    ToggleMute,
    CycleMode,
    ConnectDiscovered,
    OpenKeypad(KeypadTarget),
    CloseKeypad,
    KeyChar(char),
    KeyBackspace,
    KeyClear,
    Drag(DragSlider),
    SetPowerMode(i32),
    ToggleVoiceDsp,
    ToggleDtxSleep,
    ToggleAutoStart,
    ToggleAutoAccept,
    ToggleWakeLock,
    RequestBatteryUnrestricted,
}

struct AppUiModel {
    tab: MobileTab,
    keypad: KeypadTarget,
    dragging: DragSlider,
    addr_input: String,
    pin_input: String,
    power_mode: i32,
    gain_pct: i32,
    gate_peak: i32,
    voice_dsp: bool,
    dtx_enabled: bool,
    auto_start_on_launch: bool,
    auto_accept_pc: bool,
    use_wakelock: bool,
    battery_ok: bool,
    discovered_ip: Option<Ipv4Addr>,
    discovered_port: u16,
    discovered_pc_name: String,
    phone_ips: Vec<(&'static str, Ipv4Addr)>,
    zones: Vec<(UiRect, TouchAction)>,
    vol_rect: UiRect,
    gate_rect: UiRect,
    config_file: PathBuf,
    font: Option<TtfFont>,
    did_auto_start: bool,
    toast_msg: String,
    toast_ticks: u32,
}

impl AppUiModel {
    fn show_toast(&mut self, msg: impl Into<String>) {
        self.toast_msg = msg.into();
        self.toast_ticks = 6;
    }

    fn mode_short_label(&self) -> &'static str {
        match self.power_mode {
            0 => "Eco · 24 kHz",
            2 => "Low-Lat · 5ms",
            _ => "Balanced · 48k",
        }
    }

    fn load(data_dir: PathBuf) -> Self {
        let config_file = data_dir.join("micphone_cfg.txt");
        let mut m = Self {
            tab: MobileTab::Connect,
            keypad: KeypadTarget::None,
            dragging: DragSlider::None,
            addr_input: String::new(),
            pin_input: String::new(),
            power_mode: 1,
            gain_pct: 100,
            gate_peak: 180,
            voice_dsp: true,
            dtx_enabled: true,
            auto_start_on_launch: false,
            auto_accept_pc: true,
            use_wakelock: true,
            battery_ok: false,
            discovered_ip: None,
            discovered_port: 48765,
            discovered_pc_name: String::new(),
            phone_ips: Vec::with_capacity(4),
            zones: Vec::with_capacity(44),
            vol_rect: UiRect::new(0, 0, 0, 0),
            gate_rect: UiRect::new(0, 0, 0, 0),
            config_file,
            font: TtfFont::load_system_font(),
            did_auto_start: false,
            toast_msg: String::new(),
            toast_ticks: 0,
        };
        if let Ok(txt) = std::fs::read_to_string(&m.config_file) {
            for line in txt.lines() {
                if let Some((k, v)) = line.split_once('=') {
                    match k {
                        "addr" => m.addr_input = v.to_string(),
                        "pin" => m.pin_input = v.to_string(),
                        "mode" => m.power_mode = v.parse().unwrap_or(1).clamp(0, 2),
                        "gain" => m.gain_pct = v.parse().unwrap_or(100).clamp(25, 300),
                        "gate" => m.gate_peak = v.parse().unwrap_or(180).clamp(0, 1500),
                        "dsp" => m.voice_dsp = v == "1",
                        "dtx" => m.dtx_enabled = v == "1",
                        "autostart" => m.auto_start_on_launch = v == "1",
                        "auto" => m.auto_accept_pc = v == "1",
                        "wakelock" => m.use_wakelock = v == "1",
                        _ => {}
                    }
                }
            }
        }
        set_gain_and_gate_internal(m.gain_pct, m.gate_peak);
        set_dtx_enabled_internal(m.dtx_enabled);
        m
    }

    fn save(&self) {
        let data = format!(
            "addr={}\npin={}\nmode={}\ngain={}\ngate={}\ndsp={}\ndtx={}\nautostart={}\nauto={}\nwakelock={}\n",
            self.addr_input,
            self.pin_input,
            self.power_mode,
            self.gain_pct,
            self.gate_peak,
            if self.voice_dsp { 1 } else { 0 },
            if self.dtx_enabled { 1 } else { 0 },
            if self.auto_start_on_launch { 1 } else { 0 },
            if self.auto_accept_pc { 1 } else { 0 },
            if self.use_wakelock { 1 } else { 0 }
        );
        let _ = std::fs::write(&self.config_file, data);
    }

    fn pin_u32(&self) -> u32 {
        self.pin_input.trim().parse::<u32>().unwrap_or(0)
    }

    fn parse_addr(&self) -> Option<(Ipv4Addr, u16)> {
        let s = self.addr_input.trim();
        if s.is_empty() {
            return self.discovered_ip.map(|ip| (ip, self.discovered_port));
        }
        if let Some((ip_s, port_s)) = s.split_once(':') {
            let ip = ip_s.trim().parse::<Ipv4Addr>().ok()?;
            let port = port_s.trim().parse::<u16>().unwrap_or(48765).max(1);
            Some((ip, port))
        } else {
            let ip = s.parse::<Ipv4Addr>().ok()?;
            Some((ip, 48765))
        }
    }
}

unsafe fn draw_frame(win: *mut ANativeWindow, ui: &mut AppUiModel) {
    if win.is_null() {
        return;
    }
    let mut buf: ANativeWindow_Buffer = core::mem::zeroed();
    if ANativeWindow_lock(win, &mut buf, null_mut()) != 0 || buf.bits.is_null() {
        return;
    }

    let total_px = (buf.stride as usize) * (buf.height as usize);
    let slice = core::slice::from_raw_parts_mut(buf.bits as *mut u32, total_px);
    let mut cv = FrameCanvas {
        pixels: slice,
        width: buf.width,
        height: buf.height,
        stride: buf.stride,
    };

    cv.clear(C_BG);
    ui.zones.clear();

    let w = buf.width;
    let h = buf.height;
    // Scale proportionally to screen width (1080px reference -> unit = 3)
    let dp = |v: i32| (v * w + 180) / 360;
    let fs_title = dp(22) as u16;
    let fs_h2 = dp(16) as u16;
    let fs_body = dp(14) as u16;
    let fs_sub = dp(12) as u16;

    let pad = dp(16);
    let top_inset = dp(44); // Clears status bar / camera cutout cleanly
    let nav_h = dp(58);
    let bottom_inset = dp(20);
    let bbar_h = dp(68);
    let bbar_y0 = h - bottom_inset - bbar_h;

    // Top Header Bar
    cv.fill_rect(UiRect::new(0, 0, w, top_inset + nav_h), C_NAV);
    cv.fill_rect(UiRect::new(0, top_inset + nav_h - 2, w, top_inset + nav_h), C_BORDER);

    // Concept C Beacon Mic official 2-color badge (#4C6EF5 + #F8FAFC)
    let logo = UiRect::new(pad, top_inset + dp(10), pad + dp(38), top_inset + dp(48));
    cv.fill_round_card(logo, C_INDIGO, C_INDIGO, dp(10) as f32);
    let logo_in = UiRect::new(logo.x0 + dp(3), logo.y0 + dp(3), logo.x1 - dp(3), logo.y1 - dp(3));
    cv.draw_beacon_mic(logo_in, C_TEXT);
    cv.draw_text_ttf(&mut ui.font, pad + dp(48), top_inset + dp(9), "MicPhone", fs_title, true, C_TEXT);
    cv.draw_text_ttf(
        &mut ui.font,
        pad + dp(48),
        top_inset + dp(34),
        "Wireless Microphone",
        fs_sub,
        false,
        C_MUTED,
    );

    // Top-right connection status pill with live indicator dot
    let streaming = SHARED.running.load(Ordering::Relaxed);
    let muted = SHARED.muted.load(Ordering::Relaxed);
    let (alive, dtx, _, rtt_tenths, peak, pkts) = read_telemetry_internal();
    let pill = UiRect::new(w - pad - dp(96), top_inset + dp(14), w - pad, top_inset + dp(44));
    let (p_bg, p_bd, p_dot, p_txt) = if streaming && muted {
        (C_AMBER_DIM, C_AMBER, C_AMBER, "Muted")
    } else if streaming && dtx {
        (C_MINT_DIM, C_MINT, C_MINT, "DTX")
    } else if streaming {
        (C_MINT_DIM, C_MINT, C_MINT, "Live")
    } else {
        (C_SURFACE, C_BORDER, C_MUTED, "Standby")
    };
    cv.fill_round_card(pill, p_bg, p_bd, dp(15) as f32);
    cv.fill_circle(
        (pill.x0 + dp(15)) as f32,
        ((pill.y0 + pill.y1) / 2) as f32,
        dp(4) as f32,
        p_dot,
    );
    cv.draw_text_centered_ttf(
        &mut ui.font,
        UiRect::new(pill.x0 + dp(14), pill.y0, pill.x1 - dp(4), pill.y1),
        p_txt,
        fs_sub,
        true,
        C_TEXT,
    );

    let mut y = top_inset + nav_h + dp(14);

    match ui.tab {
        MobileTab::Connect => {
            // Card 1: Hero Stream Control Card
            let hero_h = dp(256);
            let hero = UiRect::new(pad, y, w - pad, y + hero_h);
            cv.fill_round_card(hero, C_CARD, C_BORDER, dp(18) as f32);

            let orb_cx = (w / 2) as f32;
            let orb_cy = (y + dp(66)) as f32;
            let orb_r = dp(42) as f32;
            let live_pulse = if streaming && !muted {
                ((peak.min(1000) as f32) / 1000.0) * (dp(8) as f32)
            } else {
                0.0
            };
            let (outer_halo, inner_halo, orb_col, orb_lbl) = if streaming && muted {
                (C_AMBER_DIM, C_AMBER_DIM, C_AMBER, "MUTED")
            } else if streaming {
                (C_MINT_DIM, C_MINT_DIM, C_MINT, "STOP")
            } else {
                (C_INDIGO_GLOW, C_INDIGO_DIM, C_INDIGO, "START")
            };
            cv.fill_circle(orb_cx, orb_cy, orb_r + dp(14) as f32 + live_pulse, outer_halo);
            cv.fill_circle(orb_cx, orb_cy, orb_r + dp(7) as f32 + live_pulse * 0.5, inner_halo);
            cv.fill_circle(orb_cx, orb_cy, orb_r, orb_col);

            // Beacon Mic emblem + crisp label inside hero orb
            let icon_s = dp(34);
            let orb_icon_rc = UiRect::new(
                (orb_cx as i32) - icon_s / 2,
                (orb_cy as i32) - dp(28),
                (orb_cx as i32) + icon_s / 2,
                (orb_cy as i32) - dp(28) + icon_s,
            );
            cv.draw_beacon_mic(orb_icon_rc, C_TEXT);
            cv.draw_text_centered_ttf(
                &mut ui.font,
                UiRect::new(
                    (orb_cx - orb_r) as i32,
                    (orb_cy as i32) + dp(8),
                    (orb_cx + orb_r) as i32,
                    (orb_cy as i32) + dp(28),
                ),
                orb_lbl,
                dp(13) as u16,
                true,
                C_TEXT,
            );
            let orb_rc = UiRect::new(
                (orb_cx - orb_r - dp(10) as f32) as i32,
                (orb_cy - orb_r - dp(10) as f32) as i32,
                (orb_cx + orb_r + dp(10) as f32) as i32,
                (orb_cy + orb_r + dp(10) as f32) as i32,
            );
            ui.zones.push((orb_rc, TouchAction::ToggleStream));

            let st_title = if !streaming {
                "Tap to Start Microphone"
            } else if muted {
                "Microphone Muted"
            } else if dtx {
                "Live · DTX Radio Sleep"
            } else {
                "Streaming Live Audio"
            };
            cv.draw_text_centered_ttf(
                &mut ui.font,
                UiRect::new(pad + dp(12), y + dp(120), w - pad - dp(12), y + dp(144)),
                st_title,
                fs_h2,
                true,
                C_TEXT,
            );

            let telemetry_line = if streaming {
                let rtt_ms = (rtt_tenths as f32) / 10.0;
                let link = if alive {
                    if !ui.discovered_pc_name.is_empty() {
                        format!("Connected · {}", ui.discovered_pc_name)
                    } else {
                        String::from("PC Connected")
                    }
                } else {
                    String::from("Sending UDP Audio")
                };
                format!("{link}  ·  {rtt_ms:.1} ms  ·  {pkts} pkts")
            } else {
                String::from("Ready over Wi-Fi, USB Tethering, VPN, or any IP")
            };
            cv.draw_text_centered_ttf(
                &mut ui.font,
                UiRect::new(pad + dp(12), y + dp(145), w - pad - dp(12), y + dp(165)),
                &telemetry_line,
                fs_sub,
                false,
                C_MUTED,
            );

            // Smooth 30-Segment VU Meter with subtle logarithmic response
            let vu_rc = UiRect::new(pad + dp(16), y + dp(173), w - pad - dp(16), y + dp(193));
            cv.fill_round_card(vu_rc, C_NAV, C_BORDER, dp(7) as f32);
            let segs = 30;
            let gap = dp(2).max(2);
            let seg_w = (((vu_rc.w() - dp(10)) / segs) - gap).max(3);
            let lit = if streaming && !muted {
                let norm = ((peak.min(1000) as f32) / 1000.0).powf(0.68);
                (norm * (segs as f32)).round() as i32
            } else {
                0
            };
            for i in 0..segs {
                let sx = vu_rc.x0 + dp(5) + i * (seg_w + gap);
                let sr = UiRect::new(sx, vu_rc.y0 + dp(4), sx + seg_w, vu_rc.y1 - dp(4));
                let col = if i >= lit {
                    C_SURFACE
                } else if i > 25 {
                    C_CORAL
                } else if i > 20 {
                    C_AMBER
                } else {
                    C_MINT
                };
                cv.fill_round_card(sr, col, col, 2.5);
            }

            // Smart Action Row: Standby -> [Start Mic] + [Mode: Balanced]; Live -> [Stop Mic] + [Mute]
            let by = y + dp(204);
            let bh = dp(38);
            let mid = w / 2;
            let b_left = UiRect::new(pad + dp(16), by, mid - dp(5), by + bh);
            let b_right = UiRect::new(mid + dp(5), by, w - pad - dp(16), by + bh);
            cv.fill_round_card(
                b_left,
                if streaming { C_CORAL_DIM } else { C_INDIGO },
                if streaming { C_CORAL } else { C_INDIGO },
                dp(10) as f32,
            );
            cv.draw_text_centered_ttf(
                &mut ui.font,
                b_left,
                if streaming { "Stop Mic" } else { "Start Mic" },
                fs_body,
                true,
                C_TEXT,
            );
            ui.zones.push((b_left, TouchAction::ToggleStream));

            if streaming {
                cv.fill_round_card(
                    b_right,
                    if muted { C_AMBER_DIM } else { C_SURFACE },
                    if muted { C_AMBER } else { C_BORDER },
                    dp(10) as f32,
                );
                cv.draw_text_centered_ttf(
                    &mut ui.font,
                    b_right,
                    if muted { "Unmute" } else { "Mute" },
                    fs_body,
                    true,
                    C_TEXT,
                );
                ui.zones.push((b_right, TouchAction::ToggleMute));
            } else {
                let mode_lbl = ui.mode_short_label();
                cv.fill_round_card(b_right, C_SURFACE, C_BORDER, dp(10) as f32);
                cv.draw_text_centered_ttf(
                    &mut ui.font,
                    b_right,
                    mode_lbl,
                    fs_sub,
                    true,
                    C_TEXT,
                );
                ui.zones.push((b_right, TouchAction::CycleMode));
            }

            y += hero_h + dp(14);

            // Card 2: Connect to Computer (Auto-discovered LAN/USB or Any IP Address)
            let pc_card_h = if ui.keypad == KeypadTarget::PcAddr {
                dp(274)
            } else {
                dp(142)
            };
            let pcard = UiRect::new(pad, y, w - pad, (y + pc_card_h).min(bbar_y0 - dp(10)));
            cv.fill_round_card(pcard, C_CARD, C_BORDER, dp(16) as f32);
            cv.draw_text_ttf(
                &mut ui.font,
                pad + dp(16),
                y + dp(13),
                "Target Computer",
                fs_h2,
                true,
                C_TEXT,
            );

            if let Some(dip) = ui.discovered_ip {
                let db = UiRect::new(pad + dp(16), y + dp(42), w - pad - dp(16), y + dp(80));
                cv.fill_round_card(db, C_MINT_DIM, C_MINT, dp(10) as f32);
                let host_tag = if !ui.discovered_pc_name.is_empty() {
                    format!("Connect {}  ·  {dip}", ui.discovered_pc_name)
                } else {
                    format!("Connect PC  ·  {dip}:{}", ui.discovered_port)
                };
                cv.fill_circle(
                    (db.x0 + dp(16)) as f32,
                    ((db.y0 + db.y1) / 2) as f32,
                    dp(4) as f32,
                    C_MINT,
                );
                cv.draw_text_centered_ttf(
                    &mut ui.font,
                    UiRect::new(db.x0 + dp(16), db.y0, db.x1 - dp(6), db.y1),
                    &host_tag,
                    fs_body,
                    true,
                    C_TEXT,
                );
                ui.zones.push((db, TouchAction::ConnectDiscovered));
            } else {
                cv.draw_text_ttf(
                    &mut ui.font,
                    pad + dp(16),
                    y + dp(50),
                    "Listening for PC on LAN / USB, or enter IP below:",
                    fs_sub,
                    false,
                    C_MUTED,
                );
            }

            let ip_y = y + dp(90);
            let k_btn_w = dp(82);
            let ip_box = UiRect::new(pad + dp(16), ip_y, w - pad - dp(24) - k_btn_w, ip_y + dp(40));
            let k_btn = UiRect::new(ip_box.x1 + dp(8), ip_y, w - pad - dp(16), ip_y + dp(40));
            let kp_open = ui.keypad == KeypadTarget::PcAddr;
            cv.fill_round_card(
                ip_box,
                C_NAV,
                if kp_open { C_INDIGO } else { C_BORDER },
                dp(10) as f32,
            );
            let disp = if ui.addr_input.is_empty() {
                "Enter PC IP (e.g. 192.168.0.10)"
            } else {
                ui.addr_input.as_str()
            };
            cv.draw_text_ttf_clipped(
                &mut ui.font,
                ip_box.x0 + dp(12),
                ip_box.y0 + dp(11),
                ip_box.x1 - dp(8),
                disp,
                fs_body,
                false,
                if ui.addr_input.is_empty() { C_MUTED } else { C_TEXT },
            );
            cv.fill_round_card(
                k_btn,
                if kp_open { C_INDIGO } else { C_SURFACE },
                if kp_open { C_INDIGO } else { C_BORDER },
                dp(10) as f32,
            );
            cv.draw_text_centered_ttf(
                &mut ui.font,
                k_btn,
                if kp_open { "Done" } else { "Keypad" },
                fs_sub,
                true,
                C_TEXT,
            );
            ui.zones.push((
                ip_box,
                if kp_open {
                    TouchAction::CloseKeypad
                } else {
                    TouchAction::OpenKeypad(KeypadTarget::PcAddr)
                },
            ));
            ui.zones.push((
                k_btn,
                if kp_open {
                    TouchAction::CloseKeypad
                } else {
                    TouchAction::OpenKeypad(KeypadTarget::PcAddr)
                },
            ));

            if kp_open {
                draw_touch_keypad(&mut cv, ui, pad + dp(16), ip_y + dp(48), w - pad * 2 - dp(32), dp(126), dp(6), fs_body);
            } else {
                y += pc_card_h + dp(14);
                // Card 3: Phone Local IP Addresses as crisp tinted chips
                let rem = bbar_y0 - y - dp(12);
                if rem >= dp(86) {
                    let icard = UiRect::new(pad, y, w - pad, y + dp(104).min(rem));
                    cv.fill_round_card(icard, C_CARD, C_BORDER, dp(16) as f32);
                    cv.draw_text_ttf(
                        &mut ui.font,
                        pad + dp(16),
                        y + dp(12),
                        "This Phone's IP Addresses",
                        fs_h2,
                        true,
                        C_TEXT,
                    );
                    if ui.phone_ips.is_empty() {
                        cv.draw_text_ttf(
                            &mut ui.font,
                            pad + dp(16),
                            y + dp(44),
                            "No active IPv4 network detected",
                            fs_body,
                            false,
                            C_MUTED,
                        );
                    } else {
                        let count = ui.phone_ips.len().min(2);
                        let chip_gap = dp(8);
                        let chip_w = (w - pad * 2 - dp(32) - chip_gap * ((count as i32) - 1)) / (count as i32);
                        for (idx, (k, ip)) in ui.phone_ips.iter().take(2).enumerate() {
                            let cx0 = pad + dp(16) + (idx as i32) * (chip_w + chip_gap);
                            let chip = UiRect::new(cx0, y + dp(40), cx0 + chip_w, y + dp(70));
                            cv.fill_round_card(chip, C_NAV, C_BORDER, dp(8) as f32);
                            cv.draw_text_centered_ttf(
                                &mut ui.font,
                                chip,
                                &format!("{k}  ·  {ip}"),
                                fs_sub,
                                true,
                                C_MINT,
                            );
                        }
                        cv.draw_text_ttf(
                            &mut ui.font,
                            pad + dp(16),
                            y + dp(78),
                            "Enter either IP on your PC app to connect remotely",
                            fs_sub,
                            false,
                            C_MUTED,
                        );
                    }
                }
            }
        }

        MobileTab::Audio => {
            // Card 1: Audio Quality & Battery Profile with crisp radio indicators
            let c1_h = dp(212);
            cv.fill_round_card(UiRect::new(pad, y, w - pad, y + c1_h), C_CARD, C_BORDER, dp(16) as f32);
            cv.draw_text_ttf(&mut ui.font, pad + dp(16), y + dp(14), "Quality & Power Profile", fs_h2, true, C_TEXT);

            let modes = [
                (0, "Eco Battery Saver", "24 kHz · 4:1 ADPCM · 96 kbps · 20 ms"),
                (1, "Standard Balanced", "48 kHz · 16-bit PCM · 768 kbps · 10 ms"),
                (2, "Ultra-Low Latency", "48 kHz · 16-bit PCM · 5 ms Fast-Path"),
            ];
            for (idx, (mv, title, sub)) in modes.iter().enumerate() {
                let my = y + dp(46) + (idx as i32) * dp(53);
                let rc = UiRect::new(pad + dp(16), my, w - pad - dp(16), my + dp(45));
                let active = ui.power_mode == *mv;
                cv.fill_round_card(
                    rc,
                    if active { C_INDIGO_DIM } else { C_SURFACE },
                    if active { C_INDIGO } else { C_BORDER },
                    dp(11) as f32,
                );
                let max_tx = rc.x1 - dp(40);
                cv.draw_text_ttf_clipped(&mut ui.font, rc.x0 + dp(14), rc.y0 + dp(6), max_tx, title, fs_body, true, C_TEXT);
                cv.draw_text_ttf_clipped(&mut ui.font, rc.x0 + dp(14), rc.y0 + dp(25), max_tx, sub, fs_sub, false, C_MUTED);
                cv.draw_radio_dot(
                    (rc.x1 - dp(20)) as f32,
                    ((rc.y0 + rc.y1) / 2) as f32,
                    dp(8) as f32,
                    active,
                    C_INDIGO,
                    C_BORDER,
                );
                ui.zones.push((rc, TouchAction::SetPowerMode(*mv)));
            }
            y += c1_h + dp(14);

            // Card 2: Draggable Gain & Noise Gate Sliders with friendly labels & ticks
            let c2_h = dp(188);
            cv.fill_round_card(UiRect::new(pad, y, w - pad, y + c2_h), C_CARD, C_BORDER, dp(16) as f32);
            cv.draw_text_ttf(
                &mut ui.font,
                pad + dp(16),
                y + dp(14),
                &format!("Microphone Gain:  {}%", ui.gain_pct),
                fs_body,
                true,
                C_TEXT,
            );
            let vol_rc = UiRect::new(pad + dp(16), y + dp(38), w - pad - dp(16), y + dp(70));
            ui.vol_rect = vol_rc;
            cv.slider(vol_rc, ((ui.gain_pct - 25) as f32) / 275.0, C_INDIGO, C_NAV, C_BORDER);
            ui.zones.push((vol_rc, TouchAction::Drag(DragSlider::Volume)));
            let w_300 = ui.font.as_mut().map(|f| f.measure_width("300%", fs_sub, false)).unwrap_or(dp(34));
            cv.draw_text_ttf(&mut ui.font, pad + dp(16), y + dp(72), "25%", fs_sub, false, C_MUTED);
            cv.draw_text_ttf(&mut ui.font, w - pad - dp(16) - w_300, y + dp(72), "300%", fs_sub, false, C_MUTED);

            let gate_pct = (ui.gate_peak * 100 + 750) / 1500;
            let gate_lbl = if ui.gate_peak == 0 {
                String::from("DTX Silence Gate:  Off")
            } else {
                format!("DTX Silence Gate:  {gate_pct}%")
            };
            cv.draw_text_ttf(&mut ui.font, pad + dp(16), y + dp(100), &gate_lbl, fs_body, true, C_TEXT);
            let gate_rc = UiRect::new(pad + dp(16), y + dp(124), w - pad - dp(16), y + dp(156));
            ui.gate_rect = gate_rc;
            cv.slider(gate_rc, (ui.gate_peak as f32) / 1500.0, C_MINT, C_NAV, C_BORDER);
            ui.zones.push((gate_rc, TouchAction::Drag(DragSlider::Gate)));
            let w_high = ui.font.as_mut().map(|f| f.measure_width("High", fs_sub, false)).unwrap_or(dp(30));
            cv.draw_text_ttf(&mut ui.font, pad + dp(16), y + dp(158), "Off", fs_sub, false, C_MUTED);
            cv.draw_text_ttf(&mut ui.font, w - pad - dp(16) - w_high, y + dp(158), "High", fs_sub, false, C_MUTED);
            y += c2_h + dp(14);

            // Card 3: Audio Hardware Switches with divider
            let c3_h = dp(136);
            cv.fill_round_card(UiRect::new(pad, y, w - pad, y + c3_h), C_CARD, C_BORDER, dp(16) as f32);
            draw_mobile_toggle_row(
                &mut cv,
                ui,
                pad + dp(16),
                y + dp(14),
                w - pad * 2 - dp(32),
                dp(48),
                "Hardware Voice DSP (AEC / NS)",
                "Low-power SoC echo & noise reduction",
                ui.voice_dsp,
                TouchAction::ToggleVoiceDsp,
                fs_body,
                fs_sub,
            );
            cv.draw_divider(pad + dp(16), w - pad - dp(16), y + dp(68), C_DIVIDER);
            draw_mobile_toggle_row(
                &mut cv,
                ui,
                pad + dp(16),
                y + dp(76),
                w - pad * 2 - dp(32),
                dp(48),
                "DTX Radio-Sleep on Silence",
                "Skip silent UDP bursts to save battery",
                ui.dtx_enabled,
                TouchAction::ToggleDtxSleep,
                fs_body,
                fs_sub,
            );
        }

        MobileTab::Settings => {
            // Card 1: Personal Startup & Connection Preferences with dividers
            let c1_h = dp(212);
            cv.fill_round_card(UiRect::new(pad, y, w - pad, y + c1_h), C_CARD, C_BORDER, dp(16) as f32);
            cv.draw_text_ttf(&mut ui.font, pad + dp(16), y + dp(14), "Behavior & Power Preferences", fs_h2, true, C_TEXT);

            draw_mobile_toggle_row(
                &mut cv,
                ui,
                pad + dp(16),
                y + dp(46),
                w - pad * 2 - dp(32),
                dp(46),
                "Auto-Start Mic on App Launch",
                "Connect to last saved PC on launch",
                ui.auto_start_on_launch,
                TouchAction::ToggleAutoStart,
                fs_body,
                fs_sub,
            );
            cv.draw_divider(pad + dp(16), w - pad - dp(16), y + dp(97), C_DIVIDER);
            draw_mobile_toggle_row(
                &mut cv,
                ui,
                pad + dp(16),
                y + dp(102),
                w - pad * 2 - dp(32),
                dp(46),
                "Allow 1-Click Connect from PC",
                "Accept incoming invites from PC app",
                ui.auto_accept_pc,
                TouchAction::ToggleAutoAccept,
                fs_body,
                fs_sub,
            );
            cv.draw_divider(pad + dp(16), w - pad - dp(16), y + dp(153), C_DIVIDER);
            draw_mobile_toggle_row(
                &mut cv,
                ui,
                pad + dp(16),
                y + dp(158),
                w - pad * 2 - dp(32),
                dp(46),
                "Screen-Off CPU Wake Lock",
                "Keep mic active with screen turned off",
                ui.use_wakelock,
                TouchAction::ToggleWakeLock,
                fs_body,
                fs_sub,
            );
            y += c1_h + dp(14);

            // Card 2: Security PIN & Screen-Off Battery Whitelist
            let pin_open = ui.keypad == KeypadTarget::Pin;
            let c2_h = if pin_open { dp(288) } else { dp(166) };
            cv.fill_round_card(UiRect::new(pad, y, w - pad, (y + c2_h).min(bbar_y0 - dp(10))), C_CARD, C_BORDER, dp(16) as f32);
            cv.draw_text_ttf(&mut ui.font, pad + dp(16), y + dp(14), "Security PIN & Background Battery", fs_h2, true, C_TEXT);

            let pin_box = UiRect::new(pad + dp(16), y + dp(46), w - pad - dp(104), y + dp(86));
            let pin_btn = UiRect::new(pin_box.x1 + dp(8), y + dp(46), w - pad - dp(16), y + dp(86));
            cv.fill_round_card(pin_box, C_NAV, if pin_open { C_INDIGO } else { C_BORDER }, dp(10) as f32);
            let p_str = if ui.pin_input.is_empty() || ui.pin_input == "0" {
                "PIN: Disabled (Tap to set)"
            } else {
                ui.pin_input.as_str()
            };
            cv.draw_text_ttf_clipped(
                &mut ui.font,
                pin_box.x0 + dp(12),
                pin_box.y0 + dp(11),
                pin_box.x1 - dp(8),
                p_str,
                fs_body,
                false,
                if ui.pin_input.is_empty() { C_MUTED } else { C_TEXT },
            );
            cv.fill_round_card(pin_btn, if pin_open { C_INDIGO } else { C_SURFACE }, if pin_open { C_INDIGO } else { C_BORDER }, dp(10) as f32);
            cv.draw_text_centered_ttf(&mut ui.font, pin_btn, if pin_open { "Save" } else { "Edit PIN" }, fs_sub, true, C_TEXT);
            ui.zones.push((
                pin_box,
                if pin_open { TouchAction::CloseKeypad } else { TouchAction::OpenKeypad(KeypadTarget::Pin) },
            ));
            ui.zones.push((
                pin_btn,
                if pin_open { TouchAction::CloseKeypad } else { TouchAction::OpenKeypad(KeypadTarget::Pin) },
            ));

            if pin_open {
                draw_touch_keypad(&mut cv, ui, pad + dp(16), y + dp(94), w - pad * 2 - dp(32), dp(126), dp(6), fs_body);
            } else {
                let bat_rc = UiRect::new(pad + dp(16), y + dp(104), w - pad - dp(16), y + dp(148));
                cv.fill_round_card(
                    bat_rc,
                    if ui.battery_ok { C_MINT_DIM } else { C_SURFACE },
                    if ui.battery_ok { C_MINT } else { C_AMBER },
                    dp(11) as f32,
                );
                cv.draw_text_centered_ttf(
                    &mut ui.font,
                    bat_rc,
                    if ui.battery_ok {
                        "Screen-Off Battery: Unrestricted (OK)"
                    } else {
                        "Allow Unrestricted Background Battery"
                    },
                    fs_body,
                    true,
                    C_TEXT,
                );
                ui.zones.push((bat_rc, TouchAction::RequestBatteryUnrestricted));

                // Card 3: Compact Native Engine Info Card
                y += c2_h + dp(14);
                let rem = bbar_y0 - y - dp(12);
                if rem >= dp(78) {
                    let acard = UiRect::new(pad, y, w - pad, y + dp(82).min(rem));
                    cv.fill_round_card(acard, C_CARD, C_BORDER, dp(16) as f32);
                    cv.draw_text_ttf(
                        &mut ui.font,
                        pad + dp(16),
                        y + dp(14),
                        concat!("MicPhone  v", env!("CARGO_PKG_VERSION")),
                        fs_body,
                        true,
                        C_TEXT,
                    );
                    cv.draw_text_ttf(
                        &mut ui.font,
                        pad + dp(16),
                        y + dp(38),
                        "Android 13+ AAudio  ·  Pure Rust + ARM64 NEON",
                        fs_sub,
                        false,
                        C_MUTED,
                    );
                    cv.draw_text_ttf(
                        &mut ui.font,
                        pad + dp(16),
                        y + dp(56),
                        "Zero-DEX NativeActivity  ·  Pure IPv4 Transport",
                        fs_sub,
                        false,
                        C_MUTED,
                    );
                }
            }
        }
    }

    // Floating Toast Feedback Banner
    if ui.toast_ticks > 0 && !ui.toast_msg.is_empty() {
        let tr = UiRect::new(pad + dp(12), bbar_y0 - dp(42), w - pad - dp(12), bbar_y0 - dp(10));
        cv.fill_round_card(tr, C_INDIGO_DIM, C_INDIGO, dp(10) as f32);
        cv.draw_text_centered_ttf(&mut ui.font, tr, &ui.toast_msg, fs_sub, true, C_TEXT);
    }

    // Bottom Navigation Bar (3 Modern Icon + Label Tabs: Connect | Audio | Settings)
    cv.fill_rect(UiRect::new(0, bbar_y0, w, h), C_NAV);
    cv.fill_rect(UiRect::new(0, bbar_y0, w, bbar_y0 + 2), C_BORDER);

    let btabs = [
        (MobileTab::Connect, "Connect", 0u8),
        (MobileTab::Audio, "Audio", 1u8),
        (MobileTab::Settings, "Settings", 2u8),
    ];
    let col_w = (w - pad * 2) / 3;
    for (idx, (t, lbl, icon_kind)) in btabs.iter().enumerate() {
        let bx = pad + (idx as i32) * col_w;
        let rc = UiRect::new(bx + dp(5), bbar_y0 + dp(8), bx + col_w - dp(5), bbar_y0 + bbar_h - dp(8));
        let active = ui.tab == *t;
        if active {
            cv.fill_round_card(rc, C_INDIGO_DIM, C_INDIGO, dp(13) as f32);
        }
        let col = if active { C_TEXT } else { C_MUTED };
        let ic_sz = dp(20);
        let ic_cx = (rc.x0 + rc.x1) / 2;
        let ic_rc = UiRect::new(ic_cx - ic_sz / 2, rc.y0 + dp(6), ic_cx + ic_sz / 2, rc.y0 + dp(6) + ic_sz);
        cv.draw_tab_icon(ic_rc, *icon_kind, col);
        cv.draw_text_centered_ttf(
            &mut ui.font,
            UiRect::new(rc.x0, rc.y0 + dp(28), rc.x1, rc.y1 - dp(4)),
            lbl,
            fs_sub,
            active,
            col,
        );
        ui.zones.push((rc, TouchAction::Tab(*t)));
    }

    let _ = ANativeWindow_unlockAndPost(win);
}

fn draw_mobile_toggle_row(
    cv: &mut FrameCanvas<'_>,
    ui: &mut AppUiModel,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    title: &str,
    sub: &str,
    on: bool,
    act: TouchAction,
    fs_body: u16,
    fs_sub: u16,
) {
    let sw_w = (h * 11) / 10;
    let sw_h = (h * 6) / 10;
    let sw_rc = UiRect::new(x + w - sw_w, y + (h - sw_h) / 2, x + w, y + (h + sw_h) / 2);
    let max_text_x = sw_rc.x0 - 16;
    cv.draw_text_ttf_clipped(&mut ui.font, x, y + 4, max_text_x, title, fs_body, true, C_TEXT);
    cv.draw_text_ttf_clipped(&mut ui.font, x, y + (h / 2) + 2, max_text_x, sub, fs_sub, false, C_MUTED);
    cv.toggle_switch(sw_rc, on, C_INDIGO, C_SURFACE, C_BORDER);
    ui.zones.push((UiRect::new(x, y, x + w, y + h), act));
}

fn draw_touch_keypad(
    cv: &mut FrameCanvas<'_>,
    ui: &mut AppUiModel,
    x0: i32,
    y0: i32,
    total_w: i32,
    total_h: i32,
    gap: i32,
    fs: u16,
) {
    let keys: [[(&str, TouchAction); 4]; 4] = [
        [
            ("1", TouchAction::KeyChar('1')),
            ("2", TouchAction::KeyChar('2')),
            ("3", TouchAction::KeyChar('3')),
            ("Del", TouchAction::KeyBackspace),
        ],
        [
            ("4", TouchAction::KeyChar('4')),
            ("5", TouchAction::KeyChar('5')),
            ("6", TouchAction::KeyChar('6')),
            ("Clr", TouchAction::KeyClear),
        ],
        [
            ("7", TouchAction::KeyChar('7')),
            ("8", TouchAction::KeyChar('8')),
            ("9", TouchAction::KeyChar('9')),
            (":", TouchAction::KeyChar(':')),
        ],
        [
            (".", TouchAction::KeyChar('.')),
            ("0", TouchAction::KeyChar('0')),
            ("192.", TouchAction::KeyChar('L')),
            ("OK", TouchAction::CloseKeypad),
        ],
    ];
    let kw = (total_w - gap * 3) / 4;
    let kh = (total_h - gap * 3) / 4;
    for (r, row) in keys.iter().enumerate() {
        for (c, (lbl, act)) in row.iter().enumerate() {
            let kx = x0 + (c as i32) * (kw + gap);
            let ky = y0 + (r as i32) * (kh + gap);
            let krc = UiRect::new(kx, ky, kx + kw, ky + kh);
            let is_ok = *lbl == "OK";
            cv.fill_round_card(
                krc,
                if is_ok { C_INDIGO } else { C_SURFACE },
                if is_ok { C_INDIGO } else { C_BORDER },
                (kh as f32) * 0.28,
            );
            cv.draw_text_centered_ttf(&mut ui.font, krc, lbl, fs, true, C_TEXT);
            ui.zones.push((krc, *act));
        }
    }
}

fn apply_mobile_slider(ui: &mut AppUiModel, which: DragSlider, x: i32) {
    match which {
        DragSlider::Volume => {
            let span = ui.vol_rect.w().max(1);
            let rel = (x - ui.vol_rect.x0).clamp(0, span);
            ui.gain_pct = 25 + ((rel * 275) / span);
            set_gain_and_gate_internal(ui.gain_pct, ui.gate_peak);
        }
        DragSlider::Gate => {
            let span = ui.gate_rect.w().max(1);
            let rel = (x - ui.gate_rect.x0).clamp(0, span);
            ui.gate_peak = (rel * 1500) / span;
            set_gain_and_gate_internal(ui.gain_pct, ui.gate_peak);
        }
        DragSlider::None => {}
    }
}

unsafe fn start_stream_with_ui(ui: &AppUiModel, ip: Ipv4Addr, port: u16) {
    if !os_ensure_mic_permission() {
        return;
    }
    if ui.use_wakelock {
        os_set_wakelock(true);
    }
    set_dtx_enabled_internal(ui.dtx_enabled);
    if start_engine(
        ip,
        port,
        ui.pin_u32(),
        PowerMode::from_i32(ui.power_mode),
        ui.voice_dsp,
    )
    .is_err()
    {
        os_set_wakelock(false);
    }
}

unsafe fn handle_touch_down(x: i32, y: i32, ui: &mut AppUiModel) {
    let hit = ui.zones.iter().find(|(rc, _)| rc.contains(x, y)).map(|(_, a)| *a);
    let Some(act) = hit else { return; };

    match act {
        TouchAction::Tab(t) => {
            ui.tab = t;
            ui.keypad = KeypadTarget::None;
            if t == MobileTab::Settings {
                ui.battery_ok = os_is_battery_unrestricted();
            }
        }
        TouchAction::ToggleStream => {
            if SHARED.running.load(Ordering::Relaxed) {
                stop_engine();
                os_set_wakelock(false);
            } else if let Some((ip, port)) = ui.parse_addr() {
                start_stream_with_ui(ui, ip, port);
            } else {
                ui.keypad = KeypadTarget::PcAddr;
            }
        }
        TouchAction::ToggleMute => {
            let next = !SHARED.muted.load(Ordering::Relaxed);
            set_muted_internal(next);
            ui.show_toast(if next { "Microphone muted" } else { "Microphone unmuted" });
        }
        TouchAction::CycleMode => {
            ui.power_mode = (ui.power_mode + 1) % 3;
            ui.save();
            let lbl = match ui.power_mode {
                0 => "Eco Battery Saver (24 kHz ADPCM)",
                2 => "Ultra-Low Latency (5 ms Fast-Path)",
                _ => "Standard Balanced (48 kHz PCM)",
            };
            ui.show_toast(format!("Mode: {lbl}"));
        }
        TouchAction::ConnectDiscovered => {
            if let Some(ip) = ui.discovered_ip {
                ui.addr_input = format!("{ip}:{}", ui.discovered_port);
                ui.save();
                start_stream_with_ui(ui, ip, ui.discovered_port);
                ui.show_toast(format!("Connecting to {ip}..."));
            }
        }
        TouchAction::OpenKeypad(target) => ui.keypad = target,
        TouchAction::CloseKeypad => {
            let prev = ui.keypad;
            ui.keypad = KeypadTarget::None;
            ui.save();
            start_discovery_internal(ui.pin_u32());
            if prev == KeypadTarget::Pin {
                ui.show_toast(if ui.pin_u32() > 0 { "Security PIN saved" } else { "Security PIN disabled" });
            } else if prev == KeypadTarget::PcAddr {
                ui.show_toast("Saved target PC address");
            }
        }
        TouchAction::KeyChar('L') => {
            if ui.keypad == KeypadTarget::PcAddr && ui.addr_input.len() <= 17 {
                ui.addr_input.push_str("192.168.");
            }
        }
        TouchAction::KeyChar(c) => match ui.keypad {
            KeypadTarget::PcAddr if ui.addr_input.len() < 21 => ui.addr_input.push(c),
            KeypadTarget::Pin if c.is_ascii_digit() && ui.pin_input.len() < 8 => ui.pin_input.push(c),
            _ => {}
        },
        TouchAction::KeyBackspace => match ui.keypad {
            KeypadTarget::PcAddr => { ui.addr_input.pop(); }
            KeypadTarget::Pin => { ui.pin_input.pop(); }
            KeypadTarget::None => {}
        },
        TouchAction::KeyClear => match ui.keypad {
            KeypadTarget::PcAddr => ui.addr_input.clear(),
            KeypadTarget::Pin => ui.pin_input.clear(),
            KeypadTarget::None => {}
        },
        TouchAction::Drag(which) => {
            ui.dragging = which;
            apply_mobile_slider(ui, which, x);
        }
        TouchAction::SetPowerMode(m) => {
            ui.power_mode = m;
            ui.save();
        }
        TouchAction::ToggleVoiceDsp => {
            ui.voice_dsp = !ui.voice_dsp;
            ui.save();
        }
        TouchAction::ToggleDtxSleep => {
            ui.dtx_enabled = !ui.dtx_enabled;
            set_dtx_enabled_internal(ui.dtx_enabled);
            ui.save();
        }
        TouchAction::ToggleAutoStart => {
            ui.auto_start_on_launch = !ui.auto_start_on_launch;
            ui.save();
        }
        TouchAction::ToggleAutoAccept => {
            ui.auto_accept_pc = !ui.auto_accept_pc;
            ui.save();
        }
        TouchAction::ToggleWakeLock => {
            ui.use_wakelock = !ui.use_wakelock;
            if SHARED.running.load(Ordering::Relaxed) {
                os_set_wakelock(ui.use_wakelock);
            }
            ui.save();
        }
        TouchAction::RequestBatteryUnrestricted => {
            os_request_unrestricted_battery();
        }
    }
}

unsafe fn native_event_loop(cmd_read_fd: i32) {
    let looper = ALooper_prepare(ALOOPER_PREPARE_ALLOW_NON_CALLBACKS);
    ALooper_addFd(looper, cmd_read_fd, IDENT_PIPE, 1, null(), null_mut());

    let handles = HANDLES.get().unwrap();
    let mut ui = AppUiModel::load(handles.data_dir.clone());
    ui.phone_ips = detect_phone_ips();
    ui.battery_ok = os_is_battery_unrestricted();
    let _ = os_ensure_mic_permission();

    start_discovery_internal(ui.pin_u32());

    let mut cur_win: *mut ANativeWindow = null_mut();
    let mut cur_input: *mut AInputQueue = null_mut();
    let mut visible = false;
    let mut dirty = true;

    loop {
        if ui.auto_start_on_launch && !ui.did_auto_start {
            ui.did_auto_start = true;
            if let Some((ip, port)) = ui.parse_addr() {
                start_stream_with_ui(&ui, ip, port);
                dirty = true;
            }
        }

        let timeout_ms = if !visible || cur_win.is_null() {
            -1
        } else if dirty {
            0
        } else if SHARED.running.load(Ordering::Relaxed) {
            80
        } else {
            500
        };

        let ident = ALooper_pollOnce(timeout_ms, null_mut(), null_mut(), null_mut());

        if ident == IDENT_PIPE {
            let mut cmd_byte = 0u8;
            if read(cmd_read_fd, (&mut cmd_byte as *mut u8).cast(), 1) == 1 {
                match cmd_byte {
                    x if x == AppCmd::Start as u8 => {
                        visible = true;
                        ui.phone_ips = detect_phone_ips();
                        ui.battery_ok = os_is_battery_unrestricted();
                        start_discovery_internal(ui.pin_u32());
                        dirty = true;
                    }
                    x if x == AppCmd::Stop as u8 => {
                        visible = false;
                        if !SHARED.running.load(Ordering::Relaxed) {
                            stop_discovery_internal();
                        }
                    }
                    x if x == AppCmd::Destroy as u8 => {
                        visible = false;
                        if !SHARED.running.load(Ordering::Relaxed) {
                            stop_discovery_internal();
                        }
                        if !cur_input.is_null() {
                            AInputQueue_detachLooper(cur_input);
                            cur_input = null_mut();
                        }
                        if !cur_win.is_null() {
                            ANativeWindow_release(cur_win);
                            cur_win = null_mut();
                        }
                        signal_sync_ack();
                    }
                    x if x == AppCmd::WindowReady as u8 => {
                        if !cur_win.is_null() {
                            ANativeWindow_release(cur_win);
                        }
                        cur_win = *handles.pending_window.lock().unwrap_or_else(|e| e.into_inner())
                            as *mut ANativeWindow;
                        if !cur_win.is_null() {
                            ANativeWindow_setBuffersGeometry(cur_win, 0, 0, WINDOW_FORMAT_RGBA_8888);
                            visible = true;
                            dirty = true;
                        }
                    }
                    x if x == AppCmd::WindowLost as u8 => {
                        if !cur_win.is_null() {
                            ANativeWindow_release(cur_win);
                            cur_win = null_mut();
                        }
                        signal_sync_ack();
                    }
                    x if x == AppCmd::InputReady as u8 => {
                        if !cur_input.is_null() {
                            AInputQueue_detachLooper(cur_input);
                        }
                        cur_input = *handles.pending_input.lock().unwrap_or_else(|e| e.into_inner())
                            as *mut AInputQueue;
                        if !cur_input.is_null() {
                            AInputQueue_attachLooper(cur_input, looper, IDENT_INPUT, null(), null_mut());
                        }
                    }
                    x if x == AppCmd::InputLost as u8 => {
                        if !cur_input.is_null() {
                            AInputQueue_detachLooper(cur_input);
                            cur_input = null_mut();
                        }
                        signal_sync_ack();
                    }
                    x if x == AppCmd::Redraw as u8 => dirty = true,
                    _ => {}
                }
            }
        } else if ident == IDENT_INPUT && !cur_input.is_null() {
            let mut ev: *mut AInputEvent = null_mut();
            while AInputQueue_getEvent(cur_input, &mut ev) >= 0 && !ev.is_null() {
                if AInputQueue_preDispatchEvent(cur_input, ev) != 0 {
                    continue;
                }
                let mut handled = 0;
                if AInputEvent_getType(ev) == AINPUT_EVENT_TYPE_MOTION {
                    let action = AMotionEvent_getAction(ev) & AMOTION_EVENT_ACTION_MASK;
                    let tx = AMotionEvent_getX(ev, 0) as i32;
                    let ty = AMotionEvent_getY(ev, 0) as i32;
                    match action {
                        AMOTION_EVENT_ACTION_DOWN => {
                            handle_touch_down(tx, ty, &mut ui);
                            dirty = true;
                        }
                        AMOTION_EVENT_ACTION_MOVE if ui.dragging != DragSlider::None => {
                            let which = ui.dragging;
                            apply_mobile_slider(&mut ui, which, tx);
                            dirty = true;
                        }
                        AMOTION_EVENT_ACTION_UP if ui.dragging != DragSlider::None => {
                            ui.dragging = DragSlider::None;
                            ui.save();
                            dirty = true;
                        }
                        _ => {}
                    }
                    handled = 1;
                }
                AInputQueue_finishEvent(cur_input, ev, handled);
            }
        }

        if let Some((is_invite, port, ip, pc_name)) = poll_discovery_internal() {
            let changed = ui.discovered_ip != Some(ip)
                || ui.discovered_port != port
                || (!pc_name.is_empty() && ui.discovered_pc_name != pc_name);
            ui.discovered_ip = Some(ip);
            ui.discovered_port = port;
            if !pc_name.is_empty() {
                ui.discovered_pc_name = pc_name;
            }
            if ui.addr_input.is_empty() {
                ui.addr_input = format!("{ip}:{port}");
            }
            if is_invite && ui.auto_accept_pc && !SHARED.running.load(Ordering::Relaxed) {
                start_stream_with_ui(&ui, ip, port);
                dirty = true;
            } else if changed {
                dirty = true;
            }
        }

        if ui.toast_ticks > 0 {
            ui.toast_ticks -= 1;
            dirty = true;
        }

        let (_, _, remote_stop, _, _, _) = read_telemetry_internal();
        if remote_stop && SHARED.running.load(Ordering::Relaxed) {
            stop_engine();
            os_set_wakelock(false);
            dirty = true;
        }

        if visible && !cur_win.is_null() && (dirty || SHARED.running.load(Ordering::Relaxed)) {
            draw_frame(cur_win, &mut ui);
            dirty = false;
        }
    }
}

// ============================================================================
// `ANativeActivity` Callbacks & Entrypoint
// ============================================================================

unsafe extern "C" fn cb_on_start(_act: *mut ANativeActivity) { post_cmd(AppCmd::Start); }
unsafe extern "C" fn cb_on_stop(_act: *mut ANativeActivity) { post_cmd(AppCmd::Stop); }
unsafe extern "C" fn cb_on_destroy(_act: *mut ANativeActivity) { post_cmd_and_wait(AppCmd::Destroy); }
unsafe extern "C" fn cb_on_window_redraw(_act: *mut ANativeActivity, _win: *mut ANativeWindow) { post_cmd(AppCmd::Redraw); }
unsafe extern "C" fn cb_on_window_destroyed(_act: *mut ANativeActivity, _win: *mut ANativeWindow) { post_cmd_and_wait(AppCmd::WindowLost); }
unsafe extern "C" fn cb_on_input_destroyed(_act: *mut ANativeActivity, _q: *mut AInputQueue) { post_cmd_and_wait(AppCmd::InputLost); }

unsafe extern "C" fn cb_on_window_created(_act: *mut ANativeActivity, win: *mut ANativeWindow) {
    if !win.is_null() {
        ANativeWindow_acquire(win);
        if let Some(h) = HANDLES.get() {
            *h.pending_window.lock().unwrap_or_else(|e| e.into_inner()) = win as usize;
        }
        post_cmd(AppCmd::WindowReady);
    }
}

unsafe extern "C" fn cb_on_input_created(_act: *mut ANativeActivity, queue: *mut AInputQueue) {
    if let Some(h) = HANDLES.get() {
        *h.pending_input.lock().unwrap_or_else(|e| e.into_inner()) = queue as usize;
    }
    post_cmd(AppCmd::InputReady);
}

unsafe fn cstr_to_path(ptr: *const u8) -> PathBuf {
    if ptr.is_null() {
        return PathBuf::from("/data/user/0/com.micphone.app/files");
    }
    let mut len = 0usize;
    while *ptr.add(len) != 0 {
        len += 1;
    }
    PathBuf::from(String::from_utf8_lossy(core::slice::from_raw_parts(ptr, len)).into_owned())
}

#[no_mangle]
pub unsafe extern "C" fn ANativeActivity_onCreate(
    activity: *mut ANativeActivity,
    _saved_state: *mut c_void,
    _saved_state_size: usize,
) {
    if activity.is_null() || (*activity).callbacks.is_null() {
        return;
    }

    let act_global = jni_new_global((*activity).env, (*activity).clazz) as usize;
    if let Some(br) = OS_BRIDGE.get() {
        let mut g = br.activity_global.lock().unwrap_or_else(|e| e.into_inner());
        let old = *g;
        *g = act_global;
        if old != 0 {
            jni_del_global((*activity).env, old as jobject);
        }
    } else {
        let _ = OS_BRIDGE.set(OsBridge {
            vm: (*activity).vm as usize,
            activity_global: Mutex::new(act_global),
            wakelock_global: Mutex::new(0),
        });
    }

    let cb = &mut *(*activity).callbacks;
    cb.onStart = Some(cb_on_start);
    cb.onStop = Some(cb_on_stop);
    cb.onDestroy = Some(cb_on_destroy);
    cb.onNativeWindowCreated = Some(cb_on_window_created);
    cb.onNativeWindowResized = Some(cb_on_window_redraw);
    cb.onNativeWindowRedrawNeeded = Some(cb_on_window_redraw);
    cb.onNativeWindowDestroyed = Some(cb_on_window_destroyed);
    cb.onInputQueueCreated = Some(cb_on_input_created);
    cb.onInputQueueDestroyed = Some(cb_on_input_destroyed);

    if HANDLES.get().is_none() {
        let mut fds = [0i32; 2];
        if pipe(fds.as_mut_ptr()) == 0 {
            let data_dir = cstr_to_path((*activity).internal_data_path);
            let _ = std::fs::create_dir_all(&data_dir);
            let _ = HANDLES.set(BridgeHandles {
                cmd_write_fd: fds[1],
                pending_window: Mutex::new(0),
                pending_input: Mutex::new(0),
                sync_lock: Mutex::new(0),
                sync_cv: Condvar::new(),
                data_dir,
            });
            let read_fd = fds[0];
            thread::Builder::new()
                .name("micphone-ui".into())
                .spawn(move || native_event_loop(read_fd))
                .ok();
        }
    } else {
        post_cmd(AppCmd::Start);
    }
}
