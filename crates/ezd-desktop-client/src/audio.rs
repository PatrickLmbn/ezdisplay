//! Host audio playback for the desktop client.
//!
//! Receives Opus or raw PCM packets from [`ezd_client_core::ClientHandler`], decodes Opus on a
//! background thread via `ezd-ffmpeg` (when used), buffers them in an adaptive [`Jitter`] FIFO,
//! and feeds the local audio output device (PipeWire on Linux, WASAPI on Windows).

use anyhow::{Result, bail};
use ezd_ffmpeg::{OpusDecoder, opus_decoder_available};
use ezd_proto::{AudioCodec, AudioStream, AudioVolume, ClientAudio, SampleFormat};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

/// Preferred output sample rate in Hz; the host streams at 48 kHz.
pub const SAMPLE_RATE: u32 = 48_000;
/// Initial and minimum prebuffer target in milliseconds.
const MIN_TARGET_MS: u32 = 20;
/// Upper bound for the adaptive prebuffer target in milliseconds.
const MAX_TARGET_MS: u32 = 80;
/// Step added to the prebuffer target after an underrun.
const TARGET_STEP_UP_MS: u32 = 10;
/// Step subtracted from the prebuffer target after [`CALM_SECS`] without underruns.
const TARGET_STEP_DOWN_MS: u32 = 5;
/// Continuous playback duration without an underrun before reducing the prebuffer target.
const CALM_SECS: u32 = 30;
/// Buffer excess above `target + HARD_CAP_MS` is discarded down to `target`.
const HARD_CAP_MS: u32 = 40;
/// Clock drift: start dropping one frame per pull above `target + DRIFT_START_MS`.
const DRIFT_START_MS: u32 = 20;
/// Clock drift: stop dropping single frames once below `target + DRIFT_STOP_MS`.
const DRIFT_STOP_MS: u32 = 10;
/// Decoded/encoded packets queued between the session thread and the Opus decode thread (~1.3 s).
const DECODE_QUEUE_PACKETS: usize = 64;

/// Builds the [`ClientAudio`] capability descriptor sent to the host during handshake.
pub fn client_audio_caps(enabled: bool) -> ClientAudio {
    if !enabled {
        return ClientAudio::none();
    }
    let mut codecs = Vec::with_capacity(2);
    if opus_decoder_available() {
        codecs.push(AudioCodec::Opus);
    }
    codecs.push(AudioCodec::Pcm);
    ClientAudio {
        enabled: true,
        sample_rates: vec![SAMPLE_RATE],
        max_channels: 2,
        formats: vec![SampleFormat::F32, SampleFormat::S16],
        codecs,
    }
}

/// Converts a perceptual `[0.0, 1.0]` volume and mute flag to a linear amplitude multiplier.
pub fn volume_to_gain(vol: AudioVolume) -> f32 {
    if vol.muted || !vol.volume.is_finite() {
        return 0.0;
    }
    vol.volume.clamp(0.0, 1.0).powi(3)
}

/// Lock-free linear gain shared with the real-time audio callback thread.
#[derive(Debug)]
struct SharedGain(AtomicU32);

impl SharedGain {
    fn new(gain: f32) -> Self {
        Self(AtomicU32::new(gain.to_bits()))
    }

    fn set(&self, vol: AudioVolume) {
        self.0
            .store(volume_to_gain(vol).to_bits(), Ordering::Relaxed);
    }

    fn get(&self) -> f32 {
        f32::from_bits(self.0.load(Ordering::Relaxed))
    }
}

/// Counters shared between the packet receiver, audio thread, and session teardown log.
#[derive(Default)]
struct AudioStats {
    packets: AtomicU64,
    underruns: AtomicU64,
    dropped_frames: AtomicU64,
}

impl AudioStats {
    fn snapshot(&self) -> (u64, u64, u64) {
        (
            self.packets.load(Ordering::Relaxed),
            self.underruns.load(Ordering::Relaxed),
            self.dropped_frames.load(Ordering::Relaxed),
        )
    }
}

/// Interleaved `f32` FIFO with an adaptive prebuffer and latency cap.
struct Jitter {
    rate: usize,
    channels: usize,
    buf: VecDeque<f32>,
    target_ms: u32,
    playing: bool,
    calm_frames: u64,
    draining: bool,
}

