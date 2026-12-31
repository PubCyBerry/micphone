//! 100% Pure Rust + AArch64 NEON `ANativeActivity` for Android 13+ (`arm64-v8a`).
//!
//! - Hardware display Vsync pacing via `AChoreographer_postFrameCallback64` (locked 120 Hz on S25 while animating,
//!   dropping straight to `ALooper_pollOnce(500)` / `-1` for 0.00% idle battery usage)
//! - Corner-only SDF + clipped momentum scrolling + authentic press-on-down / fire-on-up touch physics
//! - Multi-PC simulcast toggle list (`1 Phone -> up to 4 PCs`), Audio Quality (`16/24/48 kHz`),
//!   Uncompressed PCM16 toggle, Latency (`5/10/20 ms`), Ambient Noise Removal, and Keyboard Sound Suppression
//! - Native Android Skia glyph cache via `libjnigraphics.so` (full Korean + Latin + real 600 SemiBold)
//! - Zero Java, zero Kotlin, zero `classes.dex` (`android:hasCode="false"`)

#![cfg(target_os = "android")]
#![allow(non_camel_case_types, non_snake_case)]

use core::ffi::c_void;
use core::ptr::{null, null_mut};
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use soundlink_core::design::{approach, ease_out_cubic, radius, Rgb, Spring, ThemeColors, ThemeMode};
use soundlink_core::i18n::{strings, Lang, LangPref, Strings};
use soundlink_core::icons::{transport_icon, Icon};
use soundlink_core::protocol::DEFAULT_UDP_PORT;

