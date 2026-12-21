//! Optional WDM Kernel Streaming output. The bundled patch for PortAudio makes the
//! render pin reject weaker PCM formats and alternate channel counts.

use std::cell::UnsafeCell;
use std::ffi::{CStr, c_int, c_ulong, c_void};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

use adam_sink::{AudioOutputSink, Container, DeviceEvent, Negotiated, SinkError, StreamFormat};
use rtrb::{Consumer, Producer, RingBuffer};

use crate::ks_api::*;

const QUEUE_MS: usize = 80;
const DEVICE_TIMEOUT: Duration = Duration::from_secs(2);
static CONTROL: Mutex<()> = Mutex::new(());

struct CallbackState {
    queue: UnsafeCell<Consumer<i32>>,
    owner: Thread,
    container: Container,
    channels: usize,
    finishing: AtomicBool,
}

unsafe extern "C" fn render(
    _: *const c_void,
    output: *mut c_void,
    frames: c_ulong,
    _: *const c_void,
    _: c_ulong,
    user: *mut c_void,
) -> c_int {
    // SAFETY: the stream keeps the box alive until close. PortAudio serializes callbacks for this stream.
    let state = unsafe { &*user.cast::<CallbackState>() };
    if output.is_null() || frames == 0 {
        return 0;
    }
    // SAFETY: this is the only consumer while callbacks are running.
    let queue = unsafe { &mut *state.queue.get() };
    let width = state.container.bytes();
    let len = frames as usize * state.channels * width;
    // SAFETY: this is the writable interleaved output buffer for the configured sample format.
    let bytes = unsafe { std::slice::from_raw_parts_mut(output.cast::<u8>(), len) };
    let available = queue.slots().min(frames as usize * state.channels);
    let queued_bytes = available * width;
    if let Ok(chunk) = queue.read_chunk(available) {
        let (first, second) = chunk.as_slices();
        for (sample, value) in bytes[..queued_bytes]
            .chunks_exact_mut(width)
            .zip(first.iter().chain(second))
        {
            sample.copy_from_slice(&value.to_le_bytes()[(4 - width)..]);
        }
        chunk.commit_all();
        bytes[queued_bytes..].fill(0);
    } else {
        bytes.fill(0);
    }
    state.owner.unpark();
    if state.finishing.load(Ordering::Acquire) && queue.is_empty() {
        1 // paComplete. The backend drains its in-flight buffers.
    } else {
        0 // paContinue
    }
}

/// Owns the callback address without borrowing it mutably while PortAudio can call it.
struct CallbackHandle(ptr::NonNull<CallbackState>);

impl CallbackHandle {
    fn new(state: CallbackState) -> Self {
        Self(ptr::NonNull::from(Box::leak(Box::new(state))))
    }

    fn state(&self) -> &CallbackState {
        // SAFETY: this address is initialized and owned by the handle until drop.
        unsafe { self.0.as_ref() }
    }

    fn user_data(&self) -> *mut c_void {
        self.0.as_ptr().cast()
    }
}

impl Drop for CallbackHandle {
    fn drop(&mut self) {
        // SAFETY: this is the allocation from new. The owning stream has stopped callbacks before drop.
        drop(unsafe { Box::from_raw(self.0.as_ptr()) });
    }
}

/// Speaker bits in the decoder's PCM channel order.
fn channel_mask(channels: usize) -> Option<u32> {
    Some(match channels {
        1 => 0x004, // C
        2 => 0x003, // FL FR
        3 => 0x007, // FL FR FC
        4 => 0x107, // FL FR FC BC
        5 => 0x037, // FL FR FC BL BR
        6 => 0x03f, // FL FR FC LFE BL BR
        7 => 0x13f, // FL FR FC LFE BL BR BC
        8 => 0x0ff, // FL FR FC LFE BL BR FLC FRC
        _ => return None,
    })
}

