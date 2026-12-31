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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use soundlink_core::design::{approach, ease_out_cubic, radius, Spring, ThemeColors, ThemeId};
use soundlink_core::i18n::{strings, Lang, LangPref, Strings};
use soundlink_core::protocol::DEFAULT_UDP_PORT;

use crate::font_renderer::{FrameCanvas, MobIcon, UiRect};
use crate::ttf::{CachedGlyph, TtfFont};
use crate::{
    active_targets_internal, list_discovered_pcs_internal, read_telemetry_internal,
    send_bye_to_pc_internal, set_active_targets_internal, set_denoise_internal,
    set_dtx_enabled_internal, set_gain_and_gate_internal, set_muted_internal,
    set_uncompressed_internal, start_discovery_internal, start_engine_multi,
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
    fn ALooper_addFd(looper: *mut ALooper, fd: i32, ident: i32, events: i32, callback: *const c_void, data: *mut c_void) -> i32;
    fn ALooper_pollOnce(timeout_millis: i32, out_fd: *mut i32, out_events: *mut i32, out_data: *mut *mut c_void) -> i32;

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
    SetTheme(ThemeId),
    SetLangPref(LangPref),
    RequestBatteryUnrestricted,
}

struct MobileMotion {
    last_tick: Instant,
    theme_from: ThemeColors,
    theme_to: ThemeColors,
    theme_t: f32,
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
    name: String,
}

struct AppUiModel {
    os_lang: Lang,
    lang_pref: LangPref,
    theme: ThemeId,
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

