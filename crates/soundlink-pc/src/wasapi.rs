//! Zero-dependency Windows WASAPI COM audio engine & virtual microphone discovery.
//!
//! Calls `ole32.dll` / `mmdevapi.dll` / `avrt.dll` directly via raw COM vtables:
//! - Event-driven shared-mode 48 kHz IEEE Float32 streaming (`0.0%` idle CPU)
//! - MMCSS `"Pro Audio"` real-time thread scheduling
//! - Direct write into WASAPI shared buffer using our handwritten `x86_64` SSE2 assembly

#![allow(non_snake_case, non_camel_case_types)]

use core::ffi::c_void;
use core::ptr::{null, null_mut};
use std::sync::atomic::Ordering;
use std::sync::Mutex;

use soundlink_core::denoise::{DenoiseLevel, SpeechEnhancer};
use soundlink_core::latency::smooth;

use crate::net::{monotonic_ms, monotonic_us_u32, reset_all_source_rings, SAMPLE_RATE, SOURCES, STATE};

#[repr(C)]
#[derive(Clone, Copy)]
pub struct GUID {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

const CLSID_MMDEVICE_ENUMERATOR: GUID = GUID {
    data1: 0xBCDE0395,
    data2: 0xE52F,
    data3: 0x467C,
    data4: [0x8E, 0x3D, 0xC4, 0x57, 0x92, 0x91, 0x69, 0x2E],
};

const IID_IMMDEVICE_ENUMERATOR: GUID = GUID {
    data1: 0xA95664D2,
    data2: 0x9614,
    data3: 0x4F35,
    data4: [0xA7, 0x46, 0xDE, 0x8D, 0xB6, 0x36, 0x17, 0xE6],
};

const IID_IAUDIO_CLIENT: GUID = GUID {
    data1: 0x1CB9AD4C,
    data2: 0xDBFA,
    data3: 0x4C32,
    data4: [0xB1, 0x78, 0xC2, 0xF5, 0x68, 0xA7, 0x03, 0xB2],
};

// Windows 10+ exclusive low-latency shared-mode audio interface (IAudioClient3)
const IID_IAUDIO_CLIENT3: GUID = GUID {
    data1: 0x7ED4EE07,
    data2: 0x8E67,
    data3: 0x4CD4,
    data4: [0x8C, 0x1A, 0x2B, 0x7A, 0x59, 0x87, 0xAD, 0x42],
};

const IID_IAUDIO_RENDER_CLIENT: GUID = GUID {
    data1: 0xF294ACFC,
    data2: 0x3146,
    data3: 0x4483,
    data4: [0xA7, 0xBF, 0xAD, 0xDC, 0xA7, 0xC2, 0x60, 0xE2],
};

const IID_IAUDIO_CAPTURE_CLIENT: GUID = GUID {
    data1: 0xC8ADBD64,
    data2: 0xE71E,
    data3: 0x48A0,
    data4: [0xA4, 0xDE, 0x18, 0x5C, 0x39, 0x5C, 0xD3, 0x17],
};

const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: GUID = GUID {
    data1: 0x0000_0003,
    data2: 0x0000,
    data3: 0x0010,
    data4: [0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71],
};

#[repr(C)]
struct PROPERTYKEY {
    fmtid: GUID,
    pid: u32,
}

const PKEY_DEVICE_FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID {
        data1: 0xA45C254E,
        data2: 0xDF1C,
        data3: 0x4EFD,
        data4: [0x80, 0x20, 0x67, 0xD1, 0x46, 0xA8, 0x50, 0xE0],
    },
    pid: 14,
};

#[repr(C)]
struct PROPVARIANT {
    vt: u16,
    wReserved1: u16,
    wReserved2: u16,
    wReserved3: u16,
    data_ptr: *const u16,
    pad: u64,
}

#[repr(C, packed)]
struct WAVEFORMATEX {
    wFormatTag: u16,
    nChannels: u16,
    nSamplesPerSec: u32,
    nAvgBytesPerSec: u32,
    nBlockAlign: u16,
    wBitsPerSample: u16,
    cbSize: u16,
}

const COINIT_MULTITHREADED: u32 = 0x0;
const CLSCTX_ALL: u32 = 23;
const E_RENDER: u32 = 0;
const E_CAPTURE: u32 = 1;
const DEVICE_STATE_ACTIVE: u32 = 0x0000_0001;
const STGM_READ: u32 = 0;
const VT_LPWSTR: u16 = 31;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 0x0003;
const AUDCLNT_SHAREMODE_SHARED: u32 = 0;
const AUDCLNT_STREAMFLAGS_EVENTCALLBACK: u32 = 0x0004_0000;
const AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM: u32 = 0x8000_0000;
const AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY: u32 = 0x0800_0000;

#[repr(C)]
struct IMMDeviceEnumerator {
    lpVtbl: *const IMMDeviceEnumeratorVtbl,
}

#[repr(C)]
struct IMMDeviceEnumeratorVtbl {
    QueryInterface: unsafe extern "system" fn(*mut IMMDeviceEnumerator, *const GUID, *mut *mut c_void) -> i32,
    AddRef: unsafe extern "system" fn(*mut IMMDeviceEnumerator) -> u32,
    Release: unsafe extern "system" fn(*mut IMMDeviceEnumerator) -> u32,
    EnumAudioEndpoints: unsafe extern "system" fn(*mut IMMDeviceEnumerator, u32, u32, *mut *mut IMMDeviceCollection) -> i32,
    GetDefaultAudioEndpoint: unsafe extern "system" fn(*mut IMMDeviceEnumerator, u32, u32, *mut *mut IMMDevice) -> i32,
    GetDevice: unsafe extern "system" fn(*mut IMMDeviceEnumerator, *const u16, *mut *mut IMMDevice) -> i32,
    RegisterEndpointNotificationCallback: *const c_void,
    UnregisterEndpointNotificationCallback: *const c_void,
}

#[repr(C)]
struct IMMDeviceCollection {
    lpVtbl: *const IMMDeviceCollectionVtbl,
}

