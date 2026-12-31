//! 100% Pure Rust + AArch64 NEON `ANativeActivity` for Android 13+ (`arm64-v8a`).
//!
//! - Shared design tokens (`micphone_core::design`) & static KO/EN i18n (`micphone_core::i18n`)
//! - Native Android Skia glyph cache via `libjnigraphics.so` (full Korean Hangul + Latin + real 600 SemiBold, <100 KB RAM)
//! - Silky 60 FPS spring physics for every interaction & transition, dropping to `ALooper_pollOnce(-1)` (0.00% CPU) when idle/off
//! - Zero Java, zero Kotlin, zero `classes.dex` (`android:hasCode="false"`)

#![cfg(target_os = "android")]
#![allow(non_camel_case_types, non_snake_case)]

use core::ffi::c_void;
use core::ptr::{null, null_mut};
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Condvar, Mutex, OnceLock};
use std::thread;
use std::time::Instant;

use micphone_core::design::{approach, ease_out_cubic, palette, radius, Spring};
use micphone_core::i18n::{strings, Lang, LangPref, Strings};

use crate::font_renderer::{FrameCanvas, UiRect};
use crate::ttf::{CachedGlyph, TtfFont};
use crate::{
    poll_discovery_internal, read_telemetry_internal, set_dtx_enabled_internal,
    set_gain_and_gate_internal, set_muted_internal, start_discovery_internal, start_engine,
    stop_discovery_internal, stop_engine, PowerMode, SHARED,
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
// Minimal Raw C JNI OS Service & Native Skia Glyph Bridge (Zero Java Files!)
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
// Zero-Bloat Native Android Skia Glyph Rasterizer (Full Korean + Latin + 600 SemiBold)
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

    // ANTI_ALIAS_FLAG (1) | SUBPIXEL_TEXT_FLAG (128) = 129
    let p_flags = [jvalue { i: 129 }];
    let p_reg_loc = jni_new_object(env, pnt_cls, m_pnt_ctor, p_flags.as_ptr());
    let p_bld_loc = jni_new_object(env, pnt_cls, m_pnt_ctor, p_flags.as_ptr());
    if cvs_loc.is_null() || p_reg_loc.is_null() || p_bld_loc.is_null() {
        return None;
    }

    let white = [jvalue { i: -1 }]; // 0xFFFFFFFF
    jni_call_void(env, p_reg_loc, m_set_col, white.as_ptr());
    jni_call_void(env, p_bld_loc, m_set_col, white.as_ptr());

    // Native Android 13+ variable weights: 400 (Regular) and 600 (SemiBold)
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
                    let tag_s = jni_new_str(env, b"MicPhone:AudioStream\0");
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
        let _ = h.sync_cv.wait_timeout_while(g, std::time::Duration::from_millis(500), |seq| *seq == before);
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
// Mobile UI Model, Spring Motion Engine & Localization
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
    SetLangPref(LangPref),
    RequestBatteryUnrestricted,
}

struct MobileMotion {
    last_tick: Instant,
    tab_pill: Spring,
    tab_enter: f32,
    tab_dir: f32,
    lang_pill: Spring,
    orb_live: Spring,
    orb_muted: Spring,
    orb_scale: Spring,
    sw_dsp: Spring,
    sw_dtx: Spring,
    sw_autostart: Spring,
    sw_autoaccept: Spring,
    sw_wakelock: Spring,
    radio_anim: [Spring; 3],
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

struct AppUiModel {
    os_lang: Lang,
    lang_pref: LangPref,
    tab: MobileTab,
    keypad: KeypadTarget,
    last_keypad: KeypadTarget,
    dragging: DragSlider,
    pressed: Option<TouchAction>,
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
    anim: MobileMotion,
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

    fn show_toast(&mut self, msg: impl Into<String>) {
        self.toast_msg = msg.into();
        self.anim.toast_hold_sec = 2.1;
        self.anim.toast_anim.set_target(1.0);
    }

    fn mode_short_label(&self) -> &'static str {
        let tr = self.tr();
        match self.power_mode {
            0 => tr.mob_mode_eco_short,
            2 => tr.mob_mode_low_short,
            _ => tr.mob_mode_bal_short,
        }
    }

    fn press_for(&self, act: TouchAction) -> f32 {
        if self.pressed == Some(act) {
            self.anim.press_anim.value
        } else {
            0.0
        }
    }