impl Jitter {
    fn new(rate: u32, channels: usize) -> Self {
        let channels = channels.max(1);
        let rate = rate.max(1) as usize;
        Self {
            rate,
            channels,
            buf: VecDeque::with_capacity((rate * 150 / 1000) * channels),
            target_ms: MIN_TARGET_MS,
            playing: false,
            calm_frames: 0,
            draining: false,
        }
    }

    fn samples(&self, ms: u32) -> usize {
        (self.rate * ms as usize / 1000) * self.channels
    }

    /// Appends interleaved `samples`. Drops the oldest frames above `target + HARD_CAP_MS`.
    /// Returns the number of sample frames dropped.
    fn push(&mut self, samples: &[f32]) -> usize {
        let usable = samples.len() / self.channels * self.channels;
        if usable == 0 {
            return 0;
        }
        self.buf.extend(samples[..usable].iter().copied());
        let target = self.samples(self.target_ms);
        if self.buf.len() <= target + self.samples(HARD_CAP_MS) {
            return 0;
        }
        let drop = (self.buf.len() - target) / self.channels * self.channels;
        self.buf.drain(..drop);
        self.draining = false;
        drop / self.channels
    }

    /// Fills `out` with buffered audio (or silence while prebuffering / on underrun).
    /// Returns `(underrun, drift_dropped_frames)`.
    fn pull_counting(&mut self, out: &mut [f32]) -> (bool, usize) {
        let target = self.samples(self.target_ms);
        if !self.playing {
            if self.buf.len() < target {
                out.fill(0.0);
                return (false, 0);
            }
            self.playing = true;
        }

        let mut dropped = 0;
        if self.draining {
            if self.buf.len() < target + self.samples(DRIFT_STOP_MS) {
                self.draining = false;
            }
        } else if self.buf.len() > target + self.samples(DRIFT_START_MS) {
            self.draining = true;
        }
        if self.draining && self.buf.len() > self.channels {
            self.buf.drain(..self.channels);
            dropped = 1;
        }

        let n = out.len().min(self.buf.len());
        for (dst, src) in out.iter_mut().zip(self.buf.drain(..n)) {
            *dst = src;
        }
        let frames = (n / self.channels) as u64;
        if n < out.len() {
            out[n..].fill(0.0);
            self.playing = false;
            self.draining = false;
            self.calm_frames = 0;
            self.target_ms = (self.target_ms + TARGET_STEP_UP_MS).min(MAX_TARGET_MS);
            return (true, dropped);
        }

        self.calm_frames += frames;
        if self.calm_frames >= self.rate as u64 * u64::from(CALM_SECS) {
            self.calm_frames = 0;
            self.target_ms = self
                .target_ms
                .saturating_sub(TARGET_STEP_DOWN_MS)
                .max(MIN_TARGET_MS);
        }
        (false, dropped)
    }

    #[cfg(test)]
    fn target_ms(&self) -> u32 {
        self.target_ms
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.buf.len()
    }
}

/// Decodes little-endian interleaved PCM bytes into `f32` samples, ignoring trailing partial bytes.
fn pcm_to_f32(data: &[u8], format: SampleFormat, out: &mut Vec<f32>) {
    out.clear();
    match format {
        SampleFormat::S16 => out.extend(
            data.as_chunks::<2>()
                .0
                .iter()
                .map(|b| f32::from(i16::from_le_bytes(*b)) / 32768.0),
        ),
        SampleFormat::F32 => out.extend(
            data.as_chunks::<4>()
                .0
                .iter()
                .map(|b| f32::from_le_bytes(*b)),
        ),
    }
}

enum PacketSink {
    Opus(SyncSender<Vec<u8>>),
    Pcm {
        format: SampleFormat,
        scratch: Mutex<Vec<f32>>,
    },
}

/// Active audio playback pipeline for one negotiated [`AudioStream`].
pub struct AudioPlayer {
    sink: Option<PacketSink>,
    jitter: Arc<Mutex<Jitter>>,
    gain: Arc<SharedGain>,
    stats: Arc<AudioStats>,
    decode_thread: Option<JoinHandle<()>>,
    backend: Option<backend::BackendHandle>,
}