#[repr(C)]
struct IMMDeviceCollectionVtbl {
    QueryInterface: *const c_void,
    AddRef: *const c_void,
    Release: unsafe extern "system" fn(*mut IMMDeviceCollection) -> u32,
    GetCount: unsafe extern "system" fn(*mut IMMDeviceCollection, *mut u32) -> i32,
    Item: unsafe extern "system" fn(*mut IMMDeviceCollection, u32, *mut *mut IMMDevice) -> i32,
}

#[repr(C)]
struct IMMDevice {
    lpVtbl: *const IMMDeviceVtbl,
}

#[repr(C)]
struct IMMDeviceVtbl {
    QueryInterface: *const c_void,
    AddRef: *const c_void,
    Release: unsafe extern "system" fn(*mut IMMDevice) -> u32,
    Activate: unsafe extern "system" fn(*mut IMMDevice, *const GUID, u32, *const c_void, *mut *mut c_void) -> i32,
    OpenPropertyStore: unsafe extern "system" fn(*mut IMMDevice, u32, *mut *mut IPropertyStore) -> i32,
    GetId: unsafe extern "system" fn(*mut IMMDevice, *mut *mut u16) -> i32,
    GetState: *const c_void,
}

#[repr(C)]
struct IPropertyStore {
    lpVtbl: *const IPropertyStoreVtbl,
}

#[repr(C)]
struct IPropertyStoreVtbl {
    QueryInterface: *const c_void,
    AddRef: *const c_void,
    Release: unsafe extern "system" fn(*mut IPropertyStore) -> u32,
    GetCount: *const c_void,
    GetAt: *const c_void,
    GetValue: unsafe extern "system" fn(*mut IPropertyStore, *const PROPERTYKEY, *mut PROPVARIANT) -> i32,
}

#[repr(C)]
struct IAudioClient {
    lpVtbl: *const IAudioClientVtbl,
}

#[repr(C)]
struct IAudioClientVtbl {
    QueryInterface: unsafe extern "system" fn(*mut IAudioClient, *const GUID, *mut *mut c_void) -> i32,
    AddRef: *const c_void,
    Release: unsafe extern "system" fn(*mut IAudioClient) -> u32,
    Initialize: unsafe extern "system" fn(*mut IAudioClient, u32, u32, i64, i64, *const WAVEFORMATEX, *const GUID) -> i32,
    GetBufferSize: unsafe extern "system" fn(*mut IAudioClient, *mut u32) -> i32,
    GetStreamLatency: unsafe extern "system" fn(*mut IAudioClient, *mut i64) -> i32,
    GetCurrentPadding: unsafe extern "system" fn(*mut IAudioClient, *mut u32) -> i32,
    IsFormatSupported: *const c_void,
    GetMixFormat: unsafe extern "system" fn(*mut IAudioClient, *mut *mut WAVEFORMATEX) -> i32,
    GetDevicePeriod: unsafe extern "system" fn(*mut IAudioClient, *mut i64, *mut i64) -> i32,
    Start: unsafe extern "system" fn(*mut IAudioClient) -> i32,
    Stop: unsafe extern "system" fn(*mut IAudioClient) -> i32,
    Reset: unsafe extern "system" fn(*mut IAudioClient) -> i32,
    SetEventHandle: unsafe extern "system" fn(*mut IAudioClient, *mut c_void) -> i32,
    GetService: unsafe extern "system" fn(*mut IAudioClient, *const GUID, *mut *mut c_void) -> i32,
}

#[repr(C)]
struct IAudioClient3 {
    lpVtbl: *const IAudioClient3Vtbl,
}

#[repr(C)]
struct IAudioClient3Vtbl {
    base: IAudioClientVtbl,
    // IAudioClient2 methods (3)
    IsOffloadCapable: *const c_void,
    SetClientProperties: *const c_void,
    GetBufferSizeLimits: *const c_void,
    // IAudioClient3 methods (Windows 10+)
    GetSharedModeEnginePeriod: unsafe extern "system" fn(
        *mut IAudioClient3,
        *const WAVEFORMATEX,
        *mut u32,
        *mut u32,
        *mut u32,
        *mut u32,
    ) -> i32,
    GetCurrentSharedModeEnginePeriod: *const c_void,
    InitializeSharedAudioStream: unsafe extern "system" fn(
        *mut IAudioClient3,
        u32,
        u32,
        *const WAVEFORMATEX,
        *const GUID,
    ) -> i32,
}

#[repr(C)]
struct IAudioRenderClient {
    lpVtbl: *const IAudioRenderClientVtbl,
}

#[repr(C)]
struct IAudioRenderClientVtbl {
    QueryInterface: *const c_void,
    AddRef: *const c_void,
    Release: unsafe extern "system" fn(*mut IAudioRenderClient) -> u32,
    GetBuffer: unsafe extern "system" fn(*mut IAudioRenderClient, u32, *mut *mut u8) -> i32,
    ReleaseBuffer: unsafe extern "system" fn(*mut IAudioRenderClient, u32, u32) -> i32,
}

#[repr(C)]
struct IAudioCaptureClient {
    lpVtbl: *const IAudioCaptureClientVtbl,
}

#[repr(C)]
struct IAudioCaptureClientVtbl {
    QueryInterface: *const c_void,
    AddRef: *const c_void,
    Release: unsafe extern "system" fn(*mut IAudioCaptureClient) -> u32,
    GetBuffer: unsafe extern "system" fn(*mut IAudioCaptureClient, *mut *mut u8, *mut u32, *mut u32, *mut u64, *mut u64) -> i32,
    ReleaseBuffer: unsafe extern "system" fn(*mut IAudioCaptureClient, u32) -> i32,
    GetNextPacketSize: unsafe extern "system" fn(*mut IAudioCaptureClient, *mut u32) -> i32,
}

