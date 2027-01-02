//! 100% Pure Rust + AArch64 NEON `ANativeActivity` for Android 13+ (`arm64-v8a`).
//!
//! - One frame for every refresh of the display while anything moves (`AChoreographer`), none while nothing does
//! - Corner-only SDF, scrolling in step with the display, and press-on-down / fire-on-up touches
//! - Multi-PC simulcast toggle list (`1 Phone -> up to 4 PCs`), Audio Quality (`16/24/48 kHz`),
//!   Uncompressed PCM16 toggle, Latency (`5/10/20 ms`), Ambient Noise Removal, and Keyboard Sound Suppression
//! - Native Android Skia glyph cache via `libjnigraphics.so` (full Korean + Latin + real 600 SemiBold)
//! - Zero Java, zero Kotlin. The classes that Android starts come from `soundlink-dex` and have only native methods

#![allow(non_camel_case_types, non_snake_case)]

use core::cell::Cell;
use core::ffi::c_void;
use core::ptr::{null, null_mut};
use std::sync::atomic::{AtomicI32, AtomicUsize};
use std::sync::{Condvar, OnceLock};
use std::thread;
use std::time::{Duration, SystemTime};

use soundlink_core::update::Named;

mod mic_service;
mod update;

use super::*;

use crate::ttf::CachedGlyph;
use crate::{
    drop_pc_internal, list_discovered_pcs_internal, model_name, set_muted_internal, start_discovery_internal,
    start_engine_multi, stop_discovery_internal, stop_engine,
};

// ============================================================================
// Raw Android NDK C FFI (`libandroid.so` + `libjnigraphics.so` + `libc.so`)
// ============================================================================

type jobject = *mut c_void;
type jclass = *mut c_void;
type jstring = *mut c_void;
type jobjectArray = *mut c_void;
type jmethodID = *mut c_void;
type jfieldID = *mut c_void;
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
pub type AChoreographer = c_void;
type AChoreographerFrameCallbackData = c_void;
type AChoreographer_vsyncCallback = unsafe extern "C" fn(*const AChoreographerFrameCallbackData, *mut c_void);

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
const AMOTION_EVENT_ACTION_CANCEL: i32 = 3;
/// One of several fingers leaves. Its index follows in the next byte.
const AMOTION_EVENT_ACTION_POINTER_UP: i32 = 6;
/// Mouse wheel or touchpad.
const AMOTION_EVENT_ACTION_SCROLL: i32 = 8;
const AMOTION_EVENT_AXIS_VSCROLL: i32 = 9;

/// Distance in dp after which a touch is no tap any more, as everywhere on Android.
const TOUCH_SLOP: f32 = 8.0;
/// More frames per second than any display shows. Android takes its fastest mode for this.
const HIGHEST_RATE: f32 = 240.0;

const IDENT_PIPE: i32 = 1;
const IDENT_INPUT: i32 = 2;

#[link(name = "nativewindow")]
extern "C" {
    fn ANativeWindow_setFrameRate(window: *mut ANativeWindow, frame_rate: f32, compatibility: i8) -> i32;
}

#[link(name = "android")]
extern "C" {
    fn ANativeWindow_acquire(window: *mut ANativeWindow);
    fn ANativeWindow_release(window: *mut ANativeWindow);
    fn ANativeWindow_setBuffersGeometry(window: *mut ANativeWindow, width: i32, height: i32, format: i32) -> i32;
    fn ANativeWindow_lock(window: *mut ANativeWindow, out_buffer: *mut ANativeWindow_Buffer, in_out_dirty_bounds: *mut ARect) -> i32;
    fn ANativeWindow_unlockAndPost(window: *mut ANativeWindow) -> i32;

    fn ALooper_prepare(opts: i32) -> *mut ALooper;
    fn ALooper_forThread() -> *mut ALooper;
    fn ALooper_addFd(looper: *mut ALooper, fd: i32, ident: i32, events: i32, callback: *const c_void, data: *mut c_void) -> i32;
    fn ALooper_pollOnce(timeout_millis: i32, out_fd: *mut i32, out_events: *mut i32, out_data: *mut *mut c_void) -> i32;


    fn AChoreographer_getInstance() -> *mut AChoreographer;
    fn AChoreographer_postVsyncCallback(
        choreographer: *mut AChoreographer,
        callback: AChoreographer_vsyncCallback,
        data: *mut c_void,
    );
    fn AChoreographerFrameCallbackData_getFrameTimeNanos(data: *const AChoreographerFrameCallbackData) -> i64;
    fn AChoreographerFrameCallbackData_getPreferredFrameTimelineIndex(data: *const AChoreographerFrameCallbackData) -> usize;
    fn AChoreographerFrameCallbackData_getFrameTimelineExpectedPresentationTimeNanos(
        data: *const AChoreographerFrameCallbackData,
        index: usize,
    ) -> i64;

    fn AInputQueue_attachLooper(queue: *mut AInputQueue, looper: *mut ALooper, ident: i32, callback: *const c_void, data: *mut c_void);
    fn AInputQueue_detachLooper(queue: *mut AInputQueue);
    fn AInputQueue_getEvent(queue: *mut AInputQueue, out_event: *mut *mut AInputEvent) -> i32;
    fn AInputQueue_preDispatchEvent(queue: *mut AInputQueue, event: *mut AInputEvent) -> i32;
    fn AInputQueue_finishEvent(queue: *mut AInputQueue, event: *mut AInputEvent, handled: i32);
    fn AInputEvent_getType(event: *const AInputEvent) -> i32;
    fn AMotionEvent_getAction(event: *const AInputEvent) -> i32;
    fn AMotionEvent_getX(event: *const AInputEvent, pointer_index: usize) -> f32;
    fn AMotionEvent_getY(event: *const AInputEvent, pointer_index: usize) -> f32;
    fn AMotionEvent_getEventTime(event: *const AInputEvent) -> i64;
    fn AMotionEvent_getHistorySize(event: *const AInputEvent) -> usize;
    fn AMotionEvent_getHistoricalEventTime(event: *const AInputEvent, history_index: usize) -> i64;
    fn AMotionEvent_getHistoricalY(event: *const AInputEvent, pointer_index: usize, history_index: usize) -> f32;
    fn AMotionEvent_getAxisValue(event: *const AInputEvent, axis: i32, pointer_index: usize) -> f32;
}

#[link(name = "jnigraphics")]
extern "C" {
    fn AndroidBitmap_lockPixels(env: *mut JNIEnv, jbitmap: jobject, addr_ptr: *mut *mut c_void) -> i32;
    fn AndroidBitmap_unlockPixels(env: *mut JNIEnv, jbitmap: jobject) -> i32;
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
    fn __system_property_get(name: *const u8, value: *mut u8) -> i32;
}

/// A refresh of the display that the event loop has asked for.
#[derive(Clone, Copy)]
struct Refresh {
    start: i64,
    /// When the frame drawn for it will be visible. The display can change its rate at any time, so motion follows
    /// this instead of the time at which the frame is drawn.
    shown: i64,
}

unsafe extern "C" fn on_refresh(data: *const AChoreographerFrameCallbackData, refresh: *mut c_void) {
    let index = AChoreographerFrameCallbackData_getPreferredFrameTimelineIndex(data);
    (*refresh.cast::<Cell<Option<Refresh>>>()).set(Some(Refresh {
        start: AChoreographerFrameCallbackData_getFrameTimeNanos(data),
        shown: AChoreographerFrameCallbackData_getFrameTimelineExpectedPresentationTimeNanos(data, index),
    }));
}

fn detect_android_locale() -> Lang {
    let keys: [&[u8]; 2] = [b"persist.sys.locale\0", b"ro.product.locale\0"];
    for key in keys {
        let mut buf = [0u8; 64];
        let n = unsafe { __system_property_get(key.as_ptr(), buf.as_mut_ptr()) };
        if n > 0 {
            let s = String::from_utf8_lossy(&buf[..(n as usize).min(buf.len())]);
            if s.starts_with("ko") || s.starts_with("KO") {
                return Lang::Ko;
            }
            if !s.trim().is_empty() {
                return Lang::En;
            }
        }
    }
    Lang::En
}

// ============================================================================
// Raw C JNI OS Service & Native Skia Glyph Bridge (Zero Java Files!)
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