struct Stream {
    api: Api,
    handle: Handle,
    write_queue: Producer<i32>,
    callback: CallbackHandle,
    latency_frames: u64,
    started: bool,
}

// SAFETY: exclusive ownership serializes all stream operations. Only PortAudio accesses the
// consumer while the stream runs; it is accessed by Rust again after abort or close returns.
unsafe impl Send for Stream {}

impl Stream {
    fn open(path: &Path, device: Option<c_int>, want: StreamFormat) -> Result<(Self, Negotiated), SinkError> {
        let api = Api::load(path).map_err(|error| SinkError::Io(std::io::Error::other(error)))?;
        let _guard = CONTROL.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: the DLL stays alive and all initialization and stream opens are serialized.
        api.check(unsafe { (api.initialize)() })?;
        match Self::open_initialized(api, device, want) {
            Ok(open) => Ok(open),
            Err((api, error)) => {
                // SAFETY: balances the successful call to Pa_Initialize.
                unsafe { (api.terminate)() };
                Err(error)
            }
        }
    }

    fn open_initialized(
        api: Api,
        device: Option<c_int>,
        want: StreamFormat,
    ) -> Result<(Self, Negotiated), (Api, SinkError)> {
        let result = (|| {
            let (container, sample_format, valid_bits) = match want.bits {
                1..=16 => (Container::I16, 8, 16),
                17..=24 => (Container::I24Packed, 4, 24),
                25..=32 => (Container::I32, 2, 32),
                _ => return Err(SinkError::Unsupported),
            };
            let channels = usize::from(want.channels);
            let channel_mask = channel_mask(channels).ok_or(SinkError::Unsupported)?;
            if !(1..=768_000).contains(&want.rate) {
                return Err(SinkError::Unsupported);
            }
            // SAFETY: the API is initialized inside the control lock. The info is valid until termination.
            let (device, name) = unsafe {
                let index = (api.host_index)(WDM_KS);
                let host = (api.host_info)(index)
                    .as_ref()
                    .ok_or_else(|| SinkError::Io(std::io::Error::other("PortAudio has no WDM-KS host API")))?;
                let device = device.unwrap_or(host.default_output);
                let info = (api.device_info)(device).as_ref().ok_or(SinkError::Invalidated)?;
                if info.host_api != index || info.max_output_channels < c_int::from(want.channels) {
                    return Err(SinkError::Unsupported);
                }
                (device, CStr::from_ptr(info.name).to_string_lossy().into_owned())
            };
            let capacity = (want.rate as usize * QUEUE_MS / 1000).max(2) * channels;
            let (write_queue, queue) = RingBuffer::new(capacity);
            let callback = CallbackHandle::new(CallbackState {
                queue: UnsafeCell::new(queue),
                owner: thread::current(),
                container,
                channels,
                finishing: AtomicBool::new(false),
            });
            let mut info = KsInfo {
                size: std::mem::size_of::<KsInfo>() as c_ulong,
                host_api: WDM_KS,
                version: 1,
                flags: REQUIRE_EXACT_OUTPUT | USE_CHANNEL_MASK,
                packets: 0,
                channel_mask,
            };
            let params = StreamParams {
                device,
                channels: c_int::from(want.channels),
                sample_format,
                latency: 0.02,
                ks_info: &mut info,
            };
            let mut handle = ptr::null_mut();
            // SAFETY: the parameters live through the call and the callback state is pinned by its Box.
            // A stock DLL rejects the exact-format flag; the supported DLL never retries with a weaker format.
            let code = unsafe {
                (api.open)(
                    &mut handle,
                    ptr::null(),
                    &params,
                    f64::from(want.rate),
                    0,
                    CLIP_AND_DITHER_OFF,
                    render,
                    callback.user_data(),
                )
            };
            if code == -9984 {
                return Err(SinkError::Io(std::io::Error::other(
                    "The PortAudio DLL does not support strict WDM-KS format negotiation",
                )));
            }
            api.check(code)?;
            // SAFETY: the handle was opened successfully, and is closed if stream validation fails.
            let actual = unsafe { (api.stream_info)(handle).as_ref() };
            let Some(actual) = actual.filter(|actual| actual.sample_rate == f64::from(want.rate)) else {
                unsafe { (api.close)(handle) };
                return Err(SinkError::Unsupported);
            };
            let latency_frames = (actual.output_latency * actual.sample_rate).round() as u64;
            let negotiated = Negotiated {
                rate: want.rate,
                channels: want.channels,
                container,
                valid_bits,
                // A successfully opened KS render pin need not own the other pins exposed by the driver.
                exclusive: false,
                backend: "WDM-KS direct, integer, native rate",
                device: name,
            };
            Ok((handle, write_queue, callback, latency_frames, negotiated))
        })();
        match result {
            Ok((handle, write_queue, callback, latency_frames, negotiated)) => Ok((
                Self {
                    api,
                    handle,
                    write_queue,
                    callback,
                    latency_frames,
                    started: false,
                },
                negotiated,
            )),
            Err(error) => Err((api, error)),
        }
    }