#[link(name = "ole32")]
extern "system" {
    fn CoInitializeEx(pvReserved: *mut c_void, dwCoInit: u32) -> i32;
    fn CoUninitialize();
    fn CoCreateInstance(
        rclsid: *const GUID,
        pUnkOuter: *mut c_void,
        dwClsContext: u32,
        riid: *const GUID,
        ppv: *mut *mut c_void,
    ) -> i32;
    fn CoTaskMemFree(pv: *mut c_void);
    fn PropVariantClear(pvar: *mut PROPVARIANT) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn CreateEventW(
        lpEventAttributes: *const c_void,
        bManualReset: i32,
        bInitialState: i32,
        lpName: *const u16,
    ) -> *mut c_void;
    fn WaitForSingleObject(hHandle: *mut c_void, dwMilliseconds: u32) -> u32;
    fn CloseHandle(hObject: *mut c_void) -> i32;
    fn Sleep(dwMilliseconds: u32);
    fn LoadLibraryA(lpLibFileName: *const u8) -> *mut c_void;
    fn GetProcAddress(hModule: *mut c_void, lpProcName: *const u8) -> *const c_void;
}

type FnAvSetMmThreadCharacteristicsW = unsafe extern "system" fn(*const u16, *mut u32) -> *mut c_void;
type FnAvRevertMmThreadCharacteristics = unsafe extern "system" fn(*mut c_void) -> i32;

unsafe fn enter_mmcss_pro_audio() -> (*mut c_void, Option<FnAvRevertMmThreadCharacteristics>) {
    let hmod = LoadLibraryA(b"avrt.dll\0".as_ptr());
    if hmod.is_null() {
        return (null_mut(), None);
    }
    let set_ptr = GetProcAddress(hmod, b"AvSetMmThreadCharacteristicsW\0".as_ptr());
    let rev_ptr = GetProcAddress(hmod, b"AvRevertMmThreadCharacteristics\0".as_ptr());
    if set_ptr.is_null() || rev_ptr.is_null() {
        return (null_mut(), None);
    }
    let set_fn: FnAvSetMmThreadCharacteristicsW = core::mem::transmute(set_ptr);
    let rev_fn: FnAvRevertMmThreadCharacteristics = core::mem::transmute(rev_ptr);
    let pro_audio = to_wide_null("Pro Audio");
    let mut task_idx: u32 = 0;
    let handle = set_fn(pro_audio.as_ptr(), &mut task_idx);
    (handle, Some(rev_fn))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WasapiEndpoint {
    pub id: String,
    pub name: String,
    pub is_virtual: bool,
    pub virtual_kind: &'static str,
    pub paired_mic_id: Option<String>,
    pub paired_mic_name: Option<String>,
    /// Cleared for a device that was unplugged while it was in use.
    pub connected: bool,
}

/// The list after devices came or went, and which of them plays: the one the user chose when it is there,
/// otherwise the one that played before. That one stays on the list when it is unplugged, because another
/// one in its place could play the microphone out loud.
pub fn follow_outputs(
    before: &[WasapiEndpoint], playing: usize, mut now: Vec<WasapiEndpoint>, chosen: &str,
) -> (Vec<WasapiEndpoint>, usize) {
    let find = |now: &[WasapiEndpoint], id: &str| now.iter().position(|d| d.id == id);
    let current = before.get(playing);
    let known = find(&now, chosen).or_else(|| find(&now, &current?.id));
    let index = match (known, current) {
        (Some(index), _) => index,
        (None, None) => 0,
        (None, Some(gone)) => {
            now.push(WasapiEndpoint { connected: false, ..gone.clone() });
            now.len() - 1
        }
    };
    (now, index)
}

const VIRTUAL_PATTERNS: &[(usize, &str, &str, &str)] = &[
    (1, "cable input", "cable output", "VB-Audio Virtual Cable"),
    (2, "steam streaming microphone", "steam streaming microphone", "Steam Streaming Microphone"),
    (3, "voicemeeter input", "voicemeeter output", "VoiceMeeter"),
    (4, "voicemeeter aux input", "voicemeeter aux output", "VoiceMeeter AUX"),
    (5, "virtual audio cable", "virtual audio cable", "Virtual Audio Cable"),
];

fn match_virtual(name: &str) -> Option<(usize, &'static str, &'static str)> {
    let lower = name.to_lowercase();
    for &(prio, out_pat, in_pat, label) in VIRTUAL_PATTERNS {
        if lower.contains(out_pat) {
            return Some((prio, in_pat, label));
        }
    }
    None
}

unsafe fn pwstr_to_string(ptr: *const u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    while *ptr.add(len) != 0 {
        len += 1;
    }
    String::from_utf16_lossy(core::slice::from_raw_parts(ptr, len))
}

fn to_wide_null(s: &str) -> Vec<u16> {
    let mut v: Vec<u16> = s.encode_utf16().collect();
    v.push(0);
    v
}

unsafe fn enum_raw_endpoints(enumerator: *mut IMMDeviceEnumerator, data_flow: u32) -> Vec<(String, String)> {
    let mut col: *mut IMMDeviceCollection = null_mut();
    if ((*(*enumerator).lpVtbl).EnumAudioEndpoints)(enumerator, data_flow, DEVICE_STATE_ACTIVE, &mut col) < 0
        || col.is_null()
    {
        return Vec::new();
    }
    let mut count: u32 = 0;
    let _ = ((*(*col).lpVtbl).GetCount)(col, &mut count);

    let mut list = Vec::with_capacity(count as usize);
    for i in 0..count {
        let mut dev: *mut IMMDevice = null_mut();
        if ((*(*col).lpVtbl).Item)(col, i, &mut dev) >= 0 && !dev.is_null() {
            let mut id_ptr: *mut u16 = null_mut();
            let id_str = if ((*(*dev).lpVtbl).GetId)(dev, &mut id_ptr) >= 0 && !id_ptr.is_null() {
                let s = pwstr_to_string(id_ptr);
                CoTaskMemFree(id_ptr as *mut c_void);
                s
            } else {
                String::new()
            };

            let mut store: *mut IPropertyStore = null_mut();
            let mut friendly = id_str.clone();
            if ((*(*dev).lpVtbl).OpenPropertyStore)(dev, STGM_READ, &mut store) >= 0 && !store.is_null() {
                let mut pv = PROPVARIANT {
                    vt: 0,
                    wReserved1: 0,
                    wReserved2: 0,
                    wReserved3: 0,
                    data_ptr: null(),
                    pad: 0,
                };
                if ((*(*store).lpVtbl).GetValue)(store, &PKEY_DEVICE_FRIENDLY_NAME, &mut pv) >= 0
                    && pv.vt == VT_LPWSTR
                    && !pv.data_ptr.is_null()
                {
                    friendly = pwstr_to_string(pv.data_ptr);
                }
                let _ = PropVariantClear(&mut pv);
                ((*(*store).lpVtbl).Release)(store);
            }

            ((*(*dev).lpVtbl).Release)(dev);
            if !id_str.is_empty() {
                list.push((id_str, friendly));
            }
        }
    }
    ((*(*col).lpVtbl).Release)(col);
    list
}

pub fn enumerate_output_devices() -> Vec<WasapiEndpoint> {
    unsafe {
        let hr_init = CoInitializeEx(null_mut(), COINIT_MULTITHREADED);
        let mut enumerator_ptr: *mut c_void = null_mut();
        let hr = CoCreateInstance(
            &CLSID_MMDEVICE_ENUMERATOR,
            null_mut(),
            CLSCTX_ALL,
            &IID_IMMDEVICE_ENUMERATOR,
            &mut enumerator_ptr,
        );
        if hr < 0 || enumerator_ptr.is_null() {
            if hr_init >= 0 {
                CoUninitialize();
            }
            return Vec::new();
        }
        let enumerator = enumerator_ptr as *mut IMMDeviceEnumerator;
        let renders = enum_raw_endpoints(enumerator, E_RENDER);
        let captures = enum_raw_endpoints(enumerator, E_CAPTURE);
        ((*(*enumerator).lpVtbl).Release)(enumerator);
        if hr_init >= 0 {
            CoUninitialize();
        }

        let mut results: Vec<(usize, WasapiEndpoint)> = Vec::with_capacity(renders.len());
        for (id, name) in renders {
            if let Some((prio, in_pat, kind)) = match_virtual(&name) {
                let paired = captures
                    .iter()
                    .find(|(_, cname)| cname.to_lowercase().contains(in_pat));
                results.push((
                    prio,
                    WasapiEndpoint {
                        id,
                        name,
                        is_virtual: true,
                        virtual_kind: kind,
                        paired_mic_id: paired.map(|(cid, _)| cid.clone()),
                        paired_mic_name: paired.map(|(_, cname)| cname.clone()),
                        connected: true,
                    },
                ));
            } else {
                results.push((
                    99,
                    WasapiEndpoint {
                        id,
                        name,
                        is_virtual: false,
                        virtual_kind: "",
                        paired_mic_id: None,
                        paired_mic_name: None,
                        connected: true,
                    },
                ));
            }
        }

        results.sort_by_key(|(prio, _)| *prio);
        results.into_iter().map(|(_, ep)| ep).collect()
    }
}

unsafe fn is_ieee_float_format(fmt: *const WAVEFORMATEX) -> bool {
    let tag = core::ptr::read_unaligned(core::ptr::addr_of!((*fmt).wFormatTag));
    if tag == WAVE_FORMAT_IEEE_FLOAT {
        return true;
    }
    if tag == 0xFFFE {
        let cb_size = core::ptr::read_unaligned(core::ptr::addr_of!((*fmt).cbSize));
        if cb_size >= 22 {
            // In WAVEFORMATEXTENSIBLE, SubFormat GUID lies at byte offset 24
            let sub = core::ptr::read_unaligned((fmt as *const u8).add(24) as *const GUID);
            return sub.data1 == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT.data1
                && sub.data2 == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT.data2
                && sub.data3 == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT.data3
                && sub.data4 == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT.data4;
        }
    }
    false
}

fn standard_stereo_f32_format() -> WAVEFORMATEX {
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_IEEE_FLOAT,
        nChannels: 2,
        nSamplesPerSec: SAMPLE_RATE,
        nAvgBytesPerSec: SAMPLE_RATE * 8,
        nBlockAlign: 8,
        wBitsPerSample: 32,
        cbSize: 0,
    }
}