impl AudioPlayer {
    /// Opens the decoder (if Opus) and starts the local audio output stream for `stream`.
    pub fn open(stream: &AudioStream) -> Result<Self> {
        if stream.sample_rate == 0 {
            bail!("invalid audio sample rate: 0");
        }
        if !(1..=2).contains(&stream.channels) {
            bail!("unsupported audio channel count: {}", stream.channels);
        }

        let jitter = Arc::new(Mutex::new(Jitter::new(
            stream.sample_rate,
            stream.channels as usize,
        )));
        let gain = Arc::new(SharedGain::new(1.0));
        let stats = Arc::new(AudioStats::default());

        let (sink, decode_thread) = match stream.codec {
            AudioCodec::Opus => {
                if stream.sample_rate != SAMPLE_RATE {
                    bail!(
                        "Opus stream rate {} Hz does not match {SAMPLE_RATE} Hz",
                        stream.sample_rate
                    );
                }
                let decoder = OpusDecoder::open(stream.channels, &stream.codec_config)?;
                let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(DECODE_QUEUE_PACKETS);
                let dec_jitter = jitter.clone();
                let dec_stats = stats.clone();
                let handle = std::thread::Builder::new()
                    .name("ezd-desktop-audio-dec".into())
                    .spawn(move || opus_decode_worker(decoder, rx, dec_jitter, dec_stats))?;
                (PacketSink::Opus(tx), Some(handle))
            }
            AudioCodec::Pcm => (
                PacketSink::Pcm {
                    format: stream.format,
                    scratch: Mutex::new(Vec::new()),
                },
                None,
            ),
        };

        let backend = backend::BackendHandle::start(
            stream.sample_rate,
            stream.channels,
            jitter.clone(),
            gain.clone(),
            stats.clone(),
        )?;

        tracing::info!(
            codec = ?stream.codec,
            sample_rate = stream.sample_rate,
            channels = stream.channels,
            format = ?stream.format,
            "audio playback started"
        );

        Ok(Self {
            sink: Some(sink),
            jitter,
            gain,
            stats,
            decode_thread,
            backend: Some(backend),
        })
    }

    /// Updates playback gain and mute state from the host volume control.
    pub fn set_volume(&self, volume: AudioVolume) {
        self.gain.set(volume);
    }

    /// Enqueues one encoded or PCM audio packet from the host.
    pub fn push_packet(&self, data: &[u8]) {
        self.stats.packets.fetch_add(1, Ordering::Relaxed);
        let Some(sink) = &self.sink else {
            return;
        };
        match sink {
            PacketSink::Opus(tx) => match tx.try_send(data.to_vec()) {
                Ok(()) => {}
                Err(TrySendError::Full(_)) => {
                    tracing::debug!("dropping audio packet: decode queue full");
                }
                Err(TrySendError::Disconnected(_)) => {}
            },
            PacketSink::Pcm { format, scratch } => {
                let Ok(mut buf) = scratch.lock() else {
                    return;
                };
                pcm_to_f32(data, *format, &mut buf);
                if buf.is_empty() {
                    return;
                }
                if let Ok(mut j) = self.jitter.lock() {
                    let dropped = j.push(&buf);
                    if dropped > 0 {
                        self.stats
                            .dropped_frames
                            .fetch_add(dropped as u64, Ordering::Relaxed);
                    }
                }
            }
        }
    }
}

impl Drop for AudioPlayer {
    fn drop(&mut self) {
        // Close the decode channel first so `opus_decode_worker` exits promptly.
        self.sink.take();
        if let Some(t) = self.decode_thread.take() {
            let _ = t.join();
        }
        if let Some(mut b) = self.backend.take() {
            b.stop();
        }
        let (packets, underruns, dropped) = self.stats.snapshot();
        tracing::info!(
            packets,
            underruns,
            dropped_frames = dropped,
            "audio playback stopped"
        );
    }
}

fn opus_decode_worker(
    mut decoder: OpusDecoder,
    rx: mpsc::Receiver<Vec<u8>>,
    jitter: Arc<Mutex<Jitter>>,
    stats: Arc<AudioStats>,
) {
    while let Ok(pkt) = rx.recv() {
        match decoder.decode(&pkt) {
            Ok(samples) if !samples.is_empty() => {
                if let Ok(mut j) = jitter.lock() {
                    let dropped = j.push(&samples);
                    if dropped > 0 {
                        stats
                            .dropped_frames
                            .fetch_add(dropped as u64, Ordering::Relaxed);
                    }
                }
            }
            Ok(_) => {}
            Err(e) => {
                tracing::debug!(error = %e, "opus packet decode failed");
            }
        }
    }
}

