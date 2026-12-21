//! The subset of the PortAudio v19 C ABI used by the WDM-KS sink.

use std::ffi::{CStr, c_char, c_double, c_int, c_ulong, c_void};
use std::path::Path;

use adam_sink::SinkError;

pub const WDM_KS: c_int = 11;
pub const CLIP_AND_DITHER_OFF: c_ulong = 3;
pub const USE_CHANNEL_MASK: c_ulong = 2;
pub const REQUIRE_EXACT_OUTPUT: c_ulong = 4;
pub const DEVICE_UNAVAILABLE: c_int = -9985;

pub type Handle = *mut c_void;
pub type AudioCallback =
    unsafe extern "C" fn(*const c_void, *mut c_void, c_ulong, *const c_void, c_ulong, *mut c_void) -> c_int;

#[repr(C)]
pub struct HostInfo {
    pub version: c_int,
    pub kind: c_int,
    pub name: *const c_char,
    pub device_count: c_int,
    pub default_input: c_int,
    pub default_output: c_int,
}

#[repr(C)]
pub struct DeviceInfo {
    pub version: c_int,
    pub name: *const c_char,
    pub host_api: c_int,
    pub max_input_channels: c_int,
    pub max_output_channels: c_int,
    pub low_input_latency: c_double,
    pub low_output_latency: c_double,
    pub high_input_latency: c_double,
    pub high_output_latency: c_double,
    pub default_rate: c_double,
}

#[repr(C)]
pub struct StreamInfo {
    pub version: c_int,
    pub input_latency: c_double,
    pub output_latency: c_double,
    pub sample_rate: c_double,
}

#[repr(C)]
pub struct KsInfo {
    pub size: c_ulong,
    pub host_api: c_int,
    pub version: c_ulong,
    pub flags: c_ulong,
    pub packets: u32,
    pub channel_mask: u32,
}

#[repr(C)]
pub struct StreamParams {
    pub device: c_int,
    pub channels: c_int,
    pub sample_format: c_ulong,
    pub latency: c_double,
    pub ks_info: *mut KsInfo,
}

pub struct Api {
    pub initialize: unsafe extern "C" fn() -> c_int,
    pub terminate: unsafe extern "C" fn() -> c_int,
    pub host_index: unsafe extern "C" fn(c_int) -> c_int,
    pub host_info: unsafe extern "C" fn(c_int) -> *const HostInfo,
    pub device_info: unsafe extern "C" fn(c_int) -> *const DeviceInfo,
    pub stream_info: unsafe extern "C" fn(Handle) -> *const StreamInfo,
    pub open: unsafe extern "C" fn(
        *mut Handle,
        *const StreamParams,
        *const StreamParams,
        c_double,
        c_ulong,
        c_ulong,
        AudioCallback,
        *mut c_void,
    ) -> c_int,
    pub close: unsafe extern "C" fn(Handle) -> c_int,
    pub start: unsafe extern "C" fn(Handle) -> c_int,
    pub active: unsafe extern "C" fn(Handle) -> c_int,
    pub error_text: unsafe extern "C" fn(c_int) -> *const c_char,
    _dll: libloading::Library,
}

impl Api {
    pub fn load(path: &Path) -> Result<Self, String> {
        use libloading::os::windows::{LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, Library};

        if !path.is_absolute() {
            return Err("ADAM_KS_PORTAUDIO must be an absolute DLL path".into());
        }
        // SAFETY: this is a user-selected PortAudio DLL. Dependency lookup avoids the current working directory.
        let dll = unsafe {
            Library::load_with_flags(
                path,
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
            )
        }
        .map_err(|error| format!("Could not load the WDM-KS PortAudio DLL: {error}"))?;
        macro_rules! sym {
            ($name:literal) => {
                // SAFETY: the declarations match PortAudio v19. The DLL remains loaded in this struct.
                *unsafe { dll.get(concat!($name, "\0").as_bytes()) }
                    .map_err(|error| format!("PortAudio export {}: {error}", $name))?
            };
        }
        Ok(Self {
            initialize: sym!("Pa_Initialize"),
            terminate: sym!("Pa_Terminate"),
            host_index: sym!("Pa_HostApiTypeIdToHostApiIndex"),
            host_info: sym!("Pa_GetHostApiInfo"),
            device_info: sym!("Pa_GetDeviceInfo"),
            stream_info: sym!("Pa_GetStreamInfo"),
            open: sym!("Pa_OpenStream"),
            close: sym!("Pa_CloseStream"),
            start: sym!("Pa_StartStream"),
            active: sym!("Pa_IsStreamActive"),
            error_text: sym!("Pa_GetErrorText"),
            _dll: dll.into(),
        })
    }

    pub fn check(&self, code: c_int) -> Result<(), SinkError> {
        match code {
            0.. => Ok(()),
            DEVICE_UNAVAILABLE => Err(SinkError::Busy),
            // Invalid channel count, sample rate or unsupported sample format.
            -9998 | -9997 | -9994 => Err(SinkError::Unsupported),
            _ => {
                // SAFETY: Pa_GetErrorText returns a static NUL-terminated string for every error code.
                let message = unsafe { CStr::from_ptr((self.error_text)(code)) }.to_string_lossy();
                Err(SinkError::Io(std::io::Error::other(format!(
                    "WDM-KS: {message} ({code})"
                ))))
            }
        }
    }
}
