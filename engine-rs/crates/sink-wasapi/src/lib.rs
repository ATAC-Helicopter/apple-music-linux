//! The WASAPI backend of the audio output sink (custom-player-spec.md section 7.2): exclusive mode, event driven, the file's
//! own rate and sample format, never converted and never silently moved to shared mode.
//!
//! The pieces that need no Windows are plain code and tested everywhere: the format candidates ([`formats`]), the period
//! maths and the mapping from `AUDCLNT_E_*` codes to [`SinkError`](adam_sink::SinkError) ([`errors`]). The device itself,
//! [`WasapiSink`], exists on Windows only; elsewhere this crate is those pieces alone.
//!
//! Exclusive mode seizes the device (Microsoft's documentation: everything else is silenced while it is open), so the sink holds
//! it only while audio is playing: `pause()` releases it and `resume()` opens it again (decision D5, spec 7.2.1). The engine
//! calls `pause()` on a loss of focus for the same reason.

pub mod errors;
pub mod formats;

#[cfg(windows)]
mod sink;

#[cfg(windows)]
pub use sink::{WasapiConfig, WasapiSink, list_devices};

#[cfg(windows)]
mod ks;
#[cfg(windows)]
mod ks_api;

#[cfg(windows)]
#[derive(Clone, Copy, Default)]
pub enum WindowsOutput {
    #[default]
    Wasapi,
    KernelStreaming,
}

#[cfg(windows)]
impl WindowsOutput {
    pub fn from_env() -> Result<Self, String> {
        match std::env::var("ADAM_WINDOWS_OUTPUT") {
            Ok(value) if value.eq_ignore_ascii_case("ks") => Ok(Self::KernelStreaming),
            Ok(value) if value.eq_ignore_ascii_case("wasapi") => Ok(Self::Wasapi),
            Err(std::env::VarError::NotPresent) => Ok(Self::default()),
            _ => Err("ADAM_WINDOWS_OUTPUT must be wasapi or ks".into()),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Wasapi => "wasapi",
            Self::KernelStreaming => "ks",
        }
    }

    pub fn make(self) -> Result<Box<dyn adam_sink::AudioOutputSink>, String> {
        match self {
            Self::Wasapi => Ok(Box::new(WasapiSink::new(WasapiConfig::default()))),
            Self::KernelStreaming => Ok(Box::new(ks::KsSink::from_env()?)),
        }
    }
}