use crate::font_renderer::{FrameCanvas, UiRect};
use crate::ttf::{CachedGlyph, TtfFont};
use crate::{
    active_targets_internal, clean_device_name, list_discovered_pcs_internal, model_name, read_telemetry_internal,
    send_bye_to_pc_internal, set_active_targets_internal, set_denoise_internal,
    set_dtx_enabled_internal, set_gain_and_gate_internal, set_muted_internal,
    set_local_name, set_uncompressed_internal, start_discovery_internal, start_engine_multi,
    stop_discovery_internal, stop_engine, take_pending_invite_internal, DiscoveredPc,
    StreamConfig, MAX_PC_TARGETS, SHARED,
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
type AChoreographer_frameCallback64 = unsafe extern "C" fn(frame_time_nanos: i64, data: *mut c_void);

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

const IDENT_PIPE: i32 = 1;
const IDENT_INPUT: i32 = 2;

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

    fn AConfiguration_new() -> *mut c_void;
    fn AConfiguration_delete(config: *mut c_void);
    fn AConfiguration_fromAssetManager(out: *mut c_void, am: *mut c_void);
    fn AConfiguration_getUiModeNight(config: *mut c_void) -> i32;

    fn AChoreographer_getInstance() -> *mut AChoreographer;
    fn AChoreographer_postFrameCallback64(
        choreographer: *mut AChoreographer,
        callback: AChoreographer_frameCallback64,
        data: *mut c_void,
    );

    fn AInputQueue_attachLooper(queue: *mut AInputQueue, looper: *mut ALooper, ident: i32, callback: *const c_void, data: *mut c_void);
    fn AInputQueue_detachLooper(queue: *mut AInputQueue);
    fn AInputQueue_getEvent(queue: *mut AInputQueue, out_event: *mut *mut AInputEvent) -> i32;
    fn AInputQueue_preDispatchEvent(queue: *mut AInputQueue, event: *mut AInputEvent) -> i32;
    fn AInputQueue_finishEvent(queue: *mut AInputQueue, event: *mut AInputEvent, handled: i32);
    fn AInputEvent_getType(event: *const AInputEvent) -> i32;
    fn AMotionEvent_getAction(event: *const AInputEvent) -> i32;
    fn AMotionEvent_getX(event: *const AInputEvent, pointer_index: usize) -> f32;
    fn AMotionEvent_getY(event: *const AInputEvent, pointer_index: usize) -> f32;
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

static VSYNC_FIRED: AtomicBool = AtomicBool::new(false);
static VSYNC_ARMED: AtomicBool = AtomicBool::new(false);

unsafe extern "C" fn choreographer_vsync_cb(_frame_time_nanos: i64, _data: *mut c_void) {
    VSYNC_FIRED.store(true, Ordering::Release);
    VSYNC_ARMED.store(false, Ordering::Release);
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

unsafe fn os_ensure_mic_permission() -> bool {
    let Some((vm, act)) = current_activity_global() else { return false; };
    let Some(env) = attach_jni(vm as *mut JavaVM) else { return false; };
    let act_cls = jni_find_class(env, b"android/app/Activity\0");
    if act_cls.is_null() { return false; }

    let check_m = jni_get_method(env, act_cls, b"checkSelfPermission\0", b"(Ljava/lang/String;)I\0");
    let req_m = jni_get_method(env, act_cls, b"requestPermissions\0", b"([Ljava/lang/String;I)V\0");
    let perm_str = jni_new_str(env, b"android.permission.RECORD_AUDIO\0");
    if check_m.is_null() || perm_str.is_null() {
        jni_del_local(env, act_cls);
        return false;
    }

    let fns = *env;
    let call_int_a: unsafe extern "C" fn(*mut JNIEnv, jobject, jmethodID, *const jvalue) -> i32 = core::mem::transmute(*fns.add(51));
    let arg_check = [jvalue { l: perm_str }];
    let granted = call_int_a(env, act, check_m, arg_check.as_ptr()) == 0;
    let _ = jni_clear_exc(env);

    if !granted && !req_m.is_null() {
        let str_cls = jni_find_class(env, b"java/lang/String\0");
        if !str_cls.is_null() {
            let new_arr: unsafe extern "C" fn(*mut JNIEnv, i32, jclass, jobject) -> jobjectArray = core::mem::transmute(*fns.add(172));
            let arr = new_arr(env, 1, str_cls, perm_str);
            if !arr.is_null() {
                let args_req = [jvalue { l: arr }, jvalue { i: 101 }];
                jni_call_void(env, act, req_m, args_req.as_ptr());
                jni_del_local(env, arr);
            }
            jni_del_local(env, str_cls);
        }
    }
    jni_del_local(env, perm_str);
    jni_del_local(env, act_cls);
    granted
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
                let pkg_s = jni_new_str(env, b"com.micphone.app\0");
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

unsafe fn os_request_unrestricted_battery() {
    let Some((vm, act)) = current_activity_global() else { return; };
    let Some(env) = attach_jni(vm as *mut JavaVM) else { return; };
    let intent_cls = jni_find_class(env, b"android/content/Intent\0");
    let uri_cls = jni_find_class(env, b"android/net/Uri\0");
    let act_cls = jni_find_class(env, b"android/app/Activity\0");
    if !intent_cls.is_null() && !uri_cls.is_null() && !act_cls.is_null() {
        let parse_m = jni_get_static_method(env, uri_cls, b"parse\0", b"(Ljava/lang/String;)Landroid/net/Uri;\0");
        let ctor = jni_get_method(env, intent_cls, b"<init>\0", b"(Ljava/lang/String;Landroid/net/Uri;)V\0");
        let start_m = jni_get_method(env, act_cls, b"startActivity\0", b"(Landroid/content/Intent;)V\0");
        if !parse_m.is_null() && !ctor.is_null() && !start_m.is_null() {
            let action_s = jni_new_str(env, b"android.settings.REQUEST_IGNORE_BATTERY_OPTIMIZATIONS\0");
            let uri_s = jni_new_str(env, b"package:com.micphone.app\0");
            let u_arg = [jvalue { l: uri_s }];
            let uri_obj = jni_call_static_obj(env, uri_cls, parse_m, u_arg.as_ptr());
            if !uri_obj.is_null() {
                let c_args = [jvalue { l: action_s }, jvalue { l: uri_obj }];
                let intent_obj = jni_new_object(env, intent_cls, ctor, c_args.as_ptr());
                if !intent_obj.is_null() {
                    let s_arg = [jvalue { l: intent_obj }];
                    jni_call_void(env, act, start_m, s_arg.as_ptr());
                    jni_del_local(env, intent_obj);
                }
                jni_del_local(env, uri_obj);
            }
            jni_del_local(env, uri_s);
            jni_del_local(env, action_s);
        }
    }
    jni_del_local(env, act_cls);
    jni_del_local(env, uri_cls);
    jni_del_local(env, intent_cls);
}

/// Transport of a private address: `VPN` (Tailscale range), `USB` tethering or `Wi-Fi`.
fn transport_kind(ip: Ipv4Addr) -> Option<&'static str> {
    match ip.octets() {
        [100, 64..=127, ..] => Some("VPN"),
        [192, 168, 42 | 43, _] => Some("USB"),
        [192, 168, ..] | [10, ..] | [172, 16..=31, ..] => Some("Wi-Fi"),
        _ => None,
    }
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
// Main-thread tasks: system bar contrast and the soft keyboard for the device name
// ============================================================================

/// Work that Android only accepts on the activity's main thread.
#[repr(u8)]
#[derive(Clone, Copy)]
enum MainTask {
    SystemBars = 1,
    BeginNameEdit = 2,
    PollNameEdit = 3,
    EndNameEdit = 4,
}

/// The name being typed. A 1 px `EditText` receives it from the keyboard and the app draws it itself,
/// because a window with a native surface does not draw its views.
#[derive(Clone, Default)]
struct NameEdit {
    text: String,
    /// Caret position in UTF-16 units.
    caret: usize,
    keyboard_visible: bool,
    keyboard_seen: bool,
    since: Option<Instant>,
}

impl NameEdit {
    fn caret_visible(&self) -> bool {
        self.since.is_none_or(|t| t.elapsed().as_millis() % 1060 < 530)
    }

    fn text_before_caret(&self) -> String {
        let units: Vec<u16> = self.text.encode_utf16().take(self.caret).collect();
        String::from_utf16_lossy(&units)
    }
}

static MAIN_TASK_FD: AtomicI32 = AtomicI32::new(-1);
static LIGHT_BARS: AtomicBool = AtomicBool::new(false);
static OS_DARK: AtomicBool = AtomicBool::new(false);
static NAME_EDIT: Mutex<Option<NameEdit>> = Mutex::new(None);
/// Global reference to the `EditText`. Only the main thread touches it.
static NAME_VIEW: AtomicUsize = AtomicUsize::new(0);

fn run_on_main(task: MainTask) {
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
        x if x == MainTask::BeginNameEdit as u8 => main_begin_name_edit(env, activity),
        x if x == MainTask::PollNameEdit as u8 => main_poll_name_edit(env, activity),
        _ => main_end_name_edit(env, activity),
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

unsafe fn main_begin_name_edit(env: *mut JNIEnv, activity: jobject) {
    if NAME_VIEW.load(Ordering::Relaxed) != 0 {
        return;
    }
    let Some(text) = NAME_EDIT.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|e| e.text.clone()) else { return; };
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
    let units: Vec<u16> = text.encode_utf16().collect();
    let jtext = jni_new_str_utf16(env, &units);
    jni_run(env, view, b"setSingleLine\0", b"(Z)V\0", &[jvalue { z: 1 }]);
    jni_run(env, view, b"setImeOptions\0", b"(I)V\0", &[jvalue { i: IME_ACTION_DONE_NO_FULLSCREEN }]);
    jni_run(env, view, b"setText\0", b"(Ljava/lang/CharSequence;)V\0", &[jvalue { l: jtext }]);
    jni_run(env, view, b"setSelection\0", b"(I)V\0", &[jvalue { i: units.len() as i32 }]);
    jni_run(
        env,
        activity,
        b"addContentView\0",
        b"(Landroid/view/View;Landroid/view/ViewGroup$LayoutParams;)V\0",
        &[jvalue { l: view }, jvalue { l: size }],
    );
    NAME_VIEW.store(jni_new_global(env, view) as usize, Ordering::Relaxed);
    jni_get_bool(env, view, b"requestFocus\0", b"()Z\0", &[]);
    main_show_keyboard(env, activity, view);
}

unsafe fn main_poll_name_edit(env: *mut JNIEnv, activity: jobject) {
    const TYPE_IME: i32 = 8;
    let view = NAME_VIEW.load(Ordering::Relaxed) as jobject;
    if view.is_null() {
        return;
    }
    let editable = jni_get_obj(env, view, b"getText\0", b"()Landroid/text/Editable;\0", &[]);
    let text = jni_get_obj(env, editable, b"toString\0", b"()Ljava/lang/String;\0", &[]);
    let text = jni_read_string(env, text);
    let caret = jni_get_int(env, view, b"getSelectionEnd\0", b"()I\0", &[]).max(0) as usize;
    let insets = jni_get_obj(env, view, b"getRootWindowInsets\0", b"()Landroid/view/WindowInsets;\0", &[]);
    let visible = jni_get_bool(env, insets, b"isVisible\0", b"(I)Z\0", &[jvalue { i: TYPE_IME }]);

    let mut seen = true;
    if let Some(edit) = NAME_EDIT.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        edit.text = text;
        edit.caret = caret;
        edit.keyboard_visible = visible;
        edit.keyboard_seen |= visible;
        seen = edit.keyboard_seen;
    }
    if !seen {
        // The input method refuses a view until it has been laid out and focused.
        main_show_keyboard(env, activity, view);
    }
}

unsafe fn main_end_name_edit(env: *mut JNIEnv, activity: jobject) {
    let view = NAME_VIEW.swap(0, Ordering::Relaxed) as jobject;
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

unsafe fn read_os_dark(asset_manager: *mut c_void) -> bool {
    const UI_MODE_NIGHT_YES: i32 = 2;
    let cfg = AConfiguration_new();
    AConfiguration_fromAssetManager(cfg, asset_manager);
    let dark = AConfiguration_getUiModeNight(cfg) == UI_MODE_NIGHT_YES;
    AConfiguration_delete(cfg);
    dark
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
// Mobile UI Model, Spring Motion Engine, Multi-PC Targets & Audio Config
// ============================================================================

#[derive(Clone, Copy, PartialEq, Eq)]
enum MobileTab {
    Connect,
    Audio,
    Settings,
}

impl MobileTab {
    fn index(self) -> f32 {
        match self {
            MobileTab::Connect => 0.0,
            MobileTab::Audio => 1.0,
            MobileTab::Settings => 2.0,
        }
    }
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum TouchAction {
    Tab(MobileTab),
    ToggleStream,
    ToggleMute,
    TogglePcTarget(Ipv4Addr, u16),
    OpenKeypad(KeypadTarget),
    CloseKeypad,
    KeyChar(char),
    KeyBackspace,
    KeyClear,
    Drag(DragSlider),
    SetSampleRate(u32),
    ToggleUncompressed,
    SetFrameMs(u32),
    SetDenoiseLevel(u8),
    ToggleKeyboardSuppress,
    ToggleVoiceDsp,
    ToggleDtxSleep,
    ToggleAutoStart,
    ToggleAutoAccept,
    ToggleWakeLock,
    EditName,
    SetTheme(ThemeMode),
    SetLangPref(LangPref),
    RequestBatteryUnrestricted,
}

struct MobileMotion {
    last_tick: Instant,
    theme_from: ThemeColors,
    theme_to: ThemeColors,
    theme_t: f32,
    mode_pill: Spring,
    tab_pill: Spring,
    tab_enter: f32,
    tab_dir: f32,
    lang_pill: Spring,
    sr_pill: Spring,
    buf_pill: Spring,
    denoise_pill: Spring,
    orb_live: Spring,
    orb_muted: Spring,
    orb_scale: Spring,
    sw_uncomp: Spring,
    sw_kb: Spring,
    sw_dsp: Spring,
    sw_dtx: Spring,
    sw_autostart: Spring,
    sw_autoaccept: Spring,
    sw_wakelock: Spring,
    sw_battery: Spring,
    keypad_anim: Spring,
    drag_halo: Spring,
    press_anim: Spring,
    toast_anim: Spring,
    toast_hold_sec: f32,
    vu_level: f32,
    vu_peak: f32,
    vu_hold: f32,
    pulse_phase: f32,
}

#[derive(Clone)]
struct SavedPc {
    ip: Ipv4Addr,
    port: u16,
    /// Empty until the PC has announced a name.
    name: String,
}

struct PcEntry {
    ip: Ipv4Addr,
    port: u16,
    name: String,
    online: bool,
}

struct AppUiModel {
    os_lang: Lang,
    lang_pref: LangPref,
    theme: ThemeMode,
    os_dark: bool,
    /// Name shown on other devices. Empty means `default_name`.
    device_name: String,
    default_name: String,
    name_edit: Option<NameEdit>,
    tab: MobileTab,
    keypad: KeypadTarget,
    last_keypad: KeypadTarget,
    dragging: DragSlider,
    pressed: Option<TouchAction>,
    touch_down_pos: Option<(i32, i32)>,
    touch_last_y: i32,
    touch_last_time: Instant,
    touch_scrolling: bool,
    scroll_y: f32,
    scroll_vel: f32,
    max_scroll: f32,
    last_win_w: i32,
    last_content_y0: i32,
    last_bbar_y0: i32,

    addr_input: String,
    pin_input: String,
    saved_pcs: Vec<SavedPc>,
    active_pcs: Vec<(Ipv4Addr, u16)>,
    discovered_pcs: Vec<DiscoveredPc>,

    stream_cfg: StreamConfig,
    denoise_level: u8,
    keyboard_suppress: bool,
    gain_pct: i32,
    gate_peak: i32,
    dtx_enabled: bool,
    auto_start_on_launch: bool,
    auto_accept_pc: bool,
    use_wakelock: bool,
    battery_ok: bool,

    phone_ips: Vec<(&'static str, Ipv4Addr)>,
    zones: Vec<(UiRect, TouchAction)>,
    vol_rect: UiRect,
    gate_rect: UiRect,
    config_file: PathBuf,
    font: Option<TtfFont>,
    did_auto_start: bool,
    toast_msg: String,
    anim: MobileMotion,
}

fn parse_ip_port(raw: &str) -> Option<(Ipv4Addr, u16)> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Some((ip_s, port_s)) = s.split_once(':') {
        let ip = ip_s.trim().parse::<Ipv4Addr>().ok()?;
        let port = port_s.trim().parse::<u16>().unwrap_or(DEFAULT_UDP_PORT).max(1);
        Some((ip, port))
    } else {
        let ip = s.parse::<Ipv4Addr>().ok()?;
        Some((ip, DEFAULT_UDP_PORT))
    }
}

fn sr_index(sr: u32) -> f32 {
    match sr {
        16_000 => 0.0,
        24_000 => 1.0,
        _ => 2.0,
    }
}

fn fms_index(fms: u32) -> f32 {
    match fms {
        5 => 0.0,
        10 => 1.0,
        _ => 2.0,
    }
}

impl AppUiModel {
    #[inline]
    fn lang(&self) -> Lang {
        self.lang_pref.resolve(self.os_lang)
    }

    #[inline]
    fn tr(&self) -> &'static Strings {
        strings(self.lang())
    }

    #[inline]
    fn active_colors(&self) -> ThemeColors {
        self.anim.theme_from.lerp(self.anim.theme_to, ease_out_cubic(self.anim.theme_t))
    }

    /// Crossfades to the palette of the current mode and matches the system bars to it.
    fn refresh_palette(&mut self) {
        let next = self.theme.colors(self.os_dark);
        if next != self.anim.theme_to {
            self.anim.theme_from = self.active_colors();
            self.anim.theme_to = next;
            self.anim.theme_t = 0.0;
        }
        LIGHT_BARS.store(!self.theme.is_dark(self.os_dark), Ordering::Relaxed);
        run_on_main(MainTask::SystemBars);
    }

    fn announce_name(&self) {
        set_local_name(if self.device_name.is_empty() { &self.default_name } else { &self.device_name });
    }

    fn begin_name_edit(&mut self) {
        if self.name_edit.is_none() {
            let text = if self.device_name.is_empty() { self.default_name.clone() } else { self.device_name.clone() };
            let caret = text.encode_utf16().count();
            let edit = NameEdit { text, caret, since: Some(Instant::now()), ..NameEdit::default() };
            *NAME_EDIT.lock().unwrap_or_else(|e| e.into_inner()) = Some(edit.clone());
            self.name_edit = Some(edit);
            run_on_main(MainTask::BeginNameEdit);
        }
    }

    /// Copies the text the keyboard produced. Returns whether anything visible changed.
    fn sync_name_edit(&mut self) -> bool {
        let Some(edit) = self.name_edit.as_mut() else { return false; };
        let Some(latest) = NAME_EDIT.lock().unwrap_or_else(|e| e.into_inner()).clone() else { return false; };
        let closed = latest.keyboard_seen && !latest.keyboard_visible;
        let typed = latest.text != edit.text || latest.caret != edit.caret;
        let blinked = latest.caret_visible() != edit.caret_visible();
        *edit = NameEdit { since: if typed { Some(Instant::now()) } else { edit.since }, ..latest };
        if closed {
            self.finish_name_edit();
        } else {
            run_on_main(MainTask::PollNameEdit);
        }
        typed || blinked || closed
    }

    fn finish_name_edit(&mut self) {
        let Some(edit) = self.name_edit.take() else { return; };
        *NAME_EDIT.lock().unwrap_or_else(|e| e.into_inner()) = None;
        run_on_main(MainTask::EndNameEdit);
        let name = clean_device_name(&edit.text);
        let name = if name == self.default_name { String::new() } else { name };
        if name != self.device_name {
            self.device_name = name;
            self.announce_name();
            self.save();
            self.show_toast(self.tr().toast_name_saved);
        }
    }

    fn show_toast(&mut self, msg: impl Into<String>) {
        self.toast_msg = msg.into();
        self.anim.toast_hold_sec = 2.1;
        self.anim.toast_anim.set_target(1.0);
    }

    fn press_for(&self, act: TouchAction) -> f32 {
        if self.pressed == Some(act) {
            self.anim.press_anim.value
        } else {
            0.0
        }
    }

    fn upsert_saved_pc(&mut self, ip: Ipv4Addr, port: u16, name: &str) {
        if let Some(p) = self.saved_pcs.iter_mut().find(|x| x.ip == ip) {
            p.port = port;
            if !name.is_empty() {
                p.name = name.to_string();
            }
        } else {
            if self.saved_pcs.len() >= 6 {
                self.saved_pcs.remove(0);
            }
            self.saved_pcs.push(SavedPc { ip, port, name: name.to_string() });
        }
    }

    /// Announced or saved name of the PC at `ip`.
    fn pc_name(&self, ip: Ipv4Addr) -> Option<String> {
        let live = self.discovered_pcs.iter().find(|d| d.ip == ip).map(|d| &d.name);
        let saved = self.saved_pcs.iter().find(|s| s.ip == ip).map(|s| &s.name);
        live.into_iter().chain(saved).find(|n| !n.is_empty()).cloned()
    }

    fn activate_pc(&mut self, ip: Ipv4Addr, port: u16) {
        if let Some(existing) = self.active_pcs.iter_mut().find(|(eip, _)| *eip == ip) {
            existing.1 = port;
        } else {
            if self.active_pcs.len() >= MAX_PC_TARGETS {
                self.active_pcs.remove(0);
            }
            self.active_pcs.push((ip, port));
        }
    }

    fn is_pc_active(&self, ip: Ipv4Addr) -> bool {
        self.active_pcs.iter().any(|(aip, _)| *aip == ip)
    }

    /// Unified list of discovered + saved PCs for 1-tap multi-PC selection.
    fn unified_pcs(&self) -> Vec<PcEntry> {
        let live = self.discovered_pcs.iter().map(|d| (d.ip, d.port, true));
        let saved = self.saved_pcs.iter().map(|s| (s.ip, s.port, false));
        let active = self.active_pcs.iter().map(|&(ip, port)| (ip, port, false));
        let mut out: Vec<PcEntry> = Vec::new();
        for (ip, port, online) in live.chain(saved).chain(active) {
            if !out.iter().any(|p| p.ip == ip) {
                out.push(PcEntry { ip, port, name: self.pc_name(ip).unwrap_or_default(), online });
            }
        }
        out
    }

    fn load(data_dir: PathBuf) -> Self {
        let config_file = data_dir.join("soundlink_cfg.txt");
        // Settings written by v0.6.0 and earlier.
        let legacy = data_dir.join("micphone_cfg.txt");
        if !config_file.exists() && legacy.exists() {
            let _ = std::fs::copy(&legacy, &config_file);
        }
        let os_lang = detect_android_locale();
        let mut lang_pref = LangPref::Auto;
        let mut theme = ThemeMode::Auto;
        let mut device_name = String::new();
        let mut addr_input = String::new();
        let mut pin_input = String::new();
        let mut active_pcs: Vec<(Ipv4Addr, u16)> = Vec::new();
        let mut saved_pcs: Vec<SavedPc> = Vec::new();

        let mut stream_cfg = StreamConfig::default();
        let mut denoise_level = 0u8;
        let mut keyboard_suppress = false;
        let mut gain_pct = 100i32;
        let mut gate_peak = 180i32;
        let mut dtx_enabled = true;
        let mut auto_start_on_launch = false;
        let mut auto_accept_pc = true;
        let mut use_wakelock = true;

        if let Ok(txt) = std::fs::read_to_string(&config_file) {
            for line in txt.lines() {
                if let Some((k, v)) = line.split_once('=') {
                    match k {
                        "lang" => lang_pref = LangPref::from_str(v),
                        "theme" => theme = ThemeMode::from_str(v),
                        "device_name" => device_name = clean_device_name(v),
                        "addr" => {
                            for part in v.split(',') {
                                if let Some((ip, port)) = parse_ip_port(part) {
                                    if active_pcs.len() < MAX_PC_TARGETS && !active_pcs.iter().any(|(x, _)| *x == ip) {
                                        active_pcs.push((ip, port));
                                    }
                                    if !saved_pcs.iter().any(|x| x.ip == ip) {
                                        saved_pcs.push(SavedPc { ip, port, name: String::new() });
                                    }
                                }
                            }
                            if let Some((ip, port)) = active_pcs.first() {
                                addr_input = format!("{ip}:{port}");
                            }
                        }
                        "saved_pcs" => {
                            for part in v.split(',') {
                                let (addr, name) = part.split_once('|').unwrap_or((part, ""));
                                let Some((ip, port)) = parse_ip_port(addr) else { continue; };
                                let name = clean_device_name(name);
                                if let Some(pc) = saved_pcs.iter_mut().find(|x| x.ip == ip) {
                                    pc.name = name;
                                } else if saved_pcs.len() < 6 {
                                    saved_pcs.push(SavedPc { ip, port, name });
                                }
                            }
                        }
                        "pin" => pin_input = v.to_string(),
                        "sr" => stream_cfg.sample_rate = v.parse().unwrap_or(48_000),
                        "uncomp" => stream_cfg.uncompressed = v == "1",
                        "fms" => stream_cfg.frame_ms = v.parse().unwrap_or(10),
                        "mode" => {
                            // Backward-compatible migration from v0.4.0 presets
                            match v.parse::<i32>().unwrap_or(1) {
                                0 => { stream_cfg.sample_rate = 24_000; stream_cfg.uncompressed = false; stream_cfg.frame_ms = 20; }
                                2 => { stream_cfg.sample_rate = 48_000; stream_cfg.uncompressed = true; stream_cfg.frame_ms = 5; }
                                _ => {}
                            }
                        }
                        "denoise" => denoise_level = v.parse::<u8>().unwrap_or(0).min(2),
                        "kb" => keyboard_suppress = v == "1",
                        "gain" => gain_pct = v.parse().unwrap_or(100).clamp(25, 300),
                        "gate" => gate_peak = v.parse().unwrap_or(180).clamp(0, 1500),
                        "dsp" => stream_cfg.voice_dsp = v == "1",
                        "dtx" => dtx_enabled = v == "1",
                        "autostart" => auto_start_on_launch = v == "1",
                        "auto" => auto_accept_pc = v == "1",
                        "wakelock" => use_wakelock = v == "1",
                        _ => {}
                    }
                }
            }
        }
        stream_cfg = stream_cfg.sanitized();
        set_gain_and_gate_internal(gain_pct, gate_peak);
        set_dtx_enabled_internal(dtx_enabled);
        set_uncompressed_internal(stream_cfg.uncompressed);
        set_denoise_internal(denoise_level, keyboard_suppress);

        let lp = match lang_pref {
            LangPref::Auto => 0.0,
            LangPref::Ko => 1.0,
            LangPref::En => 2.0,
        };
        let os_dark = OS_DARK.load(Ordering::Relaxed);
        let init_th = theme.colors(os_dark);
        let anim = MobileMotion {
            last_tick: Instant::now(),
            theme_from: init_th,
            theme_to: init_th,
            theme_t: 1.0,
            mode_pill: Spring::control(theme as u8 as f32),
            tab_pill: Spring::nav(0.0),
            tab_enter: 1.0,
            tab_dir: 1.0,
            lang_pill: Spring::control(lp),
            sr_pill: Spring::control(sr_index(stream_cfg.sample_rate)),
            buf_pill: Spring::control(fms_index(stream_cfg.frame_ms)),
            denoise_pill: Spring::control(denoise_level as f32),
            orb_live: Spring::control(0.0),
            orb_muted: Spring::control(0.0),
            orb_scale: Spring::micro(1.0),
            sw_uncomp: Spring::control(if stream_cfg.uncompressed { 1.0 } else { 0.0 }),
            sw_kb: Spring::control(if keyboard_suppress { 1.0 } else { 0.0 }),
            sw_dsp: Spring::control(if stream_cfg.voice_dsp { 1.0 } else { 0.0 }),
            sw_dtx: Spring::control(if dtx_enabled { 1.0 } else { 0.0 }),
            sw_autostart: Spring::control(if auto_start_on_launch { 1.0 } else { 0.0 }),
            sw_autoaccept: Spring::control(if auto_accept_pc { 1.0 } else { 0.0 }),
            sw_wakelock: Spring::control(if use_wakelock { 1.0 } else { 0.0 }),
            sw_battery: Spring::control(0.0),
            keypad_anim: Spring::nav(0.0),
            drag_halo: Spring::micro(0.0),
            press_anim: Spring::micro(0.0),
            toast_anim: Spring::nav(0.0),
            toast_hold_sec: 0.0,
            vu_level: 0.0,
            vu_peak: 0.0,
            vu_hold: 0.0,
            pulse_phase: 0.0,
        };

        let font = Some(TtfFont::from_external(rasterize_android_skia_glyph));

        Self {
            os_lang,
            lang_pref,
            theme,
            os_dark,
            device_name,
            default_name: unsafe { os_device_name() },
            name_edit: None,
            tab: MobileTab::Connect,
            keypad: KeypadTarget::None,
            last_keypad: KeypadTarget::None,
            dragging: DragSlider::None,
            pressed: None,
            touch_down_pos: None,
            touch_last_y: 0,
            touch_last_time: Instant::now(),
            touch_scrolling: false,
            scroll_y: 0.0,
            scroll_vel: 0.0,
            max_scroll: 0.0,
            last_win_w: 1080,
            last_content_y0: 260,
            last_bbar_y0: 2000,
            addr_input,
            pin_input,
            saved_pcs,
            active_pcs,
            discovered_pcs: Vec::new(),
            stream_cfg,
            denoise_level,
            keyboard_suppress,
            gain_pct,
            gate_peak,
            dtx_enabled,
            auto_start_on_launch,
            auto_accept_pc,
            use_wakelock,
            battery_ok: false,
            phone_ips: Vec::with_capacity(4),
            zones: Vec::with_capacity(64),
            vol_rect: UiRect::new(0, 0, 0, 0),
            gate_rect: UiRect::new(0, 0, 0, 0),
            config_file,
            font,
            did_auto_start: false,
            toast_msg: String::new(),
            anim,
        }
    }

    fn save(&self) {
        let active_str: Vec<String> = self.active_pcs.iter().map(|(ip, p)| format!("{ip}:{p}")).collect();
        let saved_str: Vec<String> = self.saved_pcs.iter().map(|s| format!("{}:{}|{}", s.ip, s.port, s.name)).collect();
        let data = format!(
            "device_name={}\nlang={}\ntheme={}\naddr={}\nsaved_pcs={}\npin={}\nsr={}\nuncomp={}\nfms={}\ndenoise={}\nkb={}\ngain={}\ngate={}\ndsp={}\ndtx={}\nautostart={}\nauto={}\nwakelock={}\n",
            self.device_name,
            self.lang_pref.as_str(),
            self.theme.as_str(),
            active_str.join(","),
            saved_str.join(","),
            self.pin_input,
            self.stream_cfg.sample_rate,
            if self.stream_cfg.uncompressed { 1 } else { 0 },
            self.stream_cfg.frame_ms,
            self.denoise_level,
            if self.keyboard_suppress { 1 } else { 0 },
            self.gain_pct,
            self.gate_peak,
            if self.stream_cfg.voice_dsp { 1 } else { 0 },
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

    fn step_animations(&mut self) -> bool {
        let now = Instant::now();
        let dt = now.duration_since(self.anim.last_tick).as_secs_f32().clamp(0.002, 0.033);
        self.anim.last_tick = now;

        let streaming = SHARED.running.load(Ordering::Relaxed);
        let muted = SHARED.muted.load(Ordering::Relaxed);
        self.anim.orb_live.set_target(if streaming { 1.0 } else { 0.0 });
        self.anim.orb_muted.set_target(if streaming && muted { 1.0 } else { 0.0 });
        self.anim.sw_battery.set_target(if self.battery_ok { 1.0 } else { 0.0 });

        let mut moving = false;
        if self.anim.theme_t < 1.0 {
            self.anim.theme_t = (self.anim.theme_t + dt * 4.2).min(1.0);
            moving = true;
        }
        moving |= self.anim.mode_pill.step(dt);
        moving |= self.anim.tab_pill.step(dt);
        if self.anim.tab_enter < 1.0 {
            self.anim.tab_enter = (self.anim.tab_enter + dt * 5.0).min(1.0);
            moving = true;
        }
        moving |= self.anim.lang_pill.step(dt);
        moving |= self.anim.sr_pill.step(dt);
        moving |= self.anim.buf_pill.step(dt);
        moving |= self.anim.denoise_pill.step(dt);
        moving |= self.anim.orb_live.step(dt);
        moving |= self.anim.orb_muted.step(dt);
        moving |= self.anim.orb_scale.step(dt);
        moving |= self.anim.sw_uncomp.step(dt);
        moving |= self.anim.sw_kb.step(dt);
        moving |= self.anim.sw_dsp.step(dt);
        moving |= self.anim.sw_dtx.step(dt);
        moving |= self.anim.sw_autostart.step(dt);
        moving |= self.anim.sw_autoaccept.step(dt);
        moving |= self.anim.sw_wakelock.step(dt);
        moving |= self.anim.sw_battery.step(dt);
        moving |= self.anim.keypad_anim.step(dt);
        moving |= self.anim.drag_halo.step(dt);
        moving |= self.anim.press_anim.step(dt);

        // Smooth inertial scroll momentum decay
        if !self.touch_scrolling && self.scroll_vel.abs() > 8.0 {
            self.scroll_y = (self.scroll_y + self.scroll_vel * dt).clamp(0.0, self.max_scroll);
            self.scroll_vel *= (-7.5 * dt).exp();
            if self.scroll_y <= 0.0 || self.scroll_y >= self.max_scroll {
                self.scroll_vel = 0.0;
            }
            moving = true;
        } else if !self.touch_scrolling {
            self.scroll_vel = 0.0;
            if self.scroll_y > self.max_scroll {
                let (ns, sm) = approach(self.scroll_y, self.max_scroll, 18.0, dt);
                self.scroll_y = ns;
                moving |= sm;
            }
        }

        if self.anim.toast_hold_sec > 0.0 {
            self.anim.toast_hold_sec = (self.anim.toast_hold_sec - dt).max(0.0);
            if self.anim.toast_hold_sec <= 0.0 {
                self.anim.toast_anim.set_target(0.0);
            }
            moving = true;
        }
        moving |= self.anim.toast_anim.step(dt);

        let (_, _, _, _, _, peak, _) = read_telemetry_internal();
        let target_vu = if streaming && !muted {
            ((peak.min(1000) as f32) / 1000.0).powf(0.68)
        } else {
            0.0
        };
        let vu_rate = if target_vu > self.anim.vu_level { 26.0 } else { 9.5 };
        let (nv, vm) = approach(self.anim.vu_level, target_vu, vu_rate, dt);
        self.anim.vu_level = nv;
        moving |= vm;

        if self.anim.vu_level >= self.anim.vu_peak {
            self.anim.vu_peak = self.anim.vu_level;
            self.anim.vu_hold = 0.45;
        } else if self.anim.vu_peak > 0.004 {
            if self.anim.vu_hold > 0.0 {
                self.anim.vu_hold = (self.anim.vu_hold - dt).max(0.0);
            } else {
                self.anim.vu_peak = (self.anim.vu_peak - dt * 0.65).max(0.0);
            }
            moving = true;
        }

        if streaming {
            self.anim.pulse_phase = (self.anim.pulse_phase + dt * 2.2) % core::f32::consts::TAU;
            moving = true;
        }
        moving
    }
}

// ============================================================================
// Rendering: one Painter, one logical grid for every tab
// ============================================================================

// Logical layout grid in dp for a 360 dp wide screen, shared by every tab.
const CARD_L: i32 = 16;
const CARD_R: i32 = 360 - CARD_L;
const COL_L: i32 = CARD_L + 16;
const COL_R: i32 = CARD_R - 16;
/// Second column: labels next to a 20 dp icon.
const COL_2: i32 = COL_L + 30;
const CARD_GAP: i32 = 12;
const ROW_H: i32 = 48;
const SEG_W: i32 = 174;
const SLIDER_KNOB_R: i32 = 9;
const KEYPAD_H: i32 = 162;

const FS_TITLE: i32 = 20;
const FS_H2: i32 = 15;
const FS_BODY: i32 = 14;
const FS_SUB: i32 = 12;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Align {
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tone {
    Neutral,
    Primary,
    Warn,
    Danger,
}

struct Painter<'a, 'b> {
    cv: &'a mut FrameCanvas<'b>,
    ui: &'a mut AppUiModel,
    tr: &'static Strings,
    th: ThemeColors,
    /// Device pixel position of the logical origin. Moves with scrolling, tab entrance and open keypads.
    ox: i32,
    oy: i32,
    alpha: f32,
}

impl Painter<'_, '_> {
    fn dp(&self, v: i32) -> i32 {
        (v * self.cv.width + 180) / 360
    }

    fn rc(&self, x0: i32, y0: i32, x1: i32, y1: i32) -> UiRect {
        UiRect::new(self.dp(x0), self.dp(y0), self.dp(x1), self.dp(y1)).offset(self.ox, self.oy)
    }

    fn zone(&mut self, rc: UiRect, act: TouchAction) {
        let rc = UiRect::new(rc.x0, rc.y0.max(self.cv.clip_y0), rc.x1, rc.y1.min(self.cv.clip_y1));
        if rc.y1 > rc.y0 {
            self.ui.zones.push((rc, act));
        }
    }

    fn fill(&mut self, rc: UiRect, bg: Rgb, border: Rgb, rad: i32) {
        let rad = self.dp(rad) as f32;
        self.cv.fill_round_card_alpha(rc, bg, border, rad, self.alpha);
    }

    fn icon(&mut self, rc: UiRect, size: i32, icon: Icon, color: Rgb) {
        let size = self.dp(size);
        let (x, y) = ((rc.x0 + rc.x1 - size) / 2, (rc.y0 + rc.y1 - size) / 2);
        self.cv.draw_icon(UiRect::new(x, y, x + size, y + size), icon, color, self.alpha);
    }

    fn text_width(&mut self, text: &str, size: i32, bold: bool) -> i32 {
        let px = self.dp(size) as u16;
        self.ui.font.as_mut().map_or(0, |f| f.measure_width(text, px, bold))
    }

    /// Single line, vertically centered in `rc`, shortened with an ellipsis when it does not fit.
    fn text(&mut self, rc: UiRect, text: &str, size: i32, bold: bool, color: Rgb, align: Align) {
        let mut width = self.text_width(text, size, bold);
        let mut shown = text.to_string();
        if width > rc.w() {
            while width > rc.w() && shown.pop().is_some() {
                width = self.text_width(&format!("{}…", shown.trim_end()), size, bold);
            }
            shown = format!("{}…", shown.trim_end());
        }
        let x = match align {
            Align::Left => rc.x0,
            Align::Center => rc.x0 + (rc.w() - width) / 2,
            Align::Right => rc.x1 - width,
        };
        let px = self.dp(size) as u16;
        let rc = UiRect::new(x, rc.y0, self.cv.width, rc.y1);
        self.cv.draw_text_vcenter_left(&mut self.ui.font, rc, &shown, px, bold, color, self.alpha);
    }

    fn dot(&mut self, cx: f32, cy: f32, r: f32, color: Rgb) {
        self.cv.fill_circle_alpha(cx, cy, r, color, self.alpha);
    }

    /// Card with its title in a 28 dp band. `extra` is additional height in pixels for an open keypad.
    fn card(&mut self, y0: i32, y1: i32, extra: i32, title: &str) {
        let mut rc = self.rc(CARD_L, y0, CARD_R, y1);
        rc.y1 += extra;
        self.fill(rc, self.th.surface, self.th.border, radius::LG);
        if !title.is_empty() {
            let rc = self.rc(COL_L, y0 + 12, COL_R, y0 + 40);
            self.text(rc, title, FS_H2, true, self.th.text_primary, Align::Left);
        }
    }

    /// Button whose icon and label are centered together as one group.
    fn button(&mut self, rc: UiRect, tone: Tone, icon: Option<Icon>, label: &str, size: i32, act: TouchAction) {
        let th = self.th;
        let p = self.ui.press_for(act);
        let (bg, bd, fg) = match tone {
            Tone::Neutral => (th.subtle.lerp(th.subtle_pressed, p), th.border.lerp(th.border_hover, p), th.text_primary),
            Tone::Primary => {
                let bg = th.accent.lerp(th.accent_pressed, p);
                (bg, bg, th.accent_on)
            }
            Tone::Warn => (th.warn_soft.lerp(th.warn, p * 0.2), th.warn_border, th.warn),
            Tone::Danger => (th.danger_soft.lerp(th.danger, p * 0.2), th.danger_border, th.danger),
        };
        self.fill(rc, bg, bd, radius::SM);
        let text_w = if label.is_empty() { 0 } else { self.text_width(label, size, true) };
        let icon_w = if icon.is_some() { self.dp(20) } else { 0 };
        let gap = if icon.is_some() && text_w > 0 { self.dp(6) } else { 0 };
        let mut x = (rc.x0 + rc.x1 - icon_w - gap - text_w) / 2;
        if let Some(ic) = icon {
            self.icon(UiRect::new(x, rc.y0, x + icon_w, rc.y1), 20, ic, fg);
            x += icon_w + gap;
        }
        if text_w > 0 {
            self.text(UiRect::new(x, rc.y0, x + text_w, rc.y1), label, size, true, fg, Align::Left);
        }
        self.zone(rc, act);
    }

    /// Row of a settings list: divider, icon in the first column, label in the second.
    /// `control_w` is the width in dp kept free for the control at the right edge.
    fn row(&mut self, y: i32, first: bool, icon: Icon, on: bool, label: &str, control_w: i32) {
        if !first {
            let line = self.rc(COL_L, y, COL_R, y);
            self.cv.draw_divider(line.x0, line.x1, line.y0, self.th.divider);
        }
        let rc = self.rc(COL_L, y, COL_L + 20, y + ROW_H);
        self.icon(rc, 20, icon, if on { self.th.accent } else { self.th.text_secondary });
        let rc = self.rc(COL_2, y, COL_R - control_w - 6, y + ROW_H);
        self.text(rc, label, FS_BODY, true, self.th.text_primary, Align::Left);
    }

    fn toggle_row(&mut self, y: i32, first: bool, icon: Icon, label: &str, on: bool, pos: f32, act: TouchAction) {
        self.row(y, first, icon, on, label, 48);
        let sw = self.rc(COL_R - 48, y + 11, COL_R, y + ROW_H - 11);
        self.cv.toggle_switch(sw, pos, &self.th, self.alpha);
        let rc = self.rc(CARD_L, y, CARD_R, y + ROW_H);
        self.zone(rc, act);
    }

    /// Three-way segmented control filling the control column of the row at `y`.
    fn segmented(&mut self, y: i32, pill: f32, items: [(&str, bool, TouchAction); 3]) {
        let rc = self.rc(COL_R - SEG_W, y + 7, COL_R, y + ROW_H - 7);
        self.fill(rc, self.th.well, self.th.border, radius::SM);
        let pad = self.dp(3);
        let item_w = (rc.w() - pad * 2) / 3;
        let item = |x: i32| UiRect::new(rc.x0 + pad + x, rc.y0 + pad, rc.x0 + pad + x + item_w, rc.y1 - pad);
        let glide = (pill.clamp(0.0, 2.0) * item_w as f32).round() as i32;
        self.fill(item(glide), self.th.accent_soft, self.th.accent_border, radius::XS);
        for (i, (label, active, act)) in items.into_iter().enumerate() {
            let rc = item(i as i32 * item_w);
            let color = if active { self.th.text_primary } else { self.th.text_secondary };
            self.text(rc, label, FS_SUB, active, color, Align::Center);
            self.zone(rc, act);
        }
    }

    /// Row with its value at the right edge and a full-width slider below. Takes `ROW_H + 28` dp.
    fn slider_row(&mut self, y: i32, first: bool, icon: Icon, label: &str, value: &str, on: bool, frac: f32, which: DragSlider) -> UiRect {
        self.row(y, first, icon, on, label, 56);
        let color = if on { self.th.accent_text } else { self.th.text_tertiary };
        let rc = self.rc(COL_R - 56, y, COL_R, y + ROW_H);
        self.text(rc, value, FS_BODY, true, color, Align::Right);
        let travel = self.rc(COL_L + SLIDER_KNOB_R, y + 38, COL_R - SLIDER_KNOB_R, y + 70);
        let halo = if self.ui.dragging == which { self.ui.anim.drag_halo.value } else { 0.0 };
        self.cv.slider(travel, frac, self.th.accent, halo, self.dp(SLIDER_KNOB_R) as f32, &self.th, self.alpha);
        let rc = self.rc(COL_L, y + 38, COL_R, y + 70);
        self.zone(rc, TouchAction::Drag(which));
        travel
    }

    fn field(&mut self, rc: UiRect, value: &str, placeholder: &str, focused: bool, size: i32, act: TouchAction) {
        self.fill(rc, self.th.well, if focused { self.th.accent } else { self.th.border }, radius::SM);
        let inner = UiRect::new(rc.x0 + self.dp(12), rc.y0, rc.x1 - self.dp(10), rc.y1);
        if value.is_empty() {
            self.text(inner, placeholder, size, false, self.th.text_tertiary, Align::Left);
        } else {
            self.text(inner, value, size, false, self.th.text_primary, Align::Left);
        }
        self.zone(rc, act);
    }

    /// Height in pixels the keypad of `target` currently adds to its card.
    fn keypad_extra(&self, target: KeypadTarget) -> i32 {
        let shown = self.ui.keypad == target || self.ui.last_keypad == target;
        let t = if shown { self.ui.anim.keypad_anim.value.clamp(0.0, 1.0) } else { 0.0 };
        (self.dp(KEYPAD_H) as f32 * t).round() as i32
    }

    /// Digit keypad below logical `y`, revealed down to `extra` pixels.
    fn keypad(&mut self, y: i32, extra: i32) {
        use TouchAction::{CloseKeypad, KeyBackspace, KeyChar, KeyClear};
        if extra <= 0 {
            return;
        }
        let keys: [(&str, TouchAction); 16] = [
            ("1", KeyChar('1')), ("2", KeyChar('2')), ("3", KeyChar('3')), ("Del", KeyBackspace),
            ("4", KeyChar('4')), ("5", KeyChar('5')), ("6", KeyChar('6')), ("Clr", KeyClear),
            ("7", KeyChar('7')), ("8", KeyChar('8')), ("9", KeyChar('9')), (":", KeyChar(':')),
            (".", KeyChar('.')), ("0", KeyChar('0')), ("192.", KeyChar('L')), ("OK", CloseKeypad),
        ];
        let (clip, alpha) = ((self.cv.clip_y0, self.cv.clip_y1), self.alpha);
        let top = self.rc(0, y, 0, y).y0;
        let hidden = top + extra + self.dp(8) - clip.1;
        if hidden > 0 && self.ui.keypad != KeypadTarget::None && self.ui.anim.keypad_anim.value < 0.995 {
            // Keep the last key row above the tab bar while the keypad opens.
            self.ui.scroll_y += hidden as f32;
        }
        self.cv.set_clip_y(clip.0.max(top), clip.1.min(top + extra));
        self.alpha *= extra as f32 / self.dp(KEYPAD_H) as f32;
        let key_w = (COL_R - COL_L - 18) / 4;
        for (i, (label, act)) in keys.into_iter().enumerate() {
            let (col, row) = (i as i32 % 4, i as i32 / 4);
            let (kx, ky) = (COL_L + col * (key_w + 6), y + 8 + row * 40);
            let kx1 = if col == 3 { COL_R } else { kx + key_w };
            let rc = self.rc(kx, ky, kx1, ky + 34);
            let tone = if act == CloseKeypad { Tone::Primary } else { Tone::Neutral };
            self.button(rc, tone, None, label, FS_BODY, act);
        }
        self.cv.set_clip_y(clip.0, clip.1);
        self.alpha = alpha;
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
    let mut cv = FrameCanvas {
        pixels: core::slice::from_raw_parts_mut(buf.bits as *mut u32, total_px),
        width: buf.width,
        height: buf.height,
        stride: buf.stride,
        clip_y0: 0,
        clip_y1: buf.height,
    };
    let (th, tr) = (ui.active_colors(), ui.tr());
    cv.clear(th.canvas);
    ui.zones.clear();
    Painter { cv: &mut cv, ui, tr, th, ox: 0, oy: 0, alpha: 1.0 }.frame();
    let _ = ANativeWindow_unlockAndPost(win);
}

impl Painter<'_, '_> {
    fn frame(&mut self) {
        const TOP_INSET: i32 = 44;
        const NAV_H: i32 = 66;
        let (w, h) = (self.cv.width, self.cv.height);
        let content_y0 = self.dp(TOP_INSET + 56);
        let bbar_y0 = h - self.dp(20 + NAV_H);
        (self.ui.last_win_w, self.ui.last_content_y0, self.ui.last_bbar_y0) = (w, content_y0, bbar_y0);

        self.oy = self.dp(TOP_INSET);
        self.header(content_y0);

        let enter = ease_out_cubic(self.ui.anim.tab_enter);
        let start_y = content_y0 + self.dp(14) - self.ui.scroll_y.round() as i32;
        self.cv.set_clip_y(content_y0, bbar_y0);
        self.ox = ((1.0 - enter) * self.ui.anim.tab_dir * self.dp(16) as f32).round() as i32;
        self.oy = start_y;
        self.alpha = 0.28 + 0.72 * enter;
        let end = match self.ui.tab {
            MobileTab::Connect => self.connect_tab(),
            MobileTab::Audio => self.audio_tab(),
            MobileTab::Settings => self.settings_tab(),
        };
        let content_h = self.oy + self.dp(end + 14) - start_y;
        self.ui.max_scroll = (content_h - (bbar_y0 - content_y0 - self.dp(14))).max(0) as f32;

        self.cv.set_clip_y(0, h);
        (self.ox, self.oy, self.alpha) = (0, bbar_y0, 1.0);
        self.toast();
        self.bottom_bar();
    }

    fn header(&mut self, bottom: i32) {
        let (th, tr, w) = (self.th, self.tr, self.cv.width);
        self.cv.fill_rect(UiRect::new(0, 0, w, bottom), th.chrome);
        self.cv.fill_rect(UiRect::new(0, bottom - 2, w, bottom), th.border);
        let badge = self.rc(CARD_L, 10, CARD_L + 36, 46);
        self.cv.draw_brand_badge(badge);
        let rc = self.rc(CARD_L + 46, 10, CARD_R - 100, 46);
        self.text(rc, "Soundlink", FS_TITLE, true, th.text_primary, Align::Left);

        let muted = SHARED.muted.load(Ordering::Relaxed);
        let (_, dtx, ..) = read_telemetry_internal();
        let (bg, bd, dot, label) = match (SHARED.running.load(Ordering::Relaxed), muted, dtx) {
            (true, true, _) => (th.warn_soft, th.warn_border, th.warn, tr.mob_muted),
            (true, _, true) => (th.live_soft, th.live_border, th.live, tr.mob_quiet),
            (true, ..) => (th.live_soft, th.live_border, th.live, tr.mob_live),
            _ => (th.subtle, th.border, th.text_tertiary, tr.mob_standby),
        };
        let (dot_w, gap, text_w) = (self.dp(8), self.dp(6), self.text_width(label, FS_SUB, true));
        let mut pill = self.rc(CARD_R, 14, CARD_R, 42);
        pill.x0 -= dot_w + gap + text_w + self.dp(24);
        self.fill(pill, bg, bd, 14);
        let x = pill.x0 + self.dp(12);
        self.dot((x + dot_w / 2) as f32, (pill.y0 + pill.y1) as f32 * 0.5, dot_w as f32 * 0.5, dot);
        let rc = UiRect::new(x + dot_w + gap, pill.y0, pill.x1, pill.y1);
        self.text(rc, label, FS_SUB, true, th.text_primary, Align::Left);
    }

    fn toast(&mut self) {
        let t = self.ui.anim.toast_anim.value.clamp(0.0, 1.0);
        if t <= 0.02 || self.ui.toast_msg.is_empty() {
            return;
        }
        let slide = ((1.0 - t) * self.dp(22) as f32).round() as i32;
        let rc = self.rc(CARD_L, -46, CARD_R, -10).offset(0, slide);
        self.alpha = t;
        self.fill(rc, self.th.accent_soft, self.th.accent_border, radius::SM);
        let msg = self.ui.toast_msg.clone();
        self.text(rc, &msg, FS_SUB, true, self.th.text_primary, Align::Center);
        self.alpha = 1.0;
    }

    fn bottom_bar(&mut self) {
        let (th, w, h, y0) = (self.th, self.cv.width, self.cv.height, self.oy);
        self.cv.fill_rect(UiRect::new(0, y0, w, h), th.chrome);
        self.cv.fill_rect(UiRect::new(0, y0, w, y0 + 2), th.border);
        let col_w = self.dp(CARD_R - CARD_L) / 3;
        let slot = |x: i32, dp: &Self| UiRect::new(dp.dp(CARD_L) + x + dp.dp(4), y0 + dp.dp(8), dp.dp(CARD_L) + x + col_w - dp.dp(4), y0 + dp.dp(58));
        let pill = self.ui.anim.tab_pill.value;
        let rc = slot((pill * col_w as f32).round() as i32, self);
        self.fill(rc, th.accent_soft, th.accent_border, radius::LG);
        let tabs = [
            (MobileTab::Connect, self.tr.tab_connect, Icon::Mic),
            (MobileTab::Audio, self.tr.tab_audio, Icon::WaveFilter),
            (MobileTab::Settings, self.tr.tab_settings, Icon::Sliders),
        ];
        for (i, (tab, label, icon)) in tabs.into_iter().enumerate() {
            let rc = slot(i as i32 * col_w, self);
            let near = (1.0 - (pill - i as f32).abs()).clamp(0.0, 1.0);
            let color = th.text_secondary.lerp(th.text_primary, near);
            let mid = rc.y0 + self.dp(29);
            self.icon(UiRect::new(rc.x0, rc.y0 + self.dp(4), rc.x1, mid), 22, icon, color);
            self.text(UiRect::new(rc.x0, mid, rc.x1, rc.y1 - self.dp(4)), label, FS_SUB, near > 0.5, color, Align::Center);
            self.zone(rc, TouchAction::Tab(tab));
        }
    }

    /// Draws the tab from logical y 0 and returns where it ends.
    fn connect_tab(&mut self) -> i32 {
        let (tr, th) = (self.tr, self.th);
        let streaming = SHARED.running.load(Ordering::Relaxed);
        let muted = SHARED.muted.load(Ordering::Relaxed);
        let (_, _, _, _, rtt_tenths, ..) = read_telemetry_internal();
        let active = self.ui.active_pcs.len();

        // Microphone
        self.card(0, 248, 0, "");
        let live_t = self.ui.anim.orb_live.value.clamp(0.0, 1.0);
        let mute_t = self.ui.anim.orb_muted.value.clamp(0.0, 1.0);
        let scale = self.ui.anim.orb_scale.value.clamp(0.88, 1.04);
        let mix = |idle: Rgb, live: Rgb, warn: Rgb| idle.lerp(live, live_t).lerp(warn, mute_t);
        // At full level the outer halo reaches 56 dp, which keeps the 16 dp card padding clear.
        let center = self.rc(0, 72, 360, 72);
        let (cx, cy) = (center.x0 as f32 + center.w() as f32 * 0.5, center.y0 as f32);
        let unit = self.cv.width as f32 / 360.0;
        let breath = if streaming { 0.5 + 0.5 * self.ui.anim.pulse_phase.sin() } else { 0.0 };
        let swell = breath * 4.0 + self.ui.anim.vu_level * 8.0;
        let r = 34.0 * scale;
        self.dot(cx, cy, (r + 10.0 + swell) * unit, mix(th.accent_glow, th.live_glow, th.warn_soft));
        self.dot(cx, cy, (r + 5.0 + swell * 0.5) * unit, mix(th.accent_soft, th.live_soft, th.warn_soft));
        self.dot(cx, cy, r * unit, mix(th.accent, th.live, th.warn));
        let icon = match (streaming, muted) {
            (true, true) => Icon::MicMuted,
            (true, false) => Icon::Stop,
            _ => Icon::Mic,
        };
        let orb = self.rc(180 - 44, 72 - 44, 180 + 44, 72 + 44);
        self.icon(orb, (34.0 * scale).round() as i32, icon, mix(th.accent_on, th.live_on, th.canvas));
        self.zone(orb, TouchAction::ToggleStream);

        let (status, color) = match (streaming, muted) {
            (true, true) => (tr.mob_mic_muted.to_string(), th.warn),
            (true, false) => {
                let link = match self.ui.active_pcs.as_slice() {
                    [(ip, _)] => self.ui.pc_name(*ip).unwrap_or_else(|| ip.to_string()),
                    many => format!("{} {}", many.len(), tr.mob_targets_active),
                };
                let rtt = rtt_tenths as f32 / 10.0;
                (if rtt > 0.0 { format!("{link} | {rtt:.1} ms") } else { link }, th.live_text)
            }
            _ => (tr.mob_tap_start.to_string(), th.text_secondary),
        };
        let rc = self.rc(COL_L, 132, COL_R, 154);
        self.text(rc, &status, FS_BODY, true, color, Align::Center);
        self.level_meter(162, 182);

        let (start_tone, start_icon, start_label) = if streaming {
            (Tone::Danger, Icon::Stop, tr.mob_stop_mic)
        } else {
            (Tone::Primary, Icon::Mic, tr.mob_start_mic)
        };
        let rc = self.rc(COL_L, 192, 176, 232);
        self.button(rc, start_tone, Some(start_icon), start_label, FS_BODY, TouchAction::ToggleStream);
        let rc = self.rc(184, 192, COL_R, 232);
        if streaming {
            let (tone, icon, label) = if muted {
                (Tone::Warn, Icon::Mic, tr.btn_unmute)
            } else {
                (Tone::Neutral, Icon::MicMuted, tr.btn_mute)
            };
            self.button(rc, tone, Some(icon), label, FS_BODY, TouchAction::ToggleMute);
        } else {
            let cfg = self.ui.stream_cfg;
            let summary = format!("{} kHz | {} ms", cfg.sample_rate / 1000, cfg.frame_ms);
            self.button(rc, Tone::Neutral, Some(Icon::Sliders), &summary, FS_SUB, TouchAction::Tab(MobileTab::Audio));
        }

        // Computers
        let pcs = self.ui.unified_pcs();
        let shown = pcs.len().min(4);
        let list = 248 + CARD_GAP;
        let field_y = list + 48 + if shown == 0 { 32 } else { shown as i32 * 60 };
        let extra = self.keypad_extra(KeypadTarget::PcAddr);
        self.card(list, field_y + 56, extra, tr.mob_target_pc);
        if active > 0 {
            let rc = self.rc(COL_R - 64, list + 15, COL_R, list + 37);
            self.fill(rc, th.live_soft, th.live_border, 11);
            self.text(rc, &format!("{active} {}", tr.mob_targets_active), FS_SUB, true, th.live_text, Align::Center);
        }
        if shown == 0 {
            let rc = self.rc(COL_L, list + 44, COL_R, list + 72);
            self.text(rc, tr.mob_listening_pc, FS_SUB, false, th.text_secondary, Align::Left);
        }
        for (i, pc) in pcs.into_iter().take(4).enumerate() {
            self.pc_row(list + 48 + i as i32 * 60, &pc);
        }
        let open = self.ui.keypad == KeypadTarget::PcAddr;
        let act = if open { TouchAction::CloseKeypad } else { TouchAction::OpenKeypad(KeypadTarget::PcAddr) };
        let addr = self.ui.addr_input.clone();
        let rc = self.rc(COL_L, field_y, COL_R - 48, field_y + 40);
        self.field(rc, &addr, tr.mob_ip_placeholder, open, FS_BODY, act);
        let rc = self.rc(COL_R - 40, field_y, COL_R, field_y + 40);
        let (tone, icon) = if open { (Tone::Primary, Icon::Check) } else { (Tone::Neutral, Icon::Keypad) };
        self.button(rc, tone, Some(icon), "", FS_BODY, act);
        self.keypad(field_y + 40, extra);
        self.oy += extra;

        // This device
        let y = field_y + 56 + CARD_GAP;
        self.card(y, y + 100, 0, tr.mob_this_phone_ip);
        let ips: Vec<_> = self.ui.phone_ips.iter().take(2).copied().collect();
        if ips.is_empty() {
            let rc = self.rc(COL_L, y + 48, COL_R, y + 84);
            self.text(rc, tr.mob_no_network, FS_BODY, false, th.text_secondary, Align::Left);
        }
        for (i, (kind, ip)) in ips.iter().enumerate() {
            let (x0, x1) = match (ips.len(), i) {
                (1, _) => (COL_L, COL_R),
                (_, 0) => (COL_L, 176),
                _ => (184, COL_R),
            };
            let rc = self.rc(x0, y + 48, x1, y + 84);
            self.fill(rc, th.well, th.border, radius::SM);
            let rc = self.rc(x0 + 10, y + 48, x0 + 26, y + 84);
            self.icon(rc, 18, transport_icon(kind), th.accent);
            let rc = self.rc(x0 + 32, y + 48, x1 - 6, y + 84);
            self.text(rc, &ip.to_string(), FS_SUB, true, th.text_primary, Align::Left);
        }
        y + 100
    }

    fn pc_row(&mut self, y: i32, pc: &PcEntry) {
        let th = self.th;
        let selected = self.ui.is_pc_active(pc.ip);
        let act = TouchAction::TogglePcTarget(pc.ip, pc.port);
        let p = self.ui.press_for(act);
        let (icon_color, sub_color, border) = match (selected, pc.online) {
            (true, _) => (th.live, th.live_text, th.live_border),
            (_, true) => (th.accent, th.text_secondary, th.border),
            _ => (th.text_tertiary, th.text_secondary, th.border),
        };
        let rc = self.rc(COL_L, y, COL_R, y + 52);
        self.fill(rc, th.well.lerp(th.subtle_hover, p * 0.5), border, radius::SM);
        self.zone(rc, act);
        let rc = self.rc(COL_L + 10, y, COL_L + 32, y + 52);
        self.icon(rc, 22, Icon::Monitor, icon_color);
        let ip = pc.ip.to_string();
        let (title, sub) = match (pc.name.is_empty(), pc.online) {
            (false, _) => (pc.name.as_str(), ip.as_str()),
            (true, true) => (ip.as_str(), self.tr.pc_badge_ready),
            (true, false) => (ip.as_str(), self.tr.pc_badge_saved),
        };
        let rc = self.rc(COL_L + 42, y + 6, COL_R - 48, y + 28);
        self.text(rc, title, FS_BODY, true, th.text_primary, Align::Left);
        let rc = self.rc(COL_L + 42, y + 28, COL_L + 56, y + 46);
        self.icon(rc, 14, transport_icon(transport_kind(pc.ip).unwrap_or("Wi-Fi")), sub_color);
        let rc = self.rc(COL_L + 61, y + 28, COL_R - 48, y + 46);
        self.text(rc, sub, FS_SUB, false, sub_color, Align::Left);
        let rc = self.rc(COL_R - 40, y + 10, COL_R - 8, y + 42);
        let (bg, bd, icon, fg) = if selected {
            (th.live, th.live, Icon::Check, th.live_on)
        } else {
            (th.subtle, th.border, Icon::Plus, th.text_secondary)
        };
        self.fill(rc, bg, bd, radius::SM);
        self.icon(rc, 20, icon, fg);
    }

    fn level_meter(&mut self, y0: i32, y1: i32) {
        let th = self.th;
        let rc = self.rc(COL_L, y0, COL_R, y1);
        self.fill(rc, th.well, th.border, radius::XS);
        const SEGS: i32 = 30;
        let gap = self.dp(2).max(2);
        let seg_w = ((rc.w() - self.dp(10) - (SEGS - 1) * gap) / SEGS).max(3);
        let start = (rc.x0 + rc.x1 - SEGS * seg_w - (SEGS - 1) * gap) / 2;
        let lit = (self.ui.anim.vu_level * SEGS as f32).round() as i32;
        let peak = if self.ui.anim.vu_peak > 0.03 {
            ((self.ui.anim.vu_peak * SEGS as f32).round() as i32 - 1).clamp(0, SEGS - 1)
        } else {
            -1
        };
        let inset = self.dp(4);
        for i in 0..SEGS {
            let x = start + i * (seg_w + gap);
            let color = match i {
                _ if i >= lit && i != peak => th.subtle,
                26.. => th.danger,
                21.. => th.warn,
                _ => th.live,
            };
            self.cv.fill_round_card_alpha(UiRect::new(x, rc.y0 + inset, x + seg_w, rc.y1 - inset), color, color, 2.5, self.alpha);
        }
    }

    fn audio_tab(&mut self) -> i32 {
        let tr = self.tr;
        let cfg = self.ui.stream_cfg;

        self.card(0, 196, 0, tr.mob_sound_quality);
        self.row(44, true, Icon::Pulse, true, tr.mob_quality_rate, SEG_W);
        let pill = self.ui.anim.sr_pill.value;
        self.segmented(44, pill, [
            (tr.mob_q_voice, cfg.sample_rate == 16_000, TouchAction::SetSampleRate(16_000)),
            (tr.mob_q_compact, cfg.sample_rate == 24_000, TouchAction::SetSampleRate(24_000)),
            (tr.mob_q_studio, cfg.sample_rate == 48_000, TouchAction::SetSampleRate(48_000)),
        ]);
        let pos = self.ui.anim.sw_uncomp.value;
        self.toggle_row(92, false, Icon::Lossless, tr.mob_uncompressed, cfg.uncompressed, pos, TouchAction::ToggleUncompressed);
        self.row(140, false, Icon::Timer, true, tr.mob_latency_buf, SEG_W);
        let pill = self.ui.anim.buf_pill.value;
        self.segmented(140, pill, [
            (tr.mob_buf_low, cfg.frame_ms == 5, TouchAction::SetFrameMs(5)),
            (tr.mob_buf_bal, cfg.frame_ms == 10, TouchAction::SetFrameMs(10)),
            (tr.mob_buf_safe, cfg.frame_ms == 20, TouchAction::SetFrameMs(20)),
        ]);

        let y = 196 + CARD_GAP;
        self.card(y, y + 244, 0, tr.pc_audio_proc);
        let level = self.ui.denoise_level;
        self.row(y + 44, true, Icon::WaveFilter, level > 0, tr.mob_env_denoise, SEG_W);
        let pill = self.ui.anim.denoise_pill.value;
        self.segmented(y + 44, pill, [
            (tr.label_off, level == 0, TouchAction::SetDenoiseLevel(0)),
            (tr.pc_denoise_bal, level == 1, TouchAction::SetDenoiseLevel(1)),
            (tr.pc_denoise_strong, level == 2, TouchAction::SetDenoiseLevel(2)),
        ]);
        let a = &self.ui.anim;
        let toggles = [
            (Icon::Keyboard, tr.mob_kb_suppress, self.ui.keyboard_suppress, a.sw_kb.value, TouchAction::ToggleKeyboardSuppress),
            (Icon::VoiceDsp, tr.mob_voice_ns, cfg.voice_dsp, a.sw_dsp.value, TouchAction::ToggleVoiceDsp),
            (Icon::Moon, tr.mob_pause_silence, self.ui.dtx_enabled, a.sw_dtx.value, TouchAction::ToggleDtxSleep),
        ];
        for (i, (icon, label, on, pos, act)) in toggles.into_iter().enumerate() {
            self.toggle_row(y + 92 + i as i32 * ROW_H, false, icon, label, on, pos, act);
        }

        let y = y + 244 + CARD_GAP;
        self.card(y, y + 208, 0, tr.mob_input_level);
        let gain = self.ui.gain_pct;
        self.ui.vol_rect = self.slider_row(
            y + 44, true, Icon::Mic, tr.mob_mic_gain, &format!("{gain}%"), true, (gain - 25) as f32 / 275.0, DragSlider::Volume,
        );
        let gate = self.ui.gate_peak;
        let value = if gate == 0 { tr.label_off.to_string() } else { format!("{}%", (gate * 100 + 750) / 1500) };
        self.ui.gate_rect = self.slider_row(
            y + 124, false, Icon::Gate, tr.mob_noise_gate, &value, gate > 0, gate as f32 / 1500.0, DragSlider::Gate,
        );
        y + 208
    }

    fn settings_tab(&mut self) -> i32 {
        let (tr, th) = (self.tr, self.th);

        self.card(0, 340, 0, tr.mob_preferences);
        self.row(44, true, Icon::Phone, true, tr.mob_device_name, SEG_W);
        let rc = self.rc(COL_R - SEG_W, 51, COL_R, 85);
        let editing = self.ui.name_edit.is_some();
        let name = self.ui.name_edit.as_ref().map_or_else(|| self.ui.device_name.clone(), |e| e.text.clone());
        let placeholder = if editing { String::new() } else { self.ui.default_name.clone() };
        self.field(rc, &name, &placeholder, editing, FS_SUB, TouchAction::EditName);
        if let Some(edit) = self.ui.name_edit.as_ref().filter(|e| e.caret_visible()) {
            let before = edit.text_before_caret();
            let x = rc.x0 + self.dp(12) + self.text_width(&before, FS_SUB, false);
            let (mid, half) = ((rc.y0 + rc.y1) / 2, self.dp(8));
            let caret = UiRect::new(x, mid - half, x + self.dp(1).max(2), mid + half);
            if x < rc.x1 - self.dp(6) {
                self.cv.fill_rect(caret, th.accent);
            }
        }

        let a = &self.ui.anim;
        let toggles = [
            (Icon::AutoStart, tr.mob_auto_start, self.ui.auto_start_on_launch, a.sw_autostart.value, TouchAction::ToggleAutoStart),
            (Icon::Monitor, tr.mob_allow_pc, self.ui.auto_accept_pc, a.sw_autoaccept.value, TouchAction::ToggleAutoAccept),
            (Icon::ScreenOff, tr.mob_screen_off, self.ui.use_wakelock, a.sw_wakelock.value, TouchAction::ToggleWakeLock),
        ];
        for (i, (icon, label, on, pos, act)) in toggles.into_iter().enumerate() {
            self.toggle_row(92 + i as i32 * ROW_H, false, icon, label, on, pos, act);
        }
        self.row(236, false, Icon::Theme, true, tr.theme_section, SEG_W);
        let (mode, pill) = (self.ui.theme, self.ui.anim.mode_pill.value);
        self.segmented(236, pill, [
            (tr.lang_auto, mode == ThemeMode::Auto, TouchAction::SetTheme(ThemeMode::Auto)),
            (tr.theme_light, mode == ThemeMode::Light, TouchAction::SetTheme(ThemeMode::Light)),
            (tr.theme_dark, mode == ThemeMode::Dark, TouchAction::SetTheme(ThemeMode::Dark)),
        ]);
        self.row(284, false, Icon::Globe, true, tr.lang_section, SEG_W);
        let (lang, pill) = (self.ui.lang_pref, self.ui.anim.lang_pill.value);
        self.segmented(284, pill, [
            (tr.lang_auto, lang == LangPref::Auto, TouchAction::SetLangPref(LangPref::Auto)),
            (tr.lang_ko, lang == LangPref::Ko, TouchAction::SetLangPref(LangPref::Ko)),
            (tr.lang_en, lang == LangPref::En, TouchAction::SetLangPref(LangPref::En)),
        ]);

        let y = 340 + CARD_GAP;
        let extra = self.keypad_extra(KeypadTarget::Pin);
        self.card(y, y + 148, extra, tr.mob_sec_bg);
        let open = self.ui.keypad == KeypadTarget::Pin;
        let act = if open { TouchAction::CloseKeypad } else { TouchAction::OpenKeypad(KeypadTarget::Pin) };
        self.row(y + 44, true, Icon::PinLock, self.ui.pin_u32() > 0, tr.pc_pin_opt, SEG_W);
        let pin = self.ui.pin_input.clone();
        let rc = self.rc(COL_R - SEG_W, y + 51, COL_R, y + 85);
        self.field(rc, &pin, tr.label_off, open, FS_SUB, act);
        self.keypad(y + 84, extra);
        self.oy += extra;
        let (on, pos) = (self.ui.battery_ok, self.ui.anim.sw_battery.value);
        self.toggle_row(y + 92, false, Icon::Battery, tr.mob_battery, on, pos, TouchAction::RequestBatteryUnrestricted);

        let y = y + 148;
        let rc = self.rc(COL_L, y + 10, COL_R, y + 32);
        self.text(rc, concat!("Soundlink v", env!("CARGO_PKG_VERSION")), FS_SUB, false, th.text_tertiary, Align::Center);
        y + 32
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

unsafe fn start_stream_with_ui(ui: &mut AppUiModel) {
    if ui.active_pcs.is_empty() {
        if let Some((ip, port)) = parse_ip_port(&ui.addr_input) {
            ui.upsert_saved_pc(ip, port, "");
            ui.activate_pc(ip, port);
        } else if let Some(d) = ui.discovered_pcs.first().cloned() {
            ui.activate_pc(d.ip, d.port);
        }
    }
    if ui.active_pcs.is_empty() {
        return;
    }
    if !os_ensure_mic_permission() {
        return;
    }
    if ui.use_wakelock {
        os_set_wakelock(true);
    }
    set_dtx_enabled_internal(ui.dtx_enabled);
    set_uncompressed_internal(ui.stream_cfg.uncompressed);
    set_denoise_internal(ui.denoise_level, ui.keyboard_suppress);
    if start_engine_multi(&ui.active_pcs, ui.pin_u32(), ui.stream_cfg).is_err() {
        os_set_wakelock(false);
    }
}

unsafe fn restart_if_streaming(ui: &mut AppUiModel) {
    if SHARED.running.load(Ordering::Relaxed) && !ui.active_pcs.is_empty() {
        start_stream_with_ui(ui);
    }
}

unsafe fn execute_touch_action(act: TouchAction, ui: &mut AppUiModel) {
    let tr = ui.tr();
    match act {
        TouchAction::Tab(t) => {
            if ui.tab != t {
                ui.anim.tab_dir = if t.index() > ui.tab.index() { 1.0 } else { -1.0 };
                ui.tab = t;
                ui.anim.tab_pill.set_target(t.index());
                ui.anim.tab_enter = 0.0;
                ui.scroll_y = 0.0;
                ui.scroll_vel = 0.0;
                ui.keypad = KeypadTarget::None;
                ui.anim.keypad_anim.set_target(0.0);
                if t == MobileTab::Settings {
                    ui.battery_ok = os_is_battery_unrestricted();
                }
            }
        }
        TouchAction::ToggleStream => {
            if SHARED.running.load(Ordering::Relaxed) {
                stop_engine();
                os_set_wakelock(false);
            } else {
                start_stream_with_ui(ui);
                if !SHARED.running.load(Ordering::Relaxed) && ui.active_pcs.is_empty() {
                    ui.keypad = KeypadTarget::PcAddr;
                    ui.last_keypad = KeypadTarget::PcAddr;
                    ui.anim.keypad_anim.set_target(1.0);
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
                    send_bye_to_pc_internal(ip, port, ui.pin_u32());
                    set_active_targets_internal(&ui.active_pcs);
                    if ui.active_pcs.is_empty() {
                        stop_engine();
                        os_set_wakelock(false);
                    }
                }
            } else {
                ui.activate_pc(ip, port);
                if SHARED.running.load(Ordering::Relaxed) {
                    set_active_targets_internal(&ui.active_pcs);
                }
            }
            ui.save();
        }
        TouchAction::OpenKeypad(target) => {
            ui.keypad = target;
            ui.last_keypad = target;
            ui.anim.keypad_anim.set_target(1.0);
        }
        TouchAction::CloseKeypad => {
            let prev = ui.keypad;
            ui.keypad = KeypadTarget::None;
            ui.anim.keypad_anim.set_target(0.0);
            if prev == KeypadTarget::PcAddr {
                if let Some((ip, port)) = parse_ip_port(&ui.addr_input) {
                    ui.upsert_saved_pc(ip, port, "");
                    ui.activate_pc(ip, port);
                    if SHARED.running.load(Ordering::Relaxed) {
                        set_active_targets_internal(&ui.active_pcs);
                    }
                    ui.show_toast(tr.mob_toast_addr_saved);
                }
            } else if prev == KeypadTarget::Pin {
                start_discovery_internal(ui.pin_u32());
                ui.show_toast(if ui.pin_u32() > 0 { tr.mob_toast_pin_saved } else { tr.mob_toast_pin_off });
            }
            ui.save();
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
        TouchAction::SetSampleRate(sr) => {
            if ui.stream_cfg.sample_rate != sr {
                ui.stream_cfg.sample_rate = sr;
                ui.anim.sr_pill.set_target(sr_index(sr));
                ui.save();
                restart_if_streaming(ui);
            }
        }
        TouchAction::ToggleUncompressed => {
            ui.stream_cfg.uncompressed = !ui.stream_cfg.uncompressed;
            ui.anim.sw_uncomp.set_target(if ui.stream_cfg.uncompressed { 1.0 } else { 0.0 });
            set_uncompressed_internal(ui.stream_cfg.uncompressed);
            ui.save();
        }
        TouchAction::SetFrameMs(fms) => {
            if ui.stream_cfg.frame_ms != fms {
                ui.stream_cfg.frame_ms = fms;
                ui.anim.buf_pill.set_target(fms_index(fms));
                ui.save();
                restart_if_streaming(ui);
            }
        }
        TouchAction::SetDenoiseLevel(lvl) => {
            let v = lvl.min(2);
            ui.denoise_level = v;
            ui.anim.denoise_pill.set_target(v as f32);
            set_denoise_internal(v, ui.keyboard_suppress);
            ui.save();
        }
        TouchAction::ToggleKeyboardSuppress => {
            ui.keyboard_suppress = !ui.keyboard_suppress;
            ui.anim.sw_kb.set_target(if ui.keyboard_suppress { 1.0 } else { 0.0 });
            set_denoise_internal(ui.denoise_level, ui.keyboard_suppress);
            ui.save();
        }
        TouchAction::ToggleVoiceDsp => {
            ui.stream_cfg.voice_dsp = !ui.stream_cfg.voice_dsp;
            ui.anim.sw_dsp.set_target(if ui.stream_cfg.voice_dsp { 1.0 } else { 0.0 });
            ui.save();
            restart_if_streaming(ui);
        }
        TouchAction::ToggleDtxSleep => {
            ui.dtx_enabled = !ui.dtx_enabled;
            ui.anim.sw_dtx.set_target(if ui.dtx_enabled { 1.0 } else { 0.0 });
            set_dtx_enabled_internal(ui.dtx_enabled);
            ui.save();
        }
        TouchAction::ToggleAutoStart => {
            ui.auto_start_on_launch = !ui.auto_start_on_launch;
            ui.anim.sw_autostart.set_target(if ui.auto_start_on_launch { 1.0 } else { 0.0 });
            ui.save();
        }
        TouchAction::ToggleAutoAccept => {
            ui.auto_accept_pc = !ui.auto_accept_pc;
            ui.anim.sw_autoaccept.set_target(if ui.auto_accept_pc { 1.0 } else { 0.0 });
            ui.save();
        }
        TouchAction::ToggleWakeLock => {
            ui.use_wakelock = !ui.use_wakelock;
            ui.anim.sw_wakelock.set_target(if ui.use_wakelock { 1.0 } else { 0.0 });
            if SHARED.running.load(Ordering::Relaxed) {
                os_set_wakelock(ui.use_wakelock);
            }
            ui.save();
        }
        TouchAction::EditName => ui.begin_name_edit(),
        TouchAction::SetTheme(mode) => {
            if ui.theme != mode {
                ui.theme = mode;
                ui.anim.mode_pill.set_target(mode as u8 as f32);
                ui.refresh_palette();
                ui.save();
            }
        }
        TouchAction::SetLangPref(pref) => {
            if ui.lang_pref != pref {
                ui.lang_pref = pref;
                ui.anim.lang_pill.set_target(match pref {
                    LangPref::Auto => 0.0,
                    LangPref::Ko => 1.0,
                    LangPref::En => 2.0,
                });
                // Fade the new text in without sliding the page.
                (ui.anim.tab_enter, ui.anim.tab_dir) = (0.25, 0.0);
                ui.save();
            }
        }
        TouchAction::RequestBatteryUnrestricted => {
            os_request_unrestricted_battery();
        }
        TouchAction::Drag(_) => {}
    }
}

unsafe fn native_event_loop(cmd_read_fd: i32) {
    let looper = ALooper_prepare(ALOOPER_PREPARE_ALLOW_NON_CALLBACKS);
    ALooper_addFd(looper, cmd_read_fd, IDENT_PIPE, 1, null(), null_mut());
    let choreo = AChoreographer_getInstance();

    let handles = HANDLES.get().unwrap();
    let mut ui = AppUiModel::load(handles.data_dir.clone());
    ui.announce_name();
    ui.refresh_palette();
    ui.phone_ips = detect_phone_ips();
    ui.battery_ok = os_is_battery_unrestricted();
    let _ = os_ensure_mic_permission();

    start_discovery_internal(ui.pin_u32());

    let mut cur_win: *mut ANativeWindow = null_mut();
    let mut cur_input: *mut AInputQueue = null_mut();
    let mut visible = false;
    let mut dirty = true;
    let mut animating = false;

    loop {
        if ui.auto_start_on_launch && !ui.did_auto_start {
            ui.did_auto_start = true;
            if !ui.active_pcs.is_empty() {
                start_stream_with_ui(&mut ui);
                dirty = true;
            }
        }

        let streaming = SHARED.running.load(Ordering::Relaxed);
        let want_frame = visible && !cur_win.is_null() && (dirty || animating || streaming);

        if want_frame && !choreo.is_null() && !VSYNC_ARMED.load(Ordering::Acquire) && !VSYNC_FIRED.load(Ordering::Acquire) {
            VSYNC_ARMED.store(true, Ordering::Release);
            AChoreographer_postFrameCallback64(choreo, choreographer_vsync_cb, null_mut());
        }

        if ui.sync_name_edit() {
            dirty = true;
        }

        // Hardware Vsync paced wait: wakes cleanly on Choreographer Vsync edge (8.33 ms @ 120 Hz),
        // input events, or lifecycle pipe; drops to 500 ms / -1 (0.00% CPU) when settled!
        let timeout_ms = if !visible || cur_win.is_null() {
            -1
        } else if VSYNC_FIRED.load(Ordering::Acquire) {
            0
        } else if want_frame {
            if choreo.is_null() { 12 } else { 20 }
        } else if ui.name_edit.is_some() {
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
                        ui.phone_ips = detect_phone_ips();
                        ui.battery_ok = os_is_battery_unrestricted();
                        ui.anim.last_tick = Instant::now();
                        ui.anim.tab_enter = 0.0;
                        start_discovery_internal(ui.pin_u32());
                        ui.refresh_palette();
                        dirty = true;
                    }
                    x if x == AppCmd::Stop as u8 => {
                        visible = false;
                        ui.finish_name_edit();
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
                        cur_win = *handles.pending_window.lock().unwrap_or_else(|e| e.into_inner()) as *mut ANativeWindow;
                        if !cur_win.is_null() {
                            ANativeWindow_setBuffersGeometry(cur_win, 0, 0, WINDOW_FORMAT_RGBA_8888);
                            visible = true;
                            ui.anim.last_tick = Instant::now();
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
                    x if x == AppCmd::Redraw as u8 => dirty = true,
                    x if x == AppCmd::ConfigChanged as u8 => {
                        ui.os_dark = OS_DARK.load(Ordering::Relaxed);
                        ui.refresh_palette();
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
                    let tx = AMotionEvent_getX(ev, 0) as i32;
                    let ty = AMotionEvent_getY(ev, 0) as i32;
                    let slop = ((12 * ui.last_win_w + 180) / 360).max(16);

                    match action {
                        AMOTION_EVENT_ACTION_DOWN => {
                            let hit = ui.zones.iter().rev().find(|(rc, _)| rc.contains(tx, ty)).map(|(_, a)| *a);
                            ui.scroll_vel = 0.0;
                            ui.touch_down_pos = Some((tx, ty));
                            ui.touch_last_y = ty;
                            ui.touch_last_time = Instant::now();
                            ui.touch_scrolling = false;

                            match hit {
                                Some(TouchAction::Drag(which)) => {
                                    ui.dragging = which;
                                    ui.pressed = None;
                                    ui.anim.drag_halo.set_target(1.0);
                                    apply_mobile_slider(&mut ui, which, tx);
                                }
                                Some(act) => {
                                    ui.pressed = Some(act);
                                    ui.anim.press_anim.set_target(1.0);
                                    if act == TouchAction::ToggleStream {
                                        ui.anim.orb_scale.set_target(0.92);
                                    }
                                }
                                None => {
                                    ui.pressed = None;
                                }
                            }
                            dirty = true;
                        }
                        AMOTION_EVENT_ACTION_MOVE => {
                            if ui.dragging != DragSlider::None {
                                let which = ui.dragging;
                                apply_mobile_slider(&mut ui, which, tx);
                                dirty = true;
                            } else if let Some((dx0, dy0)) = ui.touch_down_pos {
                                let dist_y = (ty - dy0).abs();
                                let dist_x = (tx - dx0).abs();
                                let in_viewport = dy0 >= ui.last_content_y0 && dy0 < ui.last_bbar_y0;
                                if !ui.touch_scrolling && in_viewport && ui.max_scroll > 0.0 && dist_y > slop && dist_y > dist_x {
                                    ui.touch_scrolling = true;
                                    ui.pressed = None;
                                    ui.anim.press_anim.set_target(0.0);
                                    ui.anim.orb_scale.set_target(1.0);
                                } else if !ui.touch_scrolling && (dist_x > slop * 2 || dist_y > slop * 2) {
                                    if let Some(p) = ui.pressed {
                                        let still_in = ui.zones.iter().any(|(rc, a)| *a == p && rc.contains(tx, ty));
                                        if !still_in {
                                            ui.pressed = None;
                                            ui.anim.press_anim.set_target(0.0);
                                            ui.anim.orb_scale.set_target(1.0);
                                        }
                                    }
                                }

                                if ui.touch_scrolling {
                                    let dy = ty - ui.touch_last_y;
                                    let now = Instant::now();
                                    let dt = now.duration_since(ui.touch_last_time).as_secs_f32().clamp(0.004, 0.05);
                                    ui.scroll_y = (ui.scroll_y - (dy as f32)).clamp(0.0, ui.max_scroll);
                                    ui.scroll_vel = (-dy as f32) / dt;
                                    ui.touch_last_y = ty;
                                    ui.touch_last_time = now;
                                    dirty = true;
                                }
                            }
                        }
                        AMOTION_EVENT_ACTION_UP => {
                            ui.anim.press_anim.set_target(0.0);
                            ui.anim.orb_scale.set_target(1.0);
                            if ui.dragging != DragSlider::None {
                                ui.dragging = DragSlider::None;
                                ui.anim.drag_halo.set_target(0.0);
                                ui.save();
                            } else if !ui.touch_scrolling {
                                if ui.pressed != Some(TouchAction::EditName) {
                                    ui.finish_name_edit();
                                }
                                if let Some(act) = ui.pressed.take() {
                                    let still_in = ui.zones.iter().any(|(rc, a)| *a == act && rc.contains(tx, ty));
                                    if still_in {
                                        execute_touch_action(act, &mut ui);
                                    }
                                }
                            }
                            ui.touch_down_pos = None;
                            ui.touch_scrolling = false;
                            dirty = true;
                        }
                        AMOTION_EVENT_ACTION_CANCEL => {
                            ui.pressed = None;
                            ui.touch_down_pos = None;
                            ui.touch_scrolling = false;
                            ui.anim.press_anim.set_target(0.0);
                            ui.anim.orb_scale.set_target(1.0);
                            if ui.dragging != DragSlider::None {
                                ui.dragging = DragSlider::None;
                                ui.anim.drag_halo.set_target(0.0);
                                ui.save();
                            }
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
            || fresh_pcs.iter().zip(ui.discovered_pcs.iter()).any(|(a, b)| a.ip != b.ip || a.port != b.port || a.name != b.name)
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
                if let Some(first) = ui.discovered_pcs.first().cloned() {
                    ui.activate_pc(first.ip, first.port);
                    if ui.addr_input.is_empty() {
                        ui.addr_input = format!("{}:{}", first.ip, first.port);
                    }
                }
            }
            dirty = true;
        }

        if let Some((ip, port, pc_name)) = take_pending_invite_internal() {
            ui.upsert_saved_pc(ip, port, &pc_name);
            ui.activate_pc(ip, port);
            ui.save();
            if ui.auto_accept_pc {
                if SHARED.running.load(Ordering::Relaxed) {
                    set_active_targets_internal(&ui.active_pcs);
                } else {
                    start_stream_with_ui(&mut ui);
                }
            }
            dirty = true;
        }

        // Keep active_pcs synced if a specific PC sent Bye while streaming
        if SHARED.running.load(Ordering::Relaxed) {
            let live_t = active_targets_internal();
            if live_t != ui.active_pcs {
                ui.active_pcs = live_t;
                dirty = true;
            }
        }

        let (_, _, remote_stop, restart_req, _, _, _) = read_telemetry_internal();
        if remote_stop && SHARED.running.load(Ordering::Relaxed) {
            stop_engine();
            os_set_wakelock(false);
            dirty = true;
        } else if restart_req && SHARED.running.load(Ordering::Relaxed) {
            // Auto-recover from Bluetooth/headphone audio route disconnect!
            SHARED.stream_restart_req.store(false, Ordering::Relaxed);
            thread::sleep(Duration::from_millis(120));
            start_stream_with_ui(&mut ui);
            dirty = true;
        }

        if visible && !cur_win.is_null() {
            let vsync_ready = VSYNC_FIRED.swap(false, Ordering::AcqRel);
            let timed_out_waiting = ident == -4 && (dirty || animating || SHARED.running.load(Ordering::Relaxed));
            if timed_out_waiting {
                VSYNC_ARMED.store(false, Ordering::Release);
            }
            if vsync_ready || timed_out_waiting || (choreo.is_null() && (dirty || animating || SHARED.running.load(Ordering::Relaxed))) {
                animating = ui.step_animations();
                draw_frame(cur_win, &mut ui);
                dirty = false;
            }
        }
    }
}

// ============================================================================
// `ANativeActivity` Callbacks & Entrypoint
// ============================================================================

unsafe extern "C" fn cb_on_start(_act: *mut ANativeActivity) { post_cmd(AppCmd::Start); }
unsafe extern "C" fn cb_on_stop(_act: *mut ANativeActivity) { post_cmd(AppCmd::Stop); }
unsafe extern "C" fn cb_on_destroy(_act: *mut ANativeActivity) { post_cmd_and_wait(AppCmd::Destroy); }
unsafe extern "C" fn cb_on_config_changed(act: *mut ANativeActivity) {
    OS_DARK.store(read_os_dark((*act).asset_manager), Ordering::Relaxed);
    post_cmd(AppCmd::ConfigChanged);
}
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

    install_main_task_queue();
    OS_DARK.store(read_os_dark((*activity).asset_manager), Ordering::Relaxed);

    let cb = &mut *(*activity).callbacks;
    cb.onStart = Some(cb_on_start);
    cb.onStop = Some(cb_on_stop);
    cb.onConfigurationChanged = Some(cb_on_config_changed);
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
                .name("soundlink-ui".into())
                .spawn(move || native_event_loop(read_fd))
                .ok();
        }
    } else {
        post_cmd(AppCmd::Start);
    }
}