    fn upsert_saved_pc(&mut self, ip: Ipv4Addr, port: u16, name: Option<String>) {
        if let Some(p) = self.saved_pcs.iter_mut().find(|x| x.ip == ip) {
            p.port = port;
            if let Some(n) = name {
                if !n.is_empty() {
                    p.name = n;
                }
            }
        } else {
            let n = name.filter(|s| !s.is_empty()).unwrap_or_else(|| format!("PC ({ip})"));
            if self.saved_pcs.len() >= 6 {
                self.saved_pcs.remove(0);
            }
            self.saved_pcs.push(SavedPc { ip, port, name: n });
        }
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
    fn unified_pcs(&self) -> Vec<(Ipv4Addr, u16, String, bool)> {
        let mut out: Vec<(Ipv4Addr, u16, String, bool)> = Vec::new();
        for d in &self.discovered_pcs {
            out.push((d.ip, d.port, d.name.clone(), true));
        }
        for s in &self.saved_pcs {
            if !out.iter().any(|(ip, _, _, _)| *ip == s.ip) {
                out.push((s.ip, s.port, s.name.clone(), false));
            }
        }
        for &(ip, port) in &self.active_pcs {
            if !out.iter().any(|(eip, _, _, _)| *eip == ip) {
                out.push((ip, port, format!("PC ({ip})"), false));
            }
        }
        out
    }

    fn load(data_dir: PathBuf) -> Self {
        let config_file = data_dir.join("soundlink_cfg.txt");
        let os_lang = detect_android_locale();
        let mut lang_pref = LangPref::Auto;
        let mut theme = ThemeId::CarbonAmber;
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
                        "theme" => theme = ThemeId::from_str(v),
                        "addr" => {
                            for part in v.split(',') {
                                if let Some((ip, port)) = parse_ip_port(part) {
                                    if active_pcs.len() < MAX_PC_TARGETS && !active_pcs.iter().any(|(x, _)| *x == ip) {
                                        active_pcs.push((ip, port));
                                    }
                                    if !saved_pcs.iter().any(|x| x.ip == ip) {
                                        saved_pcs.push(SavedPc { ip, port, name: format!("PC ({ip})") });
                                    }
                                }
                            }
                            if let Some((ip, port)) = active_pcs.first() {
                                addr_input = format!("{ip}:{port}");
                            }
                        }
                        "saved_pcs" => {
                            for part in v.split(',') {
                                if let Some((ip, port)) = parse_ip_port(part) {
                                    if !saved_pcs.iter().any(|x| x.ip == ip) && saved_pcs.len() < 6 {
                                        saved_pcs.push(SavedPc { ip, port, name: format!("PC ({ip})") });
                                    }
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
        let init_th = theme.colors();
        let anim = MobileMotion {
            last_tick: Instant::now(),
            theme_from: init_th,
            theme_to: init_th,
            theme_t: 1.0,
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
        let saved_str: Vec<String> = self.saved_pcs.iter().map(|s| format!("{}:{}", s.ip, s.port)).collect();
        let data = format!(
            "lang={}\ntheme={}\naddr={}\nsaved_pcs={}\npin={}\nsr={}\nuncomp={}\nfms={}\ndenoise={}\nkb={}\ngain={}\ngate={}\ndsp={}\ndtx={}\nautostart={}\nauto={}\nwakelock={}\n",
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

        let mut moving = false;
        if self.anim.theme_t < 1.0 {
            self.anim.theme_t = (self.anim.theme_t + dt * 4.2).min(1.0);
            moving = true;
        }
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

fn push_clipped_zone(zones: &mut Vec<(UiRect, TouchAction)>, rc: UiRect, clip_y0: i32, clip_y1: i32, act: TouchAction) {
    let y0 = rc.y0.max(clip_y0);
    let y1 = rc.y1.min(clip_y1);
    if y1 > y0 && rc.x1 > rc.x0 {
        zones.push((UiRect::new(rc.x0, y0, rc.x1, y1), act));
    }
}

// ============================================================================
// Animated, Tokenized Mobile Frame Renderer (Locked 120 Hz Hardware Vsync)
// ============================================================================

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
        clip_y0: 0,
        clip_y1: buf.height,
    };

    let th = ui.active_colors();
    cv.clear(th.canvas);
    ui.zones.clear();

    let tr = ui.tr();
    let w = buf.width;
    let h = buf.height;
    let dp = |v: i32| (v * w + 180) / 360;
    let fs_title = dp(20) as u16;
    let fs_h2 = dp(15) as u16;
    let fs_body = dp(14) as u16;
    let fs_sub = dp(12) as u16;

    let pad = dp(16);
    let top_inset = dp(44);
    let nav_h = dp(56);
    let content_y0 = top_inset + nav_h;
    let bottom_inset = dp(20);
    let bbar_h = dp(66);
    let bbar_y0 = h - bottom_inset - bbar_h;

    ui.last_win_w = w;
    ui.last_content_y0 = content_y0;
    ui.last_bbar_y0 = bbar_y0;

    // Top Chrome Bar (clean brand mark + Soundlink + concise live status pill)
    cv.fill_rect(UiRect::new(0, 0, w, content_y0), th.chrome);
    cv.fill_rect(UiRect::new(0, content_y0 - 2, w, content_y0), th.border);

    let logo = UiRect::new(pad, top_inset + dp(10), pad + dp(36), top_inset + dp(46));
    cv.fill_round_card(logo, th.canvas, th.border_hover, dp(radius::MD) as f32);
    cv.draw_brand_logo(logo.inset(dp(1)), th.accent, 1.0);
    let title_rc = UiRect::new(pad + dp(46), top_inset + dp(10), w - pad - dp(104), top_inset + dp(46));
    cv.draw_text_vcenter_left_ttf_alpha(&mut ui.font, title_rc, 0, 0, "Soundlink", fs_title, true, th.text_primary, 1.0);

    // Status Pill
    let streaming = SHARED.running.load(Ordering::Relaxed);
    let muted = SHARED.muted.load(Ordering::Relaxed);
    let (alive, dtx, _, _, rtt_tenths, _, _) = read_telemetry_internal();
    let pill = UiRect::new(w - pad - dp(92), top_inset + dp(14), w - pad, top_inset + dp(42));
    let (p_bg, p_bd, p_dot, p_txt) = if streaming && muted {
        (th.warn_soft, th.warn_border, th.warn, tr.mob_muted)
    } else if streaming && dtx {
        (th.live_soft, th.live_border, th.live, tr.mob_quiet)
    } else if streaming {
        (th.live_soft, th.live_border, th.live, tr.mob_live)
    } else {
        (th.subtle, th.border, th.text_tertiary, tr.mob_standby)
    };
    cv.fill_round_card(pill, p_bg, p_bd, dp(14) as f32);
    cv.fill_circle((pill.x0 + dp(13)) as f32, ((pill.y0 + pill.y1) / 2) as f32, dp(4) as f32, p_dot);
    cv.draw_text_centered_ttf(&mut ui.font, UiRect::new(pill.x0 + dp(16), pill.y0, pill.x1 - dp(4), pill.y1), p_txt, fs_sub, true, th.text_primary);

    // Clipped Scrollable Tab Content Area
    cv.set_clip_y(content_y0, bbar_y0);

    let enter_eased = ease_out_cubic(ui.anim.tab_enter);
    let dx = ((1.0 - enter_eased) * ui.anim.tab_dir * (dp(16) as f32)).round() as i32;
    let alpha = 0.28 + 0.72 * enter_eased;

    let scroll_px = ui.scroll_y.round() as i32;
    let start_y = content_y0 + dp(14) - scroll_px;
    let mut y = start_y;

    match ui.tab {
        MobileTab::Connect => {
            // Card 1: Visual-First Animated Hero Orb + Symmetrical VU + Action Row
            let hero_h = dp(220);
            let hero = UiRect::new(pad, y, w - pad, y + hero_h).offset(dx, 0);
            cv.fill_round_card_alpha(hero, th.surface, th.border, dp(radius::XL) as f32, alpha);

            let live_t = ui.anim.orb_live.value.clamp(0.0, 1.0);
            let mute_t = ui.anim.orb_muted.value.clamp(0.0, 1.0);
            let orb_sc = ui.anim.orb_scale.value.clamp(0.88, 1.04);

            let orb_cx = (w / 2 + dx) as f32;
            let orb_cy = (y + dp(56)) as f32;
            let orb_r = (dp(38) as f32) * orb_sc;

            let breath = if streaming { (0.5 + 0.5 * ui.anim.pulse_phase.sin()) * (dp(5) as f32) } else { 0.0 };
            let peak_boost = ui.anim.vu_level * (dp(8) as f32);

            let orb_col = th.accent.lerp(th.live, live_t).lerp(th.warn, mute_t);
            let inner_halo = th.accent_soft.lerp(th.live_soft, live_t).lerp(th.warn_soft, mute_t);
            let outer_halo = th.accent_glow.lerp(th.live_glow, live_t).lerp(th.warn_soft, mute_t);
            let orb_fg = th.accent_on.lerp(th.live_on, live_t).lerp(th.canvas, mute_t);

            cv.fill_circle_alpha(orb_cx, orb_cy, orb_r + (dp(13) as f32) + breath + peak_boost, outer_halo, alpha);
            cv.fill_circle_alpha(orb_cx, orb_cy, orb_r + (dp(6) as f32) + breath * 0.5 + peak_boost * 0.5, inner_halo, alpha);
            cv.fill_circle_alpha(orb_cx, orb_cy, orb_r, orb_col, alpha);

            let icon_s = (dp(34) as f32 * orb_sc).round() as i32;
            let orb_icon_rc = UiRect::new(
                (orb_cx as i32) - icon_s / 2,
                (orb_cy as i32) - icon_s / 2,
                (orb_cx as i32) + icon_s / 2,
                (orb_cy as i32) + icon_s / 2,
            );
            let orb_icon = if streaming && muted {
                MobIcon::MicMuted
            } else if streaming {
                MobIcon::StopSquare
            } else {
                MobIcon::Mic
            };
            cv.draw_mob_icon(orb_icon_rc, orb_icon, orb_fg, alpha);

            let orb_rc = UiRect::new(
                (orb_cx - orb_r - dp(10) as f32) as i32,
                (orb_cy - orb_r - dp(10) as f32) as i32,
                (orb_cx + orb_r + dp(10) as f32) as i32,
                (orb_cy + orb_r + dp(10) as f32) as i32,
            );
            push_clipped_zone(&mut ui.zones, orb_rc, content_y0, bbar_y0, TouchAction::ToggleStream);

            let active_cnt = ui.active_pcs.len();
            let status_line = if streaming {
                if muted {
                    tr.mob_mic_muted.to_string()
                } else {
                    let rtt_ms = (rtt_tenths as f32) / 10.0;
                    let link = if active_cnt >= 2 {
                        format!("{active_cnt} {}", tr.mob_streaming_to)
                    } else if alive {
                        ui.discovered_pcs
                            .iter()
                            .find(|d| ui.is_pc_active(d.ip))
                            .map(|d| d.name.clone())
                            .unwrap_or_else(|| tr.mob_connected_pc.to_string())
                    } else {
                        tr.mob_sending.to_string()
                    };
                    if rtt_ms > 0.0 {
                        format!("{link} | {rtt_ms:.1} ms")
                    } else {
                        link
                    }
                }
            } else {
                tr.mob_tap_start.to_string()
            };
            cv.draw_text_centered_ttf_alpha(
                &mut ui.font,
                UiRect::new(pad + dp(16) + dx, y + dp(108), w - pad - dp(16) + dx, y + dp(130)),
                &status_line,
                fs_body,
                true,
                if streaming && muted { th.warn } else if streaming { th.live_text } else { th.text_secondary },
                alpha,
            );

            // Symmetrical Animated VU Meter
            let vu_rc = UiRect::new(pad + dp(16), y + dp(138), w - pad - dp(16), y + dp(158)).offset(dx, 0);
            cv.fill_round_card_alpha(vu_rc, th.well, th.border, dp(7) as f32, alpha);
            let segs = 30;
            let gap = dp(2).max(2);
            let inner_vu_w = vu_rc.w() - dp(10);
            let seg_w = ((inner_vu_w - (segs - 1) * gap) / segs).max(3);
            let total_vu_w = segs * seg_w + (segs - 1) * gap;
            let vu_start_x = vu_rc.x0 + (vu_rc.w() - total_vu_w) / 2;
            let lit = (ui.anim.vu_level * (segs as f32)).round() as i32;
            let pk_idx = if ui.anim.vu_peak > 0.03 {
                ((ui.anim.vu_peak * (segs as f32)).round() as i32 - 1).clamp(0, segs - 1)
            } else {
                -1
            };
            for i in 0..segs {
                let sx = vu_start_x + i * (seg_w + gap);
                let sr = UiRect::new(sx, vu_rc.y0 + dp(4), sx + seg_w, vu_rc.y1 - dp(4));
                let col = if i < lit || i == pk_idx {
                    if i > 25 { th.danger } else if i > 20 { th.warn } else { th.live }
                } else {
                    th.subtle
                };
                cv.fill_round_card_alpha(sr, col, col, 2.5, alpha);
            }

            // Smart Action Row (exact 16dp bottom padding inside hero card)
            let by = y + dp(166);
            let bh = dp(38);
            let mid = w / 2;
            let b_left = UiRect::new(pad + dp(16), by, mid - dp(5), by + bh).offset(dx, 0);
            let b_right = UiRect::new(mid + dp(5), by, w - pad - dp(16), by + bh).offset(dx, 0);
            let lp = ui.press_for(TouchAction::ToggleStream);
            let l_bg = if streaming {
                th.danger_soft.lerp(th.danger, lp * 0.25)
            } else {
                th.accent.lerp(th.accent_pressed, lp)
            };
            let l_bd = if streaming { th.danger_border } else { l_bg };
            let l_fg = if streaming { th.danger } else { th.accent_on };
            cv.fill_round_card_alpha(b_left, l_bg, l_bd, dp(radius::MD) as f32, alpha);
            let l_ic = UiRect::new(b_left.x0 + dp(14), b_left.y0 + dp(10), b_left.x0 + dp(32), b_left.y1 - dp(10));
            cv.draw_mob_icon(l_ic, if streaming { MobIcon::StopSquare } else { MobIcon::Mic }, l_fg, alpha);
            cv.draw_text_centered_ttf_alpha(
                &mut ui.font,
                UiRect::new(b_left.x0 + dp(24), b_left.y0, b_left.x1 - dp(6), b_left.y1),
                if streaming { tr.mob_stop_mic } else { tr.mob_start_mic },
                fs_body,
                true,
                l_fg,
                alpha,
            );
            push_clipped_zone(&mut ui.zones, b_left, content_y0, bbar_y0, TouchAction::ToggleStream);

            if streaming {
                let rp = ui.press_for(TouchAction::ToggleMute);
                let r_fg = if muted { th.warn } else { th.text_primary };
                cv.fill_round_card_alpha(
                    b_right,
                    if muted { th.warn_soft } else { th.subtle.lerp(th.subtle_pressed, rp) },
                    if muted { th.warn_border } else { th.border },
                    dp(radius::MD) as f32,
                    alpha,
                );
                let r_ic = UiRect::new(b_right.x0 + dp(14), b_right.y0 + dp(10), b_right.x0 + dp(32), b_right.y1 - dp(10));
                cv.draw_mob_icon(r_ic, if muted { MobIcon::Mic } else { MobIcon::MicMuted }, r_fg, alpha);
                cv.draw_text_centered_ttf_alpha(
                    &mut ui.font,
                    UiRect::new(b_right.x0 + dp(24), b_right.y0, b_right.x1 - dp(6), b_right.y1),
                    if muted { tr.btn_unmute } else { tr.btn_mute },
                    fs_body,
                    true,
                    r_fg,
                    alpha,
                );
                push_clipped_zone(&mut ui.zones, b_right, content_y0, bbar_y0, TouchAction::ToggleMute);
            } else {
                let rp = ui.press_for(TouchAction::Tab(MobileTab::Audio));
                let codec = if ui.stream_cfg.uncompressed { "PCM" } else { "ADPCM" };
                let summary = format!("{}k / {codec} / {}ms", ui.stream_cfg.sample_rate / 1000, ui.stream_cfg.frame_ms);
                cv.fill_round_card_alpha(b_right, th.subtle.lerp(th.subtle_pressed, rp), th.border, dp(radius::MD) as f32, alpha);
                let r_ic = UiRect::new(b_right.x0 + dp(10), b_right.y0 + dp(10), b_right.x0 + dp(28), b_right.y1 - dp(10));
                cv.draw_mob_icon(r_ic, MobIcon::Sliders, th.accent_text, alpha);
                cv.draw_text_centered_ttf_alpha(
                    &mut ui.font,
                    UiRect::new(b_right.x0 + dp(24), b_right.y0, b_right.x1 - dp(6), b_right.y1),
                    &summary,
                    fs_sub,
                    true,
                    th.text_primary,
                    alpha,
                );
                push_clipped_zone(&mut ui.zones, b_right, content_y0, bbar_y0, TouchAction::Tab(MobileTab::Audio));
            }

            y += hero_h + dp(14);

            // Card 2: Multi-PC Target Selector (Monitor Silhouettes + Check/Plus & Keypad Icons)
            let pcs = ui.unified_pcs();
            let shown_pcs = pcs.len().min(4);
            let kp_t = if ui.keypad == KeypadTarget::PcAddr || ui.last_keypad == KeypadTarget::PcAddr {
                ui.anim.keypad_anim.value.clamp(0.0, 1.0)
            } else {
                0.0
            };
            let rows_h = if shown_pcs == 0 { dp(28) } else { (shown_pcs as i32) * dp(52) };
            let pc_card_h = dp(46) + rows_h + dp(60) + ((dp(134) as f32) * kp_t).round() as i32;
            let pcard = UiRect::new(pad, y, w - pad, y + pc_card_h).offset(dx, 0);
            cv.fill_round_card_alpha(pcard, th.surface, th.border, dp(radius::LG) as f32, alpha);

            let hdr_ic = UiRect::new(pad + dp(16) + dx, y + dp(17), pad + dp(34) + dx, y + dp(35));
            cv.draw_mob_icon(hdr_ic, MobIcon::Monitor, th.text_secondary, alpha);
            let hdr_rc = UiRect::new(pad + dp(40) + dx, y + dp(14), w - pad - dp(96) + dx, y + dp(38));
            cv.draw_text_vcenter_left_ttf_alpha(&mut ui.font, hdr_rc, 0, 0, tr.mob_target_pc, fs_h2, true, th.text_primary, alpha);

            if active_cnt > 0 {
                let badge_rc = UiRect::new(w - pad - dp(76), y + dp(15), w - pad - dp(16), y + dp(37)).offset(dx, 0);
                cv.fill_round_card_alpha(badge_rc, th.live_soft, th.live_border, dp(11) as f32, alpha);
                cv.draw_text_centered_ttf_alpha(&mut ui.font, badge_rc, &format!("{active_cnt} {}", tr.mob_targets_active), fs_sub, true, th.live_text, alpha);
            }

            let mut cur_y = y + dp(46);
            if shown_pcs == 0 {
                let empty_rc = UiRect::new(pad + dp(16) + dx, cur_y, w - pad - dp(16) + dx, cur_y + dp(28));
                cv.draw_text_vcenter_left_ttf_alpha(&mut ui.font, empty_rc, 0, 0, tr.mob_listening_pc, fs_sub, false, th.text_secondary, alpha);
                cur_y += dp(28);
            } else {
                for (ip, port, name, online) in pcs.iter().take(4) {
                    let selected = ui.is_pc_active(*ip);
                    let row = UiRect::new(pad + dp(16), cur_y, w - pad - dp(16), cur_y + dp(44)).offset(dx, 0);
                    let act = TouchAction::TogglePcTarget(*ip, *port);
                    let rp = ui.press_for(act);
                    let bg = if selected {
                        th.live_soft.lerp(th.live, rp * 0.14)
                    } else {
                        th.well.lerp(th.subtle, rp * 0.5)
                    };
                    let bd = if selected { th.live_border } else { th.border };
                    cv.fill_round_card_alpha(row, bg, bd, dp(radius::MD) as f32, alpha);

                    let mon_col = if selected {
                        th.live
                    } else if *online {
                        th.accent
                    } else {
                        th.text_tertiary
                    };
                    let mon_rc = UiRect::new(row.x0 + dp(10), row.y0 + dp(12), row.x0 + dp(30), row.y1 - dp(12));
                    cv.draw_mob_icon(mon_rc, MobIcon::Monitor, mon_col, alpha);

                    let ip_s = ip.to_string();
                    let label = if name.contains(&ip_s) {
                        name.clone()
                    } else {
                        format!("{name} | {ip_s}")
                    };
                    cv.draw_text_vcenter_left_ttf_alpha(&mut ui.font, row, dp(36), dp(50), &label, fs_body, selected, th.text_primary, alpha);

                    let pill_rc = UiRect::new(row.x1 - dp(40), row.y0 + dp(8), row.x1 - dp(8), row.y1 - dp(8));
                    cv.fill_round_card_alpha(
                        pill_rc,
                        if selected { th.live } else { th.subtle },
                        if selected { th.live } else { th.border },
                        dp(8) as f32,
                        alpha,
                    );
                    cv.draw_mob_icon(
                        pill_rc.inset(dp(5)),
                        if selected { MobIcon::Check } else { MobIcon::Plus },
                        if selected { th.live_on } else { th.text_secondary },
                        alpha,
                    );
                    push_clipped_zone(&mut ui.zones, row, content_y0, bbar_y0, act);
                    cur_y += dp(52);
                }
            }

            let ip_y = cur_y + dp(4);
            let k_btn_w = dp(44);
            let ip_box = UiRect::new(pad + dp(16), ip_y, w - pad - dp(24) - k_btn_w, ip_y + dp(40)).offset(dx, 0);
            let k_btn = UiRect::new(ip_box.x1 + dp(8), ip_y, w - pad - dp(16) + dx, ip_y + dp(40));
            let kp_open = ui.keypad == KeypadTarget::PcAddr;
            cv.fill_round_card_alpha(ip_box, th.well, if kp_open { th.accent } else { th.border }, dp(radius::MD) as f32, alpha);
            let disp = if ui.addr_input.is_empty() { tr.mob_ip_placeholder } else { ui.addr_input.as_str() };
            cv.draw_text_vcenter_left_ttf_alpha(&mut ui.font, ip_box, dp(12), dp(8), disp, fs_body, false, if ui.addr_input.is_empty() { th.text_tertiary } else { th.text_primary }, alpha);
            cv.fill_round_card_alpha(k_btn, if kp_open { th.accent } else { th.subtle }, if kp_open { th.accent } else { th.border }, dp(radius::MD) as f32, alpha);
            cv.draw_mob_icon(
                k_btn.inset(dp(9)),
                if kp_open { MobIcon::Check } else { MobIcon::KeypadGrid },
                if kp_open { th.accent_on } else { th.text_primary },
                alpha,
            );
            let kp_act = if kp_open { TouchAction::CloseKeypad } else { TouchAction::OpenKeypad(KeypadTarget::PcAddr) };
            push_clipped_zone(&mut ui.zones, ip_box, content_y0, bbar_y0, kp_act);
            push_clipped_zone(&mut ui.zones, k_btn, content_y0, bbar_y0, kp_act);

            if kp_t > 0.15 {
                let kh = ((dp(126) as f32) * kp_t).round() as i32;
                draw_touch_keypad(&mut cv, ui, &th, pad + dp(16) + dx, ip_y + dp(48), w - pad * 2 - dp(32), kh, dp(6), fs_body, kp_t * alpha, content_y0, bbar_y0);
            }

            y += pc_card_h + dp(14);

            // Card 3: This Phone's IP (compact transport-icon chips, exact 16dp 4-sided margins)
            let icard_h = dp(90);
            let icard = UiRect::new(pad, y, w - pad, y + icard_h).offset(dx, 0);
            cv.fill_round_card_alpha(icard, th.surface, th.border, dp(radius::LG) as f32, alpha);
            let ihdr = UiRect::new(pad + dp(16) + dx, y + dp(14), w - pad - dp(16) + dx, y + dp(36));
            cv.draw_text_vcenter_left_ttf_alpha(&mut ui.font, ihdr, 0, 0, tr.mob_this_phone_ip, fs_h2, true, th.text_primary, alpha);
            if ui.phone_ips.is_empty() {
                let nrc = UiRect::new(pad + dp(16) + dx, y + dp(44), w - pad - dp(16) + dx, y + dp(72));
                cv.draw_text_vcenter_left_ttf_alpha(&mut ui.font, nrc, 0, 0, tr.mob_no_network, fs_body, false, th.text_secondary, alpha);
            } else {
                let count = ui.phone_ips.len().min(2);
                let chip_gap = dp(8);
                let chip_w = (w - pad * 2 - dp(32) - chip_gap * ((count as i32) - 1)) / (count as i32);
                for (idx, (k, ip)) in ui.phone_ips.iter().take(2).enumerate() {
                    let cx0 = pad + dp(16) + (idx as i32) * (chip_w + chip_gap) + dx;
                    let chip = UiRect::new(cx0, y + dp(42), cx0 + chip_w, y + dp(74));
                    cv.fill_round_card_alpha(chip, th.well, th.border, dp(radius::SM) as f32, alpha);
                    let (t_ic, t_col) = match *k {
                        "VPN" => (MobIcon::Vpn, th.accent_text),
                        "USB" => (MobIcon::Usb, th.warn),
                        _ => (MobIcon::Wifi, th.live_text),
                    };
                    let ic_rc = UiRect::new(chip.x0 + dp(8), chip.y0 + dp(8), chip.x0 + dp(24), chip.y1 - dp(8));
                    cv.draw_mob_icon(ic_rc, t_ic, t_col, alpha);
                    cv.draw_text_vcenter_left_ttf_alpha(
                        &mut ui.font,
                        chip,
                        dp(28),
                        dp(8),
                        &ip.to_string(),
                        fs_sub,
                        true,
                        th.text_primary,
                        alpha,
                    );
                }
            }
            y += icard_h + dp(16);
        }

        MobileTab::Audio => {
            // Unified 174dp segmented controls + sleek single-line icon+title rows + exact 16dp 4-sided card margins
            let seg3_w = dp(174);
            let seg_x0 = w - pad - dp(16) - seg3_w;
            let seg_x1 = w - pad - dp(16);
            let row_h = dp(40);

            // Card 1: Audio Quality, Uncompressed PCM & Frame Buffer
            let c1_h = dp(200);
            cv.fill_round_card_alpha(UiRect::new(pad, y, w - pad, y + c1_h).offset(dx, 0), th.surface, th.border, dp(radius::LG) as f32, alpha);
            let a1_hdr = UiRect::new(pad + dp(16) + dx, y + dp(14), w - pad - dp(16) + dx, y + dp(36));
            cv.draw_text_vcenter_left_ttf_alpha(&mut ui.font, a1_hdr, 0, 0, tr.mob_sound_quality, fs_h2, true, th.text_primary, alpha);

            // Row 1: Sample Rate (16 kHz | 24 kHz | 48 kHz)
            let sr_y = y + dp(44);
            cv.draw_mob_icon(UiRect::new(pad + dp(16) + dx, sr_y + dp(8), pad + dp(34) + dx, sr_y + dp(26)), MobIcon::WaveFilter, th.accent, alpha);
            let sr_lbl_rc = UiRect::new(pad + dp(39) + dx, sr_y, seg_x0 - dp(6) + dx, sr_y + dp(34));
            cv.draw_text_vcenter_left_ttf_alpha(&mut ui.font, sr_lbl_rc, 0, 0, tr.mob_quality_rate, fs_body, true, th.text_primary, alpha);
            let sr_seg = UiRect::new(seg_x0, sr_y, seg_x1, sr_y + dp(34)).offset(dx, 0);
            draw_gliding_seg3(
                &mut cv,
                ui,
                &th,
                sr_seg,
                ui.anim.sr_pill.value,
                [
                    (tr.mob_q_voice, ui.stream_cfg.sample_rate == 16_000, TouchAction::SetSampleRate(16_000)),
                    (tr.mob_q_compact, ui.stream_cfg.sample_rate == 24_000, TouchAction::SetSampleRate(24_000)),
                    (tr.mob_q_studio, ui.stream_cfg.sample_rate == 48_000, TouchAction::SetSampleRate(48_000)),
                ],
                fs_sub,
                alpha,
                content_y0,
                bbar_y0,
            );

            cv.draw_divider(pad + dp(16) + dx, w - pad - dp(16) + dx, y + dp(86), th.divider);

            // Row 2: Uncompressed Audio (Lossless PCM)
            let uncomp_pos = ui.anim.sw_uncomp.value;
            let uncomp_on = ui.stream_cfg.uncompressed;
            draw_mobile_toggle_row(&mut cv, ui, &th, pad + dp(16) + dx, y + dp(94), w - pad * 2 - dp(32), row_h, MobIcon::Lossless, uncomp_on, tr.mob_uncompressed, uncomp_pos, TouchAction::ToggleUncompressed, fs_body, alpha, content_y0, bbar_y0);

            cv.draw_divider(pad + dp(16) + dx, w - pad - dp(16) + dx, y + dp(142), th.divider);

            // Row 3: Latency & Frame Buffer (5 ms | 10 ms | 20 ms)
            let bf_y = y + dp(150);
            cv.draw_mob_icon(UiRect::new(pad + dp(16) + dx, bf_y + dp(8), pad + dp(34) + dx, bf_y + dp(26)), MobIcon::Bolt, th.accent, alpha);
            let bf_lbl_rc = UiRect::new(pad + dp(39) + dx, bf_y, seg_x0 - dp(6) + dx, bf_y + dp(34));
            cv.draw_text_vcenter_left_ttf_alpha(&mut ui.font, bf_lbl_rc, 0, 0, tr.mob_latency_buf, fs_body, true, th.text_primary, alpha);
            let bf_seg = UiRect::new(seg_x0, bf_y, seg_x1, bf_y + dp(34)).offset(dx, 0);
            draw_gliding_seg3(
                &mut cv,
                ui,
                &th,
                bf_seg,
                ui.anim.buf_pill.value,
                [
                    (tr.mob_buf_low, ui.stream_cfg.frame_ms == 5, TouchAction::SetFrameMs(5)),
                    (tr.mob_buf_bal, ui.stream_cfg.frame_ms == 10, TouchAction::SetFrameMs(10)),
                    (tr.mob_buf_safe, ui.stream_cfg.frame_ms == 20, TouchAction::SetFrameMs(20)),
                ],
                fs_sub,
                alpha,
                content_y0,
                bbar_y0,
            );
            y += c1_h + dp(14);

            // Card 2: Noise Suppression & Processing (exact 16dp 4-sided padding)
            let c2_h = dp(234);
            cv.fill_round_card_alpha(UiRect::new(pad, y, w - pad, y + c2_h).offset(dx, 0), th.surface, th.border, dp(radius::LG) as f32, alpha);

            let dn_y = y + dp(16);
            let dn_col = if ui.denoise_level > 0 { th.accent } else { th.text_secondary };
            cv.draw_mob_icon(UiRect::new(pad + dp(16) + dx, dn_y + dp(8), pad + dp(34) + dx, dn_y + dp(26)), MobIcon::WaveFilter, dn_col, alpha);
            let dn_lbl_rc = UiRect::new(pad + dp(39) + dx, dn_y, seg_x0 - dp(6) + dx, dn_y + dp(34));
            cv.draw_text_vcenter_left_ttf_alpha(&mut ui.font, dn_lbl_rc, 0, 0, tr.mob_env_denoise, fs_body, true, th.text_primary, alpha);
            let dn_seg = UiRect::new(seg_x0, dn_y, seg_x1, dn_y + dp(34)).offset(dx, 0);
            draw_gliding_seg3(
                &mut cv,
                ui,
                &th,
                dn_seg,
                ui.anim.denoise_pill.value,
                [
                    (tr.label_off, ui.denoise_level == 0, TouchAction::SetDenoiseLevel(0)),
                    (tr.pc_denoise_bal, ui.denoise_level == 1, TouchAction::SetDenoiseLevel(1)),
                    (tr.pc_denoise_strong, ui.denoise_level == 2, TouchAction::SetDenoiseLevel(2)),
                ],
                fs_sub,
                alpha,
                content_y0,
                bbar_y0,
            );

            cv.draw_divider(pad + dp(16) + dx, w - pad - dp(16) + dx, y + dp(58), th.divider);
            let kb_pos = ui.anim.sw_kb.value;
            let kb_on = ui.keyboard_suppress;
            draw_mobile_toggle_row(&mut cv, ui, &th, pad + dp(16) + dx, y + dp(66), w - pad * 2 - dp(32), row_h, MobIcon::Keyboard, kb_on, tr.mob_kb_suppress, kb_pos, TouchAction::ToggleKeyboardSuppress, fs_body, alpha, content_y0, bbar_y0);

            cv.draw_divider(pad + dp(16) + dx, w - pad - dp(16) + dx, y + dp(114), th.divider);
            let dsp_pos = ui.anim.sw_dsp.value;
            let dsp_on = ui.stream_cfg.voice_dsp;
            draw_mobile_toggle_row(&mut cv, ui, &th, pad + dp(16) + dx, y + dp(122), w - pad * 2 - dp(32), row_h, MobIcon::VoiceDsp, dsp_on, tr.mob_voice_ns, dsp_pos, TouchAction::ToggleVoiceDsp, fs_body, alpha, content_y0, bbar_y0);

            cv.draw_divider(pad + dp(16) + dx, w - pad - dp(16) + dx, y + dp(170), th.divider);
            let dtx_pos = ui.anim.sw_dtx.value;
            let dtx_on = ui.dtx_enabled;
            draw_mobile_toggle_row(&mut cv, ui, &th, pad + dp(16) + dx, y + dp(178), w - pad * 2 - dp(32), row_h, MobIcon::Moon, dtx_on, tr.mob_pause_silence, dtx_pos, TouchAction::ToggleDtxSleep, fs_body, alpha, content_y0, bbar_y0);
            y += c2_h + dp(14);

            // Card 3: Gain & Noise Gate Sliders (exact 16dp 4-sided padding)
            let c3_h = dp(186);
            cv.fill_round_card_alpha(UiRect::new(pad, y, w - pad, y + c3_h).offset(dx, 0), th.surface, th.border, dp(radius::LG) as f32, alpha);
            cv.draw_mob_icon(UiRect::new(pad + dp(16) + dx, y + dp(15), pad + dp(34) + dx, y + dp(33)), MobIcon::Mic, th.accent, alpha);
            let v_hdr = UiRect::new(pad + dp(39) + dx, y + dp(14), w - pad - dp(16) + dx, y + dp(34));
            cv.draw_text_vcenter_left_ttf_alpha(&mut ui.font, v_hdr, 0, 0, &format!("{}:  {}%", tr.mob_mic_gain, ui.gain_pct), fs_body, true, th.text_primary, alpha);
            let vol_rc = UiRect::new(pad + dp(16), y + dp(38), w - pad - dp(16), y + dp(70)).offset(dx, 0);
            ui.vol_rect = vol_rc;
            let vol_halo = if ui.dragging == DragSlider::Volume { ui.anim.drag_halo.value } else { 0.0 };
            cv.slider(vol_rc, ((ui.gain_pct - 25) as f32) / 275.0, th.accent, vol_halo, &th, alpha);
            push_clipped_zone(&mut ui.zones, vol_rc, content_y0, bbar_y0, TouchAction::Drag(DragSlider::Volume));
            let w_300 = ui.font.as_mut().map(|f| f.measure_width("300%", fs_sub, false)).unwrap_or(dp(34));
            cv.draw_text_ttf_alpha(&mut ui.font, pad + dp(16) + dx, y + dp(72), w - pad, "25%", fs_sub, false, th.text_tertiary, alpha);
            cv.draw_text_ttf_alpha(&mut ui.font, w - pad - dp(16) - w_300 + dx, y + dp(72), w - pad + dx, "300%", fs_sub, false, th.text_tertiary, alpha);

            let gate_pct = (ui.gate_peak * 100 + 750) / 1500;
            let gate_lbl = if ui.gate_peak == 0 {
                format!("{}:  {}", tr.mob_noise_gate, tr.label_off)
            } else {
                format!("{}:  {gate_pct}%", tr.mob_noise_gate)
            };
            cv.draw_mob_icon(UiRect::new(pad + dp(16) + dx, y + dp(99), pad + dp(34) + dx, y + dp(117)), MobIcon::WaveFilter, if ui.gate_peak > 0 { th.live } else { th.text_secondary }, alpha);
            let g_hdr = UiRect::new(pad + dp(39) + dx, y + dp(98), w - pad - dp(16) + dx, y + dp(118));
            cv.draw_text_vcenter_left_ttf_alpha(&mut ui.font, g_hdr, 0, 0, &gate_lbl, fs_body, true, th.text_primary, alpha);
            let gate_rc = UiRect::new(pad + dp(16), y + dp(122), w - pad - dp(16), y + dp(154)).offset(dx, 0);
            ui.gate_rect = gate_rc;
            let gate_halo = if ui.dragging == DragSlider::Gate { ui.anim.drag_halo.value } else { 0.0 };
            cv.slider(gate_rc, (ui.gate_peak as f32) / 1500.0, th.live, gate_halo, &th, alpha);
            push_clipped_zone(&mut ui.zones, gate_rc, content_y0, bbar_y0, TouchAction::Drag(DragSlider::Gate));
            let w_hi = ui.font.as_mut().map(|f| f.measure_width(tr.label_high, fs_sub, false)).unwrap_or(dp(30));
            cv.draw_text_ttf_alpha(&mut ui.font, pad + dp(16) + dx, y + dp(156), w - pad, tr.label_off, fs_sub, false, th.text_tertiary, alpha);
            cv.draw_text_ttf_alpha(&mut ui.font, w - pad - dp(16) - w_hi + dx, y + dp(156), w - pad + dx, tr.label_high, fs_sub, false, th.text_tertiary, alpha);
            y += c3_h + dp(16);
        }

        MobileTab::Settings => {
            let seg3_w = dp(174);
            let seg_x0 = w - pad - dp(16) - seg3_w;
            let seg_x1 = w - pad - dp(16);
            let row_h = dp(40);

            // Card 1: Preferences + Visual 4-Theme Swatch Picker + Language Switcher
            let c1_h = dp(304);
            cv.fill_round_card_alpha(UiRect::new(pad, y, w - pad, y + c1_h).offset(dx, 0), th.surface, th.border, dp(radius::LG) as f32, alpha);
            let s1_hdr = UiRect::new(pad + dp(16) + dx, y + dp(14), w - pad - dp(16) + dx, y + dp(36));
            cv.draw_text_vcenter_left_ttf_alpha(&mut ui.font, s1_hdr, 0, 0, tr.mob_preferences, fs_h2, true, th.text_primary, alpha);

            let p_auto = ui.anim.sw_autostart.value;
            let p_acc = ui.anim.sw_autoaccept.value;
            let p_wl = ui.anim.sw_wakelock.value;
            let auto_on = ui.auto_start_on_launch;
            let acc_on = ui.auto_accept_pc;
            let wl_on = ui.use_wakelock;
            draw_mobile_toggle_row(&mut cv, ui, &th, pad + dp(16) + dx, y + dp(44), w - pad * 2 - dp(32), row_h, MobIcon::AutoStart, auto_on, tr.mob_auto_start, p_auto, TouchAction::ToggleAutoStart, fs_body, alpha, content_y0, bbar_y0);
            cv.draw_divider(pad + dp(16) + dx, w - pad - dp(16) + dx, y + dp(90), th.divider);
            draw_mobile_toggle_row(&mut cv, ui, &th, pad + dp(16) + dx, y + dp(96), w - pad * 2 - dp(32), row_h, MobIcon::RemotePc, acc_on, tr.mob_allow_pc, p_acc, TouchAction::ToggleAutoAccept, fs_body, alpha, content_y0, bbar_y0);
            cv.draw_divider(pad + dp(16) + dx, w - pad - dp(16) + dx, y + dp(142), th.divider);
            draw_mobile_toggle_row(&mut cv, ui, &th, pad + dp(16) + dx, y + dp(148), w - pad * 2 - dp(32), row_h, MobIcon::ScreenLock, wl_on, tr.mob_screen_off, p_wl, TouchAction::ToggleWakeLock, fs_body, alpha, content_y0, bbar_y0);

            // Visual 4-Theme Swatch Picker (zero theme-name text clutter!)
            cv.draw_divider(pad + dp(16) + dx, w - pad - dp(16) + dx, y + dp(194), th.divider);
            let th_y = y + dp(200);
            cv.draw_mob_icon(UiRect::new(pad + dp(16) + dx, th_y + dp(11), pad + dp(34) + dx, th_y + dp(29)), MobIcon::ThemePalette, th.accent, alpha);
            let th_lbl_rc = UiRect::new(pad + dp(39) + dx, th_y, seg_x0 - dp(6) + dx, th_y + dp(40));
            cv.draw_text_vcenter_left_ttf_alpha(&mut ui.font, th_lbl_rc, 0, 0, tr.theme_section, fs_body, true, th.text_primary, alpha);

            let sw_sz = dp(28);
            let sw_gap = dp(12);
            let total_sw_w = sw_sz * 4 + sw_gap * 3;
            let sw_start_x = w - pad - dp(16) - total_sw_w + dx;
            for (idx, tid) in ThemeId::ALL.iter().enumerate() {
                let tc = tid.colors();
                let sx = sw_start_x + (idx as i32) * (sw_sz + sw_gap);
                let rc = UiRect::new(sx, th_y + dp(6), sx + sw_sz, th_y + dp(6) + sw_sz);
                let cx = (rc.x0 + rc.x1) as f32 * 0.5;
                let cy = (rc.y0 + rc.y1) as f32 * 0.5;
                let r_out = (sw_sz as f32) * 0.5;
                if ui.theme == *tid {
                    cv.circle_ring(cx, cy, r_out + (dp(3) as f32), dp(2) as f32, th.accent, alpha);
                }
                cv.fill_circle_alpha(cx, cy, r_out - 0.5, tc.canvas, alpha);
                cv.circle_ring(cx, cy, r_out - 0.5, 1.8, tc.border_hover, alpha);
                cv.fill_circle_alpha(cx, cy, r_out * 0.46, tc.accent, alpha);
                push_clipped_zone(&mut ui.zones, rc.inset(-dp(5)), content_y0, bbar_y0, TouchAction::SetTheme(*tid));
            }

            // Language Switcher Row
            cv.draw_divider(pad + dp(16) + dx, w - pad - dp(16) + dx, y + dp(246), th.divider);
            let ly = y + dp(254);
            cv.draw_mob_icon(UiRect::new(pad + dp(16) + dx, ly + dp(8), pad + dp(34) + dx, ly + dp(26)), MobIcon::Globe, th.text_secondary, alpha);
            let lang_lbl_rc = UiRect::new(pad + dp(39) + dx, ly, seg_x0 - dp(6) + dx, ly + dp(34));
            cv.draw_text_vcenter_left_ttf_alpha(&mut ui.font, lang_lbl_rc, 0, 0, tr.lang_section, fs_body, true, th.text_primary, alpha);
            let l_seg = UiRect::new(seg_x0, ly, seg_x1, ly + dp(34)).offset(dx, 0);
            draw_gliding_seg3(
                &mut cv,
                ui,
                &th,
                l_seg,
                ui.anim.lang_pill.value,
                [
                    (tr.lang_auto, ui.lang_pref == LangPref::Auto, TouchAction::SetLangPref(LangPref::Auto)),
                    (tr.lang_ko, ui.lang_pref == LangPref::Ko, TouchAction::SetLangPref(LangPref::Ko)),
                    (tr.lang_en, ui.lang_pref == LangPref::En, TouchAction::SetLangPref(LangPref::En)),
                ],
                fs_sub,
                alpha,
                content_y0,
                bbar_y0,
            );
            y += c1_h + dp(14);

            // Card 2: Security & Power (exact 16dp 4-sided margins)
            let kp_t = if ui.keypad == KeypadTarget::Pin || ui.last_keypad == KeypadTarget::Pin {
                ui.anim.keypad_anim.value.clamp(0.0, 1.0)
            } else {
                0.0
            };
            let pin_open = ui.keypad == KeypadTarget::Pin;
            let c2_h = dp(158) + ((dp(118) as f32) * kp_t).round() as i32;
            cv.fill_round_card_alpha(UiRect::new(pad, y, w - pad, y + c2_h).offset(dx, 0), th.surface, th.border, dp(radius::LG) as f32, alpha);
            let s2_hdr = UiRect::new(pad + dp(16) + dx, y + dp(14), w - pad - dp(16) + dx, y + dp(36));
            cv.draw_text_vcenter_left_ttf_alpha(&mut ui.font, s2_hdr, 0, 0, tr.mob_sec_bg, fs_h2, true, th.text_primary, alpha);

            let pin_btn_w = dp(44);
            let pin_box = UiRect::new(pad + dp(16), y + dp(46), w - pad - dp(24) - pin_btn_w, y + dp(86)).offset(dx, 0);
            let pin_btn = UiRect::new(pin_box.x1 + dp(8), y + dp(46), w - pad - dp(16) + dx, y + dp(86));
            cv.fill_round_card_alpha(pin_box, th.well, if pin_open { th.accent } else { th.border }, dp(radius::MD) as f32, alpha);
            cv.draw_mob_icon(UiRect::new(pin_box.x0 + dp(10), pin_box.y0 + dp(11), pin_box.x0 + dp(28), pin_box.y1 - dp(11)), MobIcon::PinLock, if ui.pin_input.is_empty() { th.text_tertiary } else { th.accent }, alpha);
            let p_str = if ui.pin_input.is_empty() || ui.pin_input == "0" { tr.mob_pin_disabled } else { ui.pin_input.as_str() };
            cv.draw_text_vcenter_left_ttf_alpha(&mut ui.font, pin_box, dp(34), dp(8), p_str, fs_body, false, if ui.pin_input.is_empty() { th.text_tertiary } else { th.text_primary }, alpha);
            cv.fill_round_card_alpha(pin_btn, if pin_open { th.accent } else { th.subtle }, if pin_open { th.accent } else { th.border }, dp(radius::MD) as f32, alpha);
            cv.draw_mob_icon(
                pin_btn.inset(dp(9)),
                if pin_open { MobIcon::Check } else { MobIcon::KeypadGrid },
                if pin_open { th.accent_on } else { th.text_primary },
                alpha,
            );
            let p_act = if pin_open { TouchAction::CloseKeypad } else { TouchAction::OpenKeypad(KeypadTarget::Pin) };
            push_clipped_zone(&mut ui.zones, pin_box, content_y0, bbar_y0, p_act);
            push_clipped_zone(&mut ui.zones, pin_btn, content_y0, bbar_y0, p_act);

            if kp_t > 0.15 {
                let kh = ((dp(126) as f32) * kp_t).round() as i32;
                draw_touch_keypad(&mut cv, ui, &th, pad + dp(16) + dx, y + dp(94), w - pad * 2 - dp(32), kh, dp(6), fs_body, kp_t * alpha, content_y0, bbar_y0);
            } else {
                let bat_rc = UiRect::new(pad + dp(16), y + dp(98), w - pad - dp(16), y + dp(142)).offset(dx, 0);
                cv.fill_round_card_alpha(
                    bat_rc,
                    if ui.battery_ok { th.live_soft } else { th.subtle },
                    if ui.battery_ok { th.live_border } else { th.warn_border },
                    dp(radius::MD) as f32,
                    alpha,
                );
                let bat_ic = UiRect::new(bat_rc.x0 + dp(14), bat_rc.y0 + dp(13), bat_rc.x0 + dp(32), bat_rc.y1 - dp(13));
                cv.draw_mob_icon(bat_ic, MobIcon::Battery, if ui.battery_ok { th.live_text } else { th.warn }, alpha);
                cv.draw_text_centered_ttf_alpha(
                    &mut ui.font,
                    UiRect::new(bat_rc.x0 + dp(24), bat_rc.y0, bat_rc.x1 - dp(8), bat_rc.y1),
                    if ui.battery_ok { tr.mob_bat_ok } else { tr.mob_bat_req },
                    fs_body,
                    true,
                    th.text_primary,
                    alpha,
                );
                push_clipped_zone(&mut ui.zones, bat_rc, content_y0, bbar_y0, TouchAction::RequestBatteryUnrestricted);
            }

            y += c2_h + dp(18);
            cv.draw_text_centered_ttf_alpha(
                &mut ui.font,
                UiRect::new(pad + dx, y, w - pad + dx, y + dp(22)),
                concat!("Soundlink v", env!("CARGO_PKG_VERSION")),
                fs_sub,
                false,
                th.text_tertiary,
                alpha,
            );
            y += dp(30);
        }
    }

    let content_total_h = (y - start_y).max(0);
    let viewport_h = (bbar_y0 - content_y0 - dp(14)).max(1);
    ui.max_scroll = (content_total_h - viewport_h).max(0) as f32;

    // Reset clip for Toast & Fixed Bottom Navigation Bar
    cv.reset_clip_y();

    let toast_t = ui.anim.toast_anim.value.clamp(0.0, 1.0);
    if toast_t > 0.02 && !ui.toast_msg.is_empty() {
        let slide = ((1.0 - toast_t) * (dp(22) as f32)).round() as i32;
        let trc = UiRect::new(pad + dp(16), bbar_y0 - dp(44) + slide, w - pad - dp(16), bbar_y0 - dp(10) + slide);
        cv.fill_round_card_alpha(trc, th.accent_soft, th.accent_border, dp(radius::MD) as f32, toast_t);
        cv.draw_text_centered_ttf_alpha(&mut ui.font, trc, &ui.toast_msg, fs_sub, true, th.text_primary, toast_t);
    }

    // Bottom Navigation Bar with Spring-Gliding Active Pill
    cv.fill_rect(UiRect::new(0, bbar_y0, w, h), th.chrome);
    cv.fill_rect(UiRect::new(0, bbar_y0, w, bbar_y0 + 2), th.border);

    let btabs = [
        (MobileTab::Connect, tr.tab_connect, 0u8),
        (MobileTab::Audio, tr.tab_audio, 1u8),
        (MobileTab::Settings, tr.tab_settings, 2u8),
    ];
    let col_w = (w - pad * 2) / 3;
    let glide_x = pad + (ui.anim.tab_pill.value * (col_w as f32)).round() as i32;
    let glide_rc = UiRect::new(glide_x + dp(5), bbar_y0 + dp(8), glide_x + col_w - dp(5), bbar_y0 + bbar_h - dp(8));
    cv.fill_round_card(glide_rc, th.accent_soft, th.accent_border, dp(13) as f32);

    for (idx, (t, lbl, icon_kind)) in btabs.iter().enumerate() {
        let bx = pad + (idx as i32) * col_w;
        let rc = UiRect::new(bx + dp(5), bbar_y0 + dp(8), bx + col_w - dp(5), bbar_y0 + bbar_h - dp(8));
        let proximity = (1.0 - (ui.anim.tab_pill.value - (idx as f32)).abs()).clamp(0.0, 1.0);
        let col = th.text_tertiary.lerp(th.text_primary, proximity);
        let ic_sz = dp(20);
        let ic_cx = (rc.x0 + rc.x1) / 2;
        let ic_rc = UiRect::new(ic_cx - ic_sz / 2, rc.y0 + dp(6), ic_cx + ic_sz / 2, rc.y0 + dp(6) + ic_sz);
        cv.draw_tab_icon(ic_rc, *icon_kind, col);
        cv.draw_text_centered_ttf(&mut ui.font, UiRect::new(rc.x0, rc.y0 + dp(28), rc.x1, rc.y1 - dp(4)), lbl, fs_sub, proximity > 0.5, col);
        ui.zones.push((rc, TouchAction::Tab(*t)));
    }

    let _ = ANativeWindow_unlockAndPost(win);
}

fn draw_gliding_seg3(
    cv: &mut FrameCanvas<'_>,
    ui: &mut AppUiModel,
    th: &ThemeColors,
    seg: UiRect,
    pill_val: f32,
    items: [(&str, bool, TouchAction); 3],
    fs: u16,
    alpha: f32,
    clip_y0: i32,
    clip_y1: i32,
) {
    let pad = (seg.h() / 11).max(3);
    let item_w = (seg.w() - pad * 2) / 3;
    cv.fill_round_card_alpha(seg, th.well, th.border, (seg.h() as f32) * 0.25, alpha);
    let px = seg.x0 + pad + (pill_val.clamp(0.0, 2.0) * (item_w as f32)).round() as i32;
    cv.fill_round_card_alpha(
        UiRect::new(px, seg.y0 + pad, px + item_w, seg.y1 - pad),
        th.accent_soft,
        th.accent_border,
        (seg.h() as f32) * 0.19,
        alpha,
    );
    for (i, (lbl, active, act)) in items.iter().enumerate() {
        let bx = seg.x0 + pad + (i as i32) * item_w;
        let rc = UiRect::new(bx, seg.y0 + pad, bx + item_w, seg.y1 - pad);
        cv.draw_text_centered_ttf_alpha(
            &mut ui.font,
            rc,
            lbl,
            fs,
            *active,
            if *active { th.text_primary } else { th.text_secondary },
            alpha,
        );
        push_clipped_zone(&mut ui.zones, rc, clip_y0, clip_y1, *act);
    }
}

fn draw_mobile_toggle_row(
    cv: &mut FrameCanvas<'_>,
    ui: &mut AppUiModel,
    th: &ThemeColors,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    icon: MobIcon,
    is_on: bool,
    title: &str,
    anim_pos: f32,
    act: TouchAction,
    fs_body: u16,
    alpha: f32,
    clip_y0: i32,
    clip_y1: i32,
) {
    let sw_w = (cv.width * 48 + 180) / 360;
    let sw_h = (cv.width * 26 + 180) / 360;
    let ic_sz = (cv.width * 18 + 180) / 360;
    let ic_gap = (cv.width * 23 + 180) / 360;
    let sw_rc = UiRect::new(x + w - sw_w, y + (h - sw_h) / 2, x + w, y + (h + sw_h) / 2);
    let ic_rc = UiRect::new(x, y + (h - ic_sz) / 2, x + ic_sz, y + (h + ic_sz) / 2);
    cv.draw_mob_icon(ic_rc, icon, if is_on { th.accent } else { th.text_secondary }, alpha);
    let max_text_x = sw_rc.x0 - ((cv.width * 10 + 180) / 360);
    let txt_rc = UiRect::new(x + ic_gap, y, max_text_x, y + h);
    cv.draw_text_vcenter_left_ttf_alpha(&mut ui.font, txt_rc, 0, 0, title, fs_body, true, th.text_primary, alpha);
    cv.toggle_switch(sw_rc, anim_pos, th, alpha);
    push_clipped_zone(&mut ui.zones, UiRect::new(x, y, x + w, y + h), clip_y0, clip_y1, act);
}

fn draw_touch_keypad(
    cv: &mut FrameCanvas<'_>,
    ui: &mut AppUiModel,
    th: &ThemeColors,
    x0: i32,
    y0: i32,
    total_w: i32,
    total_h: i32,
    gap: i32,
    fs: u16,
    alpha: f32,
    clip_y0: i32,
    clip_y1: i32,
) {
    let keys: [[(&str, TouchAction); 4]; 4] = [
        [("1", TouchAction::KeyChar('1')), ("2", TouchAction::KeyChar('2')), ("3", TouchAction::KeyChar('3')), ("Del", TouchAction::KeyBackspace)],
        [("4", TouchAction::KeyChar('4')), ("5", TouchAction::KeyChar('5')), ("6", TouchAction::KeyChar('6')), ("Clr", TouchAction::KeyClear)],
        [("7", TouchAction::KeyChar('7')), ("8", TouchAction::KeyChar('8')), ("9", TouchAction::KeyChar('9')), (":", TouchAction::KeyChar(':'))],
        [(".", TouchAction::KeyChar('.')), ("0", TouchAction::KeyChar('0')), ("192.", TouchAction::KeyChar('L')), ("OK", TouchAction::CloseKeypad)],
    ];
    let kw = (total_w - gap * 3) / 4;
    let kh = ((total_h - gap * 3) / 4).max(8);
    for (r, row) in keys.iter().enumerate() {
        for (c, (lbl, act)) in row.iter().enumerate() {
            let kx = x0 + (c as i32) * (kw + gap);
            let ky = y0 + (r as i32) * (kh + gap);
            let krc = UiRect::new(kx, ky, kx + kw, ky + kh);
            let is_ok = *lbl == "OK";
            let prs = ui.press_for(*act);
            let bg = if is_ok {
                th.accent.lerp(th.accent_pressed, prs)
            } else {
                th.subtle.lerp(th.subtle_pressed, prs)
            };
            cv.fill_round_card_alpha(krc, bg, if is_ok { bg } else { th.border }, (kh as f32) * 0.28, alpha);
            cv.draw_text_centered_ttf_alpha(&mut ui.font, krc, lbl, fs, true, if is_ok { th.accent_on } else { th.text_primary }, alpha);
            if alpha > 0.5 {
                push_clipped_zone(&mut ui.zones, krc, clip_y0, clip_y1, *act);
            }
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

unsafe fn start_stream_with_ui(ui: &mut AppUiModel) {
    if ui.active_pcs.is_empty() {
        if let Some((ip, port)) = parse_ip_port(&ui.addr_input) {
            ui.upsert_saved_pc(ip, port, None);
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
                    ui.upsert_saved_pc(ip, port, None);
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
        TouchAction::SetTheme(tid) => {
            if ui.theme != tid {
                ui.anim.theme_from = ui.active_colors();
                ui.anim.theme_to = tid.colors();
                ui.anim.theme_t = 0.0;
                ui.theme = tid;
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
                ui.anim.tab_enter = 0.25;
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

        // Hardware Vsync paced wait: wakes cleanly on Choreographer Vsync edge (8.33 ms @ 120 Hz),
        // input events, or lifecycle pipe; drops to 500 ms / -1 (0.00% CPU) when settled!
        let timeout_ms = if !visible || cur_win.is_null() {
            -1
        } else if VSYNC_FIRED.load(Ordering::Acquire) {
            0
        } else if want_frame {
            if choreo.is_null() { 12 } else { 20 }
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
            ui.upsert_saved_pc(ip, port, if pc_name.is_empty() { None } else { Some(pc_name) });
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
                .name("soundlink-ui".into())
                .spawn(move || native_event_loop(read_fd))
                .ok();
        }
    } else {
        post_cmd(AppCmd::Start);
    }
}