/// Copies `want_frames * channels` from `jitter` into `out` (little-endian `f32`), applying
/// `gain` and updating `stats`.
fn fill_f32_le_bytes(
    out: &mut [u8],
    want_frames: usize,
    channels: usize,
    jitter: &Mutex<Jitter>,
    gain: &SharedGain,
    stats: &AudioStats,
    scratch: &mut Vec<f32>,
) {
    let n_samples = want_frames * channels;
    scratch.resize(n_samples, 0.0);
    let (underrun, drift_dropped) = if let Ok(mut j) = jitter.lock() {
        j.pull_counting(&mut scratch[..n_samples])
    } else {
        scratch.fill(0.0);
        (false, 0)
    };
    if underrun {
        stats.underruns.fetch_add(1, Ordering::Relaxed);
    }
    if drift_dropped > 0 {
        stats
            .dropped_frames
            .fetch_add(drift_dropped as u64, Ordering::Relaxed);
    }
    let g = gain.get();
    let byte_len = n_samples * size_of::<f32>();
    for (dst, &sample) in out[..byte_len]
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(scratch.iter())
    {
        let scaled = (sample * g).clamp(-1.0, 1.0);
        *dst = scaled.to_le_bytes();
    }
}

#[cfg(target_os = "linux")]
mod backend {
    use super::{AudioStats, Jitter, SharedGain, fill_f32_le_bytes};
    use anyhow::{Result, anyhow, bail};
    use pipewire as pw;
    use pw::properties::properties;
    use pw::spa;
    use pw::spa::pod::Pod;
    use pw::spa::sys as spa_sys;
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::{Arc, Mutex, mpsc};
    use std::thread::JoinHandle;
    use std::time::Duration;

    const INIT_TIMEOUT: Duration = Duration::from_secs(3);
    /// Requests a 10 ms quantum (480 samples at 48 kHz) to match our packet cadence.
    const NODE_LATENCY: &str = "480/48000";

    pub(super) struct BackendHandle {
        stop_tx: Option<pw::channel::Sender<()>>,
        thread: Option<JoinHandle<()>>,
    }

    impl BackendHandle {
        pub(super) fn start(
            sample_rate: u32,
            channels: u8,
            jitter: Arc<Mutex<Jitter>>,
            gain: Arc<SharedGain>,
            stats: Arc<AudioStats>,
        ) -> Result<Self> {
            let (init_tx, init_rx) = mpsc::sync_channel::<Result<(), String>>(1);
            let (stop_tx, stop_rx) = pw::channel::channel::<()>();

            let thread = std::thread::Builder::new()
                .name("ezd-desktop-audio-pw".into())
                .spawn(move || {
                    if let Err(e) = run_pipewire(
                        sample_rate,
                        channels,
                        jitter,
                        gain,
                        stats,
                        stop_rx,
                        &init_tx,
                    ) {
                        tracing::warn!("PipeWire audio playback ended: {e}");
                        let _ = init_tx.try_send(Err(e));
                    }
                })?;

            match init_rx.recv_timeout(INIT_TIMEOUT) {
                Ok(Ok(())) => Ok(Self {
                    stop_tx: Some(stop_tx),
                    thread: Some(thread),
                }),
                Ok(Err(e)) => {
                    let _ = stop_tx.send(());
                    let _ = thread.join();
                    Err(anyhow!("{e}"))
                }
                Err(_) => {
                    let _ = stop_tx.send(());
                    bail!("PipeWire audio playback did not start in time")
                }
            }
        }

        pub(super) fn stop(&mut self) {
            if let Some(tx) = self.stop_tx.take() {
                let _ = tx.send(());
            }
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }

    fn channel_positions(channels: u8) -> [u32; spa::param::audio::MAX_CHANNELS] {
        let mut pos = [0; spa::param::audio::MAX_CHANNELS];
        if channels == 1 {
            pos[0] = spa_sys::SPA_AUDIO_CHANNEL_MONO;
        } else {
            pos[0] = spa_sys::SPA_AUDIO_CHANNEL_FL;
            pos[1] = spa_sys::SPA_AUDIO_CHANNEL_FR;
        }
        pos
    }