/// Probes WASAPI loopback from `render_id` into `capture_id` using a short 440 Hz tone,
/// returning the peak amplitude captured on the paired virtual microphone.
pub fn probe_virtual_loopback(render_id: &str, capture_id: &str) -> Result<f32, String> {
    unsafe {
        let hr_init = CoInitializeEx(null_mut(), COINIT_MULTITHREADED);
        let res = (|| -> Result<f32, String> {
            let mut enum_void: *mut c_void = null_mut();
            let hr = CoCreateInstance(
                &CLSID_MMDEVICE_ENUMERATOR,
                null_mut(),
                CLSCTX_ALL,
                &IID_IMMDEVICE_ENUMERATOR,
                &mut enum_void,
            );
            if hr < 0 || enum_void.is_null() {
                return Err(format!("CoCreateInstance failed: 0x{hr:08X}"));
            }
            let enumerator = enum_void as *mut IMMDeviceEnumerator;

            let r_wide = to_wide_null(render_id);
            let c_wide = to_wide_null(capture_id);
            let mut r_dev: *mut IMMDevice = null_mut();
            let mut c_dev: *mut IMMDevice = null_mut();
            if ((*(*enumerator).lpVtbl).GetDevice)(enumerator, r_wide.as_ptr(), &mut r_dev) < 0 || r_dev.is_null() {
                ((*(*enumerator).lpVtbl).Release)(enumerator);
                return Err("Render endpoint not found".into());
            }
            if ((*(*enumerator).lpVtbl).GetDevice)(enumerator, c_wide.as_ptr(), &mut c_dev) < 0 || c_dev.is_null() {
                ((*(*r_dev).lpVtbl).Release)(r_dev);
                ((*(*enumerator).lpVtbl).Release)(enumerator);
                return Err("Capture endpoint not found".into());
            }
            ((*(*enumerator).lpVtbl).Release)(enumerator);

            let mut r_client_v: *mut c_void = null_mut();
            let mut c_client_v: *mut c_void = null_mut();
            let _ = ((*(*r_dev).lpVtbl).Activate)(r_dev, &IID_IAUDIO_CLIENT, CLSCTX_ALL, null(), &mut r_client_v);
            let _ = ((*(*c_dev).lpVtbl).Activate)(c_dev, &IID_IAUDIO_CLIENT, CLSCTX_ALL, null(), &mut c_client_v);
            ((*(*r_dev).lpVtbl).Release)(r_dev);
            ((*(*c_dev).lpVtbl).Release)(c_dev);
            if r_client_v.is_null() || c_client_v.is_null() {
                return Err("Failed to activate IAudioClient".into());
            }
            let r_client = r_client_v as *mut IAudioClient;
            let c_client = c_client_v as *mut IAudioClient;

            let fmt = standard_stereo_f32_format();
            let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            let dur = 500_000i64; // 50ms
            if ((*(*r_client).lpVtbl).Initialize)(r_client, AUDCLNT_SHAREMODE_SHARED, flags, dur, 0, &fmt, null()) < 0
                || ((*(*c_client).lpVtbl).Initialize)(c_client, AUDCLNT_SHAREMODE_SHARED, flags, dur, 0, &fmt, null()) < 0
            {
                ((*(*r_client).lpVtbl).Release)(r_client);
                ((*(*c_client).lpVtbl).Release)(c_client);
                return Err("IAudioClient::Initialize failed".into());
            }

            let mut render_v: *mut c_void = null_mut();
            let mut capture_v: *mut c_void = null_mut();
            let _ = ((*(*r_client).lpVtbl).GetService)(r_client, &IID_IAUDIO_RENDER_CLIENT, &mut render_v);
            let _ = ((*(*c_client).lpVtbl).GetService)(c_client, &IID_IAUDIO_CAPTURE_CLIENT, &mut capture_v);
            let render = render_v as *mut IAudioRenderClient;
            let capture = capture_v as *mut IAudioCaptureClient;

            let mut buf_frames: u32 = 0;
            let _ = ((*(*r_client).lpVtbl).GetBufferSize)(r_client, &mut buf_frames);
            let _ = ((*(*c_client).lpVtbl).Start)(c_client);
            let _ = ((*(*r_client).lpVtbl).Start)(r_client);

            let mut peak = 0.0f32;
            let mut phase = 0.0f32;
            let step = core::f32::consts::TAU * 440.0 / (SAMPLE_RATE as f32);

            for _ in 0..20 {
                let mut pad: u32 = 0;
                let _ = ((*(*r_client).lpVtbl).GetCurrentPadding)(r_client, &mut pad);
                let avail = buf_frames.saturating_sub(pad);
                if avail > 0 {
                    let mut p_data: *mut u8 = null_mut();
                    if ((*(*render).lpVtbl).GetBuffer)(render, avail, &mut p_data) >= 0 && !p_data.is_null() {
                        let slice = core::slice::from_raw_parts_mut(p_data as *mut f32, (avail as usize) * 2);
                        for f in 0..(avail as usize) {
                            let s = 0.15 * phase.sin();
                            phase += step;
                            slice[f * 2] = s;
                            slice[f * 2 + 1] = s;
                        }
                        let _ = ((*(*render).lpVtbl).ReleaseBuffer)(render, avail, 0);
                    }
                }
                Sleep(10);

                let mut pkt_frames: u32 = 0;
                while ((*(*capture).lpVtbl).GetNextPacketSize)(capture, &mut pkt_frames) >= 0 && pkt_frames > 0 {
                    let mut c_data: *mut u8 = null_mut();
                    let mut frames_read: u32 = 0;
                    let mut c_flags: u32 = 0;
                    if ((*(*capture).lpVtbl).GetBuffer)(
                        capture,
                        &mut c_data,
                        &mut frames_read,
                        &mut c_flags,
                        null_mut(),
                        null_mut(),
                    ) >= 0
                    {
                        if !c_data.is_null() && (c_flags & 2) == 0 {
                            let c_slice =
                                core::slice::from_raw_parts(c_data as *const f32, (frames_read as usize) * 2);
                            for &v in c_slice {
                                let av = v.abs();
                                if av > peak {
                                    peak = av;
                                }
                            }
                        }
                        let _ = ((*(*capture).lpVtbl).ReleaseBuffer)(capture, frames_read);
                    } else {
                        break;
                    }
                }
            }

            let _ = ((*(*r_client).lpVtbl).Stop)(r_client);
            let _ = ((*(*c_client).lpVtbl).Stop)(c_client);
            ((*(*render).lpVtbl).Release)(render);
            ((*(*capture).lpVtbl).Release)(capture);
            ((*(*r_client).lpVtbl).Release)(r_client);
            ((*(*c_client).lpVtbl).Release)(c_client);
            Ok(peak)
        })();

        if hr_init >= 0 {
            CoUninitialize();
        }
        res
    }
}