    fn start(&mut self) -> Result<(), SinkError> {
        if !self.started {
            // SAFETY: this handle is open and stream control is single-owner.
            self.api.check(unsafe { (self.api.start)(self.handle) })?;
            self.started = true;
        }
        Ok(())
    }

    fn queued_samples(&self) -> usize {
        self.write_queue.buffer().capacity() - self.write_queue.slots()
    }

    fn active(&self) -> Result<bool, SinkError> {
        // SAFETY: the stream handle remains open until Drop.
        let status = unsafe { (self.api.active)(self.handle) };
        self.api.check(status)?;
        Ok(status > 0)
    }

    fn write(&mut self, frames: &[i32]) -> Result<usize, SinkError> {
        let channels = self.callback.state().channels;
        let deadline = Instant::now() + DEVICE_TIMEOUT;
        while self.write_queue.slots() < channels {
            if !self.active()? {
                return Err(SinkError::Invalidated);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(SinkError::Io(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "WDM-KS render stalled",
                )));
            }
            thread::park_timeout(remaining);
        }
        // The consumer can only increase the number of free samples.
        let count = frames.len().min(self.write_queue.slots()) / channels * channels;
        let (queued, _) = self.write_queue.push_partial_slice(&frames[..count]);
        debug_assert_eq!(queued.len(), count);
        if self.queued_samples() >= self.write_queue.buffer().capacity() / 2 {
            self.start()?;
        }
        Ok(count / channels)
    }

    fn drain(&mut self) -> Result<(), SinkError> {
        if !self.started && self.queued_samples() == 0 {
            return Ok(());
        }
        self.callback.state().finishing.store(true, Ordering::Release);
        self.start()?;
        let deadline = Instant::now() + DEVICE_TIMEOUT;
        while self.active()? {
            if Instant::now() >= deadline {
                return Err(SinkError::Io(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "WDM-KS drain timed out",
                )));
            }
            thread::park_timeout(Duration::from_millis(10));
        }
        Ok(())
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        let _guard = CONTROL.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: close aborts an active stream and waits for callbacks before the Box or DLL are dropped.
        unsafe {
            (self.api.close)(self.handle);
            (self.api.terminate)();
        }
    }
}

pub struct KsSink {
    path: PathBuf,
    device: Option<c_int>,
    stream: Option<Stream>,
    resume_format: Option<StreamFormat>,
    format: Option<StreamFormat>,
    events_tx: Sender<DeviceEvent>,
    events_rx: Option<Receiver<DeviceEvent>>,
}