    fn run_pipewire(
        sample_rate: u32,
        channels: u8,
        jitter: Arc<Mutex<Jitter>>,
        gain: Arc<SharedGain>,
        stats: Arc<AudioStats>,
        stop_rx: pw::channel::Receiver<()>,
        init_tx: &mpsc::SyncSender<Result<(), String>>,
    ) -> Result<(), String> {
        let err = |what: &str, e: pw::Error| format!("{what}: {e}");
        pw::init();

        let mainloop =
            pw::main_loop::MainLoopRc::new(None).map_err(|e| err("PipeWire main loop", e))?;
        let context =
            pw::context::ContextRc::new(&mainloop, None).map_err(|e| err("PipeWire context", e))?;
        let core = context
            .connect_rc(None)
            .map_err(|e| err("PipeWire connect", e))?;

        let ch_str = channels.to_string();
        let props = properties! {
            *pw::keys::MEDIA_TYPE => "Audio",
            *pw::keys::MEDIA_CATEGORY => "Playback",
            *pw::keys::MEDIA_ROLE => "Music",
            *pw::keys::AUDIO_CHANNELS => ch_str.as_str(),
            *pw::keys::NODE_LATENCY => NODE_LATENCY,
        };
        let stream = pw::stream::StreamRc::new(core, "ezdisplay", props)
            .map_err(|e| err("PipeWire stream", e))?;

        let ch = channels as usize;
        let stride = size_of::<f32>() * ch;
        let ready = Rc::new(Cell::new(false));
        let failure: Rc<std::cell::RefCell<Option<String>>> = Default::default();
        let mut scratch = Vec::<f32>::new();
        let fallback_frames = (sample_rate as usize / 100).max(1);

        let _stream_listener = {
            let ml = mainloop.clone();
            let ready = ready.clone();
            let failure = failure.clone();
            let init_tx = init_tx.clone();
            stream
                .add_local_listener()
                .state_changed(move |_, _, old, new| {
                    tracing::debug!("PipeWire playback state {old:?} -> {new:?}");
                    match new {
                        pw::stream::StreamState::Paused | pw::stream::StreamState::Streaming => {
                            if !ready.replace(true) {
                                let _ = init_tx.send(Ok(()));
                            }
                        }
                        pw::stream::StreamState::Error(msg) => {
                            let e = format!("PipeWire playback stream error: {msg}");
                            *failure.borrow_mut() = Some(e.clone());
                            if !ready.replace(true) {
                                let _ = init_tx.try_send(Err(e));
                            }
                            ml.quit();
                        }
                        pw::stream::StreamState::Unconnected
                            if matches!(
                                old,
                                pw::stream::StreamState::Paused
                                    | pw::stream::StreamState::Streaming
                            ) =>
                        {
                            *failure.borrow_mut() =
                                Some("PipeWire playback stream disconnected".into());
                            ml.quit();
                        }
                        _ => {}
                    }
                })
                .process(move |stream, ()| {
                    let Some(mut buffer) = stream.dequeue_buffer() else {
                        return;
                    };
                    let requested = buffer.requested() as usize;
                    let Some(data) = buffer.datas_mut().first_mut() else {
                        return;
                    };
                    let n_frames = if let Some(slice) = data.data() {
                        let cap_frames = slice.len() / stride;
                        let want_frames = if requested > 0 {
                            cap_frames.min(requested)
                        } else {
                            cap_frames.min(fallback_frames)
                        };
                        fill_f32_le_bytes(
                            slice,
                            want_frames,
                            ch,
                            &jitter,
                            &gain,
                            &stats,
                            &mut scratch,
                        );
                        want_frames
                    } else {
                        0
                    };
                    let chunk = data.chunk_mut();
                    *chunk.offset_mut() = 0;
                    *chunk.stride_mut() = stride as _;
                    *chunk.size_mut() = (stride * n_frames) as _;
                })
                .register()
                .map_err(|e| err("PipeWire stream listener", e))?
        };

        let mut info = spa::param::audio::AudioInfoRaw::new();
        info.set_format(spa::param::audio::AudioFormat::F32LE);
        info.set_rate(sample_rate);
        info.set_channels(u32::from(channels));
        info.set_position(channel_positions(channels));

        let format_bytes = spa::pod::serialize::PodSerializer::serialize(
            std::io::Cursor::new(Vec::new()),
            &spa::pod::Value::Object(spa::pod::Object {
                type_: spa_sys::SPA_TYPE_OBJECT_Format,
                id: spa_sys::SPA_PARAM_EnumFormat,
                properties: info.into(),
            }),
        )
        .map_err(|e| format!("PipeWire audio format: {e:?}"))?
        .0
        .into_inner();
        let mut params = [Pod::from_bytes(&format_bytes).ok_or("invalid audio format pod")?];

        stream
            .connect(
                spa::utils::Direction::Output,
                None,
                pw::stream::StreamFlags::AUTOCONNECT
                    | pw::stream::StreamFlags::MAP_BUFFERS
                    | pw::stream::StreamFlags::RT_PROCESS,
                &mut params,
            )
            .map_err(|e| err("PipeWire stream connect", e))?;

        let _stop_watch = {
            let ml = mainloop.clone();
            stop_rx.attach(mainloop.loop_(), move |()| ml.quit())
        };

        mainloop.run();
        let _ = stream.disconnect();

        if let Some(msg) = failure.borrow_mut().take() {
            return Err(msg);
        }
        Ok(())
    }
}

#[cfg(windows)]
mod backend {
    use super::{AudioStats, Jitter, SharedGain, fill_f32_le_bytes};
    use anyhow::{Result, anyhow, bail};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, mpsc};
    use std::thread::JoinHandle;
    use std::time::Duration;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Media::Audio::{
        AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
        AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, IAudioClient,
        IAudioRenderClient, IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX,
        WAVEFORMATEXTENSIBLE, WAVEFORMATEXTENSIBLE_0, eConsole, eRender,
    };
    use windows::Win32::System::Com::{
        CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
    };
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
    use windows::core::GUID;