/// How many frames to keep in the buffer of the device.
///
/// Windows asks for the next period as soon as it has taken one, which leaves a whole period to write it. More
/// only adds delay. But some devices take two periods at once, and a busy PC can be late.
struct Fill {
    frames: u32,
    lowest: u32,
    highest: u32,
    step: u32,
    /// Fewest frames that were left since `since_ms`.
    least_left: u32,
    since_ms: u64,
}

impl Fill {
    /// Long, because an empty buffer is heard and a few milliseconds of delay are not.
    const WATCHED_MS: u64 = 5 * 60_000;

    fn new(lowest: u32, highest: u32, step: u32, now: u64) -> Self {
        Self { frames: lowest, lowest, highest, step, least_left: u32::MAX, since_ms: now }
    }

    /// Grows when the device had nothing `left`, and shrinks when there was more than needed for a long time.
    fn follow(&mut self, left: u32, now: u64) {
        self.least_left = self.least_left.min(left);
        if left == 0 {
            self.frames = self.highest.min(self.frames + self.step);
        } else if now.saturating_sub(self.since_ms) < Self::WATCHED_MS {
            return;
        } else if self.least_left > self.step {
            self.frames = self.lowest.max(self.frames - self.step);
        }
        self.least_left = u32::MAX;
        self.since_ms = now;
    }
}