/// Has to run before a thread ends that used `attach_jni`.
unsafe fn detach_jni() {
    if let Some(bridge) = OS_BRIDGE.get() {
        let vm = bridge.vm as *mut JavaVM;
        let fns = *vm;
        let detach: unsafe extern "C" fn(*mut JavaVM) -> i32 = core::mem::transmute(*fns.add(5));
        detach(vm);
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
    let f: unsafe extern "C" fn(*mut JNIEnv, *const u8) -> jclass = core::mem::transmute(*fns.add(6));
    let cls = f(env, name.as_ptr());
    if jni_clear_exc(env) { null_mut() } else { cls }
}

unsafe fn jni_get_method(env: *mut JNIEnv, cls: jclass, name: &[u8], sig: &[u8]) -> jmethodID {
    let fns = *env;
    let f: unsafe extern "C" fn(*mut JNIEnv, jclass, *const u8, *const u8) -> jmethodID = core::mem::transmute(*fns.add(33));
    let m = f(env, cls, name.as_ptr(), sig.as_ptr());
    if jni_clear_exc(env) { null_mut() } else { m }
}

unsafe fn jni_get_static_method(env: *mut JNIEnv, cls: jclass, name: &[u8], sig: &[u8]) -> jmethodID {
    let fns = *env;
    let f: unsafe extern "C" fn(*mut JNIEnv, jclass, *const u8, *const u8) -> jmethodID = core::mem::transmute(*fns.add(113));
    let m = f(env, cls, name.as_ptr(), sig.as_ptr());
    if jni_clear_exc(env) { null_mut() } else { m }
}

unsafe fn jni_get_static_field(env: *mut JNIEnv, cls: jclass, name: &[u8], sig: &[u8]) -> jfieldID {
    let fns = *env;
    let f: unsafe extern "C" fn(*mut JNIEnv, jclass, *const u8, *const u8) -> jfieldID = core::mem::transmute(*fns.add(144));
    let id = f(env, cls, name.as_ptr(), sig.as_ptr());
    if jni_clear_exc(env) { null_mut() } else { id }
}

unsafe fn jni_get_static_obj_field(env: *mut JNIEnv, cls: jclass, fid: jfieldID) -> jobject {
    let fns = *env;
    let f: unsafe extern "C" fn(*mut JNIEnv, jclass, jfieldID) -> jobject = core::mem::transmute(*fns.add(145));
    let o = f(env, cls, fid);
    if jni_clear_exc(env) { null_mut() } else { o }
}

unsafe fn jni_new_object(env: *mut JNIEnv, cls: jclass, ctor: jmethodID, args: *const jvalue) -> jobject {
    let fns = *env;
    let f: unsafe extern "C" fn(*mut JNIEnv, jclass, jmethodID, *const jvalue) -> jobject = core::mem::transmute(*fns.add(30));
    let o = f(env, cls, ctor, args);
    if jni_clear_exc(env) { null_mut() } else { o }
}

unsafe fn jni_call_obj(env: *mut JNIEnv, obj: jobject, m: jmethodID, args: *const jvalue) -> jobject {
    let fns = *env;
    let f: unsafe extern "C" fn(*mut JNIEnv, jobject, jmethodID, *const jvalue) -> jobject = core::mem::transmute(*fns.add(36));
    let o = f(env, obj, m, args);
    if jni_clear_exc(env) { null_mut() } else { o }
}

unsafe fn jni_call_float(env: *mut JNIEnv, obj: jobject, m: jmethodID, args: *const jvalue) -> f32 {
    let fns = *env;
    let f: unsafe extern "C" fn(*mut JNIEnv, jobject, jmethodID, *const jvalue) -> f32 = core::mem::transmute(*fns.add(57));
    let v = f(env, obj, m, args);
    if jni_clear_exc(env) { 0.0 } else { v }
}

unsafe fn jni_call_void(env: *mut JNIEnv, obj: jobject, m: jmethodID, args: *const jvalue) {
    let fns = *env;
    let f: unsafe extern "C" fn(*mut JNIEnv, jobject, jmethodID, *const jvalue) = core::mem::transmute(*fns.add(63));
    f(env, obj, m, args);
    let _ = jni_clear_exc(env);
}

unsafe fn jni_call_static_obj(env: *mut JNIEnv, cls: jclass, m: jmethodID, args: *const jvalue) -> jobject {
    let fns = *env;
    let f: unsafe extern "C" fn(*mut JNIEnv, jclass, jmethodID, *const jvalue) -> jobject = core::mem::transmute(*fns.add(116));
    let o = f(env, cls, m, args);
    if jni_clear_exc(env) { null_mut() } else { o }
}

/// Method `name` of the class of `obj`, or null when either is missing.
unsafe fn jni_method(env: *mut JNIEnv, obj: jobject, name: &[u8], sig: &[u8]) -> jmethodID {
    if obj.is_null() {
        return null_mut();
    }
    let fns = *env;
    let get_class: unsafe extern "C" fn(*mut JNIEnv, jobject) -> jclass = core::mem::transmute(*fns.add(31));
    let cls = get_class(env, obj);
    let m = jni_get_method(env, cls, name, sig);
    jni_del_local(env, cls);
    m
}

unsafe fn jni_run(env: *mut JNIEnv, obj: jobject, name: &[u8], sig: &[u8], args: &[jvalue]) {
    let m = jni_method(env, obj, name, sig);
    if !m.is_null() {
        jni_call_void(env, obj, m, args.as_ptr());
    }
}

unsafe fn jni_get_obj(env: *mut JNIEnv, obj: jobject, name: &[u8], sig: &[u8], args: &[jvalue]) -> jobject {
    let m = jni_method(env, obj, name, sig);
    if m.is_null() { null_mut() } else { jni_call_obj(env, obj, m, args.as_ptr()) }
}

unsafe fn jni_get_bool(env: *mut JNIEnv, obj: jobject, name: &[u8], sig: &[u8], args: &[jvalue]) -> bool {
    let m = jni_method(env, obj, name, sig);
    if m.is_null() {
        return false;
    }
    let fns = *env;
    let call: unsafe extern "C" fn(*mut JNIEnv, jobject, jmethodID, *const jvalue) -> u8 = core::mem::transmute(*fns.add(39));
    let v = call(env, obj, m, args.as_ptr());
    !jni_clear_exc(env) && v != 0
}

unsafe fn jni_get_int(env: *mut JNIEnv, obj: jobject, name: &[u8], sig: &[u8], args: &[jvalue]) -> i32 {
    let m = jni_method(env, obj, name, sig);
    if m.is_null() {
        return 0;
    }
    let fns = *env;
    let call: unsafe extern "C" fn(*mut JNIEnv, jobject, jmethodID, *const jvalue) -> i32 = core::mem::transmute(*fns.add(51));
    let v = call(env, obj, m, args.as_ptr());
    if jni_clear_exc(env) { 0 } else { v }
}

unsafe fn jni_field(env: *mut JNIEnv, obj: jobject, name: &[u8], sig: &[u8]) -> Option<jfieldID> {
    if obj.is_null() {
        return None;
    }
    let fns = *env;
    let get_class: unsafe extern "C" fn(*mut JNIEnv, jobject) -> jclass = core::mem::transmute(*fns.add(31));
    let get_id: unsafe extern "C" fn(*mut JNIEnv, jclass, *const u8, *const u8) -> jfieldID =
        core::mem::transmute(*fns.add(94));
    let id = get_id(env, get_class(env, obj), name.as_ptr(), sig.as_ptr());
    (!jni_clear_exc(env) && !id.is_null()).then_some(id)
}

unsafe fn jni_get_int_field(env: *mut JNIEnv, obj: jobject, name: &[u8]) -> i32 {
    let get: unsafe extern "C" fn(*mut JNIEnv, jobject, jfieldID) -> i32 = core::mem::transmute(*(*env).add(100));
    jni_field(env, obj, name, b"I\0").map_or(0, |id| get(env, obj, id))
}

unsafe fn jni_get_float_field(env: *mut JNIEnv, obj: jobject, name: &[u8]) -> f32 {
    let get: unsafe extern "C" fn(*mut JNIEnv, jobject, jfieldID) -> f32 = core::mem::transmute(*(*env).add(102));
    jni_field(env, obj, name, b"F\0").map_or(0.0, |id| get(env, obj, id))
}

/// Opens a frame that frees every local reference created until `jni_pop_frame`.
unsafe fn jni_push_frame(env: *mut JNIEnv) -> bool {
    let fns = *env;
    let f: unsafe extern "C" fn(*mut JNIEnv, i32) -> i32 = core::mem::transmute(*fns.add(19));
    let ok = f(env, 32) == 0;
    !jni_clear_exc(env) && ok
}

unsafe fn jni_pop_frame(env: *mut JNIEnv) {
    let fns = *env;
    let f: unsafe extern "C" fn(*mut JNIEnv, jobject) -> jobject = core::mem::transmute(*fns.add(20));
    f(env, null_mut());
}

unsafe fn jni_read_string(env: *mut JNIEnv, s: jstring) -> String {
    if s.is_null() {
        return String::new();
    }
    let fns = *env;
    let length: unsafe extern "C" fn(*mut JNIEnv, jstring) -> i32 = core::mem::transmute(*fns.add(164));
    let region: unsafe extern "C" fn(*mut JNIEnv, jstring, i32, i32, *mut u16) = core::mem::transmute(*fns.add(220));
    let n = length(env, s).max(0);
    let mut buf = vec![0u16; n as usize];
    region(env, s, 0, n, buf.as_mut_ptr());
    let _ = jni_clear_exc(env);
    String::from_utf16_lossy(&buf)
}

unsafe fn jni_new_str(env: *mut JNIEnv, utf8_nul: &[u8]) -> jstring {
    let fns = *env;
    let f: unsafe extern "C" fn(*mut JNIEnv, *const u8) -> jstring = core::mem::transmute(*fns.add(167));
    f(env, utf8_nul.as_ptr())
}

unsafe fn jni_new_str_utf16(env: *mut JNIEnv, u16s: &[u16]) -> jstring {
    let fns = *env;
    let f: unsafe extern "C" fn(*mut JNIEnv, *const u16, i32) -> jstring = core::mem::transmute(*fns.add(163));
    f(env, u16s.as_ptr(), u16s.len() as i32)
}

unsafe fn jni_new_global(env: *mut JNIEnv, obj: jobject) -> jobject {
    let fns = *env;
    let f: unsafe extern "C" fn(*mut JNIEnv, jobject) -> jobject = core::mem::transmute(*fns.add(21));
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

// ============================================================================
// Native Android Skia Glyph Rasterizer (Korean Hangul + Latin + 600 SemiBold)
// ============================================================================

const GLYPH_BMP_DIM: i32 = 160;
const GLYPH_PAD_X: i32 = 24;
const GLYPH_BASE_Y: i32 = 114;

struct SkiaGlyphState {
    bitmap: usize,
    canvas: usize,
    paint_reg: usize,
    paint_bold: usize,
    m_set_size: usize,
    m_measure: usize,
    m_erase: usize,
    m_draw_text: usize,
}

static SKIA_GLYPH: OnceLock<Mutex<Option<SkiaGlyphState>>> = OnceLock::new();

unsafe fn init_skia_glyph_engine() -> Option<SkiaGlyphState> {
    let br = OS_BRIDGE.get()?;
    let env = attach_jni(br.vm as *mut JavaVM)?;

    let cfg_cls = jni_find_class(env, b"android/graphics/Bitmap$Config\0");
    let bmp_cls = jni_find_class(env, b"android/graphics/Bitmap\0");
    let cvs_cls = jni_find_class(env, b"android/graphics/Canvas\0");
    let pnt_cls = jni_find_class(env, b"android/graphics/Paint\0");
    let tf_cls = jni_find_class(env, b"android/graphics/Typeface\0");
    if cfg_cls.is_null() || bmp_cls.is_null() || cvs_cls.is_null() || pnt_cls.is_null() || tf_cls.is_null() {
        return None;
    }

    let alpha8_fid = jni_get_static_field(env, cfg_cls, b"ALPHA_8\0", b"Landroid/graphics/Bitmap$Config;\0");
    let alpha8_cfg = jni_get_static_obj_field(env, cfg_cls, alpha8_fid);
    let m_create_bmp = jni_get_static_method(
        env,
        bmp_cls,
        b"createBitmap\0",
        b"(IILandroid/graphics/Bitmap$Config;)Landroid/graphics/Bitmap;\0",
    );
    let m_cvs_ctor = jni_get_method(env, cvs_cls, b"<init>\0", b"(Landroid/graphics/Bitmap;)V\0");
    let m_pnt_ctor = jni_get_method(env, pnt_cls, b"<init>\0", b"(I)V\0");
    let m_set_col = jni_get_method(env, pnt_cls, b"setColor\0", b"(I)V\0");
    let m_set_tf = jni_get_method(
        env,
        pnt_cls,
        b"setTypeface\0",
        b"(Landroid/graphics/Typeface;)Landroid/graphics/Typeface;\0",
    );
    let m_tf_create = jni_get_static_method(
        env,
        tf_cls,
        b"create\0",
        b"(Landroid/graphics/Typeface;IZ)Landroid/graphics/Typeface;\0",
    );
    let m_set_size = jni_get_method(env, pnt_cls, b"setTextSize\0", b"(F)V\0");
    let m_measure = jni_get_method(env, pnt_cls, b"measureText\0", b"(Ljava/lang/String;)F\0");
    let m_erase = jni_get_method(env, bmp_cls, b"eraseColor\0", b"(I)V\0");
    let m_draw_text = jni_get_method(
        env,
        cvs_cls,
        b"drawText\0",
        b"(Ljava/lang/String;FFLandroid/graphics/Paint;)V\0",
    );

    if alpha8_cfg.is_null()
        || m_create_bmp.is_null()
        || m_cvs_ctor.is_null()
        || m_pnt_ctor.is_null()
        || m_set_size.is_null()
        || m_measure.is_null()
        || m_erase.is_null()
        || m_draw_text.is_null()
    {
        return None;
    }

    let bmp_args = [
        jvalue { i: GLYPH_BMP_DIM },
        jvalue { i: GLYPH_BMP_DIM },
        jvalue { l: alpha8_cfg },
    ];
    let bmp_loc = jni_call_static_obj(env, bmp_cls, m_create_bmp, bmp_args.as_ptr());
    if bmp_loc.is_null() {
        return None;
    }
    let cvs_args = [jvalue { l: bmp_loc }];
    let cvs_loc = jni_new_object(env, cvs_cls, m_cvs_ctor, cvs_args.as_ptr());

    let p_flags = [jvalue { i: 129 }];
    let p_reg_loc = jni_new_object(env, pnt_cls, m_pnt_ctor, p_flags.as_ptr());
    let p_bld_loc = jni_new_object(env, pnt_cls, m_pnt_ctor, p_flags.as_ptr());
    if cvs_loc.is_null() || p_reg_loc.is_null() || p_bld_loc.is_null() {
        return None;
    }

    let white = [jvalue { i: -1 }];
    jni_call_void(env, p_reg_loc, m_set_col, white.as_ptr());
    jni_call_void(env, p_bld_loc, m_set_col, white.as_ptr());

    if !m_tf_create.is_null() && !m_set_tf.is_null() {
        let tf_r_args = [jvalue { l: null_mut() }, jvalue { i: 400 }, jvalue { z: 0 }];
        let tf_r = jni_call_static_obj(env, tf_cls, m_tf_create, tf_r_args.as_ptr());
        if !tf_r.is_null() {
            let arg = [jvalue { l: tf_r }];
            let _ = jni_call_obj(env, p_reg_loc, m_set_tf, arg.as_ptr());
            jni_del_local(env, tf_r);
        }
        let tf_b_args = [jvalue { l: null_mut() }, jvalue { i: 600 }, jvalue { z: 0 }];
        let tf_b = jni_call_static_obj(env, tf_cls, m_tf_create, tf_b_args.as_ptr());
        if !tf_b.is_null() {
            let arg = [jvalue { l: tf_b }];
            let _ = jni_call_obj(env, p_bld_loc, m_set_tf, arg.as_ptr());
            jni_del_local(env, tf_b);
        }
    }

    let state = SkiaGlyphState {
        bitmap: jni_new_global(env, bmp_loc) as usize,
        canvas: jni_new_global(env, cvs_loc) as usize,
        paint_reg: jni_new_global(env, p_reg_loc) as usize,
        paint_bold: jni_new_global(env, p_bld_loc) as usize,
        m_set_size: m_set_size as usize,
        m_measure: m_measure as usize,
        m_erase: m_erase as usize,
        m_draw_text: m_draw_text as usize,
    };

    for l in [bmp_loc, cvs_loc, p_reg_loc, p_bld_loc, alpha8_cfg, cfg_cls, bmp_cls, cvs_cls, pnt_cls, tf_cls] {
        jni_del_local(env, l);
    }
    Some(state)
}

fn rasterize_android_skia_glyph(ch: char, px_size: u16, bold: bool) -> Option<CachedGlyph> {
    let lock = SKIA_GLYPH.get_or_init(|| Mutex::new(unsafe { init_skia_glyph_engine() }));
    let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let st = guard.as_ref()?;
    let br = OS_BRIDGE.get()?;

    unsafe {
        let env = attach_jni(br.vm as *mut JavaVM)?;
        let paint = if bold { st.paint_bold } else { st.paint_reg } as jobject;
        let bitmap = st.bitmap as jobject;
        let canvas = st.canvas as jobject;

        let sz_arg = [jvalue { f: px_size as f32 }];
        jni_call_void(env, paint, st.m_set_size as jmethodID, sz_arg.as_ptr());

        let mut u16buf = [0u16; 2];
        let u16s = ch.encode_utf16(&mut u16buf);
        let jstr = jni_new_str_utf16(env, u16s);
        if jstr.is_null() {
            return None;
        }

        let meas_arg = [jvalue { l: jstr }];
        let adv_f = jni_call_float(env, paint, st.m_measure as jmethodID, meas_arg.as_ptr());
        let advance = (adv_f + 0.5).round() as i32;

        if ch.is_whitespace() {
            jni_del_local(env, jstr);
            return Some(CachedGlyph {
                width: 0,
                height: 0,
                x_off: 0,
                y_off: 0,
                advance: advance.max((px_size as i32) / 4),
                alpha: Vec::new(),
            });
        }

        let zero = [jvalue { i: 0 }];
        jni_call_void(env, bitmap, st.m_erase as jmethodID, zero.as_ptr());

        let draw_args = [
            jvalue { l: jstr },
            jvalue { f: GLYPH_PAD_X as f32 },
            jvalue { f: GLYPH_BASE_Y as f32 },
            jvalue { l: paint },
        ];
        jni_call_void(env, canvas, st.m_draw_text as jmethodID, draw_args.as_ptr());
        jni_del_local(env, jstr);

        let mut px_ptr: *mut c_void = null_mut();
        if AndroidBitmap_lockPixels(env, bitmap, &mut px_ptr) != 0 || px_ptr.is_null() {
            return None;
        }

        let dim = GLYPH_BMP_DIM as usize;
        let raw = core::slice::from_raw_parts(px_ptr as *const u8, dim * dim);
        let mut min_x = dim;
        let mut max_x = 0usize;
        let mut min_y = dim;
        let mut max_y = 0usize;

        for y in 0..dim {
            let row = y * dim;
            for x in 0..dim {
                if raw[row + x] > 2 {
                    if x < min_x { min_x = x; }
                    if x > max_x { max_x = x; }
                    if y < min_y { min_y = y; }
                    if y > max_y { max_y = y; }
                }
            }
        }

        let glyph = if min_x <= max_x && min_y <= max_y {
            let gw = max_x - min_x + 1;
            let gh = max_y - min_y + 1;
            let mut alpha = Vec::with_capacity(gw * gh);
            for y in min_y..=max_y {
                let row = y * dim;
                alpha.extend_from_slice(&raw[row + min_x..row + max_x + 1]);
            }
            CachedGlyph {
                width: gw as i32,
                height: gh as i32,
                x_off: (min_x as i32) - GLYPH_PAD_X,
                y_off: (min_y as i32) - GLYPH_BASE_Y,
                advance: advance.max(gw as i32),
                alpha,
            }
        } else {
            CachedGlyph {
                width: 0,
                height: 0,
                x_off: 0,
                y_off: 0,
                advance: advance.max((px_size as i32) / 3),
                alpha: Vec::new(),
            }
        };

        let _ = AndroidBitmap_unlockPixels(env, bitmap);
        Some(glyph)
    }
}

fn current_activity_global() -> Option<(usize, jobject)> {
    let br = OS_BRIDGE.get()?;
    let act = *br.activity_global.lock().unwrap_or_else(|e| e.into_inner()) as jobject;
    if act.is_null() { None } else { Some((br.vm, act)) }
}

const MIC_PERMISSION: &[u8] = b"android.permission.RECORD_AUDIO\0";
const NOTIFICATION_PERMISSION: &[u8] = b"android.permission.POST_NOTIFICATIONS\0";

unsafe fn os_has_permission(name: &[u8]) -> bool {
    let Some((vm, act)) = current_activity_global() else { return false; };
    let Some(env) = attach_jni(vm as *mut JavaVM) else { return false; };
    let arg = jni_new_str(env, name);
    let state = jni_get_int(env, act, b"checkSelfPermission\0", b"(Ljava/lang/String;)I\0", &[jvalue { l: arg }]);
    jni_del_local(env, arg);
    state == 0
}

/// Asks for the permissions in `names` that are missing. The dialog needs the app on screen.
unsafe fn os_request_permissions(names: &[&[u8]]) {
    let missing: Vec<&[u8]> = names.iter().copied().filter(|n| !os_has_permission(n)).collect();
    let Some((vm, act)) = current_activity_global() else { return; };
    let Some(env) = attach_jni(vm as *mut JavaVM) else { return; };
    if missing.is_empty() || !jni_push_frame(env) {
        return;
    }
    let fns = *env;
    let new_array: unsafe extern "C" fn(*mut JNIEnv, i32, jclass, jobject) -> jobjectArray =
        core::mem::transmute(*fns.add(172));
    let set_item: unsafe extern "C" fn(*mut JNIEnv, jobjectArray, i32, jobject) = core::mem::transmute(*fns.add(174));
    let array = new_array(env, missing.len() as i32, jni_find_class(env, b"java/lang/String\0"), null_mut());
    for (i, name) in missing.iter().enumerate() {
        set_item(env, array, i as i32, jni_new_str(env, name));
    }
    jni_run(env, act, b"requestPermissions\0", b"([Ljava/lang/String;I)V\0", &[jvalue { l: array }, jvalue { i: 101 }]);
    jni_pop_frame(env);
}

unsafe fn os_set_wakelock(acquire: bool) {
    let Some(br) = OS_BRIDGE.get() else { return; };
    let Some((vm, act)) = current_activity_global() else { return; };
    let Some(env) = attach_jni(vm as *mut JavaVM) else { return; };

    let mut wl_guard = br.wakelock_global.lock().unwrap_or_else(|e| e.into_inner());
    let mut wl_obj = *wl_guard as jobject;

    if acquire && wl_obj.is_null() {
        let ctx_cls = jni_find_class(env, b"android/content/Context\0");
        let pm_cls = jni_find_class(env, b"android/os/PowerManager\0");
        if !ctx_cls.is_null() && !pm_cls.is_null() {
            let get_svc = jni_get_method(env, ctx_cls, b"getSystemService\0", b"(Ljava/lang/String;)Ljava/lang/Object;\0");
            let new_wl = jni_get_method(env, pm_cls, b"newWakeLock\0", b"(ILjava/lang/String;)Landroid/os/PowerManager$WakeLock;\0");
            if !get_svc.is_null() && !new_wl.is_null() {
                let power_s = jni_new_str(env, b"power\0");
                let svc_arg = [jvalue { l: power_s }];
                let pm_obj = jni_call_obj(env, act, get_svc, svc_arg.as_ptr());
                if !pm_obj.is_null() {
                    let tag_s = jni_new_str(env, b"Soundlink:AudioStream\0");
                    let wl_args = [jvalue { i: 1 }, jvalue { l: tag_s }];
                    let wl_local = jni_call_obj(env, pm_obj, new_wl, wl_args.as_ptr());
                    if !wl_local.is_null() {
                        wl_obj = jni_new_global(env, wl_local);
                        *wl_guard = wl_obj as usize;
                        jni_del_local(env, wl_local);
                    }
                    jni_del_local(env, tag_s);
                    jni_del_local(env, pm_obj);
                }
                jni_del_local(env, power_s);
            }
        }
        jni_del_local(env, pm_cls);
        jni_del_local(env, ctx_cls);
    }

    if !wl_obj.is_null() {
        let wl_cls = jni_find_class(env, b"android/os/PowerManager$WakeLock\0");
        if !wl_cls.is_null() {
            let is_held_m = jni_get_method(env, wl_cls, b"isHeld\0", b"()Z\0");
            let fns = *env;
            let call_bool: unsafe extern "C" fn(*mut JNIEnv, jobject, jmethodID, *const jvalue) -> u8 = core::mem::transmute(*fns.add(39));
            let held = !is_held_m.is_null() && call_bool(env, wl_obj, is_held_m, null()) != 0;
            let _ = jni_clear_exc(env);
            if acquire && !held {
                let acq = jni_get_method(env, wl_cls, b"acquire\0", b"()V\0");
                if !acq.is_null() {
                    jni_call_void(env, wl_obj, acq, null());
                }
            } else if !acquire && held {
                let rel = jni_get_method(env, wl_cls, b"release\0", b"()V\0");
                if !rel.is_null() {
                    jni_call_void(env, wl_obj, rel, null());
                }
            }
            jni_del_local(env, wl_cls);
        }
    }
}

unsafe fn os_is_battery_unrestricted() -> bool {
    let Some((vm, act)) = current_activity_global() else { return false; };
    let Some(env) = attach_jni(vm as *mut JavaVM) else { return false; };
    let ctx_cls = jni_find_class(env, b"android/content/Context\0");
    let pm_cls = jni_find_class(env, b"android/os/PowerManager\0");
    let mut ok = false;
    if !ctx_cls.is_null() && !pm_cls.is_null() {
        let get_svc = jni_get_method(env, ctx_cls, b"getSystemService\0", b"(Ljava/lang/String;)Ljava/lang/Object;\0");
        let is_ign = jni_get_method(env, pm_cls, b"isIgnoringBatteryOptimizations\0", b"(Ljava/lang/String;)Z\0");
        if !get_svc.is_null() && !is_ign.is_null() {
            let power_s = jni_new_str(env, b"power\0");
            let svc_arg = [jvalue { l: power_s }];
            let pm_obj = jni_call_obj(env, act, get_svc, svc_arg.as_ptr());
            if !pm_obj.is_null() {
                let pkg_s = jni_new_str(env, b"com.soundlink.app\0");
                let pkg_arg = [jvalue { l: pkg_s }];
                let fns = *env;
                let call_bool: unsafe extern "C" fn(*mut JNIEnv, jobject, jmethodID, *const jvalue) -> u8 = core::mem::transmute(*fns.add(39));
                ok = call_bool(env, pm_obj, is_ign, pkg_arg.as_ptr()) != 0;
                let _ = jni_clear_exc(env);
                jni_del_local(env, pkg_s);
                jni_del_local(env, pm_obj);
            }
            jni_del_local(env, power_s);
        }
    }
    jni_del_local(env, pm_cls);
    jni_del_local(env, ctx_cls);
    ok
}

/// Opens the page of the Android settings where `action` is decided for this app.
unsafe fn os_open_settings(action: &str) {
    os_open(action, "package:com.soundlink.app");
}

/// Starts the activity that handles `action` for `uri`.
unsafe fn os_open(action: &str, uri: &str) {
    mic_service::with_activity(|env, activity| {
        let uri_class = jni_find_class(env, b"android/net/Uri\0");
        let parse = jni_get_static_method(env, uri_class, b"parse\0", b"(Ljava/lang/String;)Landroid/net/Uri;\0");
        if parse.is_null() {
            return;
        }
        let text = [mic_service::jstr(env, uri)];
        let uri = jni_call_static_obj(env, uri_class, parse, text.as_ptr());
        let args = [mic_service::jstr(env, action), jvalue { l: uri }];
        let sig = b"(Ljava/lang/String;Landroid/net/Uri;)V\0";
        let intent = mic_service::new_object(env, b"android/content/Intent\0", sig, &args);
        jni_run(env, activity, b"startActivity\0", b"(Landroid/content/Intent;)V\0", &[jvalue { l: intent }]);
    });
}

fn detect_phone_ips() -> Vec<(&'static str, Ipv4Addr)> {
    let mut list: Vec<(&'static str, Ipv4Addr)> = Vec::new();
    unsafe {
        let mut head: *mut ifaddrs = null_mut();
        if getifaddrs(&mut head) == 0 && !head.is_null() {
            let mut cur = head;
            while !cur.is_null() {
                let addr = (*cur).ifa_addr;
                if !addr.is_null() && (*addr).sa_family == 2 {
                    let sin = &*(addr as *const sockaddr_in);
                    let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr));
                    if let Some(k) = transport_kind(ip) {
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
// Main-thread tasks: system bar contrast and the soft keyboard
// ============================================================================

static MAIN_TASK_FD: AtomicI32 = AtomicI32::new(-1);
static OS_DARK: AtomicBool = AtomicBool::new(false);
static DISPLAY: Mutex<Display> = Mutex::new(Display::UNKNOWN);
/// Global reference to the `EditText`. Only the main thread touches it.
static EDIT_VIEW: AtomicUsize = AtomicUsize::new(0);

pub(super) fn run_on_main(task: MainTask) {
    let fd = MAIN_TASK_FD.load(Ordering::Acquire);
    if fd >= 0 {
        let b = [task as u8];
        unsafe {
            let _ = write(fd, b.as_ptr().cast(), 1);
        }
    }
}

unsafe fn install_main_task_queue() {
    if MAIN_TASK_FD.load(Ordering::Acquire) >= 0 {
        return;
    }
    let looper = ALooper_forThread();
    let mut fds = [0i32; 2];
    if looper.is_null() || pipe(fds.as_mut_ptr()) != 0 {
        return;
    }
    const ALOOPER_POLL_CALLBACK: i32 = -2;
    const ALOOPER_EVENT_INPUT: i32 = 1;
    ALooper_addFd(looper, fds[0], ALOOPER_POLL_CALLBACK, ALOOPER_EVENT_INPUT, main_task_cb as *const c_void, null_mut());
    MAIN_TASK_FD.store(fds[1], Ordering::Release);
}

unsafe extern "C" fn main_task_cb(fd: i32, _events: i32, _data: *mut c_void) -> i32 {
    let mut task = 0u8;
    if read(fd, (&mut task as *mut u8).cast(), 1) != 1 {
        return 1;
    }
    let Some((vm, activity)) = current_activity_global() else { return 1; };
    let Some(env) = attach_jni(vm as *mut JavaVM) else { return 1; };
    if !jni_push_frame(env) {
        return 1;
    }
    match task {
        x if x == MainTask::SystemBars as u8 => main_apply_system_bars(env, activity),
        x if x == MainTask::BeginEdit as u8 => main_begin_edit(env, activity),
        x if x == MainTask::PollEdit as u8 => main_poll_edit(env, activity),
        _ => main_end_edit(env, activity),
    }
    jni_pop_frame(env);
    1
}

/// Dark status and navigation icons on the light palette, light ones on the dark palette.
unsafe fn main_apply_system_bars(env: *mut JNIEnv, activity: jobject) {
    const LIGHT_STATUS_AND_NAVIGATION: i32 = 8 | 16;
    let window = jni_get_obj(env, activity, b"getWindow\0", b"()Landroid/view/Window;\0", &[]);
    let bars = jni_get_obj(env, window, b"getInsetsController\0", b"()Landroid/view/WindowInsetsController;\0", &[]);
    let value = if LIGHT_BARS.load(Ordering::Relaxed) { LIGHT_STATUS_AND_NAVIGATION } else { 0 };
    jni_run(
        env,
        bars,
        b"setSystemBarsAppearance\0",
        b"(II)V\0",
        &[jvalue { i: value }, jvalue { i: LIGHT_STATUS_AND_NAVIGATION }],
    );
}

unsafe fn main_input_manager(env: *mut JNIEnv, activity: jobject) -> jobject {
    let service = jni_new_str(env, b"input_method\0");
    jni_get_obj(env, activity, b"getSystemService\0", b"(Ljava/lang/String;)Ljava/lang/Object;\0", &[jvalue { l: service }])
}

unsafe fn main_show_keyboard(env: *mut JNIEnv, activity: jobject, view: jobject) {
    let imm = main_input_manager(env, activity);
    jni_get_bool(env, imm, b"showSoftInput\0", b"(Landroid/view/View;I)Z\0", &[jvalue { l: view }, jvalue { i: 0 }]);
}

unsafe fn main_set_text(env: *mut JNIEnv, view: jobject, text: &str, caret: usize) {
    let units: Vec<u16> = text.encode_utf16().collect();
    let jtext = jni_new_str_utf16(env, &units);
    jni_run(env, view, b"setText\0", b"(Ljava/lang/CharSequence;)V\0", &[jvalue { l: jtext }]);
    jni_run(env, view, b"setSelection\0", b"(I)V\0", &[jvalue { i: caret.min(units.len()) as i32 }]);
}

unsafe fn main_begin_edit(env: *mut JNIEnv, activity: jobject) {
    if EDIT_VIEW.load(Ordering::Relaxed) != 0 {
        return;
    }
    let edit = TEXT_EDIT.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|e| (e.field, e.text.clone()));
    let Some((field, text)) = edit else { return; };
    let new = |cls: &[u8], sig: &[u8], args: &[jvalue]| {
        let cls = jni_find_class(env, cls);
        let ctor = if cls.is_null() { null_mut() } else { jni_get_method(env, cls, b"<init>\0", sig) };
        if ctor.is_null() { null_mut() } else { jni_new_object(env, cls, ctor, args.as_ptr()) }
    };
    let view = new(b"android/widget/EditText\0", b"(Landroid/content/Context;)V\0", &[jvalue { l: activity }]);
    let size = new(b"android/view/ViewGroup$LayoutParams\0", b"(II)V\0", &[jvalue { i: 1 }, jvalue { i: 1 }]);
    if view.is_null() || size.is_null() {
        return;
    }
    const IME_ACTION_DONE_NO_FULLSCREEN: i32 = 6 | 0x0200_0000 | 0x1000_0000;
    // The view has several lines, so that Enter on a real keyboard leaves a mark in its text.
    jni_run(env, view, b"setImeOptions\0", b"(I)V\0", &[jvalue { i: IME_ACTION_DONE_NO_FULLSCREEN }]);
    jni_run(env, view, b"setRawInputType\0", b"(I)V\0", &[jvalue { i: field.input_type() }]);
    main_set_text(env, view, &text, usize::MAX);
    jni_run(
        env,
        activity,
        b"addContentView\0",
        b"(Landroid/view/View;Landroid/view/ViewGroup$LayoutParams;)V\0",
        &[jvalue { l: view }, jvalue { l: size }],
    );
    EDIT_VIEW.store(jni_new_global(env, view) as usize, Ordering::Relaxed);
    jni_get_bool(env, view, b"requestFocus\0", b"()Z\0", &[]);
    main_show_keyboard(env, activity, view);
}

unsafe fn main_poll_edit(env: *mut JNIEnv, activity: jobject) {
    const TYPE_IME: i32 = 8;
    let view = EDIT_VIEW.load(Ordering::Relaxed) as jobject;
    if view.is_null() {
        return;
    }
    let editable = jni_get_obj(env, view, b"getText\0", b"()Landroid/text/Editable;\0", &[]);
    let text = jni_get_obj(env, editable, b"toString\0", b"()Ljava/lang/String;\0", &[]);
    let text = jni_read_string(env, text);
    let caret = jni_get_int(env, view, b"getSelectionEnd\0", b"()I\0", &[]).max(0) as usize;
    let insets = jni_get_obj(env, view, b"getRootWindowInsets\0", b"()Landroid/view/WindowInsets;\0", &[]);
    let area = jni_get_obj(env, insets, b"getInsets\0", b"(I)Landroid/graphics/Insets;\0", &[jvalue { i: TYPE_IME }]);
    let keyboard_px = jni_get_int_field(env, area, b"bottom\0");

    let mut seen = true;
    if let Some(edit) = TEXT_EDIT.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        let accepted = edit.field.accept(&text);
        if accepted != text {
            main_set_text(env, view, &accepted, caret);
        }
        edit.caret = caret.min(accepted.encode_utf16().count());
        edit.text = accepted;
        edit.keyboard_px = keyboard_px;
        edit.keyboard_seen |= keyboard_px > 0;
        edit.entered |= text.contains('\n');
        seen = edit.keyboard_seen;
    }
    if !seen {
        // The input method refuses a view until it has been laid out and focused.
        main_show_keyboard(env, activity, view);
    }
}

unsafe fn main_end_edit(env: *mut JNIEnv, activity: jobject) {
    let view = EDIT_VIEW.swap(0, Ordering::Relaxed) as jobject;
    if view.is_null() {
        return;
    }
    let token = jni_get_obj(env, view, b"getWindowToken\0", b"()Landroid/os/IBinder;\0", &[]);
    if !token.is_null() {
        let imm = main_input_manager(env, activity);
        let args = [jvalue { l: token }, jvalue { i: 0 }];
        jni_get_bool(env, imm, b"hideSoftInputFromWindow\0", b"(Landroid/os/IBinder;I)Z\0", &args);
    }
    let parent = jni_get_obj(env, view, b"getParent\0", b"()Landroid/view/ViewParent;\0", &[]);
    jni_run(env, parent, b"removeView\0", b"(Landroid/view/View;)V\0", &[jvalue { l: view }]);
    jni_del_global(env, view);
}

/// Name the user gave this device in Android settings, or its model name.
unsafe fn os_device_name() -> String {
    let global = (|| {
        let (vm, activity) = current_activity_global()?;
        let env = attach_jni(vm as *mut JavaVM)?;
        if !jni_push_frame(env) {
            return None;
        }
        let resolver = jni_get_obj(env, activity, b"getContentResolver\0", b"()Landroid/content/ContentResolver;\0", &[]);
        let cls = jni_find_class(env, b"android/provider/Settings$Global\0");
        let mut name = String::new();
        if !resolver.is_null() && !cls.is_null() {
            let get = jni_get_static_method(
                env,
                cls,
                b"getString\0",
                b"(Landroid/content/ContentResolver;Ljava/lang/String;)Ljava/lang/String;\0",
            );
            if !get.is_null() {
                let args = [jvalue { l: resolver }, jvalue { l: jni_new_str(env, b"device_name\0") }];
                name = jni_read_string(env, jni_call_static_obj(env, cls, get, args.as_ptr()));
            }
        }
        jni_pop_frame(env);
        Some(clean_device_name(&name))
    })();
    global.filter(|n| !n.is_empty()).unwrap_or_else(|| clean_device_name(&model_name()))
}

/// Reads the night mode, the density and the text size from the activity, whose resources are replaced on every
/// change, and the edges that system bars and cutouts cover from its window. The asset manager in
/// `ANativeActivity` keeps the configuration of the start.
unsafe fn read_display(activity: *mut ANativeActivity) {
    const UI_MODE_NIGHT_MASK: i32 = 0x30;
    const UI_MODE_NIGHT_YES: i32 = 0x20;
    const STATUS_NAVIGATION_AND_CAPTION_BAR: i32 = 1 | 2 | 4;
    const DISPLAY_CUTOUT: i32 = 128;
    let (env, activity) = ((*activity).env, (*activity).clazz);
    if !jni_push_frame(env) {
        return;
    }
    let resources = jni_get_obj(env, activity, b"getResources\0", b"()Landroid/content/res/Resources;\0", &[]);
    let config = jni_get_obj(env, resources, b"getConfiguration\0", b"()Landroid/content/res/Configuration;\0", &[]);
    let mode = jni_get_int_field(env, config, b"uiMode\0");
    OS_DARK.store(mode & UI_MODE_NIGHT_MASK == UI_MODE_NIGHT_YES, Ordering::Relaxed);
    let dpi = jni_get_int_field(env, config, b"densityDpi\0");
    let font_scale = jni_get_float_field(env, config, b"fontScale\0");

    let window = jni_get_obj(env, activity, b"getWindow\0", b"()Landroid/view/Window;\0", &[]);
    let decor = jni_get_obj(env, window, b"getDecorView\0", b"()Landroid/view/View;\0", &[]);
    let insets = jni_get_obj(env, decor, b"getRootWindowInsets\0", b"()Landroid/view/WindowInsets;\0", &[]);
    let covered = [jvalue { i: STATUS_NAVIGATION_AND_CAPTION_BAR | DISPLAY_CUTOUT }];
    let edges = jni_get_obj(env, insets, b"getInsets\0", b"(I)Landroid/graphics/Insets;\0", &covered);
    {
        let mut display = DISPLAY.lock().unwrap_or_else(|e| e.into_inner());
        if dpi > 0 {
            display.density = dpi as f32 / 160.0;
        }
        if font_scale > 0.0 {
            display.font_scale = font_scale;
        }
        // The window has none before it is attached.
        if !edges.is_null() {
            let edge = |name| jni_get_int_field(env, edges, name).max(0);
            (display.left, display.top) = (edge(b"left\0"), edge(b"top\0"));
            (display.right, display.bottom) = (edge(b"right\0"), edge(b"bottom\0"));
        }
    }
    jni_pop_frame(env);
}

/// Asks for every touch sample as soon as it is there. Android otherwise hands them over in step with the frames of
/// its main thread, which is not in step with the one that draws.
unsafe fn take_touches_at_once(env: *mut JNIEnv, activity: jobject) {
    const SOURCE_CLASS_POINTER: i32 = 2;
    if !jni_push_frame(env) {
        return;
    }
    let window = jni_get_obj(env, activity, b"getWindow\0", b"()Landroid/view/Window;\0", &[]);
    let decor = jni_get_obj(env, window, b"getDecorView\0", b"()Landroid/view/View;\0", &[]);
    jni_run(env, decor, b"requestUnbufferedDispatch\0", b"(I)V\0", &[jvalue { i: SOURCE_CLASS_POINTER }]);
    jni_pop_frame(env);
}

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
    ConfigChanged = 9,
    /// Something changed outside the UI thread. The event loop looks at all shared state when it wakes.
    Wake = 10,
    ToggleStream = 11,
    ToggleMute = 12,
    Close = 13,
    TaskRemoved = 14,
    Resumed = 15,
    AllowPc = 16,
    DenyPc = 17,
}

impl AppCmd {
    /// Commands that the notification sends as the number of its intent action.
    fn from_notification(n: u8) -> Option<Self> {
        use AppCmd::*;
        [ToggleStream, ToggleMute, Close, AllowPc, DenyPc].into_iter().find(|c| *c as u8 == n)
    }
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
/// Set when Android creates the activity again while the process lives on.
static ACTIVITY_RECREATED: AtomicBool = AtomicBool::new(false);

/// Wakes the UI thread, which sleeps without a timeout while the app is not on screen.
pub(crate) fn wake_ui() {
    post_cmd(AppCmd::Wake);
}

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
        let _ = h.sync_cv.wait_timeout_while(g, Duration::from_millis(500), |seq| *seq == before);
    }
}

fn signal_sync_ack() {
    if let Some(h) = HANDLES.get() {
        let mut g = h.sync_lock.lock().unwrap_or_else(|e| e.into_inner());
        *g = g.wrapping_add(1);
        h.sync_cv.notify_all();
    }
}

// ============================================================================
// Event loop
// ============================================================================

impl AppUiModel {
    /// Keeps the service and its notification in step with the microphone. While nothing is sent, the
    /// service stays for connections from a PC, and after a stop outside the app for a new start.
    unsafe fn sync_service(&mut self, visible: bool) {
        let (running, on) = (SHARED.running.load(Ordering::Relaxed), mic_service::is_on());
        self.service_closed &= !running;
        if !running && (self.service_closed || !(self.options.auto_accept_pc || on && !visible)) {
            if on {
                mic_service::hide();
            }
            return;
        }
        let now = Instant::now();
        if !on && (!visible || now < self.service_retry || !os_has_permission(MIC_PERMISSION)) {
            return;
        }
        // Pauses in speech are not worth a new notification.
        let state = match link_state() {
            LinkState::Quiet => LinkState::Live,
            state => state,
        };
        if !running || !SHARED.server_alive.load(Ordering::Relaxed) {
            self.connected_since_ms = 0;
        } else if self.connected_since_ms == 0 {
            let unix = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
            self.connected_since_ms = unix.map_or(0, |t| t.as_millis() as i64);
        }
        let names = self.active_pcs.iter().map(|(ip, _)| self.pc_name(*ip).unwrap_or_else(|| ip.to_string()));
        let detail = match state {
            LinkState::Idle if self.options.auto_accept_pc => self.tr().notify_waiting.to_string(),
            _ => names.collect::<Vec<_>>().join(", "),
        };
        mic_service::show(mic_service::Status {
            state,
            detail,
            since_ms: self.connected_since_ms,
            lang: self.lang(),
            allowed: self.notifications_allowed,
        });
        if !mic_service::is_on() {
            self.service_retry = now + Duration::from_secs(1);
        }
    }

    /// Looks for new versions, shows where that is, and tells once about each version. An automatic update
    /// tells when it is done. Returns whether anything changed, and after how many milliseconds to look again.
    unsafe fn follow_update(&mut self, visible: bool) -> (bool, i32) {
        let tr = self.tr();
        let unused = !visible && !SHARED.running.load(Ordering::Relaxed);
        let unattended = self.options.auto_update && unused && update::can_install_alone();
        let wait_ms = update::follow(visible, unattended);
        let status = update::status();
        let changed = core::mem::replace(&mut self.update, status) != status;
        if let Status::Available(release) = status {
            let version = release.version.to_string();
            if self.told_version != version && !unattended {
                self.told_version = version;
                self.save();
                if visible {
                    self.show_toast(&Named(tr.update_found, release.version).to_string());
                } else {
                    update::announce(release.version, tr);
                }
            }
        }
        (changed, wait_ms)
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
    ui.display = *DISPLAY.lock().unwrap_or_else(|e| e.into_inner());
    let mut cv = FrameCanvas {
        pixels: core::slice::from_raw_parts_mut(buf.bits as *mut u32, total_px),
        width: buf.width,
        height: buf.height,
        stride: buf.stride,
        clip_y0: 0,
        clip_y1: buf.height,
        stroke: 1.0,
    };
    ui.draw(&mut cv);
    let _ = ANativeWindow_unlockAndPost(win);
}

fn apply_mobile_slider(ui: &mut AppUiModel, which: DragSlider, x: i32) {
    match which {
        DragSlider::Volume => {
            let span = ui.vol_rect.w().max(1);
            let rel = (x - ui.vol_rect.x0).clamp(0, span);
            ui.options.gain_pct = 25 + ((rel * 275) / span);
            set_gain_and_gate_internal(ui.options.gain_pct, ui.options.gate_peak);
        }
        DragSlider::Gate => {
            let span = ui.gate_rect.w().max(1);
            let rel = (x - ui.gate_rect.x0).clamp(0, span);
            ui.options.gate_peak = (rel * 1500) / span;
            set_gain_and_gate_internal(ui.options.gain_pct, ui.options.gate_peak);
        }
        DragSlider::None => {}
    }
}

unsafe fn start_stream_with_ui(ui: &mut AppUiModel) {
    if ui.active_pcs.is_empty() {
        let online = ui.discovered_pcs.iter().map(|d| (d.ip, d.port));
        let candidates: Vec<_> = online.chain(ui.saved_pcs.iter().rev().map(|s| (s.ip, s.port))).collect();
        let known = candidates.iter().find(|(ip, _)| ui.key_of(*ip).is_some());
        if let Some(&(ip, port)) = known.or(candidates.first()) {
            ui.start_when_paired = true;
            ui.choose_pc(ip, port);
        }
    }
    if ui.active_pcs.is_empty() {
        return;
    }
    ui.start_when_paired = false;
    if !os_has_permission(MIC_PERMISSION) {
        ui.start_when_allowed = true;
        os_request_permissions(&[MIC_PERMISSION]);
        return;
    }
    if ui.options.use_wakelock {
        os_set_wakelock(true);
    }
    set_dtx_enabled_internal(ui.options.dtx_enabled);
    set_uncompressed_internal(ui.options.stream_cfg.uncompressed);
    set_denoise_internal(ui.options.denoise_level, ui.options.keyboard_suppress);
    if start_engine_multi(&ui.targets(), ui.options.stream_cfg).is_err() {
        os_set_wakelock(false);
    }
}

/// Chooses a PC that is registered now, and starts the microphone if that is what it is for.
unsafe fn welcome_pc(ui: &mut AppUiModel, pc: link::Registered) {
    ui.register_pc(&pc.target, &pc.name);
    let start = core::mem::take(&mut ui.start_when_paired) || !pc.by_user;
    if SHARED.running.load(Ordering::Relaxed) {
        link::set_targets(&ui.targets());
    } else if start {
        start_stream_with_ui(ui);
    }
}

unsafe fn answer_pairing(ui: &mut AppUiModel, allow: bool) {
    match link::answer(allow) {
        Some(pc) => welcome_pc(ui, pc),
        None if !allow => ui.start_when_paired = false,
        None => {}
    }
}

unsafe fn stop_stream() {
    stop_engine();
    os_set_wakelock(false);
}

unsafe fn restart_if_streaming(ui: &mut AppUiModel) {
    if SHARED.running.load(Ordering::Relaxed) && !ui.active_pcs.is_empty() {
        start_stream_with_ui(ui);
    }
}

/// Puts `options` in the place of the current ones.
unsafe fn apply_options(ui: &mut AppUiModel, options: Options) {
    let before = core::mem::replace(&mut ui.options, options);
    ui.options.apply();
    if ui.options.lang_pref != before.lang_pref {
        ui.anim.page.relabel();
    }
    ui.refresh_palette();
    ui.save_options();
    if ui.options.stream_cfg != before.stream_cfg {
        restart_if_streaming(ui);
    }
    if SHARED.running.load(Ordering::Relaxed) {
        os_set_wakelock(ui.options.use_wakelock);
    }
}

unsafe fn execute_touch_action(act: TouchAction, ui: &mut AppUiModel) {
    let tr = ui.tr();
    match act {
        TouchAction::Tab(t) => {
            ui.open_tab(t);
            if t == MobileTab::Settings {
                ui.battery_ok = os_is_battery_unrestricted();
            }
        }
        TouchAction::ToggleHelp(card) => {
            let help = &mut ui.anim.help[card as usize];
            help.set_target(1.0 - help.target);
        }
        TouchAction::ToggleStream => {
            if SHARED.running.load(Ordering::Relaxed) {
                stop_stream();
            } else {
                start_stream_with_ui(ui);
                if !SHARED.running.load(Ordering::Relaxed) && ui.active_pcs.is_empty() && !ui.start_when_paired {
                    ui.begin_edit(Field::Address);
                }
            }
        }
        TouchAction::ToggleMute => {
            let next = !SHARED.muted.load(Ordering::Relaxed);
            set_muted_internal(next);
            ui.show_toast(if next { tr.mob_toast_muted } else { tr.mob_toast_unmuted });
        }
        TouchAction::TogglePcTarget(ip, port) => {
            let was_active = ui.is_pc_active(ip);
            if was_active {
                ui.active_pcs.retain(|(aip, _)| *aip != ip);
                if SHARED.running.load(Ordering::Relaxed) {
                    drop_pc_internal(ip);
                    if ui.active_pcs.is_empty() {
                        stop_stream();
                    }
                }
            } else {
                ui.choose_pc(ip, port);
            }
            ui.save_options();
        }
        TouchAction::SetSampleRate(sr) => {
            if ui.options.stream_cfg.sample_rate != sr {
                ui.options.stream_cfg.sample_rate = sr;
                ui.save_options();
                restart_if_streaming(ui);
            }
        }
        TouchAction::ToggleUncompressed => {
            ui.options.stream_cfg.uncompressed = !ui.options.stream_cfg.uncompressed;
            set_uncompressed_internal(ui.options.stream_cfg.uncompressed);
            ui.save_options();
        }
        TouchAction::SetFrameMs(fms) => {
            if ui.options.stream_cfg.frame_ms != fms {
                ui.options.stream_cfg.frame_ms = fms;
                ui.save_options();
                restart_if_streaming(ui);
            }
        }
        TouchAction::SetDenoiseLevel(lvl) => {
            let v = lvl.min(2);
            ui.options.denoise_level = v;
            set_denoise_internal(v, ui.options.keyboard_suppress);
            ui.save_options();
        }
        TouchAction::ToggleKeyboardSuppress => {
            ui.options.keyboard_suppress = !ui.options.keyboard_suppress;
            set_denoise_internal(ui.options.denoise_level, ui.options.keyboard_suppress);
            ui.save_options();
        }
        TouchAction::ToggleVoiceDsp => {
            ui.options.stream_cfg.voice_dsp = !ui.options.stream_cfg.voice_dsp;
            ui.save_options();
            restart_if_streaming(ui);
        }
        TouchAction::ToggleDtxSleep => {
            ui.options.dtx_enabled = !ui.options.dtx_enabled;
            set_dtx_enabled_internal(ui.options.dtx_enabled);
            ui.save_options();
        }
        TouchAction::ToggleAutoStart => {
            ui.options.auto_start_on_launch = !ui.options.auto_start_on_launch;
            ui.save_options();
        }
        TouchAction::ToggleAutoAccept => {
            ui.options.auto_accept_pc = !ui.options.auto_accept_pc;
            link::ACCEPT_INVITES.store(ui.options.auto_accept_pc, Ordering::Relaxed);
            ui.save_options();
        }
        TouchAction::ToggleWakeLock => {
            ui.options.use_wakelock = !ui.options.use_wakelock;
            if SHARED.running.load(Ordering::Relaxed) {
                os_set_wakelock(ui.options.use_wakelock);
            }
            ui.save_options();
        }
        TouchAction::AnswerPairing(allow) => answer_pairing(ui, allow),
        TouchAction::ForgetPcs => {
            if !ui.saved_pcs.is_empty() {
                stop_stream();
                ui.forget_pcs(|_| true, tr.mob_toast_forgot);
            }
        }
        TouchAction::ForgetPc(ip) => ui.forget_pcs(|known| known == ip, tr.mob_toast_forgot_one),
        TouchAction::TakeOffer => {
            match ui.offer.take() {
                Some(Offer::Pcs { saved, active }) => ui.restore_pcs(saved, active),
                Some(Offer::Options(options)) => apply_options(ui, *options),
                Some(Offer::AppSettings) => {
                    ui.start_when_allowed = true;
                    os_open_settings("android.settings.APPLICATION_DETAILS_SETTINGS");
                }
                None => {}
            }
            ui.anim.toast.hide();
        }
        TouchAction::ResetOptions => {
            let before = ui.options.clone();
            apply_options(ui, Options::default());
            ui.show_offer(ui.tr().toast_reset, Offer::Options(Box::new(before)));
        }
        TouchAction::OpenPage(url) => os_open("android.intent.action.VIEW", url),
        TouchAction::Update => update::press(),
        TouchAction::ToggleAutoUpdate => {
            ui.options.auto_update = !ui.options.auto_update;
            ui.save_options();
            if ui.options.auto_update && !update::is_allowed() {
                os_open_settings("android.settings.MANAGE_UNKNOWN_APP_SOURCES");
            }
        }
        TouchAction::BeginEdit(field) => ui.begin_edit(field),
        TouchAction::EndEdit => ui.finish_edit(),
        TouchAction::SetTheme(mode) => {
            if ui.options.theme != mode {
                ui.options.theme = mode;
                ui.refresh_palette();
                ui.save_options();
            }
        }
        TouchAction::SetLangPref(pref) => {
            if ui.options.lang_pref != pref {
                ui.options.lang_pref = pref;
                ui.anim.page.relabel();
                ui.save_options();
            }
        }
        TouchAction::RequestBatteryUnrestricted => {
            os_open_settings("android.settings.REQUEST_IGNORE_BATTERY_OPTIMIZATIONS");
        }
        TouchAction::Drag(_) => {}
    }
}

unsafe fn native_event_loop(cmd_read_fd: i32) {
    let looper = ALooper_prepare(ALOOPER_PREPARE_ALLOW_NON_CALLBACKS);
    ALooper_addFd(looper, cmd_read_fd, IDENT_PIPE, 1, null(), null_mut());
    let choreo = AChoreographer_getInstance();

    let handles = HANDLES.get().unwrap();
    let os = SystemInfo {
        lang: detect_android_locale(),
        dark: OS_DARK.load(Ordering::Relaxed),
        device_name: os_device_name(),
        font: Some(TtfFont::from_external(rasterize_android_skia_glyph)),
    };
    // Android leaves this folder out of its backups.
    link::load_identity(&handles.data_dir.with_file_name("no_backup"));
    let mut ui = AppUiModel::load(handles.data_dir.clone(), os);
    ui.announce_name();
    ui.refresh_palette();
    ui.phone_ips = detect_phone_ips();
    ui.battery_ok = os_is_battery_unrestricted();
    if ui.notifications_asked {
        os_request_permissions(&[MIC_PERMISSION]);
    } else {
        os_request_permissions(&[MIC_PERMISSION, NOTIFICATION_PERMISSION]);
        ui.notifications_asked = true;
        ui.save();
    }

    start_discovery_internal();

    let mut cur_win: *mut ANativeWindow = null_mut();
    let mut cur_input: *mut AInputQueue = null_mut();
    let mut visible = false;
    let mut dirty = true;
    let mut pace = Pace::Still;
    let mut update_wait_ms = 0;
    let refresh: Cell<Option<Refresh>> = Cell::new(None);
    let ask_for_refresh = || AChoreographer_postVsyncCallback(choreo, on_refresh, (&raw const refresh).cast_mut().cast());
    let mut refresh_asked = false;
    let mut fast = false;

    loop {
        if ui.options.auto_start_on_launch && !ui.did_auto_start && ui.mic_allowed {
            ui.did_auto_start = true;
            // PCs saved by 0.8 and earlier have to be registered once.
            let is_new = !ui.saved_pcs.is_empty() && ui.saved_pcs.iter().all(|pc| pc.key.is_none());
            if !ui.active_pcs.is_empty() || is_new {
                start_stream_with_ui(&mut ui);
                dirty = true;
            }
        }

        if ui.sync_edit() {
            dirty = true;
        }
        let wanted = dirty || pace != Pace::Still || SHARED.running.load(Ordering::Relaxed);
        if visible && !cur_win.is_null() && wanted && !refresh_asked {
            refresh_asked = true;
            ask_for_refresh();
        }

        // A refresh, a touch or a command ends the wait as well.
        let timeout_ms = if !visible || cur_win.is_null() {
            update_wait_ms
        } else if ui.edit.is_some() {
            50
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
                        ui.service_closed = false;
                        if ACTIVITY_RECREATED.swap(false, Ordering::Relaxed) {
                            ui.did_auto_start = SHARED.running.load(Ordering::Relaxed);
                        }
                        ui.phone_ips = detect_phone_ips();
                        ui.battery_ok = os_is_battery_unrestricted();
                        ui.anim.page.enter(0.0);
                        start_discovery_internal();
                        update::withdraw();
                        ui.refresh_palette();
                        dirty = true;
                    }
                    x if x == AppCmd::Stop as u8 => {
                        visible = false;
                        ui.finish_edit();
                    }
                    x if x == AppCmd::Destroy as u8 => {
                        visible = false;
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
                        cur_win = *handles.pending_window.lock().unwrap_or_else(|e| e.into_inner()) as *mut ANativeWindow;
                        if !cur_win.is_null() {
                            ANativeWindow_setBuffersGeometry(cur_win, 0, 0, WINDOW_FORMAT_RGBA_8888);
                            visible = true;
                            fast = false;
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
                        cur_input = *handles.pending_input.lock().unwrap_or_else(|e| e.into_inner()) as *mut AInputQueue;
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
                    // Also after a permission dialog, which only pauses the activity.
                    x if x == AppCmd::Resumed as u8 => {
                        ui.notifications_allowed = os_has_permission(NOTIFICATION_PERMISSION);
                        ui.mic_allowed = os_has_permission(MIC_PERMISSION);
                        if core::mem::take(&mut ui.start_when_allowed) {
                            if ui.mic_allowed {
                                start_stream_with_ui(&mut ui);
                            } else {
                                ui.show_offer(ui.tr().mob_toast_mic, Offer::AppSettings);
                            }
                            dirty = true;
                        }
                    }
                    x if x == AppCmd::Redraw as u8 => dirty = true,
                    x if x == AppCmd::ConfigChanged as u8 => {
                        ui.os_dark = OS_DARK.load(Ordering::Relaxed);
                        ui.refresh_palette();
                        dirty = true;
                    }
                    x if x == AppCmd::ToggleStream as u8 => {
                        if SHARED.running.load(Ordering::Relaxed) {
                            stop_stream();
                        } else {
                            start_stream_with_ui(&mut ui);
                        }
                        dirty = true;
                    }
                    x if x == AppCmd::ToggleMute as u8 => {
                        set_muted_internal(!SHARED.muted.load(Ordering::Relaxed));
                        dirty = true;
                    }
                    x if x == AppCmd::AllowPc as u8 || x == AppCmd::DenyPc as u8 => {
                        answer_pairing(&mut ui, x == AppCmd::AllowPc as u8);
                        dirty = true;
                    }
                    // A running microphone outlives both, see `sync_service`.
                    x if x == AppCmd::Close as u8 || x == AppCmd::TaskRemoved as u8 => ui.service_closed = true,
                    _ => dirty = true,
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
                    let action = AMotionEvent_getAction(ev);
                    let (action, finger) = (action & AMOTION_EVENT_ACTION_MASK, action >> 8 & 0xff);
                    let time = AMotionEvent_getEventTime(ev);
                    let y = AMotionEvent_getY(ev, 0);
                    let (tx, ty) = (AMotionEvent_getX(ev, 0) as i32, y as i32);
                    let slop = (TOUCH_SLOP * ui.display.density) as i32;

                    match action {
                        AMOTION_EVENT_ACTION_DOWN => {
                            // A touch that stops the page does not press what happens to be below it.
                            let stops = ui.scroll.touch(time, y);
                            let hit = ui.zones.iter().rev().find(|(rc, _)| rc.contains(tx, ty)).map(|(_, a)| *a);
                            let hit = hit.filter(|_| !stops || !ui.view.contains(tx, ty));
                            ui.touch_down_pos = Some((tx, ty));

                            match hit {
                                Some(TouchAction::Drag(which)) => {
                                    ui.held_slider = which;
                                    ui.pressed = None;
                                }
                                Some(act) => {
                                    ui.pressed = Some(act);
                                }
                                None => {
                                    ui.pressed = None;
                                }
                            }
                            dirty = true;
                        }
                        AMOTION_EVENT_ACTION_MOVE => {
                            for i in 0..AMotionEvent_getHistorySize(ev) {
                                ui.scroll.track(AMotionEvent_getHistoricalEventTime(ev, i), AMotionEvent_getHistoricalY(ev, 0, i));
                            }
                            ui.scroll.track(time, y);
                            if ui.dragging != DragSlider::None {
                                let which = ui.dragging;
                                apply_mobile_slider(&mut ui, which, tx);
                                dirty = true;
                            } else if let Some((dx0, dy0)) = ui.touch_down_pos {
                                let dist_y = (ty - dy0).abs();
                                let dist_x = (tx - dx0).abs();
                                let in_viewport = ui.view.contains(dx0, dy0);
                                let dragged = ui.scroll.is_dragged();
                                if !dragged && in_viewport && ui.scroll.max > 0.0 && dist_y > slop && dist_y > dist_x {
                                    // From where the finger got away from its first position, so that the page does not jump.
                                    ui.scroll.drag_from((dy0 + slop * (ty - dy0).signum()) as f32);
                                    ui.pressed = None;
                                    ui.held_slider = DragSlider::None;
                                    dirty = true;
                                } else if !dragged && ui.held_slider != DragSlider::None && dist_x > slop / 2 && dist_x >= dist_y {
                                    ui.dragging = ui.held_slider;
                                    ui.held_slider = DragSlider::None;
                                    let which = ui.dragging;
                                    apply_mobile_slider(&mut ui, which, tx);
                                    dirty = true;
                                } else if !dragged && (dist_x > slop * 2 || dist_y > slop * 2) {
                                    if let Some(p) = ui.pressed {
                                        let still_in = ui.zones.iter().any(|(rc, a)| *a == p && rc.contains(tx, ty));
                                        if !still_in {
                                            ui.pressed = None;
                                            dirty = true;
                                        }
                                    }
                                }
                            }
                        }
                        AMOTION_EVENT_ACTION_UP => {
                            let tapped = core::mem::replace(&mut ui.held_slider, DragSlider::None);
                            if tapped != DragSlider::None {
                                apply_mobile_slider(&mut ui, tapped, tx);
                                ui.save();
                            } else if ui.dragging != DragSlider::None {
                                ui.dragging = DragSlider::None;
                                ui.save();
                            } else if !ui.scroll.is_dragged() {
                                ui.leave_edit(ui.pressed);
                                if let Some(act) = ui.pressed.take() {
                                    let still_in = ui.zones.iter().any(|(rc, a)| *a == act && rc.contains(tx, ty));
                                    if still_in {
                                        execute_touch_action(act, &mut ui);
                                    }
                                }
                            }
                            ui.touch_down_pos = None;
                            ui.scroll.release(time, ui.display.density);
                            dirty = true;
                        }
                        // The first of the fingers that stay counts from now on.
                        AMOTION_EVENT_ACTION_POINTER_UP if finger == 0 => ui.scroll.change_finger(),
                        AMOTION_EVENT_ACTION_CANCEL => {
                            ui.pressed = None;
                            ui.touch_down_pos = None;
                            ui.scroll.cancel();
                            ui.held_slider = DragSlider::None;
                            if ui.dragging != DragSlider::None {
                                ui.dragging = DragSlider::None;
                                ui.save();
                            }
                            dirty = true;
                        }
                        AMOTION_EVENT_ACTION_SCROLL => {
                            // One step of a wheel moves the page by about two rows.
                            const STEP: f32 = 96.0;
                            let steps = AMotionEvent_getAxisValue(ev, AMOTION_EVENT_AXIS_VSCROLL, 0);
                            ui.scroll.nudge(-steps * STEP * ui.unit);
                            dirty = true;
                        }
                        _ => {}
                    }
                    handled = 1;
                }
                AInputQueue_finishEvent(cur_input, ev, handled);
            }
        }

        // Poll multi-PC discovery list & incoming invites
        let fresh_pcs = list_discovered_pcs_internal();
        if fresh_pcs.len() != ui.discovered_pcs.len()
            || fresh_pcs.iter().zip(ui.discovered_pcs.iter()).any(|(a, b)| {
                (a.ip, a.port, a.outdated, &a.name) != (b.ip, b.port, b.outdated, &b.name)
            })
        {
            ui.discovered_pcs = fresh_pcs;
            let mut renamed = false;
            for pc in ui.saved_pcs.iter_mut() {
                if let Some(live) = ui.discovered_pcs.iter().find(|d| d.ip == pc.ip && !d.name.is_empty() && d.name != pc.name) {
                    pc.name = live.name.clone();
                    renamed = true;
                }
            }
            if renamed {
                ui.save();
            }
            if ui.active_pcs.is_empty() {
                let known = ui.discovered_pcs.iter().find(|d| ui.key_of(d.ip).is_some());
                if let Some((ip, port)) = known.map(|d| (d.ip, d.port)) {
                    ui.activate_pc(ip, port);
                }
            }
            dirty = true;
        }

        // Before the events: a PC that leaves may come right back, as after a change of its port.
        // Keep active_pcs synced if a specific PC sent Bye while streaming.
        if SHARED.running.load(Ordering::Relaxed) {
            let live_t = link::targets();
            if live_t != ui.active_pcs {
                ui.active_pcs = live_t;
                dirty = true;
            }
        }

        let (_, _, remote_stop, restart_req, _, _, _) = read_telemetry_internal();
        if remote_stop && SHARED.running.load(Ordering::Relaxed) {
            stop_stream();
            dirty = true;
        } else if restart_req && SHARED.running.load(Ordering::Relaxed) {
            // Auto-recover from Bluetooth/headphone audio route disconnect!
            SHARED.stream_restart_req.store(false, Ordering::Relaxed);
            thread::sleep(Duration::from_millis(120));
            start_stream_with_ui(&mut ui);
            dirty = true;
        }

        for event in link::take_events() {
            let tr = ui.tr();
            match event {
                link::Event::Found(pc) => welcome_pc(&mut ui, pc),
                link::Event::NoAnswer => {
                    ui.start_when_paired = false;
                    ui.show_toast(tr.toast_no_answer);
                }
                link::Event::PinDiffers => {
                    ui.start_when_paired = false;
                    ui.show_toast(tr.toast_pin_differs);
                }
                link::Event::OtherPc(ip, port) => {
                    ui.active_pcs.retain(|(active, _)| *active != ip);
                    ui.start_when_paired = true;
                    link::request_pairing(ip, port);
                    ui.show_toast(tr.mob_toast_other_pc);
                }
            }
            dirty = true;
        }
        dirty |= ui.follow_pairing();
        mic_service::ask(ui.prompt.as_ref().filter(|_| !visible && ui.anim.pairing.target == 1.0), ui.lang());

        let (update_changed, wait_ms) = ui.follow_update(visible);
        update_wait_ms = wait_ms;
        dirty |= update_changed;

        ui.sync_service(visible);
        if ident == IDENT_PIPE && !visible && !mic_service::is_on() {
            stop_discovery_internal();
        }

        let Some(Refresh { start, shown }) = refresh.take() else { continue };
        refresh_asked = false;
        if visible && !cur_win.is_null() && (dirty || ui.anim.clock.is_due(shown, pace)) {
            pace = ui.step_animations(start, shown);
            dirty = false;
            // Displays with an adaptive rate are fast while something moves, and choose for themselves otherwise.
            if fast != (pace == Pace::Lively) {
                fast = !fast;
                ANativeWindow_setFrameRate(cur_win, if fast { HIGHEST_RATE } else { 0.0 }, 0);
            }
            // The next refresh can come while this frame is still being drawn.
            if pace == Pace::Lively {
                refresh_asked = true;
                ask_for_refresh();
            }
            draw_frame(cur_win, &mut ui);
        }
    }
}

// ============================================================================
// `ANativeActivity` Callbacks & Entrypoint
// ============================================================================

unsafe extern "C" fn cb_on_start(_act: *mut ANativeActivity) { post_cmd(AppCmd::Start); }
unsafe extern "C" fn cb_on_resume(_act: *mut ANativeActivity) {
    post_cmd(AppCmd::Resumed);
}

unsafe extern "C" fn cb_on_stop(_act: *mut ANativeActivity) { post_cmd(AppCmd::Stop); }
unsafe extern "C" fn cb_on_destroy(_act: *mut ANativeActivity) { post_cmd_and_wait(AppCmd::Destroy); }
unsafe extern "C" fn cb_on_config_changed(act: *mut ANativeActivity) {
    read_display(act);
    post_cmd(AppCmd::ConfigChanged);
}
unsafe extern "C" fn cb_on_window_redraw(act: *mut ANativeActivity, _win: *mut ANativeWindow) {
    read_display(act);
    post_cmd(AppCmd::Redraw);
}
unsafe extern "C" fn cb_on_content_rect_changed(act: *mut ANativeActivity, _rc: *const ARect) {
    read_display(act);
    post_cmd(AppCmd::Redraw);
}
unsafe extern "C" fn cb_on_window_destroyed(_act: *mut ANativeActivity, _win: *mut ANativeWindow) { post_cmd_and_wait(AppCmd::WindowLost); }
unsafe extern "C" fn cb_on_input_destroyed(_act: *mut ANativeActivity, _q: *mut AInputQueue) { post_cmd_and_wait(AppCmd::InputLost); }

unsafe extern "C" fn cb_on_window_created(act: *mut ANativeActivity, win: *mut ANativeWindow) {
    if !win.is_null() {
        read_display(act);
        take_touches_at_once((*act).env, (*act).clazz);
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
        return PathBuf::from("/data/user/0/com.soundlink.app/files");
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

    install_main_task_queue();
    read_display(activity);

    let cb = &mut *(*activity).callbacks;
    cb.onStart = Some(cb_on_start);
    cb.onResume = Some(cb_on_resume);
    cb.onStop = Some(cb_on_stop);
    cb.onConfigurationChanged = Some(cb_on_config_changed);
    cb.onDestroy = Some(cb_on_destroy);
    cb.onNativeWindowCreated = Some(cb_on_window_created);
    cb.onNativeWindowResized = Some(cb_on_window_redraw);
    cb.onNativeWindowRedrawNeeded = Some(cb_on_window_redraw);
    cb.onContentRectChanged = Some(cb_on_content_rect_changed);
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
                .name("soundlink-ui".into())
                .spawn(move || native_event_loop(read_fd))
                .ok();
        }
    } else {
        ACTIVITY_RECREATED.store(true, Ordering::Relaxed);
        post_cmd(AppCmd::Start);
    }
}