    const INIT_TIMEOUT: Duration = Duration::from_secs(3);
    /// Requested WASAPI render buffer duration: 20 ms in 100-ns units.
    const BUFFER_HNS: i64 = 200_000;
    const WAIT_MS: u32 = 50;
    const SUBTYPE_IEEE_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
    const FORMAT_TAG_EXTENSIBLE: u16 = 0xFFFE;
    const SPEAKER_MONO: u32 = 0x4;
    const SPEAKER_STEREO: u32 = 0x3;

    pub(super) struct BackendHandle {
        stop: Arc<AtomicBool>,
        thread: Option<JoinHandle<()>>,
    }

    impl BackendHandle {
        pub(super) fn start(
            sample_rate: u32,
            channels: u8,
            jitter: Arc<Mutex<Jitter>>,
            gain: Arc<SharedGain>,
            stats: Arc<AudioStats>,
        ) -> Result<Self> {
            let stop = Arc::new(AtomicBool::new(false));
            let (init_tx, init_rx) = mpsc::sync_channel::<Result<(), String>>(1);
            let stop_t = stop.clone();
            let thread = std::thread::Builder::new()
                .name("ezd-desktop-audio-wasapi".into())
                .spawn(move || {
                    render_thread(
                        sample_rate,
                        channels,
                        jitter,
                        gain,
                        stats,
                        &stop_t,
                        &init_tx,
                    );
                })?;

            match init_rx.recv_timeout(INIT_TIMEOUT) {
                Ok(Ok(())) => Ok(Self {
                    stop,
                    thread: Some(thread),
                }),
                Ok(Err(e)) => {
                    stop.store(true, Ordering::SeqCst);
                    let _ = thread.join();
                    Err(anyhow!("{e}"))
                }
                Err(_) => {
                    stop.store(true, Ordering::SeqCst);
                    bail!("WASAPI audio playback did not start in time")
                }
            }
        }

        pub(super) fn stop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }

    struct EventGuard(HANDLE);
    impl Drop for EventGuard {
        fn drop(&mut self) {
            // SAFETY: `self.0` was created by `CreateEventW` and is closed once here.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    struct ComGuard;
    impl Drop for ComGuard {
        fn drop(&mut self) {
            // SAFETY: balanced with a successful `CoInitializeEx` on this thread.
            unsafe { CoUninitialize() }
        }
    }

    fn render_thread(
        sample_rate: u32,
        channels: u8,
        jitter: Arc<Mutex<Jitter>>,
        gain: Arc<SharedGain>,
        stats: Arc<AudioStats>,
        stop: &AtomicBool,
        init_tx: &mpsc::SyncSender<Result<(), String>>,
    ) {
        // SAFETY: COM is initialized on this dedicated thread and uninitialized by `ComGuard`.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_err() {
            let _ = init_tx.send(Err(format!("CoInitializeEx failed: {hr:?}")));
            return;
        }
        let _com = ComGuard;

        if let Err(e) = run_wasapi(sample_rate, channels, &jitter, &gain, &stats, stop, init_tx) {
            tracing::warn!("WASAPI audio playback ended: {e}");
            let _ = init_tx.try_send(Err(e));
        }
    }