/// Updates the measured delay of every phone that is heard, right before the next frames are written.
/// `frames` is how many are played before those.
///
/// It ends where Windows hands the sound to the device. What drivers report beyond that is not reliable: a
/// virtual device was measured at the same delay while its `IAudioClock` said 2 ms one time and 42 ms another.
fn measure_delays(frames: usize) {
    let heard_at = monotonic_us_u32().wrapping_add((frames * 1000 / 48) as u32);
    for slot in &SOURCES {
        let heard = slot.ring.is_playing() && slot.ring.buffered_samples() > 0;
        let Some(captured) = slot.ring.next_captured_us().filter(|_| heard) else { continue };
        let delay = heard_at.wrapping_sub(captured);
        if delay < 5_000_000 {
            slot.delay_us.store(smooth(slot.delay_us.load(Ordering::Relaxed), delay), Ordering::Relaxed);
        }
    }
}

/// Endpoint ID of the device that plays the sound. Empty while there is none.
static OUTPUT: Mutex<String> = Mutex::new(String::new());

/// Plays on the device with this endpoint ID from now on.
pub fn play_on(id: &str) {
    *OUTPUT.lock().unwrap_or_else(|e| e.into_inner()) = id.to_string();
    STATE.device_switch_seq.fetch_add(1, Ordering::Release);
}

