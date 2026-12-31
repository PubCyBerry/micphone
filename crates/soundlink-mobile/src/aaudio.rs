//! Raw C FFI bindings to Android 13+ (API 33+) NDK `libaaudio.so`.
//!
//! Captures hardware `i16` mono audio directly into a native C callback without
//! any Java or Kotlin anywhere in the process.

#![cfg(target_os = "android")]
#![allow(non_camel_case_types, dead_code)]

use core::ffi::c_void;

pub type AAudioStream = c_void;
pub type AAudioStreamBuilder = c_void;
pub type aaudio_result_t = i32;
pub type aaudio_data_callback_result_t = i32;

pub const AAUDIO_OK: aaudio_result_t = 0;
pub const AAUDIO_DIRECTION_INPUT: i32 = 1;
pub const AAUDIO_FORMAT_PCM_I16: i32 = 1;
pub const AAUDIO_SHARING_MODE_SHARED: i32 = 0;

pub const AAUDIO_PERFORMANCE_MODE_NONE: i32 = 10;
pub const AAUDIO_PERFORMANCE_MODE_POWER_SAVING: i32 = 11;
pub const AAUDIO_PERFORMANCE_MODE_LOW_LATENCY: i32 = 12;

pub const AAUDIO_USAGE_VOICE_COMMUNICATION: i32 = 2;
pub const AAUDIO_CONTENT_TYPE_SPEECH: i32 = 1;
pub const AAUDIO_SPATIALIZATION_BEHAVIOR_NEVER: i32 = 2; // API 32+ (Android 13+ guaranteed)

pub const AAUDIO_INPUT_PRESET_VOICE_RECOGNITION: i32 = 6;
pub const AAUDIO_INPUT_PRESET_VOICE_COMMUNICATION: i32 = 7;
pub const AAUDIO_INPUT_PRESET_UNPROCESSED: i32 = 9;

pub const AAUDIO_CALLBACK_RESULT_CONTINUE: aaudio_data_callback_result_t = 0;
pub const AAUDIO_CALLBACK_RESULT_STOP: aaudio_data_callback_result_t = 1;

pub type AAudioStream_dataCallback = unsafe extern "C" fn(
    stream: *mut AAudioStream,
    user_data: *mut c_void,
    audio_data: *mut c_void,
    num_frames: i32,
) -> aaudio_data_callback_result_t;

pub type AAudioStream_errorCallback = unsafe extern "C" fn(
    stream: *mut AAudioStream,
    user_data: *mut c_void,
    error: aaudio_result_t,
);

#[link(name = "aaudio")]
extern "C" {
    pub fn AAudio_createStreamBuilder(builder: *mut *mut AAudioStreamBuilder) -> aaudio_result_t;
    pub fn AAudioStreamBuilder_delete(builder: *mut AAudioStreamBuilder) -> aaudio_result_t;

    // Android 12/13+ attribution & spatialization controls
    pub fn AAudioStreamBuilder_setPackageName(
        builder: *mut AAudioStreamBuilder,
        package_name: *const u8,
    );
    pub fn AAudioStreamBuilder_setUsage(builder: *mut AAudioStreamBuilder, usage: i32);
    pub fn AAudioStreamBuilder_setContentType(builder: *mut AAudioStreamBuilder, content_type: i32);
    pub fn AAudioStreamBuilder_setSpatializationBehavior(
        builder: *mut AAudioStreamBuilder,
        spatialization_behavior: i32,
    );
    pub fn AAudioStreamBuilder_setPrivacySensitive(
        builder: *mut AAudioStreamBuilder,
        privacy_sensitive: bool,
    );

    pub fn AAudioStreamBuilder_setDirection(builder: *mut AAudioStreamBuilder, direction: i32);
    pub fn AAudioStreamBuilder_setSharingMode(builder: *mut AAudioStreamBuilder, sharing_mode: i32);
    pub fn AAudioStreamBuilder_setSampleRate(builder: *mut AAudioStreamBuilder, sample_rate: i32);
    pub fn AAudioStreamBuilder_setChannelCount(builder: *mut AAudioStreamBuilder, channel_count: i32);
    pub fn AAudioStreamBuilder_setFormat(builder: *mut AAudioStreamBuilder, format: i32);
    pub fn AAudioStreamBuilder_setPerformanceMode(builder: *mut AAudioStreamBuilder, mode: i32);
    pub fn AAudioStreamBuilder_setInputPreset(builder: *mut AAudioStreamBuilder, preset: i32);
    pub fn AAudioStreamBuilder_setFramesPerDataCallback(
        builder: *mut AAudioStreamBuilder,
        num_frames: i32,
    );
    pub fn AAudioStreamBuilder_setDataCallback(
        builder: *mut AAudioStreamBuilder,
        callback: AAudioStream_dataCallback,
        user_data: *mut c_void,
    );
    pub fn AAudioStreamBuilder_setErrorCallback(
        builder: *mut AAudioStreamBuilder,
        callback: AAudioStream_errorCallback,
        user_data: *mut c_void,
    );
    pub fn AAudioStreamBuilder_openStream(
        builder: *mut AAudioStreamBuilder,
        stream: *mut *mut AAudioStream,
    ) -> aaudio_result_t;

    pub fn AAudioStream_requestStart(stream: *mut AAudioStream) -> aaudio_result_t;
    pub fn AAudioStream_requestStop(stream: *mut AAudioStream) -> aaudio_result_t;
    pub fn AAudioStream_close(stream: *mut AAudioStream) -> aaudio_result_t;
    pub fn AAudioStream_getSampleRate(stream: *mut AAudioStream) -> i32;
    pub fn AAudioStream_getFramesRead(stream: *mut AAudioStream) -> i64;
    pub fn AAudioStream_getTimestamp(
        stream: *mut AAudioStream,
        clock: i32,
        frame: *mut i64,
        time_ns: *mut i64,
    ) -> aaudio_result_t;
}

pub const CLOCK_MONOTONIC: i32 = 1;

/// The clock of the time stamps of a stream.
pub fn monotonic_ns() -> i64 {
    #[repr(C)]
    struct Timespec {
        seconds: i64,
        nanoseconds: i64,
    }
    extern "C" {
        fn clock_gettime(clock: i32, time: *mut Timespec) -> i32;
    }
    let mut now = Timespec { seconds: 0, nanoseconds: 0 };
    unsafe { clock_gettime(CLOCK_MONOTONIC, &mut now) };
    now.seconds * 1_000_000_000 + now.nanoseconds
}