    fn run_wasapi(
        sample_rate: u32,
        channels: u8,
        jitter: &Mutex<Jitter>,
        gain: &SharedGain,
        stats: &AudioStats,
        stop: &AtomicBool,
        init_tx: &mpsc::SyncSender<Result<(), String>>,
    ) -> Result<(), String> {
        let err = |what: &str, e: windows::core::Error| format!("{what}: {e}");
        let ch = usize::from(channels);
        let block_align = (ch * size_of::<f32>()) as u16;
        let avg_bytes_per_sec = sample_rate * u32::from(block_align);
        let channel_mask = if channels == 1 {
            SPEAKER_MONO
        } else {
            SPEAKER_STEREO
        };

        // SAFETY: COM objects and raw sample pointers live strictly within their WASAPI
        // `GetBuffer`/`ReleaseBuffer` scope on this initialized MTA thread.
        unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                    .map_err(|e| err("creating device enumerator", e))?;
            let device = enumerator
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .map_err(|e| err("opening default audio output device", e))?;
            let client: IAudioClient = device
                .Activate(CLSCTX_ALL, None)
                .map_err(|e| err("activating audio client", e))?;

            let wf = WAVEFORMATEXTENSIBLE {
                Format: WAVEFORMATEX {
                    wFormatTag: FORMAT_TAG_EXTENSIBLE,
                    nChannels: u16::from(channels),
                    nSamplesPerSec: sample_rate,
                    nAvgBytesPerSec: avg_bytes_per_sec,
                    nBlockAlign: block_align,
                    wBitsPerSample: 32,
                    cbSize: (size_of::<WAVEFORMATEXTENSIBLE>() - size_of::<WAVEFORMATEX>()) as u16,
                },
                Samples: WAVEFORMATEXTENSIBLE_0 {
                    wValidBitsPerSample: 32,
                },
                dwChannelMask: channel_mask,
                SubFormat: SUBTYPE_IEEE_FLOAT,
            };

            let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            client
                .Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    flags,
                    BUFFER_HNS,
                    0,
                    (&raw const wf).cast::<WAVEFORMATEX>(),
                    None,
                )
                .map_err(|e| err("initializing WASAPI render client", e))?;

            let buf_frames = client
                .GetBufferSize()
                .map_err(|e| err("reading WASAPI buffer size", e))?;
            let event = CreateEventW(None, false, false, None)
                .map_err(|e| err("creating WASAPI render event", e))?;
            let _event = EventGuard(event);
            client
                .SetEventHandle(event)
                .map_err(|e| err("setting WASAPI render event", e))?;
            let render: IAudioRenderClient = client
                .GetService()
                .map_err(|e| err("getting IAudioRenderClient", e))?;
            client
                .Start()
                .map_err(|e| err("starting WASAPI render stream", e))?;
            let _ = init_tx.send(Ok(()));

            let mut scratch = Vec::<f32>::new();
            while !stop.load(Ordering::SeqCst) {
                let padding = client
                    .GetCurrentPadding()
                    .map_err(|e| err("reading WASAPI padding", e))?;
                let avail = buf_frames.saturating_sub(padding) as usize;
                if avail > 0 {
                    let ptr = render
                        .GetBuffer(avail as u32)
                        .map_err(|e| err("acquiring WASAPI render buffer", e))?;
                    let slice =
                        std::slice::from_raw_parts_mut(ptr, avail * usize::from(block_align));
                    fill_f32_le_bytes(slice, avail, ch, jitter, gain, stats, &mut scratch);
                    render
                        .ReleaseBuffer(avail as u32, 0)
                        .map_err(|e| err("releasing WASAPI render buffer", e))?;
                }
                let _ = WaitForSingleObject(event, WAIT_MS);
            }
            let _ = client.Stop();
            Ok(())
        }
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
mod backend {
    use super::{AudioStats, Jitter, SharedGain};
    use anyhow::{Result, bail};
    use std::sync::{Arc, Mutex};

    pub(super) struct BackendHandle;

    impl BackendHandle {
        pub(super) fn start(
            _sample_rate: u32,
            _channels: u8,
            _jitter: Arc<Mutex<Jitter>>,
            _gain: Arc<SharedGain>,
            _stats: Arc<AudioStats>,
        ) -> Result<Self> {
            bail!("audio playback is not supported on this OS")
        }