    fn load(data_dir: PathBuf) -> Self {
        let config_file = data_dir.join("micphone_cfg.txt");
        let os_lang = detect_android_locale();
        let mut lang_pref = LangPref::Auto;
        let mut addr_input = String::new();
        let mut pin_input = String::new();
        let mut power_mode = 1i32;
        let mut gain_pct = 100i32;
        let mut gate_peak = 180i32;
        let mut voice_dsp = true;
        let mut dtx_enabled = true;
        let mut auto_start_on_launch = false;
        let mut auto_accept_pc = true;
        let mut use_wakelock = true;

        if let Ok(txt) = std::fs::read_to_string(&config_file) {
            for line in txt.lines() {
                if let Some((k, v)) = line.split_once('=') {
                    match k {
                        "lang" => lang_pref = LangPref::from_str(v),
                        "addr" => addr_input = v.to_string(),
                        "pin" => pin_input = v.to_string(),
                        "mode" => power_mode = v.parse().unwrap_or(1).clamp(0, 2),
                        "gain" => gain_pct = v.parse().unwrap_or(100).clamp(25, 300),
                        "gate" => gate_peak = v.parse().unwrap_or(180).clamp(0, 1500),
                        "dsp" => voice_dsp = v == "1",
                        "dtx" => dtx_enabled = v == "1",
                        "autostart" => auto_start_on_launch = v == "1",
                        "auto" => auto_accept_pc = v == "1",
                        "wakelock" => use_wakelock = v == "1",
                        _ => {}
                    }
                }
            }
        }
        set_gain_and_gate_internal(gain_pct, gate_peak);
        set_dtx_enabled_internal(dtx_enabled);

        let lp = match lang_pref {
            LangPref::Auto => 0.0,
            LangPref::Ko => 1.0,
            LangPref::En => 2.0,
        };
        let anim = MobileMotion {
            last_tick: Instant::now(),
            tab_pill: Spring::nav(0.0),
            tab_enter: 1.0,
            tab_dir: 1.0,
            lang_pill: Spring::control(lp),
            orb_live: Spring::control(0.0),
            orb_muted: Spring::control(0.0),
            orb_scale: Spring::micro(1.0),
            sw_dsp: Spring::control(if voice_dsp { 1.0 } else { 0.0 }),
            sw_dtx: Spring::control(if dtx_enabled { 1.0 } else { 0.0 }),
            sw_autostart: Spring::control(if auto_start_on_launch { 1.0 } else { 0.0 }),
            sw_autoaccept: Spring::control(if auto_accept_pc { 1.0 } else { 0.0 }),
            sw_wakelock: Spring::control(if use_wakelock { 1.0 } else { 0.0 }),
            radio_anim: [
                Spring::control(if power_mode == 0 { 1.0 } else { 0.0 }),
                Spring::control(if power_mode == 1 { 1.0 } else { 0.0 }),
                Spring::control(if power_mode == 2 { 1.0 } else { 0.0 }),
            ],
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

        // Prefer native Android Skia glyph engine (Korean Hangul + Latin + real 600 SemiBold)
        let font = Some(TtfFont::from_external(rasterize_android_skia_glyph));

        Self {
            os_lang,
            lang_pref,
            tab: MobileTab::Connect,
            keypad: KeypadTarget::None,
            last_keypad: KeypadTarget::None,
            dragging: DragSlider::None,
            pressed: None,
            addr_input,
            pin_input,
            power_mode,
            gain_pct,
            gate_peak,
            voice_dsp,
            dtx_enabled,
            auto_start_on_launch,
            auto_accept_pc,
            use_wakelock,
            battery_ok: false,
            discovered_ip: None,
            discovered_port: 48765,
            discovered_pc_name: String::new(),
            phone_ips: Vec::with_capacity(4),
            zones: Vec::with_capacity(48),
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
        let data = format!(
            "lang={}\naddr={}\npin={}\nmode={}\ngain={}\ngate={}\ndsp={}\ndtx={}\nautostart={}\nauto={}\nwakelock={}\n",
            self.lang_pref.as_str(),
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

    fn step_animations(&mut self) -> bool {
        let now = Instant::now();
        let dt = now.duration_since(self.anim.last_tick).as_secs_f32().clamp(0.001, 0.050);
        self.anim.last_tick = now;

        let streaming = SHARED.running.load(Ordering::Relaxed);
        let muted = SHARED.muted.load(Ordering::Relaxed);
        self.anim.orb_live.set_target(if streaming { 1.0 } else { 0.0 });
        self.anim.orb_muted.set_target(if streaming && muted { 1.0 } else { 0.0 });

        let mut moving = false;
        moving |= self.anim.tab_pill.step(dt);
        if self.anim.tab_enter < 1.0 {
            self.anim.tab_enter = (self.anim.tab_enter + dt * 4.6).min(1.0);
            moving = true;
        }
        moving |= self.anim.lang_pill.step(dt);
        moving |= self.anim.orb_live.step(dt);
        moving |= self.anim.orb_muted.step(dt);
        moving |= self.anim.orb_scale.step(dt);
        moving |= self.anim.sw_dsp.step(dt);
        moving |= self.anim.sw_dtx.step(dt);
        moving |= self.anim.sw_autostart.step(dt);
        moving |= self.anim.sw_autoaccept.step(dt);
        moving |= self.anim.sw_wakelock.step(dt);
        for r in &mut self.anim.radio_anim {
            moving |= r.step(dt);
        }
        moving |= self.anim.keypad_anim.step(dt);
        moving |= self.anim.drag_halo.step(dt);
        moving |= self.anim.press_anim.step(dt);

        if self.anim.toast_hold_sec > 0.0 {
            self.anim.toast_hold_sec = (self.anim.toast_hold_sec - dt).max(0.0);
            if self.anim.toast_hold_sec <= 0.0 {
                self.anim.toast_anim.set_target(0.0);
            }
            moving = true;
        }
        moving |= self.anim.toast_anim.step(dt);

        let (_, _, _, _, peak, _) = read_telemetry_internal();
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
// Animated, Tokenized Mobile Frame Renderer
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
    };

    cv.clear(palette::CANVAS);
    ui.zones.clear();

    let tr = ui.tr();
    let w = buf.width;
    let h = buf.height;
    let dp = |v: i32| (v * w + 180) / 360;
    let fs_title = dp(21) as u16;
    let fs_h2 = dp(15) as u16;
    let fs_body = dp(14) as u16;
    let fs_sub = dp(12) as u16;

    let pad = dp(16);
    let top_inset = dp(44);
    let nav_h = dp(58);
    let bottom_inset = dp(20);
    let bbar_h = dp(68);
    let bbar_y0 = h - bottom_inset - bbar_h;

    // Top Chrome Bar
    cv.fill_rect(UiRect::new(0, 0, w, top_inset + nav_h), palette::CHROME);
    cv.fill_rect(UiRect::new(0, top_inset + nav_h - 2, w, top_inset + nav_h), palette::BORDER);

    let logo = UiRect::new(pad, top_inset + dp(10), pad + dp(38), top_inset + dp(48));
    cv.fill_round_card(logo, palette::ACCENT, palette::ACCENT, dp(radius::MD) as f32);
    cv.draw_beacon_mic(logo.inset(dp(3)), palette::KNOB, 1.0);
    cv.draw_text_ttf(&mut ui.font, pad + dp(48), top_inset + dp(9), "MicPhone", fs_title, true, palette::TEXT_PRIMARY);
    cv.draw_text_ttf(&mut ui.font, pad + dp(48), top_inset + dp(34), tr.app_subtitle, fs_sub, false, palette::TEXT_TERTIARY);

    // Status Pill with smooth color interpolation
    let streaming = SHARED.running.load(Ordering::Relaxed);
    let muted = SHARED.muted.load(Ordering::Relaxed);
    let (alive, dtx, _, rtt_tenths, _, _) = read_telemetry_internal();
    let pill = UiRect::new(w - pad - dp(96), top_inset + dp(14), w - pad, top_inset + dp(44));
    let (p_bg, p_bd, p_dot, p_txt) = if streaming && muted {
        (palette::WARN_SOFT, palette::WARN_BORDER, palette::WARN, tr.mob_muted)
    } else if streaming && dtx {
        (palette::LIVE_SOFT, palette::LIVE_BORDER, palette::LIVE, tr.mob_quiet)
    } else if streaming {
        (palette::LIVE_SOFT, palette::LIVE_BORDER, palette::LIVE, tr.mob_live)
    } else {
        (palette::SUBTLE, palette::BORDER, palette::TEXT_TERTIARY, tr.mob_standby)
    };
    cv.fill_round_card(pill, p_bg, p_bd, dp(15) as f32);
    cv.fill_circle((pill.x0 + dp(14)) as f32, ((pill.y0 + pill.y1) / 2) as f32, dp(4) as f32, p_dot);
    cv.draw_text_centered_ttf(&mut ui.font, UiRect::new(pill.x0 + dp(16), pill.y0, pill.x1 - dp(4), pill.y1), p_txt, fs_sub, true, palette::TEXT_PRIMARY);

    // Directional smooth page entrance transition
    let enter_eased = ease_out_cubic(ui.anim.tab_enter);
    let dx = ((1.0 - enter_eased) * ui.anim.tab_dir * (dp(18) as f32)).round() as i32;
    let alpha = 0.25 + 0.75 * enter_eased;

    let mut y = top_inset + nav_h + dp(14);

    match ui.tab {
        MobileTab::Connect => {
            // Card 1: Animated Hero Start/Stop Orb + Smooth VU + Quick Action Row
            let hero_h = dp(254);
            let hero = UiRect::new(pad, y, w - pad, y + hero_h).offset(dx, 0);
            cv.fill_round_card_alpha(hero, palette::SURFACE, palette::BORDER, dp(radius::XL) as f32, alpha);

            let live_t = ui.anim.orb_live.value.clamp(0.0, 1.0);
            let mute_t = ui.anim.orb_muted.value.clamp(0.0, 1.0);
            let orb_sc = ui.anim.orb_scale.value.clamp(0.88, 1.04);

            let orb_cx = (w / 2 + dx) as f32;
            let orb_cy = (y + dp(66)) as f32;
            let orb_r = (dp(42) as f32) * orb_sc;

            let breath = if streaming { (0.5 + 0.5 * ui.anim.pulse_phase.sin()) * (dp(5) as f32) } else { 0.0 };
            let peak_boost = ui.anim.vu_level * (dp(9) as f32);

            let orb_col = palette::ACCENT.lerp(palette::LIVE, live_t).lerp(palette::WARN, mute_t);
            let inner_halo = palette::ACCENT_SOFT.lerp(palette::LIVE_SOFT, live_t).lerp(palette::WARN_SOFT, mute_t);
            let outer_halo = palette::ACCENT_GLOW.lerp(palette::LIVE_GLOW, live_t).lerp(palette::WARN_SOFT, mute_t);

            cv.fill_circle_alpha(orb_cx, orb_cy, orb_r + (dp(14) as f32) + breath + peak_boost, outer_halo, alpha);
            cv.fill_circle_alpha(orb_cx, orb_cy, orb_r + (dp(7) as f32) + breath * 0.5 + peak_boost * 0.5, inner_halo, alpha);
            cv.fill_circle_alpha(orb_cx, orb_cy, orb_r, orb_col, alpha);

            let icon_s = (dp(33) as f32 * orb_sc).round() as i32;
            let orb_icon_rc = UiRect::new(
                (orb_cx as i32) - icon_s / 2,
                (orb_cy as i32) - dp(27),
                (orb_cx as i32) + icon_s / 2,
                (orb_cy as i32) - dp(27) + icon_s,
            );
            cv.draw_beacon_mic(orb_icon_rc, palette::KNOB, alpha);

            let orb_lbl = if streaming && muted {
                tr.mob_orb_muted
            } else if streaming {
                tr.mob_orb_stop
            } else {
                tr.mob_orb_start
            };
            cv.draw_text_centered_ttf_alpha(
                &mut ui.font,
                UiRect::new((orb_cx - orb_r) as i32, (orb_cy as i32) + dp(8), (orb_cx + orb_r) as i32, (orb_cy as i32) + dp(28)),
                orb_lbl,
                dp(13) as u16,
                true,
                palette::KNOB,
                alpha,
            );
            let orb_rc = UiRect::new(
                (orb_cx - orb_r - dp(10) as f32) as i32,
                (orb_cy - orb_r - dp(10) as f32) as i32,
                (orb_cx + orb_r + dp(10) as f32) as i32,
                (orb_cy + orb_r + dp(10) as f32) as i32,
            );
            ui.zones.push((orb_rc, TouchAction::ToggleStream));

            let st_title = if !streaming {
                tr.mob_tap_start
            } else if muted {
                tr.mob_mic_muted
            } else if dtx {
                tr.mob_streaming_quiet
            } else {
                tr.mob_streaming
            };
            cv.draw_text_centered_ttf_alpha(&mut ui.font, UiRect::new(pad + dp(12) + dx, y + dp(119), w - pad - dp(12) + dx, y + dp(143)), st_title, fs_h2, true, palette::TEXT_PRIMARY, alpha);

            let telemetry_line = if streaming {
                let rtt_ms = (rtt_tenths as f32) / 10.0;
                let link = if alive {
                    if !ui.discovered_pc_name.is_empty() {
                        ui.discovered_pc_name.clone()
                    } else {
                        tr.mob_connected_pc.to_string()
                    }
                } else {
                    tr.mob_sending.to_string()
                };
                if rtt_ms > 0.0 {
                    format!("{link}  ·  {rtt_ms:.1} ms")
                } else {
                    link
                }
            } else {
                tr.mob_ready_sub.to_string()
            };
            cv.draw_text_centered_ttf_alpha(&mut ui.font, UiRect::new(pad + dp(12) + dx, y + dp(144), w - pad - dp(12) + dx, y + dp(164)), &telemetry_line, fs_sub, false, palette::TEXT_SECONDARY, alpha);

            // Smooth Animated VU Meter with Peak-Hold
            let vu_rc = UiRect::new(pad + dp(16), y + dp(172), w - pad - dp(16), y + dp(192)).offset(dx, 0);
            cv.fill_round_card_alpha(vu_rc, palette::WELL, palette::BORDER, dp(7) as f32, alpha);
            let segs = 30;
            let gap = dp(2).max(2);
            let seg_w = (((vu_rc.w() - dp(10)) / segs) - gap).max(3);
            let lit = (ui.anim.vu_level * (segs as f32)).round() as i32;
            let pk_idx = if ui.anim.vu_peak > 0.03 {
                ((ui.anim.vu_peak * (segs as f32)).round() as i32 - 1).clamp(0, segs - 1)
            } else {
                -1
            };
            for i in 0..segs {
                let sx = vu_rc.x0 + dp(5) + i * (seg_w + gap);
                let sr = UiRect::new(sx, vu_rc.y0 + dp(4), sx + seg_w, vu_rc.y1 - dp(4));
                let col = if i < lit || i == pk_idx {
                    if i > 25 { palette::DANGER } else if i > 20 { palette::WARN } else { palette::LIVE }
                } else {
                    palette::SUBTLE
                };
                cv.fill_round_card_alpha(sr, col, col, 2.5, alpha);
            }

            // Smart Action Row with Press Feedback
            let by = y + dp(202);
            let bh = dp(38);
            let mid = w / 2;
            let b_left = UiRect::new(pad + dp(16), by, mid - dp(5), by + bh).offset(dx, 0);
            let b_right = UiRect::new(mid + dp(5), by, w - pad - dp(16), by + bh).offset(dx, 0);
            let lp = ui.press_for(TouchAction::ToggleStream);
            let l_bg = if streaming {
                palette::DANGER_SOFT.lerp(palette::DANGER, lp * 0.25)
            } else {
                palette::ACCENT.lerp(palette::ACCENT_PRESSED, lp)
            };
            let l_bd = if streaming { palette::DANGER_BORDER } else { l_bg };
            cv.fill_round_card_alpha(b_left, l_bg, l_bd, dp(radius::MD) as f32, alpha);
            cv.draw_text_centered_ttf_alpha(&mut ui.font, b_left, if streaming { tr.mob_stop_mic } else { tr.mob_start_mic }, fs_body, true, palette::KNOB, alpha);
            ui.zones.push((b_left, TouchAction::ToggleStream));

            if streaming {
                let rp = ui.press_for(TouchAction::ToggleMute);
                cv.fill_round_card_alpha(
                    b_right,
                    if muted { palette::WARN_SOFT } else { palette::SUBTLE.lerp(palette::SUBTLE_PRESSED, rp) },
                    if muted { palette::WARN_BORDER } else { palette::BORDER },
                    dp(radius::MD) as f32,
                    alpha,
                );
                cv.draw_text_centered_ttf_alpha(&mut ui.font, b_right, if muted { tr.btn_unmute } else { tr.btn_mute }, fs_body, true, if muted { palette::WARN } else { palette::TEXT_PRIMARY }, alpha);
                ui.zones.push((b_right, TouchAction::ToggleMute));
            } else {
                let rp = ui.press_for(TouchAction::CycleMode);
                let mode_lbl = ui.mode_short_label();
                cv.fill_round_card_alpha(b_right, palette::SUBTLE.lerp(palette::SUBTLE_PRESSED, rp), palette::BORDER, dp(radius::MD) as f32, alpha);
                cv.draw_text_centered_ttf_alpha(&mut ui.font, b_right, mode_lbl, fs_sub, true, palette::TEXT_PRIMARY, alpha);
                ui.zones.push((b_right, TouchAction::CycleMode));
            }

            y += hero_h + dp(14);

            // Card 2: Target Computer + Smooth Animated Keypad Drawer
            let kp_t = if ui.keypad == KeypadTarget::PcAddr || ui.last_keypad == KeypadTarget::PcAddr {
                ui.anim.keypad_anim.value.clamp(0.0, 1.0)
            } else {
                0.0
            };
            let pc_card_h = dp(142) + ((dp(134) as f32) * kp_t).round() as i32;
            let pcard = UiRect::new(pad, y, w - pad, (y + pc_card_h).min(bbar_y0 - dp(10))).offset(dx, 0);
            cv.fill_round_card_alpha(pcard, palette::SURFACE, palette::BORDER, dp(radius::LG) as f32, alpha);
            cv.draw_text_ttf_alpha(&mut ui.font, pad + dp(16) + dx, y + dp(13), w - pad - dp(16), tr.mob_target_pc, fs_h2, true, palette::TEXT_PRIMARY, alpha);

            if let Some(dip) = ui.discovered_ip {
                let db = UiRect::new(pad + dp(16), y + dp(42), w - pad - dp(16), y + dp(80)).offset(dx, 0);
                let dp_p = ui.press_for(TouchAction::ConnectDiscovered);
                cv.fill_round_card_alpha(db, palette::LIVE_SOFT.lerp(palette::LIVE, dp_p * 0.15), palette::LIVE_BORDER, dp(radius::MD) as f32, alpha);
                let host_tag = if !ui.discovered_pc_name.is_empty() {
                    if ui.lang() == Lang::Ko {
                        format!("{} {}  ·  {dip}", ui.discovered_pc_name, tr.mob_connect_to)
                    } else {
                        format!("{} {}  ·  {dip}", tr.mob_connect_to, ui.discovered_pc_name)
                    }
                } else {
                    format!("{}  ·  {dip}:{}", tr.mob_connect_to, ui.discovered_port)
                };
                cv.fill_circle_alpha((db.x0 + dp(16)) as f32, ((db.y0 + db.y1) / 2) as f32, dp(4) as f32, palette::LIVE, alpha);
                cv.draw_text_centered_ttf_alpha(&mut ui.font, UiRect::new(db.x0 + dp(16), db.y0, db.x1 - dp(6), db.y1), &host_tag, fs_body, true, palette::TEXT_PRIMARY, alpha);
                ui.zones.push((db, TouchAction::ConnectDiscovered));
            } else {
                cv.draw_text_ttf_alpha(&mut ui.font, pad + dp(16) + dx, y + dp(50), w - pad - dp(16), tr.mob_listening_pc, fs_sub, false, palette::TEXT_SECONDARY, alpha);
            }

            let ip_y = y + dp(90);
            let k_btn_w = dp(82);
            let ip_box = UiRect::new(pad + dp(16), ip_y, w - pad - dp(24) - k_btn_w, ip_y + dp(40)).offset(dx, 0);
            let k_btn = UiRect::new(ip_box.x1 + dp(8), ip_y, w - pad - dp(16) + dx, ip_y + dp(40));
            let kp_open = ui.keypad == KeypadTarget::PcAddr;
            cv.fill_round_card_alpha(ip_box, palette::WELL, if kp_open { palette::ACCENT } else { palette::BORDER }, dp(radius::MD) as f32, alpha);
            let disp = if ui.addr_input.is_empty() { tr.mob_ip_placeholder } else { ui.addr_input.as_str() };
            cv.draw_text_ttf_alpha(&mut ui.font, ip_box.x0 + dp(12), ip_box.y0 + dp(11), ip_box.x1 - dp(8), disp, fs_body, false, if ui.addr_input.is_empty() { palette::TEXT_TERTIARY } else { palette::TEXT_PRIMARY }, alpha);
            cv.fill_round_card_alpha(k_btn, if kp_open { palette::ACCENT } else { palette::SUBTLE }, if kp_open { palette::ACCENT } else { palette::BORDER }, dp(radius::MD) as f32, alpha);
            cv.draw_text_centered_ttf_alpha(&mut ui.font, k_btn, if kp_open { tr.btn_done } else { tr.btn_keypad }, fs_sub, true, palette::KNOB, alpha);
            let kp_act = if kp_open { TouchAction::CloseKeypad } else { TouchAction::OpenKeypad(KeypadTarget::PcAddr) };
            ui.zones.push((ip_box, kp_act));
            ui.zones.push((k_btn, kp_act));

            if kp_t > 0.15 {
                let kh = ((dp(126) as f32) * kp_t).round() as i32;
                draw_touch_keypad(&mut cv, ui, pad + dp(16) + dx, ip_y + dp(48), w - pad * 2 - dp(32), kh, dp(6), fs_body, kp_t * alpha);
            }

            if kp_t < 0.85 {
                y += pc_card_h + dp(14);
                let rem = bbar_y0 - y - dp(12);
                let card_a = (1.0 - kp_t * 1.4).clamp(0.0, 1.0) * alpha;
                if rem >= dp(86) && card_a > 0.05 {
                    let icard = UiRect::new(pad, y, w - pad, y + dp(104).min(rem)).offset(dx, 0);
                    cv.fill_round_card_alpha(icard, palette::SURFACE, palette::BORDER, dp(radius::LG) as f32, card_a);
                    cv.draw_text_ttf_alpha(&mut ui.font, pad + dp(16) + dx, y + dp(12), w - pad - dp(16), tr.mob_this_phone_ip, fs_h2, true, palette::TEXT_PRIMARY, card_a);
                    if ui.phone_ips.is_empty() {
                        cv.draw_text_ttf_alpha(&mut ui.font, pad + dp(16) + dx, y + dp(44), w - pad - dp(16), tr.mob_no_network, fs_body, false, palette::TEXT_SECONDARY, card_a);
                    } else {
                        let count = ui.phone_ips.len().min(2);
                        let chip_gap = dp(8);
                        let chip_w = (w - pad * 2 - dp(32) - chip_gap * ((count as i32) - 1)) / (count as i32);
                        for (idx, (k, ip)) in ui.phone_ips.iter().take(2).enumerate() {
                            let cx0 = pad + dp(16) + (idx as i32) * (chip_w + chip_gap) + dx;
                            let chip = UiRect::new(cx0, y + dp(40), cx0 + chip_w, y + dp(70));
                            cv.fill_round_card_alpha(chip, palette::WELL, palette::BORDER, dp(radius::SM) as f32, card_a);
                            cv.draw_text_centered_ttf_alpha(&mut ui.font, chip, &format!("{k}  ·  {ip}"), fs_sub, true, palette::LIVE_TEXT, card_a);
                        }
                        cv.draw_text_ttf_alpha(&mut ui.font, pad + dp(16) + dx, y + dp(78), w - pad - dp(16), tr.mob_phone_ip_hint, fs_sub, false, palette::TEXT_TERTIARY, card_a);
                    }
                }
            }
        }

        MobileTab::Audio => {
            // Card 1: Sound Quality Profiles with Spring Radio Indicators
            let c1_h = dp(214);
            cv.fill_round_card_alpha(UiRect::new(pad, y, w - pad, y + c1_h).offset(dx, 0), palette::SURFACE, palette::BORDER, dp(radius::LG) as f32, alpha);
            cv.draw_text_ttf_alpha(&mut ui.font, pad + dp(16) + dx, y + dp(14), w - pad - dp(16), tr.mob_sound_quality, fs_h2, true, palette::TEXT_PRIMARY, alpha);

            let modes = [
                (0, tr.mob_mode_eco, tr.mob_mode_eco_sub),
                (1, tr.mob_mode_bal, tr.mob_mode_bal_sub),
                (2, tr.mob_mode_low, tr.mob_mode_low_sub),
            ];
            for (idx, (mv, title, sub)) in modes.iter().enumerate() {
                let my = y + dp(46) + (idx as i32) * dp(54);
                let rc = UiRect::new(pad + dp(16), my, w - pad - dp(16), my + dp(46)).offset(dx, 0);
                let rt = ui.anim.radio_anim[idx].value.clamp(0.0, 1.0);
                let bg = palette::SUBTLE.lerp(palette::ACCENT_SOFT, rt);
                let bd = palette::BORDER.lerp(palette::ACCENT_BORDER, rt);
                cv.fill_round_card_alpha(rc, bg, bd, dp(radius::MD) as f32, alpha);
                let max_tx = rc.x1 - dp(40);
                cv.draw_text_ttf_alpha(&mut ui.font, rc.x0 + dp(14), rc.y0 + dp(6), max_tx, title, fs_body, true, palette::TEXT_PRIMARY, alpha);
                cv.draw_text_ttf_alpha(&mut ui.font, rc.x0 + dp(14), rc.y0 + dp(25), max_tx, sub, fs_sub, false, palette::TEXT_SECONDARY, alpha);
                cv.draw_radio_dot((rc.x1 - dp(20)) as f32, ((rc.y0 + rc.y1) / 2) as f32, dp(8) as f32, rt, alpha);
                ui.zones.push((rc, TouchAction::SetPowerMode(*mv)));
            }
            y += c1_h + dp(14);

            // Card 2: Gain & Noise Gate Sliders with Drag Halos
            let c2_h = dp(188);
            cv.fill_round_card_alpha(UiRect::new(pad, y, w - pad, y + c2_h).offset(dx, 0), palette::SURFACE, palette::BORDER, dp(radius::LG) as f32, alpha);
            cv.draw_text_ttf_alpha(&mut ui.font, pad + dp(16) + dx, y + dp(14), w - pad - dp(16), &format!("{}:  {}%", tr.mob_mic_gain, ui.gain_pct), fs_body, true, palette::TEXT_PRIMARY, alpha);
            let vol_rc = UiRect::new(pad + dp(16), y + dp(38), w - pad - dp(16), y + dp(70)).offset(dx, 0);
            ui.vol_rect = vol_rc;
            let vol_halo = if ui.dragging == DragSlider::Volume { ui.anim.drag_halo.value } else { 0.0 };
            cv.slider(vol_rc, ((ui.gain_pct - 25) as f32) / 275.0, palette::ACCENT, vol_halo, alpha);
            ui.zones.push((vol_rc, TouchAction::Drag(DragSlider::Volume)));
            let w_300 = ui.font.as_mut().map(|f| f.measure_width("300%", fs_sub, false)).unwrap_or(dp(34));
            cv.draw_text_ttf_alpha(&mut ui.font, pad + dp(16) + dx, y + dp(72), w - pad, "25%", fs_sub, false, palette::TEXT_TERTIARY, alpha);
            cv.draw_text_ttf_alpha(&mut ui.font, w - pad - dp(16) - w_300 + dx, y + dp(72), w - pad + dx, "300%", fs_sub, false, palette::TEXT_TERTIARY, alpha);

            let gate_pct = (ui.gate_peak * 100 + 750) / 1500;
            let gate_lbl = if ui.gate_peak == 0 {
                format!("{}:  {}", tr.mob_noise_gate, tr.label_off)
            } else {
                format!("{}:  {gate_pct}%", tr.mob_noise_gate)
            };
            cv.draw_text_ttf_alpha(&mut ui.font, pad + dp(16) + dx, y + dp(100), w - pad - dp(16), &gate_lbl, fs_body, true, palette::TEXT_PRIMARY, alpha);
            let gate_rc = UiRect::new(pad + dp(16), y + dp(124), w - pad - dp(16), y + dp(156)).offset(dx, 0);
            ui.gate_rect = gate_rc;
            let gate_halo = if ui.dragging == DragSlider::Gate { ui.anim.drag_halo.value } else { 0.0 };
            cv.slider(gate_rc, (ui.gate_peak as f32) / 1500.0, palette::LIVE, gate_halo, alpha);
            ui.zones.push((gate_rc, TouchAction::Drag(DragSlider::Gate)));
            let w_hi = ui.font.as_mut().map(|f| f.measure_width(tr.label_high, fs_sub, false)).unwrap_or(dp(30));
            cv.draw_text_ttf_alpha(&mut ui.font, pad + dp(16) + dx, y + dp(158), w - pad, tr.label_off, fs_sub, false, palette::TEXT_TERTIARY, alpha);
            cv.draw_text_ttf_alpha(&mut ui.font, w - pad - dp(16) - w_hi + dx, y + dp(158), w - pad + dx, tr.label_high, fs_sub, false, palette::TEXT_TERTIARY, alpha);
            y += c2_h + dp(14);

            // Card 3: Audio Switches with Spring Animation
            let c3_h = dp(136);
            cv.fill_round_card_alpha(UiRect::new(pad, y, w - pad, y + c3_h).offset(dx, 0), palette::SURFACE, palette::BORDER, dp(radius::LG) as f32, alpha);
            let dsp_pos = ui.anim.sw_dsp.value;
            let dtx_pos = ui.anim.sw_dtx.value;
            draw_mobile_toggle_row(&mut cv, ui, pad + dp(16) + dx, y + dp(14), w - pad * 2 - dp(32), dp(48), tr.mob_voice_ns, tr.mob_voice_ns_sub, dsp_pos, TouchAction::ToggleVoiceDsp, fs_body, fs_sub, alpha);
            cv.draw_divider(pad + dp(16) + dx, w - pad - dp(16) + dx, y + dp(68), palette::DIVIDER);
            draw_mobile_toggle_row(&mut cv, ui, pad + dp(16) + dx, y + dp(76), w - pad * 2 - dp(32), dp(48), tr.mob_pause_silence, tr.mob_pause_silence_sub, dtx_pos, TouchAction::ToggleDtxSleep, fs_body, fs_sub, alpha);
        }

        MobileTab::Settings => {
            // Card 1: Preferences + Gliding Language Segmented Pill
            let c1_h = dp(264);
            cv.fill_round_card_alpha(UiRect::new(pad, y, w - pad, y + c1_h).offset(dx, 0), palette::SURFACE, palette::BORDER, dp(radius::LG) as f32, alpha);
            cv.draw_text_ttf_alpha(&mut ui.font, pad + dp(16) + dx, y + dp(14), w - pad - dp(16), tr.mob_preferences, fs_h2, true, palette::TEXT_PRIMARY, alpha);

            let p_auto = ui.anim.sw_autostart.value;
            let p_acc = ui.anim.sw_autoaccept.value;
            let p_wl = ui.anim.sw_wakelock.value;
            draw_mobile_toggle_row(&mut cv, ui, pad + dp(16) + dx, y + dp(46), w - pad * 2 - dp(32), dp(46), tr.mob_auto_start, tr.mob_auto_start_sub, p_auto, TouchAction::ToggleAutoStart, fs_body, fs_sub, alpha);
            cv.draw_divider(pad + dp(16) + dx, w - pad - dp(16) + dx, y + dp(97), palette::DIVIDER);
            draw_mobile_toggle_row(&mut cv, ui, pad + dp(16) + dx, y + dp(102), w - pad * 2 - dp(32), dp(46), tr.mob_allow_pc, tr.mob_allow_pc_sub, p_acc, TouchAction::ToggleAutoAccept, fs_body, fs_sub, alpha);
            cv.draw_divider(pad + dp(16) + dx, w - pad - dp(16) + dx, y + dp(153), palette::DIVIDER);
            draw_mobile_toggle_row(&mut cv, ui, pad + dp(16) + dx, y + dp(158), w - pad * 2 - dp(32), dp(46), tr.mob_screen_off, tr.mob_screen_off_sub, p_wl, TouchAction::ToggleWakeLock, fs_body, fs_sub, alpha);

            // Gliding 3-way Language Switcher (Auto | 한국어 | English)
            cv.draw_divider(pad + dp(16) + dx, w - pad - dp(16) + dx, y + dp(209), palette::DIVIDER);
            let ly = y + dp(218);
            cv.draw_text_ttf_alpha(&mut ui.font, pad + dp(16) + dx, ly + dp(7), pad + dp(116) + dx, tr.lang_section, fs_body, true, palette::TEXT_PRIMARY, alpha);

            let l_seg = UiRect::new(w - pad - dp(214), ly, w - pad - dp(16), ly + dp(34)).offset(dx, 0);
            let l_pad = dp(3);
            let l_item_w = (l_seg.w() - l_pad * 2) / 3;
            cv.fill_round_card_alpha(l_seg, palette::WELL, palette::BORDER, dp(radius::SM) as f32, alpha);
            let l_px = l_seg.x0 + l_pad + (ui.anim.lang_pill.value * (l_item_w as f32)).round() as i32;
            cv.fill_round_card_alpha(
                UiRect::new(l_px, l_seg.y0 + l_pad, l_px + l_item_w, l_seg.y1 - l_pad),
                palette::ACCENT_SOFT,
                palette::ACCENT_BORDER,
                dp(6) as f32,
                alpha,
            );
            let langs = [
                (LangPref::Auto, tr.lang_auto),
                (LangPref::Ko, tr.lang_ko),
                (LangPref::En, tr.lang_en),
            ];
            for (i, (pref, lbl)) in langs.iter().enumerate() {
                let bx = l_seg.x0 + l_pad + (i as i32) * l_item_w;
                let rc = UiRect::new(bx, l_seg.y0 + l_pad, bx + l_item_w, l_seg.y1 - l_pad);
                let active = ui.lang_pref == *pref;
                cv.draw_text_centered_ttf_alpha(&mut ui.font, rc, lbl, fs_sub, active, if active { palette::TEXT_PRIMARY } else { palette::TEXT_SECONDARY }, alpha);
                ui.zones.push((rc, TouchAction::SetLangPref(*pref)));
            }
            y += c1_h + dp(14);

            // Card 2: Security & Background with Animated Keypad Drawer
            let kp_t = if ui.keypad == KeypadTarget::Pin || ui.last_keypad == KeypadTarget::Pin {
                ui.anim.keypad_anim.value.clamp(0.0, 1.0)
            } else {
                0.0
            };
            let pin_open = ui.keypad == KeypadTarget::Pin;
            let c2_h = dp(164) + ((dp(118) as f32) * kp_t).round() as i32;
            cv.fill_round_card_alpha(UiRect::new(pad, y, w - pad, (y + c2_h).min(bbar_y0 - dp(10))).offset(dx, 0), palette::SURFACE, palette::BORDER, dp(radius::LG) as f32, alpha);
            cv.draw_text_ttf_alpha(&mut ui.font, pad + dp(16) + dx, y + dp(14), w - pad - dp(16), tr.mob_sec_bg, fs_h2, true, palette::TEXT_PRIMARY, alpha);

            let pin_box = UiRect::new(pad + dp(16), y + dp(46), w - pad - dp(104), y + dp(86)).offset(dx, 0);
            let pin_btn = UiRect::new(pin_box.x1 + dp(8), y + dp(46), w - pad - dp(16) + dx, y + dp(86));
            cv.fill_round_card_alpha(pin_box, palette::WELL, if pin_open { palette::ACCENT } else { palette::BORDER }, dp(radius::MD) as f32, alpha);
            let p_str = if ui.pin_input.is_empty() || ui.pin_input == "0" { tr.mob_pin_disabled } else { ui.pin_input.as_str() };
            cv.draw_text_ttf_alpha(&mut ui.font, pin_box.x0 + dp(12), pin_box.y0 + dp(11), pin_box.x1 - dp(8), p_str, fs_body, false, if ui.pin_input.is_empty() { palette::TEXT_TERTIARY } else { palette::TEXT_PRIMARY }, alpha);
            cv.fill_round_card_alpha(pin_btn, if pin_open { palette::ACCENT } else { palette::SUBTLE }, if pin_open { palette::ACCENT } else { palette::BORDER }, dp(radius::MD) as f32, alpha);
            cv.draw_text_centered_ttf_alpha(&mut ui.font, pin_btn, if pin_open { tr.btn_save } else { tr.mob_edit_pin }, fs_sub, true, palette::KNOB, alpha);
            let p_act = if pin_open { TouchAction::CloseKeypad } else { TouchAction::OpenKeypad(KeypadTarget::Pin) };
            ui.zones.push((pin_box, p_act));
            ui.zones.push((pin_btn, p_act));

            if kp_t > 0.15 {
                let kh = ((dp(126) as f32) * kp_t).round() as i32;
                draw_touch_keypad(&mut cv, ui, pad + dp(16) + dx, y + dp(94), w - pad * 2 - dp(32), kh, dp(6), fs_body, kp_t * alpha);
            } else {
                let bat_rc = UiRect::new(pad + dp(16), y + dp(104), w - pad - dp(16), y + dp(148)).offset(dx, 0);
                cv.fill_round_card_alpha(
                    bat_rc,
                    if ui.battery_ok { palette::LIVE_SOFT } else { palette::SUBTLE },
                    if ui.battery_ok { palette::LIVE_BORDER } else { palette::WARN_BORDER },
                    dp(radius::MD) as f32,
                    alpha,
                );
                cv.draw_text_centered_ttf_alpha(&mut ui.font, bat_rc, if ui.battery_ok { tr.mob_bat_ok } else { tr.mob_bat_req }, fs_body, true, palette::TEXT_PRIMARY, alpha);
                ui.zones.push((bat_rc, TouchAction::RequestBatteryUnrestricted));
            }

            // Quiet Version-Only Footer (zero engineering jargon)
            let ver_y = bbar_y0 - dp(34);
            if ver_y > y + c2_h + dp(8) {
                cv.draw_text_centered_ttf_alpha(
                    &mut ui.font,
                    UiRect::new(pad + dx, ver_y, w - pad + dx, ver_y + dp(22)),
                    concat!("MicPhone v", env!("CARGO_PKG_VERSION")),
                    fs_sub,
                    false,
                    palette::TEXT_TERTIARY,
                    alpha,
                );
            }
        }
    }

    // Smoothly Sliding Toast Banner
    let toast_t = ui.anim.toast_anim.value.clamp(0.0, 1.0);
    if toast_t > 0.02 && !ui.toast_msg.is_empty() {
        let slide = ((1.0 - toast_t) * (dp(22) as f32)).round() as i32;
        let trc = UiRect::new(pad + dp(16), bbar_y0 - dp(44) + slide, w - pad - dp(16), bbar_y0 - dp(10) + slide);
        cv.fill_round_card_alpha(trc, palette::ACCENT_SOFT, palette::ACCENT_BORDER, dp(radius::MD) as f32, toast_t);
        cv.draw_text_centered_ttf_alpha(&mut ui.font, trc, &ui.toast_msg, fs_sub, true, palette::TEXT_PRIMARY, toast_t);
    }

    // Bottom Navigation Bar with Spring-Gliding Active Pill & Vector Icons
    cv.fill_rect(UiRect::new(0, bbar_y0, w, h), palette::CHROME);
    cv.fill_rect(UiRect::new(0, bbar_y0, w, bbar_y0 + 2), palette::BORDER);

    let btabs = [
        (MobileTab::Connect, tr.tab_connect, 0u8),
        (MobileTab::Audio, tr.tab_audio, 1u8),
        (MobileTab::Settings, tr.tab_settings, 2u8),
    ];
    let col_w = (w - pad * 2) / 3;
    let glide_x = pad + (ui.anim.tab_pill.value * (col_w as f32)).round() as i32;
    let glide_rc = UiRect::new(glide_x + dp(5), bbar_y0 + dp(8), glide_x + col_w - dp(5), bbar_y0 + bbar_h - dp(8));
    cv.fill_round_card(glide_rc, palette::ACCENT_SOFT, palette::ACCENT_BORDER, dp(13) as f32);

    for (idx, (t, lbl, icon_kind)) in btabs.iter().enumerate() {
        let bx = pad + (idx as i32) * col_w;
        let rc = UiRect::new(bx + dp(5), bbar_y0 + dp(8), bx + col_w - dp(5), bbar_y0 + bbar_h - dp(8));
        let proximity = (1.0 - (ui.anim.tab_pill.value - (idx as f32)).abs()).clamp(0.0, 1.0);
        let col = palette::TEXT_TERTIARY.lerp(palette::TEXT_PRIMARY, proximity);
        let ic_sz = dp(20);
        let ic_cx = (rc.x0 + rc.x1) / 2;
        let ic_rc = UiRect::new(ic_cx - ic_sz / 2, rc.y0 + dp(6), ic_cx + ic_sz / 2, rc.y0 + dp(6) + ic_sz);
        cv.draw_tab_icon(ic_rc, *icon_kind, col);
        cv.draw_text_centered_ttf(&mut ui.font, UiRect::new(rc.x0, rc.y0 + dp(28), rc.x1, rc.y1 - dp(4)), lbl, fs_sub, proximity > 0.5, col);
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
    anim_pos: f32,
    act: TouchAction,
    fs_body: u16,
    fs_sub: u16,
    alpha: f32,
) {
    let sw_w = (h * 11) / 10;
    let sw_h = (h * 6) / 10;
    let sw_rc = UiRect::new(x + w - sw_w, y + (h - sw_h) / 2, x + w, y + (h + sw_h) / 2);
    let max_text_x = sw_rc.x0 - 16;
    cv.draw_text_ttf_alpha(&mut ui.font, x, y + 4, max_text_x, title, fs_body, true, palette::TEXT_PRIMARY, alpha);
    cv.draw_text_ttf_alpha(&mut ui.font, x, y + (h / 2) + 2, max_text_x, sub, fs_sub, false, palette::TEXT_SECONDARY, alpha);
    cv.toggle_switch(sw_rc, anim_pos, alpha);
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
    alpha: f32,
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
                palette::ACCENT.lerp(palette::ACCENT_PRESSED, prs)
            } else {
                palette::SUBTLE.lerp(palette::SUBTLE_PRESSED, prs)
            };
            cv.fill_round_card_alpha(krc, bg, if is_ok { bg } else { palette::BORDER }, (kh as f32) * 0.28, alpha);
            cv.draw_text_centered_ttf_alpha(&mut ui.font, krc, lbl, fs, true, palette::TEXT_PRIMARY, alpha);
            if alpha > 0.5 {
                ui.zones.push((krc, *act));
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

unsafe fn start_stream_with_ui(ui: &AppUiModel, ip: Ipv4Addr, port: u16) {
    if !os_ensure_mic_permission() {
        return;
    }
    if ui.use_wakelock {
        os_set_wakelock(true);
    }
    set_dtx_enabled_internal(ui.dtx_enabled);
    if start_engine(ip, port, ui.pin_u32(), PowerMode::from_i32(ui.power_mode), ui.voice_dsp).is_err() {
        os_set_wakelock(false);
    }
}

unsafe fn handle_touch_down(x: i32, y: i32, ui: &mut AppUiModel) {
    let hit = ui.zones.iter().find(|(rc, _)| rc.contains(x, y)).map(|(_, a)| *a);
    let Some(act) = hit else { return; };

    ui.pressed = Some(act);
    ui.anim.press_anim.set_target(1.0);
    if act == TouchAction::ToggleStream {
        ui.anim.orb_scale.set_target(0.92);
    }

    let tr = ui.tr();
    match act {
        TouchAction::Tab(t) => {
            if ui.tab != t {
                ui.anim.tab_dir = if t.index() > ui.tab.index() { 1.0 } else { -1.0 };
                ui.tab = t;
                ui.anim.tab_pill.set_target(t.index());
                ui.anim.tab_enter = 0.0;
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
            } else if let Some((ip, port)) = ui.parse_addr() {
                start_stream_with_ui(ui, ip, port);
            } else {
                ui.keypad = KeypadTarget::PcAddr;
                ui.last_keypad = KeypadTarget::PcAddr;
                ui.anim.keypad_anim.set_target(1.0);
            }
        }
        TouchAction::ToggleMute => {
            let next = !SHARED.muted.load(Ordering::Relaxed);
            set_muted_internal(next);
            ui.show_toast(if next { tr.mob_toast_muted } else { tr.mob_toast_unmuted });
        }
        TouchAction::CycleMode => {
            ui.power_mode = (ui.power_mode + 1) % 3;
            for i in 0..3 {
                ui.anim.radio_anim[i].set_target(if ui.power_mode as usize == i { 1.0 } else { 0.0 });
            }
            ui.save();
            ui.show_toast(ui.mode_short_label());
        }
        TouchAction::ConnectDiscovered => {
            if let Some(ip) = ui.discovered_ip {
                ui.addr_input = format!("{ip}:{}", ui.discovered_port);
                ui.save();
                start_stream_with_ui(ui, ip, ui.discovered_port);
                ui.show_toast(tr.mob_toast_connecting);
            }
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
            ui.save();
            start_discovery_internal(ui.pin_u32());
            if prev == KeypadTarget::Pin {
                ui.show_toast(if ui.pin_u32() > 0 { tr.mob_toast_pin_saved } else { tr.mob_toast_pin_off });
            } else if prev == KeypadTarget::PcAddr {
                ui.show_toast(tr.mob_toast_addr_saved);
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
            ui.anim.drag_halo.set_target(1.0);
            apply_mobile_slider(ui, which, x);
        }
        TouchAction::SetPowerMode(m) => {
            ui.power_mode = m;
            for i in 0..3 {
                ui.anim.radio_anim[i].set_target(if m as usize == i { 1.0 } else { 0.0 });
            }
            ui.save();
        }
        TouchAction::ToggleVoiceDsp => {
            ui.voice_dsp = !ui.voice_dsp;
            ui.anim.sw_dsp.set_target(if ui.voice_dsp { 1.0 } else { 0.0 });
            ui.save();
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
    let mut animating = false;

    loop {
        if ui.auto_start_on_launch && !ui.did_auto_start {
            ui.did_auto_start = true;
            if let Some((ip, port)) = ui.parse_addr() {
                start_stream_with_ui(&ui, ip, port);
                dirty = true;
            }
        }

        // Dynamic Vsync pacing: -1 (0% CPU) when background/off, 16 ms (60 FPS) while animating/live, 500 ms standby
        let timeout_ms = if !visible || cur_win.is_null() {
            -1
        } else if dirty {
            0
        } else if animating || SHARED.running.load(Ordering::Relaxed) {
            16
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
                        AMOTION_EVENT_ACTION_UP | AMOTION_EVENT_ACTION_CANCEL => {
                            ui.pressed = None;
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

        let (_, _, remote_stop, _, _, _) = read_telemetry_internal();
        if remote_stop && SHARED.running.load(Ordering::Relaxed) {
            stop_engine();
            os_set_wakelock(false);
            dirty = true;
        }

        if visible && !cur_win.is_null() {
            animating = ui.step_animations();
            if dirty || animating || SHARED.running.load(Ordering::Relaxed) {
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
                .name("micphone-ui".into())
                .spawn(move || native_event_loop(read_fd))
                .ok();
        }
    } else {
        post_cmd(AppCmd::Start);
    }
}