impl KsSink {
    pub fn from_env() -> Result<Self, String> {
        let path = std::env::var_os("ADAM_KS_PORTAUDIO")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .ok_or("Set ADAM_KS_PORTAUDIO to the absolute path of the strict WDM-KS PortAudio DLL")?;
        let device = match std::env::var("ADAM_KS_DEVICE") {
            Ok(value) => Some(
                value
                    .parse::<c_int>()
                    .ok()
                    .filter(|&device| device >= 0)
                    .ok_or("ADAM_KS_DEVICE must be a non-negative PortAudio device index")?,
            ),
            Err(std::env::VarError::NotPresent) => None,
            Err(error) => return Err(error.to_string()),
        };
        let (events_tx, events_rx) = channel();
        Ok(Self {
            path,
            device,
            stream: None,
            format: None,
            resume_format: None,
            events_tx,
            events_rx: Some(events_rx),
        })
    }

    fn notify(&self, error: SinkError) {
        let _ = self.events_tx.send(match error {
            SinkError::Busy => DeviceEvent::Busy,
            SinkError::Invalidated => DeviceEvent::Invalidated,
            _ => DeviceEvent::FormatLost,
        });
    }
}

impl AudioOutputSink for KsSink {
    fn open(&mut self, want: StreamFormat) -> Result<Negotiated, SinkError> {
        self.close();
        let (stream, negotiated) = Stream::open(&self.path, self.device, want)?;
        self.stream = Some(stream);
        self.format = Some(want);
        Ok(negotiated)
    }

    fn write(&mut self, frames: &[i32]) -> Result<usize, SinkError> {
        self.stream.as_mut().ok_or(SinkError::Invalidated)?.write(frames)
    }

    fn delay_frames(&self) -> u64 {
        self.stream.as_ref().map_or(0, |stream| {
            (stream.queued_samples() / stream.callback.state().channels) as u64
                + if stream.started { stream.latency_frames } else { 0 }
        })
    }

    fn pause(&mut self) {
        if self.stream.is_some() {
            self.drain();
            self.stream = None;
            self.resume_format = self.format.take();
        }
    }

    fn resume(&mut self) {
        if let Some(format) = self.resume_format.take()
            && let Err(error) = self.open(format)
        {
            self.notify(error);
        }
    }

    fn flush(&mut self) {
        if let Some(format) = self.format
            && let Err(error) = self.open(format)
        {
            self.notify(error);
        }
    }

    fn drain(&mut self) {
        if let Some(stream) = &mut self.stream
            && let Err(error) = stream.drain()
        {
            self.notify(error);
        }
    }

    fn close(&mut self) {
        self.stream = None;
        self.format = None;
        self.resume_format = None;
    }

    fn events(&mut self) -> Option<Receiver<DeviceEvent>> {
        self.events_rx.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callback_preserves_integer_samples_and_completes_after_the_last_frame() {
        let samples = [0x1234_5600_i32, -256, i32::MIN, 0x0000_0100];
        let (mut producer, queue) = RingBuffer::new(16);
        let (queued, _) = producer.push_partial_slice(&samples);
        assert_eq!(queued, &samples);
        let context = CallbackHandle::new(CallbackState {
            queue: UnsafeCell::new(queue),
            owner: thread::current(),
            container: Container::I24Packed,
            channels: 2,
            finishing: AtomicBool::new(true),
        });
        let mut output = [0xffu8; 18];
        // SAFETY: three stereo frames in a buffer of six packed 24-bit samples.
        let result = unsafe {
            render(
                ptr::null(),
                output.as_mut_ptr().cast(),
                3,
                ptr::null(),
                0,
                context.user_data(),
            )
        };
        assert_eq!(result, 1);
        assert_eq!(
            output,
            [
                0x56, 0x34, 0x12, 0xff, 0xff, 0xff, 0, 0, 0x80, 1, 0, 0, 0, 0, 0, 0, 0, 0
            ]
        );
        assert_eq!(producer.slots(), 16);
    }

    #[test]
    fn channel_masks_match_the_decoded_layout() {
        assert_eq!(channel_mask(4), Some(0x107));
        assert_eq!(channel_mask(7), Some(0x13f));
        assert_eq!(channel_mask(8), Some(0xff));
        assert_eq!(channel_mask(9), None);
    }
}