        pub(super) fn stop(&mut self) {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jitter_waits_for_prebuffer_before_playing() {
        let mut j = Jitter::new(1000, 1);
        let mut out = [9.0; 10];
        let (underrun, _) = j.pull_counting(&mut out);
        assert!(!underrun);
        assert_eq!(out, [0.0; 10]);

        j.push(&[1.0; 19]);
        let (underrun, _) = j.pull_counting(&mut out);
        assert!(!underrun);
        assert_eq!(out, [0.0; 10]);

        j.push(&[2.0; 1]);
        let (underrun, _) = j.pull_counting(&mut out);
        assert!(!underrun);
        assert_eq!(out, [1.0; 10]);
    }

    #[test]
    fn jitter_grows_target_on_underrun_and_shrinks_after_calm_playback() {
        let mut j = Jitter::new(1000, 1);
        j.push(&[1.0; 25]);
        let mut out = [0.0; 20];
        assert_eq!(j.pull_counting(&mut out), (false, 0));
        assert_eq!(j.pull_counting(&mut out), (true, 0));
        assert_eq!(j.target_ms(), MIN_TARGET_MS + TARGET_STEP_UP_MS);

        let mut chunk = [0.0; 10];
        j.push(&[1.0; 40]);
        for _ in 0..(CALM_SECS * 100) {
            j.push(&[1.0; 10]);
            let (underrun, _) = j.pull_counting(&mut chunk);
            assert!(!underrun);
        }
        assert_eq!(
            j.target_ms(),
            MIN_TARGET_MS + TARGET_STEP_UP_MS - TARGET_STEP_DOWN_MS
        );
    }

    #[test]
    fn jitter_drops_excess_above_hard_cap_and_gradually_on_drift() {
        let mut j = Jitter::new(1000, 2);
        // 100 frames at 1000 Hz = 100 ms, above target (20 ms) + HARD_CAP_MS (40 ms).
        let dropped = j.push(&vec![1.0; 200]);
        assert_eq!(dropped, 80);
        assert_eq!(j.len(), 40);

        // Above target (20 ms) + DRIFT_START_MS (20 ms) = 40 frames (80 samples).
        let mut j2 = Jitter::new(1000, 2);
        j2.push(&vec![1.0; 90]);
        let mut out = [0.0; 2];
        let (underrun, drift) = j2.pull_counting(&mut out);
        assert!(!underrun);
        assert_eq!(drift, 1);
    }

    #[test]
    fn pcm_to_f32_converts_s16_and_f32_and_ignores_trailing_bytes() {
        let mut out = Vec::new();
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&i16::MIN.to_le_bytes());
        bytes.extend_from_slice(&16384i16.to_le_bytes());
        bytes.push(0xAA);
        pcm_to_f32(&bytes, SampleFormat::S16, &mut out);
        assert_eq!(out.len(), 2);
        assert!((out[0] + 1.0).abs() < 1e-6);
        assert!((out[1] - 0.5).abs() < 1e-6);

        let mut f_bytes = Vec::new();
        f_bytes.extend_from_slice(&(-0.25f32).to_le_bytes());
        f_bytes.extend_from_slice(&0.75f32.to_le_bytes());
        f_bytes.extend_from_slice(&[1, 2, 3]);
        pcm_to_f32(&f_bytes, SampleFormat::F32, &mut out);
        assert_eq!(out, vec![-0.25, 0.75]);
    }

    #[test]
    fn volume_to_gain_is_cubic_and_respects_mute() {
        assert_eq!(
            volume_to_gain(AudioVolume {
                volume: 0.5,
                muted: true
            }),
            0.0
        );
        assert_eq!(
            volume_to_gain(AudioVolume {
                volume: f32::NAN,
                muted: false
            }),
            0.0
        );
        assert!(
            (volume_to_gain(AudioVolume {
                volume: 0.5,
                muted: false
            }) - 0.125)
                .abs()
                < 1e-6
        );
        assert_eq!(
            volume_to_gain(AudioVolume {
                volume: 1.5,
                muted: false
            }),
            1.0
        );
    }

    #[test]
    fn client_audio_caps_reflects_enabled_flag() {
        assert!(!client_audio_caps(false).enabled);
        let on = client_audio_caps(true);
        assert!(on.enabled);
        assert_eq!(on.sample_rates, vec![SAMPLE_RATE]);
        assert_eq!(on.max_channels, 2);
        assert!(on.codecs.contains(&AudioCodec::Pcm));
    }
}
