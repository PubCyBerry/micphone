//! 100% Pure Rust + AArch64 NEON `ANativeActivity` implementation for Android 13+ (`arm64-v8a`).
//!
//! - Zero `.java`, zero `.kt`, zero `classes.dex` (`android:hasCode="false"`)
//! - Kernel `epoll`-backed `ALooper_pollOnce(-1)` event loop: 0.00% CPU when screen is off or idle
//! - Direct `ANativeWindow` RGBA8888 software surface blitter
//! - Linux POSIX `getifaddrs()` network interface inspection for Tailscale (`100.64.0.0/10`) & LAN IPs
//! - Raw C JNI vtable calls ONLY to built-in Android 13+ OS services (`RECORD_AUDIO` permission,
//!   `PowerManager.PARTIAL_WAKE_LOCK`, and `ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS`)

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
use crate::{
    poll_discovery_internal, read_telemetry_internal, set_gain_and_gate_internal,
    set_muted_internal, start_discovery_internal, start_engine, stop_discovery_internal,
    stop_engine, PowerMode, SHARED,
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
// Minimal Raw C JNI Helpers (calls Android 13+ OS services with 0 Java files!)
// ============================================================================

struct OsBridge {
    vm: usize,
    activity_global: Mutex<usize>,
    wakelock_global: Mutex<usize>,
}

static OS_BRIDGE: OnceLock<OsBridge> = OnceLock::new();

unsafe fn jni_del_global(env: *mut JNIEnv, obj: jobject) {
    if !obj.is_null() {
        let fns = *env;
        let f: unsafe extern "C" fn(*mut JNIEnv, jobject) = core::mem::transmute(*fns.add(22));
        f(env, obj);
    }
}

fn current_activity_global() -> Option<(usize, jobject)> {
    let br = OS_BRIDGE.get()?;
    let act = *br.activity_global.lock().unwrap_or_else(|e| e.into_inner()) as jobject;
    if act.is_null() {
        None
    } else {
        Some((br.vm, act))
    }
}

unsafe fn attach_jni(vm_ptr: *mut JavaVM) -> Option<*mut JNIEnv> {
    if vm_ptr.is_null() {
        return None;
    }
    let fns = *vm_ptr;
    // JNIInvokeInterface slot 4 = AttachCurrentThread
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
    if jni_clear_exc(env) {
        null_mut()
    } else {
        cls
    }
}

unsafe fn jni_get_method(env: *mut JNIEnv, cls: jclass, name: &[u8], sig: &[u8]) -> jmethodID {
    let fns = *env;
    let f: unsafe extern "C" fn(*mut JNIEnv, jclass, *const u8, *const u8) -> jmethodID =
        core::mem::transmute(*fns.add(33));
    let m = f(env, cls, name.as_ptr(), sig.as_ptr());
    if jni_clear_exc(env) {
        null_mut()
    } else {
        m
    }
}

unsafe fn jni_get_static_method(
    env: *mut JNIEnv,
    cls: jclass,
    name: &[u8],
    sig: &[u8],
) -> jmethodID {
    let fns = *env;
    let f: unsafe extern "C" fn(*mut JNIEnv, jclass, *const u8, *const u8) -> jmethodID =
        core::mem::transmute(*fns.add(113));
    let m = f(env, cls, name.as_ptr(), sig.as_ptr());
    if jni_clear_exc(env) {
        null_mut()
    } else {
        m
    }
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

unsafe fn jni_del_local(env: *mut JNIEnv, obj: jobject) {
    if !obj.is_null() {
        let fns = *env;
        let f: unsafe extern "C" fn(*mut JNIEnv, jobject) = core::mem::transmute(*fns.add(23));
        f(env, obj);
    }
}

unsafe fn os_ensure_mic_permission() -> bool {
    let Some((vm, act)) = current_activity_global() else {
        return false;
    };
    let Some(env) = attach_jni(vm as *mut JavaVM) else {
        return false;
    };
    let act_cls = jni_find_class(env, b"android/app/Activity\0");
    if act_cls.is_null() {
        return false;
    }

    let check_m = jni_get_method(env, act_cls, b"checkSelfPermission\0", b"(Ljava/lang/String;)I\0");
    let perm_str = jni_new_str(env, b"android.permission.RECORD_AUDIO\0");
    let call_int: unsafe extern "C" fn(*mut JNIEnv, jobject, jmethodID, *const jvalue) -> i32 =
        core::mem::transmute(*(*env).add(51));
    let args_chk = [jvalue { l: perm_str }];
    let granted = call_int(env, act, check_m, args_chk.as_ptr()) == 0;
    let _ = jni_clear_exc(env);

    if !granted {
        let str_cls = jni_find_class(env, b"java/lang/String\0");
        let new_arr: unsafe extern "C" fn(*mut JNIEnv, i32, jclass, jobject) -> jobjectArray =
            core::mem::transmute(*(*env).add(172));
        let arr = new_arr(env, 1, str_cls, perm_str);
        let req_m = jni_get_method(
            env,
            act_cls,
            b"requestPermissions\0",
            b"([Ljava/lang/String;I)V\0",
        );
        let call_void: unsafe extern "C" fn(*mut JNIEnv, jobject, jmethodID, *const jvalue) =
            core::mem::transmute(*(*env).add(63));
        let args_req = [jvalue { l: arr }, jvalue { i: 100 }];
        call_void(env, act, req_m, args_req.as_ptr());
        let _ = jni_clear_exc(env);
        jni_del_local(env, arr);
        jni_del_local(env, str_cls);
    }

    jni_del_local(env, perm_str);
    jni_del_local(env, act_cls);
    granted
}

unsafe fn os_set_wakelock(acquire: bool) {
    let Some(br) = OS_BRIDGE.get() else {
        return;
    };
    let Some(env) = attach_jni(br.vm as *mut JavaVM) else {
        return;
    };
    let mut wl_guard = br.wakelock_global.lock().unwrap_or_else(|e| e.into_inner());

    if *wl_guard == 0 && acquire {
        let act = *br.activity_global.lock().unwrap_or_else(|e| e.into_inner()) as jobject;
        if act.is_null() {
            return;
        }
        let act_cls = jni_find_class(env, b"android/app/Activity\0");
        let get_sys = jni_get_method(
            env,
            act_cls,
            b"getSystemService\0",
            b"(Ljava/lang/String;)Ljava/lang/Object;\0",
        );
        let pwr_str = jni_new_str(env, b"power\0");
        let call_obj: unsafe extern "C" fn(*mut JNIEnv, jobject, jmethodID, *const jvalue) -> jobject =
            core::mem::transmute(*(*env).add(36));
        let pm = call_obj(env, act, get_sys, [jvalue { l: pwr_str }].as_ptr());
        let _ = jni_clear_exc(env);

        if !pm.is_null() {
            let pm_cls = jni_find_class(env, b"android/os/PowerManager\0");
            let new_wl = jni_get_method(
                env,
                pm_cls,
                b"newWakeLock\0",
                b"(ILjava/lang/String;)Landroid/os/PowerManager$WakeLock;\0",
            );
            let tag = jni_new_str(env, b"MicPhone::NativeAudioLock\0");
            // PARTIAL_WAKE_LOCK = 1 (CPU stays awake while OLED display is completely OFF)
            let wl = call_obj(
                env,
                pm,
                new_wl,
                [jvalue { i: 1 }, jvalue { l: tag }].as_ptr(),
            );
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
    let Some((vm, act)) = current_activity_global() else {
        return false;
    };
    let Some(env) = attach_jni(vm as *mut JavaVM) else {
        return false;
    };
    let act_cls = jni_find_class(env, b"android/app/Activity\0");
    let get_sys = jni_get_method(
        env,
        act_cls,
        b"getSystemService\0",
        b"(Ljava/lang/String;)Ljava/lang/Object;\0",
    );
    let pwr_str = jni_new_str(env, b"power\0");
    let call_obj: unsafe extern "C" fn(*mut JNIEnv, jobject, jmethodID, *const jvalue) -> jobject =
        core::mem::transmute(*(*env).add(36));
    let pm = call_obj(env, act, get_sys, [jvalue { l: pwr_str }].as_ptr());
    let mut unrestricted = false;
    if !pm.is_null() {
        let pm_cls = jni_find_class(env, b"android/os/PowerManager\0");
        let ign_m = jni_get_method(
            env,
            pm_cls,
            b"isIgnoringBatteryOptimizations\0",
            b"(Ljava/lang/String;)Z\0",
        );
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
    let Some((vm, act)) = current_activity_global() else {
        return;
    };
    let Some(env) = attach_jni(vm as *mut JavaVM) else {
        return;
    };
    let uri_cls = jni_find_class(env, b"android/net/Uri\0");
    let parse_m = jni_get_static_method(
        env,
        uri_cls,
        b"parse\0",
        b"(Ljava/lang/String;)Landroid/net/Uri;\0",
    );
    let uri_str = jni_new_str(env, b"package:com.micphone.app\0");
    let call_static_obj: unsafe extern "C" fn(*mut JNIEnv, jclass, jmethodID, *const jvalue) -> jobject =
        core::mem::transmute(*(*env).add(116));
    let uri_obj = call_static_obj(env, uri_cls, parse_m, [jvalue { l: uri_str }].as_ptr());

    let intent_cls = jni_find_class(env, b"android/content/Intent\0");
    let ctor = jni_get_method(
        env,
        intent_cls,
        b"<init>\0",
        b"(Ljava/lang/String;Landroid/net/Uri;)V\0",
    );
    let action_str = jni_new_str(
        env,
        b"android.settings.REQUEST_IGNORE_BATTERY_OPTIMIZATIONS\0",
    );
    let new_obj: unsafe extern "C" fn(*mut JNIEnv, jclass, jmethodID, *const jvalue) -> jobject =
        core::mem::transmute(*(*env).add(30));
    let intent = new_obj(
        env,
        intent_cls,
        ctor,
        [jvalue { l: action_str }, jvalue { l: uri_obj }].as_ptr(),
    );

    if !intent.is_null() {
        let act_cls = jni_find_class(env, b"android/app/Activity\0");
        let start_m = jni_get_method(
            env,
            act_cls,
            b"startActivity\0",
            b"(Landroid/content/Intent;)V\0",
        );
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
// Pure POSIX `getifaddrs()` Network Interface Discovery (Zero Java!)
// ============================================================================

fn detect_phone_ips() -> (Option<Ipv4Addr>, Option<Ipv4Addr>) {
    let mut ts_ip = None;
    let mut lan_ip = None;
    unsafe {
        let mut head: *mut ifaddrs = null_mut();
        if getifaddrs(&mut head) == 0 && !head.is_null() {
            let mut cur = head;
            while !cur.is_null() {
                let addr = (*cur).ifa_addr;
                // AF_INET = 2, IFF_UP = 1, IFF_LOOPBACK = 8
                if !addr.is_null()
                    && (*addr).sa_family == 2
                    && ((*cur).ifa_flags & 1) != 0
                    && ((*cur).ifa_flags & 8) == 0
                {
                    let sin = &*(addr as *const sockaddr_in);
                    let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr));
                    let oct = ip.octets();
                    if oct[0] == 100 && (64..=127).contains(&oct[1]) {
                        ts_ip = Some(ip);
                    } else if (oct[0] == 192 && oct[1] == 168)
                        || oct[0] == 10
                        || (oct[0] == 172 && (16..=31).contains(&oct[1]))
                    {
                        lan_ip = Some(ip);
                    }
                }
                cur = (*cur).ifa_next;
            }
            freeifaddrs(head);
        }
    }
    (ts_ip, lan_ip)
}

// ============================================================================
// Native Activity State & Event-Driven UI Loop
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
        let deadline = std::time::Duration::from_millis(500);
        let _ = h.sync_cv.wait_timeout_while(g, deadline, |seq| *seq == before);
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
    Server,
    Settings,
}

#[derive(Clone, Copy)]
enum TouchAction {
    Tab(MobileTab),
    ToggleStream,
    ToggleMute,
    ConnectDiscovered,
    ToggleKeypad,
    KeyChar(char),
    KeyBackspace,
    KeyClear,
    GainDelta(i32),
    SetPowerMode(i32),
    ToggleVoiceDsp,
    ToggleAutoAccept,
    GateDelta(i32),
    RequestBatteryUnrestricted,
}

struct AppUiModel {
    tab: MobileTab,
    addr_input: String,
    keypad_open: bool,
    power_mode: i32,
    gain_pct: i32,
    gate_peak: i32,
    voice_dsp: bool,
    auto_accept: bool,
    battery_ok: bool,
    discovered_ip: Option<Ipv4Addr>,
    discovered_port: u16,
    phone_ts_ip: Option<Ipv4Addr>,
    phone_lan_ip: Option<Ipv4Addr>,
    zones: Vec<(UiRect, TouchAction)>,
    config_file: PathBuf,
}

impl AppUiModel {
    fn load(data_dir: PathBuf) -> Self {
        let config_file = data_dir.join("micphone_cfg.txt");
        let mut model = Self {
            tab: MobileTab::Server,
            addr_input: String::new(),
            keypad_open: false,
            power_mode: 1,
            gain_pct: 100,
            gate_peak: 180,
            voice_dsp: true,
            auto_accept: true,
            battery_ok: false,
            discovered_ip: None,
            discovered_port: 48765,
            phone_ts_ip: None,
            phone_lan_ip: None,
            zones: Vec::with_capacity(32),
            config_file,
        };
        if let Ok(txt) = std::fs::read_to_string(&model.config_file) {
            for line in txt.lines() {
                if let Some((k, v)) = line.split_once('=') {
                    match k {
                        "addr" => model.addr_input = v.to_string(),
                        "mode" => model.power_mode = v.parse().unwrap_or(1).clamp(0, 2),
                        "gain" => model.gain_pct = v.parse().unwrap_or(100).clamp(25, 300),
                        "gate" => model.gate_peak = v.parse().unwrap_or(180).clamp(0, 2000),
                        "dsp" => model.voice_dsp = v == "1",
                        "auto" => model.auto_accept = v == "1",
                        _ => {}
                    }
                }
            }
        }
        set_gain_and_gate_internal(model.gain_pct, model.gate_peak);
        model
    }

    fn save(&self) {
        let data = format!(
            "addr={}\nmode={}\ngain={}\ngate={}\ndsp={}\nauto={}\n",
            self.addr_input,
            self.power_mode,
            self.gain_pct,
            self.gate_peak,
            if self.voice_dsp { 1 } else { 0 },
            if self.auto_accept { 1 } else { 0 }
        );
        let _ = std::fs::write(&self.config_file, data);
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

const C_BG: u32 = rgba(11, 16, 27);
const C_NAV: u32 = rgba(16, 23, 38);
const C_CARD: u32 = rgba(20, 29, 47);
const C_BORDER: u32 = rgba(38, 52, 79);
const C_BTN: u32 = rgba(30, 42, 66);
const C_ACCENT: u32 = rgba(16, 185, 129);
const C_ACCENT_DARK: u32 = rgba(6, 95, 70);
const C_WARN: u32 = rgba(245, 158, 11);
const C_DANGER: u32 = rgba(220, 38, 38);
const C_TEXT: u32 = rgba(241, 245, 249);
const C_MUTED: u32 = rgba(148, 163, 184);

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
    let sc = (w / 270).clamp(2, 5); // e.g. 1080px -> scale=4
    let pad = w / 28;
    let top_inset = (buf.height / 22).max(sc * 12); // Clear Android 13+ camera punch-hole status bar

    // Top Navigation Bar
    let nav_h = sc * 22;
    cv.fill_rect(UiRect::new(0, 0, w, top_inset + nav_h), C_NAV);
    cv.draw_text(pad, top_inset + sc * 4, "MICPHONE", sc + 1, C_TEXT);
    cv.draw_text(
        pad,
        top_inset + sc * 14,
        "RUST + ARM64 NEON",
        (sc - 1).max(2),
        C_ACCENT,
    );

    let tab_w = w / 4;
    let srv_tab = UiRect::new(w - pad - tab_w * 2 - sc * 3, top_inset + sc * 3, w - pad - tab_w - sc * 3, top_inset + nav_h - sc * 3);
    let set_tab = UiRect::new(w - pad - tab_w, top_inset + sc * 3, w - pad, top_inset + nav_h - sc * 3);
    let on_srv = ui.tab == MobileTab::Server;
    cv.fill_round_card(
        srv_tab,
        if on_srv { C_ACCENT_DARK } else { C_BTN },
        if on_srv { C_ACCENT } else { C_BORDER },
        sc * 3,
    );
    cv.draw_text_centered(srv_tab, "SERVER", sc, C_TEXT);
    cv.fill_round_card(
        set_tab,
        if !on_srv { C_ACCENT_DARK } else { C_BTN },
        if !on_srv { C_ACCENT } else { C_BORDER },
        sc * 3,
    );
    cv.draw_text_centered(set_tab, "SETTINGS", sc, C_TEXT);
    ui.zones.push((srv_tab, TouchAction::Tab(MobileTab::Server)));
    ui.zones.push((set_tab, TouchAction::Tab(MobileTab::Settings)));

    let mut y = top_inset + nav_h + pad;

    if on_srv {
        // 1. Phone Tailscale / LAN IP Card
        let ip_h = sc * 22;
        let ip_card = UiRect::new(pad, y, w - pad, y + ip_h);
        cv.fill_round_card(ip_card, C_CARD, C_BORDER, sc * 4);
        cv.draw_text(pad * 2, y + sc * 4, "PHONE NETWORK", (sc - 1).max(2), C_MUTED);
        let ip_line = match (ui.phone_ts_ip, ui.phone_lan_ip) {
            (Some(ts), Some(lan)) => format!("TS {ts}  LAN {lan}"),
            (Some(ts), None) => format!("TAILSCALE: {ts}"),
            (None, Some(lan)) => format!("TS OFF | LAN: {lan}"),
            (None, None) => String::from("TAILSCALE: NOT CONNECTED"),
        };
        cv.draw_text(pad * 2, y + sc * 12, &ip_line, sc, C_ACCENT);
        y += ip_h + pad;

        // 2. Active Microphone Stream Card
        let stream_h = sc * 66;
        let scard = UiRect::new(pad, y, w - pad, y + stream_h);
        cv.fill_round_card(scard, C_CARD, C_BORDER, sc * 4);

        let streaming = SHARED.running.load(Ordering::Relaxed);
        let muted = SHARED.muted.load(Ordering::Relaxed);
        let (alive, dtx, _rstop, rtt_tenths, peak, pkts) = read_telemetry_internal();

        let (st_txt, st_col) = if !streaming {
            ("IDLE - READY TO STREAM", C_TEXT)
        } else if muted {
            ("MICROPHONE MUTED", C_WARN)
        } else if dtx {
            ("LIVE (DTX RADIO SLEEP)", C_ACCENT)
        } else {
            ("LIVE STREAMING", C_ACCENT)
        };
        cv.draw_text(pad * 2, y + sc * 5, st_txt, sc, st_col);

        let sub_txt = if streaming {
            let rtt_ms = (rtt_tenths as f32) / 10.0;
            let link = if alive { "PC LINKED" } else { "SENDING UDP" };
            format!("{link} | RTT {rtt_ms:.1}MS | PKT {pkts}")
        } else {
            String::from("TAP START OR CONNECT FROM PC PLAYER")
        };
        cv.draw_text(pad * 2, y + sc * 14, &sub_txt, (sc - 1).max(2), C_MUTED);

        // Segmented VU Meter
        let vu_rc = UiRect::new(pad * 2, y + sc * 22, w - pad * 2, y + sc * 30);
        cv.fill_round_card(vu_rc, C_NAV, C_BORDER, sc * 2);
        let segs = 24;
        let inner_w = vu_rc.w() - sc * 4;
        let seg_w = (inner_w / segs) - sc;
        let lit = if streaming && !muted {
            ((peak.min(1000) * (segs as u32)) / 1000) as i32
        } else {
            0
        };
        for s in 0..segs {
            let sx = vu_rc.x0 + sc * 2 + s * (seg_w + sc);
            let sr = UiRect::new(sx, vu_rc.y0 + sc * 2, sx + seg_w, vu_rc.y1 - sc * 2);
            let col = if s >= lit {
                rgba(28, 38, 58)
            } else if s > 20 {
                C_DANGER
            } else if s > 15 {
                C_WARN
            } else {
                C_ACCENT
            };
            cv.fill_rect(sr, col);
        }

        // Start/Stop + Mute buttons
        let btn_y = y + sc * 34;
        let btn_h = sc * 14;
        let mid_x = pad * 2 + ((w - pad * 4) * 3) / 5;
        let start_rc = UiRect::new(pad * 2, btn_y, mid_x - sc * 2, btn_y + btn_h);
        let mute_rc = UiRect::new(mid_x + sc * 2, btn_y, w - pad * 2, btn_y + btn_h);

        if streaming {
            cv.fill_round_card(start_rc, C_DANGER, C_DANGER, sc * 3);
            cv.draw_text_centered(start_rc, "STOP STREAM", sc, C_TEXT);
            cv.fill_round_card(
                mute_rc,
                if muted { rgba(120, 53, 15) } else { C_BTN },
                if muted { C_WARN } else { C_BORDER },
                sc * 3,
            );
            cv.draw_text_centered(mute_rc, if muted { "UNMUTE" } else { "MUTE" }, sc, C_TEXT);
            ui.zones.push((mute_rc, TouchAction::ToggleMute));
        } else {
            cv.fill_round_card(start_rc, C_ACCENT, C_ACCENT, sc * 3);
            cv.draw_text_centered(start_rc, "START MIC", sc, C_BG);
            cv.fill_round_card(mute_rc, C_NAV, C_BORDER, sc * 3);
            cv.draw_text_centered(mute_rc, "MUTE", sc, C_MUTED);
        }
        ui.zones.push((start_rc, TouchAction::ToggleStream));

        // Gain controls [- 15%] [ VOLUME: 100% ] [+ 15%]
        let gy = y + sc * 51;
        let gh = sc * 11;
        let gm_rc = UiRect::new(pad * 2, gy, pad * 2 + sc * 18, gy + gh);
        let gp_rc = UiRect::new(w - pad * 2 - sc * 18, gy, w - pad * 2, gy + gh);
        let gl_rc = UiRect::new(gm_rc.x1 + sc * 2, gy, gp_rc.x0 - sc * 2, gy + gh);
        cv.fill_round_card(gm_rc, C_BTN, C_BORDER, sc * 2);
        cv.draw_text_centered(gm_rc, "-", sc, C_TEXT);
        cv.fill_round_card(gp_rc, C_BTN, C_BORDER, sc * 2);
        cv.draw_text_centered(gp_rc, "+", sc, C_TEXT);
        cv.draw_text_centered(gl_rc, &format!("VOLUME: {}%", ui.gain_pct), sc, C_TEXT);
        ui.zones.push((gm_rc, TouchAction::GainDelta(-15)));
        ui.zones.push((gp_rc, TouchAction::GainDelta(15)));

        y += stream_h + pad;

        // 3. Discovered PC + Target IP & Built-In Touch Numeric Pad Card
        let pc_h = if ui.keypad_open { sc * 90 } else { sc * 44 };
        let pcard = UiRect::new(pad, y, w - pad, y + pc_h);
        cv.fill_round_card(pcard, C_CARD, C_BORDER, sc * 4);

        if let Some(dip) = ui.discovered_ip {
            let db_rc = UiRect::new(pad * 2, y + sc * 4, w - pad * 2, y + sc * 18);
            cv.fill_round_card(db_rc, C_ACCENT_DARK, C_ACCENT, sc * 3);
            cv.draw_text_centered(
                db_rc,
                &format!("CONNECT PC {dip}:{}", ui.discovered_port),
                sc,
                C_TEXT,
            );
            ui.zones.push((db_rc, TouchAction::ConnectDiscovered));
        } else {
            cv.draw_text(
                pad * 2,
                y + sc * 8,
                "LISTENING FOR PC TAILSCALE BEACON...",
                (sc - 1).max(2),
                C_MUTED,
            );
        }

        let ip_box_y = y + sc * 22;
        let edit_btn_w = sc * 32;
        let ip_box = UiRect::new(pad * 2, ip_box_y, w - pad * 2 - edit_btn_w - sc * 2, ip_box_y + sc * 14);
        let edit_btn = UiRect::new(ip_box.x1 + sc * 2, ip_box_y, w - pad * 2, ip_box_y + sc * 14);
        cv.fill_round_card(
            ip_box,
            C_NAV,
            if ui.keypad_open { C_ACCENT } else { C_BORDER },
            sc * 3,
        );
        let disp_ip = if ui.addr_input.is_empty() {
            "TAP TO ENTER PC IP"
        } else {
            ui.addr_input.as_str()
        };
        cv.draw_text(
            ip_box.x0 + sc * 3,
            ip_box.y0 + sc * 3,
            disp_ip,
            sc,
            if ui.addr_input.is_empty() { C_MUTED } else { C_TEXT },
        );
        cv.fill_round_card(edit_btn, C_BTN, C_BORDER, sc * 3);
        cv.draw_text_centered(
            edit_btn,
            if ui.keypad_open { "DONE" } else { "KEYPAD" },
            (sc - 1).max(2),
            C_TEXT,
        );
        ui.zones.push((ip_box, TouchAction::ToggleKeypad));
        ui.zones.push((edit_btn, TouchAction::ToggleKeypad));

        if ui.keypad_open {
            let keys: [[(&str, TouchAction); 4]; 4] = [
                [
                    ("1", TouchAction::KeyChar('1')),
                    ("2", TouchAction::KeyChar('2')),
                    ("3", TouchAction::KeyChar('3')),
                    ("DEL", TouchAction::KeyBackspace),
                ],
                [
                    ("4", TouchAction::KeyChar('4')),
                    ("5", TouchAction::KeyChar('5')),
                    ("6", TouchAction::KeyChar('6')),
                    ("CLR", TouchAction::KeyClear),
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
                    ("100.", TouchAction::KeyChar('T')),
                    ("OK", TouchAction::ToggleKeypad),
                ],
            ];
            let ky0 = ip_box_y + sc * 17;
            let kw = (w - pad * 4 - sc * 6) / 4;
            let kh = sc * 11;
            for (r_idx, row) in keys.iter().enumerate() {
                for (c_idx, (lbl, act)) in row.iter().enumerate() {
                    let kx = pad * 2 + (c_idx as i32) * (kw + sc * 2);
                    let ky = ky0 + (r_idx as i32) * (kh + sc * 2);
                    let krc = UiRect::new(kx, ky, kx + kw, ky + kh);
                    cv.fill_round_card(krc, C_BTN, C_BORDER, sc * 2);
                    cv.draw_text_centered(krc, lbl, sc, C_TEXT);
                    ui.zones.push((krc, *act));
                }
            }
        }
    } else {
        // SETTINGS TAB
        let p_card_h = sc * 60;
        let p_card = UiRect::new(pad, y, w - pad, y + p_card_h);
        cv.fill_round_card(p_card, C_CARD, C_BORDER, sc * 4);
        cv.draw_text(pad * 2, y + sc * 5, "POWER & AUDIO PROFILE", sc, C_TEXT);

        let modes = [
            (0, "ECO 24KHZ ADPCM 96K + DTX"),
            (1, "STANDARD 48KHZ PCM16 + DTX"),
            (2, "LOW LATENCY 48KHZ 5MS"),
        ];
        for (idx, (m_val, lbl)) in modes.iter().enumerate() {
            let my = y + sc * 15 + (idx as i32) * (sc * 14);
            let mrc = UiRect::new(pad * 2, my, w - pad * 2, my + sc * 12);
            let active = ui.power_mode == *m_val;
            cv.fill_round_card(
                mrc,
                if active { C_ACCENT_DARK } else { C_BTN },
                if active { C_ACCENT } else { C_BORDER },
                sc * 3,
            );
            cv.draw_text_centered(mrc, lbl, (sc - 1).max(2), C_TEXT);
            ui.zones.push((mrc, TouchAction::SetPowerMode(*m_val)));
        }
        y += p_card_h + pad;

        // DSP & Screen-Off Battery Card
        let d_card_h = sc * 74;
        let d_card = UiRect::new(pad, y, w - pad, y + d_card_h);
        cv.fill_round_card(d_card, C_CARD, C_BORDER, sc * 4);
        cv.draw_text(pad * 2, y + sc * 5, "HARDWARE DSP & SCREEN-OFF", sc, C_TEXT);

        let dsp_rc = UiRect::new(pad * 2, y + sc * 15, w - pad * 2, y + sc * 27);
        cv.fill_round_card(
            dsp_rc,
            if ui.voice_dsp { C_ACCENT_DARK } else { C_BTN },
            if ui.voice_dsp { C_ACCENT } else { C_BORDER },
            sc * 3,
        );
        cv.draw_text_centered(
            dsp_rc,
            if ui.voice_dsp {
                "HW VOICE DSP (AEC/NS): ON"
            } else {
                "HW VOICE DSP: OFF (RAW MIC)"
            },
            (sc - 1).max(2),
            C_TEXT,
        );
        ui.zones.push((dsp_rc, TouchAction::ToggleVoiceDsp));

        let auto_rc = UiRect::new(pad * 2, y + sc * 30, w - pad * 2, y + sc * 42);
        cv.fill_round_card(
            auto_rc,
            if ui.auto_accept { C_ACCENT_DARK } else { C_BTN },
            if ui.auto_accept { C_ACCENT } else { C_BORDER },
            sc * 3,
        );
        cv.draw_text_centered(
            auto_rc,
            if ui.auto_accept {
                "PC 1-CLICK AUTO-CONNECT: ON"
            } else {
                "PC 1-CLICK AUTO-CONNECT: OFF"
            },
            (sc - 1).max(2),
            C_TEXT,
        );
        ui.zones.push((auto_rc, TouchAction::ToggleAutoAccept));

        let gy = y + sc * 45;
        let gm = UiRect::new(pad * 2, gy, pad * 2 + sc * 18, gy + sc * 11);
        let gp = UiRect::new(w - pad * 2 - sc * 18, gy, w - pad * 2, gy + sc * 11);
        let gl = UiRect::new(gm.x1 + sc * 2, gy, gp.x0 - sc * 2, gy + sc * 11);
        cv.fill_round_card(gm, C_BTN, C_BORDER, sc * 2);
        cv.draw_text_centered(gm, "-", sc, C_TEXT);
        cv.fill_round_card(gp, C_BTN, C_BORDER, sc * 2);
        cv.draw_text_centered(gp, "+", sc, C_TEXT);
        cv.draw_text_centered(
            gl,
            &format!("DTX GATE: {}", ui.gate_peak),
            (sc - 1).max(2),
            C_TEXT,
        );
        ui.zones.push((gm, TouchAction::GateDelta(-40)));
        ui.zones.push((gp, TouchAction::GateDelta(40)));

        let bat_rc = UiRect::new(pad * 2, y + sc * 59, w - pad * 2, y + sc * 71);
        cv.fill_round_card(
            bat_rc,
            if ui.battery_ok { C_ACCENT_DARK } else { C_BTN },
            if ui.battery_ok { C_ACCENT } else { C_WARN },
            sc * 3,
        );
        cv.draw_text_centered(
            bat_rc,
            if ui.battery_ok {
                "SCREEN-OFF BATTERY: UNRESTRICTED"
            } else {
                "ALLOW UNRESTRICTED BATTERY"
            },
            (sc - 1).max(2),
            C_TEXT,
        );
        ui.zones.push((bat_rc, TouchAction::RequestBatteryUnrestricted));
    }

    let _ = ANativeWindow_unlockAndPost(win);
}

unsafe fn handle_touch(x: i32, y: i32, ui: &mut AppUiModel) {
    let hit = ui
        .zones
        .iter()
        .find(|(rc, _)| rc.contains(x, y))
        .map(|(_, a)| *a);
    let Some(act) = hit else {
        return;
    };

    match act {
        TouchAction::Tab(t) => {
            ui.tab = t;
            if t == MobileTab::Settings {
                ui.battery_ok = os_is_battery_unrestricted();
            }
        }
        TouchAction::ToggleStream => {
            if SHARED.running.load(Ordering::Relaxed) {
                stop_engine();
                os_set_wakelock(false);
            } else if os_ensure_mic_permission() {
                if let Some((ip, port)) = ui.parse_addr() {
                    os_set_wakelock(true);
                    if start_engine(ip, port, 0, PowerMode::from_i32(ui.power_mode), ui.voice_dsp)
                        .is_err()
                    {
                        os_set_wakelock(false);
                    }
                } else {
                    ui.keypad_open = true;
                }
            }
        }
        TouchAction::ToggleMute => {
            let next = !SHARED.muted.load(Ordering::Relaxed);
            set_muted_internal(next);
        }
        TouchAction::ConnectDiscovered => {
            if let Some(ip) = ui.discovered_ip {
                ui.addr_input = format!("{ip}:{}", ui.discovered_port);
                ui.save();
                if os_ensure_mic_permission() {
                    os_set_wakelock(true);
                    if start_engine(
                        ip,
                        ui.discovered_port,
                        0,
                        PowerMode::from_i32(ui.power_mode),
                        ui.voice_dsp,
                    )
                    .is_err()
                    {
                        os_set_wakelock(false);
                    }
                }
            }
        }
        TouchAction::ToggleKeypad => {
            ui.keypad_open = !ui.keypad_open;
            if !ui.keypad_open {
                ui.save();
            }
        }
        TouchAction::KeyChar('T') => {
            if ui.addr_input.len() <= 18 {
                ui.addr_input.push_str("100.");
            }
        }
        TouchAction::KeyChar(c) => {
            if ui.addr_input.len() < 21 {
                ui.addr_input.push(c);
            }
        }
        TouchAction::KeyBackspace => {
            ui.addr_input.pop();
        }
        TouchAction::KeyClear => {
            ui.addr_input.clear();
        }
        TouchAction::GainDelta(d) => {
            ui.gain_pct = (ui.gain_pct + d).clamp(25, 300);
            set_gain_and_gate_internal(ui.gain_pct, ui.gate_peak);
            ui.save();
        }
        TouchAction::SetPowerMode(m) => {
            ui.power_mode = m;
            ui.save();
        }
        TouchAction::ToggleVoiceDsp => {
            ui.voice_dsp = !ui.voice_dsp;
            ui.save();
        }
        TouchAction::ToggleAutoAccept => {
            ui.auto_accept = !ui.auto_accept;
            ui.save();
        }
        TouchAction::GateDelta(d) => {
            ui.gate_peak = (ui.gate_peak + d).clamp(0, 2000);
            set_gain_and_gate_internal(ui.gain_pct, ui.gate_peak);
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
    let (ts, lan) = detect_phone_ips();
    ui.phone_ts_ip = ts;
    ui.phone_lan_ip = lan;
    ui.battery_ok = os_is_battery_unrestricted();
    let _ = os_ensure_mic_permission();

    start_discovery_internal(0);

    let mut cur_win: *mut ANativeWindow = null_mut();
    let mut cur_input: *mut AInputQueue = null_mut();
    let mut visible = false;
    let mut dirty = true;

    loop {
        // Power-critical timeout policy:
        // - Screen OFF / hidden (`!visible` or `cur_win.is_null()`): `-1` (infinite kernel epoll sleep, 0.00% UI CPU!)
        // - Visible & streaming: `80` ms (~12.5 Hz smooth VU meter)
        // - Visible & idle (listening for PC discovery): `500` ms (2 Hz ultra-low wakeup)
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
                        let (ts2, lan2) = detect_phone_ips();
                        ui.phone_ts_ip = ts2;
                        ui.phone_lan_ip = lan2;
                        ui.battery_ok = os_is_battery_unrestricted();
                        start_discovery_internal(0);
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
                        let w_ptr = *handles
                            .pending_window
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            as *mut ANativeWindow;
                        cur_win = w_ptr;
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
                        cur_input = *handles
                            .pending_input
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            as *mut AInputQueue;
                        if !cur_input.is_null() {
                            AInputQueue_attachLooper(
                                cur_input,
                                looper,
                                IDENT_INPUT,
                                null(),
                                null_mut(),
                            );
                        }
                    }
                    x if x == AppCmd::InputLost as u8 => {
                        if !cur_input.is_null() {
                            AInputQueue_detachLooper(cur_input);
                            cur_input = null_mut();
                        }
                        signal_sync_ack();
                    }
                    x if x == AppCmd::Redraw as u8 => {
                        dirty = true;
                    }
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
                    if action == AMOTION_EVENT_ACTION_DOWN {
                        let tx = AMotionEvent_getX(ev, 0) as i32;
                        let ty = AMotionEvent_getY(ev, 0) as i32;
                        handle_touch(tx, ty, &mut ui);
                        dirty = true;
                    }
                    handled = 1;
                }
                AInputQueue_finishEvent(cur_input, ev, handled);
            }
        }

        // Poll PC discovery & remote stop
        if let Some((is_invite, port, ip)) = poll_discovery_internal() {
            ui.discovered_ip = Some(ip);
            ui.discovered_port = port;
            if ui.addr_input.is_empty() {
                ui.addr_input = format!("{ip}:{port}");
            }
            if is_invite && ui.auto_accept && !SHARED.running.load(Ordering::Relaxed) {
                if os_ensure_mic_permission() {
                    os_set_wakelock(true);
                    if start_engine(
                        ip,
                        port,
                        0,
                        PowerMode::from_i32(ui.power_mode),
                        ui.voice_dsp,
                    )
                    .is_err()
                    {
                        os_set_wakelock(false);
                    }
                }
            }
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
// `ANativeActivity` Lifecycle Callbacks & Sole Entrypoint
// ============================================================================

unsafe extern "C" fn cb_on_start(_act: *mut ANativeActivity) {
    post_cmd(AppCmd::Start);
}

unsafe extern "C" fn cb_on_stop(_act: *mut ANativeActivity) {
    post_cmd(AppCmd::Stop);
}

unsafe extern "C" fn cb_on_destroy(_act: *mut ANativeActivity) {
    post_cmd_and_wait(AppCmd::Destroy);
}

unsafe extern "C" fn cb_on_window_created(_act: *mut ANativeActivity, win: *mut ANativeWindow) {
    if !win.is_null() {
        ANativeWindow_acquire(win);
        if let Some(h) = HANDLES.get() {
            *h.pending_window.lock().unwrap_or_else(|e| e.into_inner()) = win as usize;
        }
        post_cmd(AppCmd::WindowReady);
    }
}

unsafe extern "C" fn cb_on_window_redraw(_act: *mut ANativeActivity, _win: *mut ANativeWindow) {
    post_cmd(AppCmd::Redraw);
}

unsafe extern "C" fn cb_on_window_destroyed(_act: *mut ANativeActivity, _win: *mut ANativeWindow) {
    post_cmd_and_wait(AppCmd::WindowLost);
}

unsafe extern "C" fn cb_on_input_created(_act: *mut ANativeActivity, queue: *mut AInputQueue) {
    if let Some(h) = HANDLES.get() {
        *h.pending_input.lock().unwrap_or_else(|e| e.into_inner()) = queue as usize;
    }
    post_cmd(AppCmd::InputReady);
}

unsafe extern "C" fn cb_on_input_destroyed(_act: *mut ANativeActivity, _queue: *mut AInputQueue) {
    post_cmd_and_wait(AppCmd::InputLost);
}

unsafe fn cstr_to_path(ptr: *const u8) -> PathBuf {
    if ptr.is_null() {
        return PathBuf::from("/data/user/0/com.micphone.app/files");
    }
    let mut len = 0usize;
    while *ptr.add(len) != 0 {
        len += 1;
    }
    let s = String::from_utf8_lossy(core::slice::from_raw_parts(ptr, len)).into_owned();
    PathBuf::from(s)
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