/// Runs the real-time event-driven WASAPI output loop on an MMCSS "Pro Audio" thread.
/// Automatically switches devices cleanly whenever `STATE.device_switch_seq` increments, and waits for a
/// device that is not connected.
pub fn run_wasapi_render_loop() {
    unsafe {
        let hr_init = CoInitializeEx(null_mut(), COINIT_MULTITHREADED);
        let (mmcss, revert_mmcss) = enter_mmcss_pro_audio();

        let mut mono_scratch = [0i16; 4800];
        let mut mix_f32 = [0.0f32; 4800];
        let mut enhancer = SpeechEnhancer::new();

        while STATE.running.load(Ordering::Relaxed) {
            let observed_seq = STATE.device_switch_seq.load(Ordering::Acquire);
            let dev_id = OUTPUT.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if dev_id.is_empty() {
                Sleep(250);
                continue;
            }

            let mut enum_void: *mut c_void = null_mut();
            if CoCreateInstance(
                &CLSID_MMDEVICE_ENUMERATOR,
                null_mut(),
                CLSCTX_ALL,
                &IID_IMMDEVICE_ENUMERATOR,
                &mut enum_void,
            ) < 0
                || enum_void.is_null()
            {
                Sleep(250);
                continue;
            }
            let enumerator = enum_void as *mut IMMDeviceEnumerator;
            let wide_id = to_wide_null(&dev_id);
            let mut imm_dev: *mut IMMDevice = null_mut();
            let hr_dev = ((*(*enumerator).lpVtbl).GetDevice)(enumerator, wide_id.as_ptr(), &mut imm_dev);
            ((*(*enumerator).lpVtbl).Release)(enumerator);
            if hr_dev < 0 || imm_dev.is_null() {
                Sleep(250);
                continue;
            }

            let mut client_void: *mut c_void = null_mut();
            let hr_act = ((*(*imm_dev).lpVtbl).Activate)(
                imm_dev,
                &IID_IAUDIO_CLIENT,
                CLSCTX_ALL,
                null(),
                &mut client_void,
            );
            ((*(*imm_dev).lpVtbl).Release)(imm_dev);
            if hr_act < 0 || client_void.is_null() {
                Sleep(250);
                continue;
            }
            let audio_client = client_void as *mut IAudioClient;

            let fmt = standard_stereo_f32_format();
            let base_flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            // Request 15ms shared buffer duration (150,000 * 100ns)
            let hns_dur: i64 = 150_000;

            let event_handle = CreateEventW(null(), 0, 0, null());
            let mut use_event = !event_handle.is_null();

            // 1. Try Windows 10+ IAudioClient3::InitializeSharedAudioStream at minimum driver period first
            //    when native device mix format is 48 kHz 2-channel 32-bit float!
            let mut initialized_via_ac3 = false;
            let mut low_latency_period = 0;
            if use_event && STATE.use_iaudioclient3.load(Ordering::Relaxed) {
                let mut ac3_void: *mut c_void = null_mut();
                if ((*(*audio_client).lpVtbl).QueryInterface)(
                    audio_client,
                    &IID_IAUDIO_CLIENT3,
                    &mut ac3_void,
                ) >= 0
                    && !ac3_void.is_null()
                {
                    let ac3 = ac3_void as *mut IAudioClient3;
                    let mut mix_fmt: *mut WAVEFORMATEX = null_mut();
                    if ((*(*ac3).lpVtbl).base.GetMixFormat)(ac3 as *mut IAudioClient, &mut mix_fmt) >= 0
                        && !mix_fmt.is_null()
                    {
                        let ch = core::ptr::read_unaligned(core::ptr::addr_of!((*mix_fmt).nChannels));
                        let sr = core::ptr::read_unaligned(core::ptr::addr_of!((*mix_fmt).nSamplesPerSec));
                        let bps = core::ptr::read_unaligned(core::ptr::addr_of!((*mix_fmt).wBitsPerSample));
                        if ch == 2 && sr == SAMPLE_RATE && bps == 32 && is_ieee_float_format(mix_fmt) {
                            let mut def_p = 0u32;
                            let mut fund_p = 0u32;
                            let mut min_p = 0u32;
                            let mut max_p = 0u32;
                            if ((*(*ac3).lpVtbl).GetSharedModeEnginePeriod)(
                                ac3,
                                mix_fmt,
                                &mut def_p,
                                &mut fund_p,
                                &mut min_p,
                                &mut max_p,
                            ) >= 0
                                && min_p > 0
                            {
                                if ((*(*ac3).lpVtbl).InitializeSharedAudioStream)(
                                    ac3,
                                    AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                                    min_p,
                                    mix_fmt,
                                    null(),
                                ) >= 0
                                {
                                    initialized_via_ac3 = true;
                                    low_latency_period = min_p;
                                }
                            }
                        }
                        CoTaskMemFree(mix_fmt as *mut c_void);
                    }
                    ((*(*ac3).lpVtbl).base.Release)(ac3 as *mut IAudioClient);
                }
            }

            STATE
                .active_wasapi_ac3
                .store(initialized_via_ac3, Ordering::Relaxed);
            let mut hr_init_client = if initialized_via_ac3 {
                0
            } else if use_event {
                ((*(*audio_client).lpVtbl).Initialize)(
                    audio_client,
                    AUDCLNT_SHAREMODE_SHARED,
                    base_flags | AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                    hns_dur,
                    0,
                    &fmt,
                    null(),
                )
            } else {
                -1
            };

            if hr_init_client < 0 {
                use_event = false;
                hr_init_client = ((*(*audio_client).lpVtbl).Initialize)(
                    audio_client,
                    AUDCLNT_SHAREMODE_SHARED,
                    base_flags,
                    hns_dur,
                    0,
                    &fmt,
                    null(),
                );
            }

            if hr_init_client < 0 {
                if !event_handle.is_null() {
                    CloseHandle(event_handle);
                }
                ((*(*audio_client).lpVtbl).Release)(audio_client);
                Sleep(250);
                continue;
            }

            if use_event {
                let _ = ((*(*audio_client).lpVtbl).SetEventHandle)(audio_client, event_handle);
            }

            let mut buf_frames: u32 = 0;
            let _ = ((*(*audio_client).lpVtbl).GetBufferSize)(audio_client, &mut buf_frames);

            let mut render_void: *mut c_void = null_mut();
            if ((*(*audio_client).lpVtbl).GetService)(
                audio_client,
                &IID_IAUDIO_RENDER_CLIENT,
                &mut render_void,
            ) < 0
                || render_void.is_null()
            {
                if !event_handle.is_null() {
                    CloseHandle(event_handle);
                }
                ((*(*audio_client).lpVtbl).Release)(audio_client);
                Sleep(250);
                continue;
            }
            let render_client = render_void as *mut IAudioRenderClient;

            // Frames that Windows takes at a time.
            let mut period = 0i64;
            let _ = ((*(*audio_client).lpVtbl).GetDevicePeriod)(audio_client, &mut period, null_mut());
            let period = if low_latency_period > 0 { low_latency_period } else { (period * 48 / 10_000) as u32 };
            let short = use_event && period > 0 && STATE.use_iaudioclient3.load(Ordering::Relaxed);
            let lowest = if short { buf_frames.min(period + period / 4) } else { buf_frames };
            let mut fill = Fill::new(lowest, buf_frames, period / 2, monotonic_ms());
            let mut started = false;
            let mut next_measure_ms = 0;

            reset_all_source_rings();
            enhancer.reset();
            let _ = ((*(*audio_client).lpVtbl).Start)(audio_client);

            while STATE.running.load(Ordering::Relaxed)
                && STATE.device_switch_seq.load(Ordering::Acquire) == observed_seq
            {
                if use_event {
                    let _ = WaitForSingleObject(event_handle, 25);
                } else {
                    Sleep(5);
                }

                let mut padding: u32 = 0;
                if ((*(*audio_client).lpVtbl).GetCurrentPadding)(audio_client, &mut padding) < 0 {
                    // Device invalidated / sleep-resume recovery: break cleanly & reopen
                    break;
                }
                let now = monotonic_ms();
                if started {
                    fill.follow(padding, now);
                }
                started = true;
                let avail = (fill.frames.saturating_sub(padding) as usize).min(mono_scratch.len());
                if avail == 0 {
                    continue;
                }

                let mut p_data: *mut u8 = null_mut();
                if ((*(*render_client).lpVtbl).GetBuffer)(render_client, avail as u32, &mut p_data) < 0
                    || p_data.is_null()
                {
                    break;
                }

                let master_muted = STATE.master_muted.load(Ordering::Relaxed);
                let dn_lvl = DenoiseLevel::from_u8(STATE.denoise_level.load(Ordering::Relaxed));
                if now >= next_measure_ms {
                    next_measure_ms = now + 100;
                    measure_delays((padding + period) as usize + SpeechEnhancer::delay(dn_lvl));
                }
                let (mut listening, mut active_mixed) = (false, 0usize);
                mix_f32[..avail].fill(0.0);

                const INV_I16: f32 = 1.0 / 32768.0;
                for slot in &SOURCES {
                    if master_muted || !slot.is_active(now) || slot.muted.load(Ordering::Relaxed) {
                        slot.ring.drain();
                        slot.peak_permille.store(0, Ordering::Relaxed);
                        continue;
                    }
                    listening = true;
                    let popped = slot.ring.pop_into(&mut mono_scratch[..avail]);
                    if popped > 0 {
                        let mut slot_peak = 0.0f32;
                        for i in 0..avail {
                            let v = (mono_scratch[i] as f32) * INV_I16;
                            let av = v.abs();
                            if av > slot_peak {
                                slot_peak = av;
                            }
                            mix_f32[i] += v;
                        }
                        slot.peak_permille
                            .store(((slot_peak * 1000.0) as u32).min(1000), Ordering::Relaxed);
                        active_mixed += 1;
                    } else {
                        let prev = slot.peak_permille.load(Ordering::Relaxed);
                        slot.peak_permille.store((prev * 3) / 4, Ordering::Relaxed);
                    }
                }

                if !listening {
                    enhancer.drop_sound();
                }
                if active_mixed == 0 {
                    let _ = ((*(*render_client).lpVtbl).ReleaseBuffer)(render_client, avail as u32, 2);
                    let prev = STATE.last_peak_permille.load(Ordering::Relaxed);
                    STATE.last_peak_permille.store((prev * 3) / 4, Ordering::Relaxed);
                } else {
                    // Apply real-time RNNoise-style perceptual ambient denoiser & keyboard click suppressor
                    let kb_sup = STATE.keyboard_suppress.load(Ordering::Relaxed);
                    if dn_lvl != DenoiseLevel::Off || kb_sup {
                        enhancer.process_in_place(&mut mix_f32[..avail], dn_lvl, kb_sup);
                    }

                    let gain = (STATE.gain_pct.load(Ordering::Relaxed) as f32) * 0.01;
                    let soft_lim = STATE.soft_limiter.load(Ordering::Relaxed);
                    let dst_f32 = core::slice::from_raw_parts_mut(p_data as *mut f32, avail * 2);

                    let mut peak = 0.0f32;
                    for i in 0..avail {
                        let mut v = mix_f32[i] * gain;
                        if soft_lim && v.abs() > 0.90 {
                            v = v.tanh();
                        } else {
                            v = v.clamp(-1.0, 1.0);
                        }
                        let av = v.abs();
                        if av > peak {
                            peak = av;
                        }
                        dst_f32[i * 2] = v;
                        dst_f32[i * 2 + 1] = v;
                    }

                    let gate_pm = STATE.noise_gate_permille.load(Ordering::Relaxed);
                    if gate_pm > 0 && ((peak * 1000.0) as u32) < gate_pm {
                        let _ = ((*(*render_client).lpVtbl).ReleaseBuffer)(render_client, avail as u32, 2);
                        let prev = STATE.last_peak_permille.load(Ordering::Relaxed);
                        STATE.last_peak_permille.store((prev * 3) / 4, Ordering::Relaxed);
                        continue;
                    }

                    let _ = ((*(*render_client).lpVtbl).ReleaseBuffer)(render_client, avail as u32, 0);
                    let permille = ((peak * 1000.0) as u32).min(1000);
                    STATE.last_peak_permille.store(permille, Ordering::Relaxed);
                }
            }

            let _ = ((*(*audio_client).lpVtbl).Stop)(audio_client);
            ((*(*render_client).lpVtbl).Release)(render_client);
            ((*(*audio_client).lpVtbl).Release)(audio_client);
            if !event_handle.is_null() {
                CloseHandle(event_handle);
            }
        }

        if !mmcss.is_null() {
            if let Some(rev) = revert_mmcss {
                let _ = rev(mmcss);
            }
        }
        if hr_init >= 0 {
            CoUninitialize();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Plays `periods` of 480 frames and returns how often the device ran empty. It takes `at_once` periods
    /// at a time.
    fn play(fill: &mut Fill, now: &mut u64, periods: u32, at_once: u32) -> u32 {
        let (mut left, mut empty) = (fill.frames, 0);
        for _ in 0..periods / at_once {
            left = left.saturating_sub(480 * at_once);
            *now += 10 * at_once as u64;
            empty += (left == 0) as u32;
            fill.follow(left, *now);
            left = left.max(fill.frames);
        }
        empty
    }

    #[test]
    fn the_sound_never_moves_to_another_device_by_itself() {
        let device = |id: &str| WasapiEndpoint {
            id: id.into(),
            name: id.into(),
            is_virtual: id == "cable",
            virtual_kind: "",
            paired_mic_id: None,
            paired_mic_name: None,
            connected: true,
        };
        let (cable, speakers, headset) = (device("cable"), device("speakers"), device("headset"));
        let both = vec![cable.clone(), speakers.clone()];
        // Another device in front of it only changes its position.
        let more = vec![headset.clone(), cable.clone(), speakers.clone()];
        assert_eq!(follow_outputs(&both, 0, more.clone(), ""), (more, 1));
        // Unplugged, it stays on the list until it is back.
        let (list, playing) = follow_outputs(&both, 0, vec![speakers.clone()], "cable");
        assert_eq!((playing, list[1].id.as_str(), list[1].connected), (1, "cable", false));
        assert_eq!(follow_outputs(&list, 1, vec![speakers.clone()], "cable"), (list.clone(), 1));
        assert_eq!(follow_outputs(&list, 1, both.clone(), "cable"), (both.clone(), 0));
        // The chosen device comes back after a start without it.
        assert_eq!(follow_outputs(&[speakers.clone()], 0, both.clone(), "cable"), (both.clone(), 0));
        assert_eq!(follow_outputs(&[], 0, both.clone(), ""), (both, 0));
        assert_eq!(follow_outputs(&[], 0, Vec::new(), "cable"), (Vec::new(), 0));
    }

    #[test]
    fn a_single_delay_does_not_raise_the_latency_for_good() {
        let mut now = 0;
        let mut fill = Fill::new(600, 1440, 240, now);
        assert_eq!((play(&mut fill, &mut now, 1000, 1), fill.frames), (0, 600));
        // The app was late once.
        fill.follow(0, now);
        assert_eq!((play(&mut fill, &mut now, 1000, 1), fill.frames), (0, 840));
        assert_eq!((play(&mut fill, &mut now, 30_000, 1), fill.frames), (0, 600));
        assert_eq!((play(&mut fill, &mut now, 60_000, 1), fill.frames), (0, 600));
    }

    #[test]
    fn a_device_that_needs_more_keeps_it() {
        let mut now = 0;
        let mut fill = Fill::new(600, 1440, 240, now);
        assert_eq!((play(&mut fill, &mut now, 100, 2), fill.frames), (2, 1080));
        assert_eq!((play(&mut fill, &mut now, 100_000, 2), fill.frames), (0, 1080));
        // Without a period to go by, the whole buffer is used.
        let mut fill = Fill::new(720, 720, 0, now);
        play(&mut fill, &mut now, 60_000, 1);
        assert_eq!(fill.frames, 720);
    }
}
