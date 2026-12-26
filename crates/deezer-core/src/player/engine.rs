use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rodio::queue::SourcesQueueOutput;
use rodio::{Decoder, OutputStream, OutputStreamHandle, Sink, Source};
use tracing::{debug, info, warn};

use crate::api::models::{AudioQuality, DeezerError, TrackData};
use crate::player::eq::{EqHandle, Equalizer};
use crate::player::flac::{self, FlacDecoder};
use crate::player::state::{PlaybackStatus, PlayerState};
use crate::player::stream::{StreamHandle, StreamReader};

/// Audio handed to the engine: a fully downloaded file (offline tracks,
/// podcast episodes) or a track still streaming from the CDN.
pub enum AudioInput {
    Bytes(Cursor<Vec<u8>>),
    Stream(StreamReader),
}

impl From<Vec<u8>> for AudioInput {
    fn from(data: Vec<u8>) -> Self {
        Self::Bytes(Cursor::new(data))
    }
}

impl From<StreamReader> for AudioInput {
    fn from(reader: StreamReader) -> Self {
        Self::Stream(reader)
    }
}

impl AudioInput {
    /// Size for logs: the full length for downloaded audio, `None` while streaming.
    pub fn known_len(&self) -> Option<usize> {
        match self {
            Self::Bytes(c) => Some(c.get_ref().len()),
            Self::Stream(_) => None,
        }
    }

    /// Bytes readable without waiting: everything for a downloaded file, what
    /// has arrived so far for a stream.
    pub fn available_len(&self) -> u64 {
        match self {
            Self::Bytes(c) => c.get_ref().len() as u64,
            Self::Stream(s) => s.available_len(),
        }
    }

    fn stream_handle(&self) -> Option<StreamHandle> {
        match self {
            Self::Bytes(_) => None,
            Self::Stream(s) => Some(s.handle()),
        }
    }
}

impl Read for AudioInput {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Bytes(c) => c.read(buf),
            Self::Stream(s) => s.read(buf),
        }
    }
}

impl Seek for AudioInput {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        match self {
            Self::Bytes(c) => c.seek(pos),
            Self::Stream(s) => s.seek(pos),
        }
    }
}

/// Source that ends as soon as its flag is set. Lets a track queued for a
/// gapless transition be dropped without touching the one playing.
struct Cancellable<S> {
    inner: S,
    cancelled: Arc<AtomicBool>,
}

impl<S: Iterator> Iterator for Cancellable<S> {
    type Item = S::Item;

    fn next(&mut self) -> Option<S::Item> {
        if self.cancelled.load(Ordering::Relaxed) {
            return None;
        }
        self.inner.next()
    }
}

impl<S: Source<Item = i16>> Source for Cancellable<S> {
    fn current_frame_len(&self) -> Option<usize> {
        self.inner.current_frame_len()
    }

    fn channels(&self) -> u16 {
        self.inner.channels()
    }

    fn sample_rate(&self) -> u32 {
        self.inner.sample_rate()
    }

    fn total_duration(&self) -> Option<Duration> {
        self.inner.total_duration()
    }

    fn try_seek(&mut self, pos: Duration) -> Result<(), rodio::source::SeekError> {
        self.inner.try_seek(pos)
    }
}

/// Next track appended behind the current one in the sink, so it starts on
/// the exact sample the current one ends.
struct QueuedTrack {
    track: TrackData,
    quality: AudioQuality,
    stream: Option<StreamHandle>,
    cancelled: Arc<AtomicBool>,
}

/// Source bridge between a `Sink`'s `SourcesQueueOutput` and the active
/// `OutputStream`. Decoupling the sink from the output stream lets us hot-swap
/// the Windows WASAPI output device (for example when Bluetooth headphones
/// connect or disconnect) without losing the current track, playback position,
/// volume, equalizer, or gapless queue.
struct SwitchableSource {
    queue: Arc<Mutex<SourcesQueueOutput<f32>>>,
    active: Arc<AtomicBool>,
}

impl SwitchableSource {
    fn new(queue: Arc<Mutex<SourcesQueueOutput<f32>>>, active: Arc<AtomicBool>) -> Self {
        Self { queue, active }
    }
}

impl Iterator for SwitchableSource {
    type Item = f32;

    #[inline]
    fn next(&mut self) -> Option<f32> {
        if !self.active.load(Ordering::Acquire) {
            return None;
        }
        match self.queue.try_lock() {
            Ok(mut guard) => guard.next(),
            Err(std::sync::TryLockError::WouldBlock) => Some(0.0),
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner().next(),
        }
    }
}

impl Source for SwitchableSource {
    #[inline]
    fn current_frame_len(&self) -> Option<usize> {
        if !self.active.load(Ordering::Acquire) {
            return Some(0);
        }
        self.queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .current_frame_len()
    }

    #[inline]
    fn channels(&self) -> u16 {
        self.queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .channels()
    }

    #[inline]
    fn sample_rate(&self) -> u32 {
        self.queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .sample_rate()
    }

    #[inline]
    fn total_duration(&self) -> Option<Duration> {
        self.queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .total_duration()
    }

    #[inline]
    fn try_seek(&mut self, pos: Duration) -> Result<(), rodio::source::SeekError> {
        self.queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .try_seek(pos)
    }
}

#[cfg(windows)]
mod windows_audio {
    use rodio::cpal::traits::{DeviceTrait, HostTrait};
    use rodio::cpal::{self, SampleFormat, SampleRate, SupportedStreamConfig};
    use rodio::{OutputStream, OutputStreamHandle};
    use tracing::{debug, warn};
    use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
    use windows::Win32::Media::Audio::{
        eConsole, eMultimedia, eRender, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
        COINIT_MULTITHREADED, STGM_READ,
    };

    /// RAII guard balancing `CoInitializeEx` with `CoUninitialize` whenever
    /// COM initialization succeeded (`S_OK` or `S_FALSE`).
    struct ComGuard(bool);

    impl ComGuard {
        fn init_multithreaded() -> Self {
            // `hr.is_ok()` is true for S_OK and S_FALSE (both increment the
            // per-thread COM refcount and must be paired with CoUninitialize).
            // RPC_E_CHANGED_MODE is an error HRESULT and must NOT be uninitialized.
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            Self(hr.is_ok())
        }
    }

    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }

    /// RAII guard freeing a `PWSTR` returned by COM via `CoTaskMemFree`.
    struct CoTaskMemStr(windows::core::PWSTR);

    impl Drop for CoTaskMemStr {
        fn drop(&mut self) {
            if !self.0 .0.is_null() {
                unsafe { CoTaskMemFree(Some(self.0 .0 as *const _)) };
            }
        }
    }

    /// Identity of the current Windows default multimedia output endpoint.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct EndpointInfo {
        pub id: String,
        pub name: String,
    }

    /// Query Windows for the current default audio render endpoint.
    /// Prefers `eMultimedia` (music/media playback — updated when Bluetooth
    /// headphones or speakers become active) and falls back to `eConsole`.
    pub fn default_render_endpoint() -> Option<EndpointInfo> {
        let _com = ComGuard::init_multithreaded();
        unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;

            let device: IMMDevice = enumerator
                .GetDefaultAudioEndpoint(eRender, eMultimedia)
                .or_else(|_| enumerator.GetDefaultAudioEndpoint(eRender, eConsole))
                .ok()?;

            let id_pwstr = CoTaskMemStr(device.GetId().ok()?);
            let id = id_pwstr.0.to_string().ok()?;

            let name = device
                .OpenPropertyStore(STGM_READ)
                .ok()
                .and_then(|store| store.GetValue(&PKEY_Device_FriendlyName).ok())
                .map(|prop| prop.to_string())
                .unwrap_or_default();

            Some(EndpointInfo { id, name })
        }
    }

    /// Find the `cpal::Device` corresponding to `endpoint`.
    fn find_cpal_device(endpoint: &EndpointInfo) -> Option<cpal::Device> {
        let host = cpal::default_host();

        // Fast path: cpal's default_output_device (eConsole) already matches eMultimedia.
        if let Some(dev) = host.default_output_device() {
            if endpoint.name.is_empty() || dev.name().ok().as_deref() == Some(endpoint.name.as_str())
            {
                return Some(dev);
            }
        }

        // eMultimedia differs from eConsole (common with Bluetooth Stereo vs PC speakers):
        // find the exact matching output device by its Windows friendly name.
        if !endpoint.name.is_empty() {
            if let Ok(mut devices) = host.output_devices() {
                if let Some(dev) =
                    devices.find(|d| d.name().ok().as_deref() == Some(endpoint.name.as_str()))
                {
                    return Some(dev);
                }
            }
        }

        host.default_output_device()
    }

    /// Open an `OutputStream` on `device`, trying its default config first and
    /// then alternate supported configs on THAT SAME device before giving up.
    ///
    /// On Windows WASAPI, `cpal` 0.15 sends `F32` with `KSAUDIO_SPEAKER_DIRECTOUT`,
    /// which some Bluetooth A2DP/HFP drivers reject. Trying `I16` (standard
    /// `WAVE_FORMAT_PCM`) on the same Bluetooth device prevents `rodio` from
    /// silently falling back to the PC's internal speakers.
    fn open_stream_on_device(
        device: &cpal::Device,
    ) -> Result<(OutputStream, OutputStreamHandle), String> {
        match OutputStream::try_from_device(device) {
            Ok(pair) => return Ok(pair),
            Err(first_err) => {
                debug!(
                    device = ?device.name(),
                    err = %first_err,
                    "Default config failed on target device; probing alternate formats on same device"
                );

                let Ok(ranges) = device.supported_output_configs() else {
                    return Err(first_err.to_string());
                };

                // Build prioritized configs on the same device:
                // 1) I16 stereo (WAVE_FORMAT_PCM — best compatibility with Bluetooth A2DP)
                // 2) F32 stereo
                // 3) Any other supported format on this device
                let mut candidates: Vec<(u8, SupportedStreamConfig)> = Vec::new();
                for range in ranges {
                    let channels = range.channels();
                    let fmt = range.sample_format();
                    let priority = match (fmt, channels) {
                        (SampleFormat::I16, 2) => 0,
                        (SampleFormat::F32, 2) => 1,
                        (SampleFormat::I16, _) => 2,
                        (SampleFormat::F32, _) => 3,
                        _ => 4,
                    };

                    // Pick a standard music rate within [min, max] if possible.
                    let chosen = [48_000u32, 44_100u32]
                        .into_iter()
                        .find_map(|hz| range.try_with_sample_rate(SampleRate(hz)))
                        .unwrap_or_else(|| range.with_max_sample_rate());

                    candidates.push((priority, chosen));
                }
                candidates.sort_by_key(|(prio, _)| *prio);

                for (_, cfg) in candidates {
                    if let Ok(pair) = OutputStream::try_from_device_config(device, cfg) {
                        return Ok(pair);
                    }
                }

                Err(first_err.to_string())
            }
        }
    }

    /// Open a stream on the current Windows default multimedia endpoint.
    /// When `allow_fallback` is true (initial startup), falls back to
    /// `OutputStream::try_default()` if the preferred endpoint is unavailable,
    /// returning `device_id = None` so future ticks retry switching to it.
    pub fn open_default_stream(
        allow_fallback: bool,
    ) -> Result<(OutputStream, OutputStreamHandle, Option<EndpointInfo>), String> {
        if let Some(endpoint) = default_render_endpoint() {
            if let Some(device) = find_cpal_device(&endpoint) {
                match open_stream_on_device(&device) {
                    Ok((stream, handle)) => return Ok((stream, handle, Some(endpoint))),
                    Err(e) => {
                        warn!(
                            device = %endpoint.name,
                            err = %e,
                            "Failed to open Windows default audio endpoint"
                        );
                    }
                }
            }
        }

        if allow_fallback {
            let (stream, handle) = OutputStream::try_default().map_err(|e| e.to_string())?;
            Ok((stream, handle, None))
        } else {
            Err("Default Windows audio endpoint is not ready".into())
        }
    }
}

/// How often `sync_output_device` checks whether the Windows default audio
/// output endpoint has changed (e.g. Bluetooth connected/disconnected).
#[cfg(windows)]
const DEVICE_CHECK_INTERVAL: Duration = Duration::from_secs(1);

pub struct PlayerEngine {
    state: Arc<Mutex<PlayerState>>,
    _stream: OutputStream,
    stream_handle: OutputStreamHandle,
    sink: Sink,
    sink_output: Arc<Mutex<SourcesQueueOutput<f32>>>,
    source_active: Arc<AtomicBool>,
    eq: EqHandle,
    /// Download behind the current track, when it is streamed from the CDN.
    stream: Option<StreamHandle>,
    queued: Option<QueuedTrack>,
    /// Currently bound Windows default render endpoint ID (if known).
    #[cfg(windows)]
    active_device_id: Option<String>,
    /// Last time we polled Windows for default audio output device changes.
    #[cfg(windows)]
    last_device_check: Instant,
}

impl PlayerEngine {
    /// Builds the engine on top of an existing shared state handle, so callers that
    /// already handed out `Arc` clones (e.g. MPRIS) keep seeing live updates instead
    /// of a snapshot frozen before the engine existed. `eq` is likewise shared:
    /// settings applied to it are heard live on the playing track.
    pub fn new(
        _master_key: [u8; 16],
        state: Arc<Mutex<PlayerState>>,
        eq: EqHandle,
    ) -> Result<Self, DeezerError> {
        #[cfg(windows)]
        let (stream, stream_handle, active_device_id) = {
            let (stream, handle, endpoint) =
                windows_audio::open_default_stream(true).map_err(DeezerError::Playback)?;
            if let Some(ref ep) = endpoint {
                info!(device = %ep.name, "Opened Windows audio output device");
            }
            (stream, handle, endpoint.map(|ep| ep.id))
        };

        #[cfg(not(windows))]
        let (stream, stream_handle) =
            OutputStream::try_default().map_err(|e| DeezerError::Playback(e.to_string()))?;

        let (sink, queue_rx) = Sink::new_idle();
        let sink_output = Arc::new(Mutex::new(queue_rx));
        let source_active = Arc::new(AtomicBool::new(true));
        stream_handle
            .play_raw(SwitchableSource::new(
                Arc::clone(&sink_output),
                Arc::clone(&source_active),
            ))
            .map_err(|e| DeezerError::Playback(e.to_string()))?;

        Ok(Self {
            state,
            _stream: stream,
            stream_handle,
            sink,
            sink_output,
            source_active,
            eq,
            stream: None,
            queued: None,
            #[cfg(windows)]
            active_device_id,
            #[cfg(windows)]
            last_device_check: Instant::now(),
        })
    }

    /// Check if the OS default audio output device changed (throttled on ticks)
    /// and hot-swap the underlying output stream without interrupting playback.
    pub fn sync_output_device(&mut self) {
        #[cfg(windows)]
        {
            if self.last_device_check.elapsed() < DEVICE_CHECK_INTERVAL {
                return;
            }
            self.sync_output_device_now();
        }
    }

    /// Immediately check whether the Windows default multimedia output device
    /// changed (e.g. Bluetooth connected/disconnected or output switched in
    /// Windows Sound settings) and seamlessly move audio output to it.
    pub fn sync_output_device_now(&mut self) {
        #[cfg(windows)]
        {
            self.last_device_check = Instant::now();
            let Some(current) = windows_audio::default_render_endpoint() else {
                return;
            };
            if self.active_device_id.as_deref() == Some(current.id.as_str()) {
                return;
            }

            info!(
                device = %current.name,
                "Default Windows audio output changed; switching stream"
            );

            match windows_audio::open_default_stream(false) {
                Ok((new_stream, new_handle, endpoint)) => {
                    // Detach the old output stream from our shared sink queue
                    // before dropping it so the old audio thread stops pulling
                    // samples immediately.
                    self.source_active.store(false, Ordering::Release);
                    let old_stream = std::mem::replace(&mut self._stream, new_stream);
                    self.stream_handle = new_handle;
                    drop(old_stream);

                    let new_active = Arc::new(AtomicBool::new(true));
                    if let Err(e) = self.stream_handle.play_raw(SwitchableSource::new(
                        Arc::clone(&self.sink_output),
                        Arc::clone(&new_active),
                    )) {
                        warn!(err = %e, "Failed to attach playback queue to new audio device");
                        self.active_device_id = None;
                        return;
                    }

                    self.source_active = new_active;
                    self.active_device_id = endpoint.map(|ep| ep.id);
                    info!(device = %current.name, "Audio output switched successfully");
                }
                Err(e) => {
                    // Keep the previous stream active and retry on a future tick
                    // (Bluetooth endpoints can briefly reject open while pairing).
                    warn!(
                        device = %current.name,
                        err = %e,
                        "Unable to open new audio output yet; will retry"
                    );
                }
            }
        }
    }

    /// Replace the `Sink` with a fresh one attached to the current output stream.
    fn replace_sink(&mut self) -> Result<(), DeezerError> {
        self.source_active.store(false, Ordering::Release);
        self.sink.stop();

        let (sink, queue_rx) = Sink::new_idle();
        let sink_output = Arc::new(Mutex::new(queue_rx));
        let source_active = Arc::new(AtomicBool::new(true));

        if let Err(first_err) = self.stream_handle.play_raw(SwitchableSource::new(
            Arc::clone(&sink_output),
            Arc::clone(&source_active),
        )) {
            // Stream handle died (e.g. audio device unplugged): install the new
            // sink first so `sync_output_device_now` attaches it directly without
            // spawning a zombie consumer for the previous sink.
            #[cfg(windows)]
            {
                warn!(err = %first_err, "Audio output stream handle lost; reopening default device");
                self.sink = sink;
                self.sink_output = sink_output;
                self.active_device_id = None;
                self.sync_output_device_now();
                return Ok(());
            }
            #[cfg(not(windows))]
            {
                return Err(DeezerError::Playback(first_err.to_string()));
            }
        }

        self.sink = sink;
        self.sink_output = sink_output;
        self.source_active = source_active;
        Ok(())
    }

    pub fn state(&self) -> Arc<Mutex<PlayerState>> {
        Arc::clone(&self.state)
    }

    /// Decoder for `audio`, with the equalizer applied.
    fn decode(
        &self,
        mut audio: AudioInput,
    ) -> Result<Equalizer<Box<dyn Source<Item = i16> + Send>>, DeezerError> {
        // rodio's own decoder cannot seek in FLAC (see `flac`); MP3 keeps it.
        let source: Box<dyn Source<Item = i16> + Send> = if flac::is_flac(&mut audio) {
            Box::new(FlacDecoder::new(audio)?)
        } else {
            Box::new(
                Decoder::new(audio)
                    .map_err(|e| DeezerError::Playback(format!("Failed to decode audio: {e}")))?,
            )
        };
        Ok(Equalizer::new(source, self.eq.clone()))
    }

    /// Play decrypted audio: fully downloaded, or still streaming in.
    /// Called on the main thread with audio from a background fetch.
    pub fn play_decoded(
        &mut self,
        audio: impl Into<AudioInput>,
        track: &TrackData,
        quality: AudioQuality,
    ) -> Result<(), DeezerError> {
        let audio = audio.into();
        let stream = audio.stream_handle();
        let source = self.decode(audio)?;
        self.cancel_queued();

        // Preserve current volume before recreating the sink
        let current_volume = self.state.lock().unwrap().volume;

        // The previous track may be blocked on the network inside the audio
        // thread: cancel its stream so stopping the sink takes effect now.
        if let Some(old) = std::mem::replace(&mut self.stream, stream) {
            old.cancel();
        }

        // Ensure we are playing on the current default audio output (e.g. newly connected Bluetooth).
        self.sync_output_device_now();

        // Clear the current sink and create a fresh one (Sink can't be reused after stop)
        self.replace_sink()?;
        self.sink.set_volume(current_volume);
        self.sink.append(source);
        self.sink.play();

        info!(
            title = %track.title,
            artist = %track.artist,
            quality = quality.as_api_format(),
            "Now playing"
        );

        {
            let mut state = self.state.lock().unwrap();
            state.status = PlaybackStatus::Playing;
            state.current_track = Some(track.clone());
            state.duration_secs = track.duration_secs();
            state.position_secs = 0;
            state.quality = quality;
        }

        Ok(())
    }

    pub fn pause(&self) {
        self.sink.pause();
        let mut state = self.state.lock().unwrap();
        state.status = PlaybackStatus::Paused;
        debug!("Paused");
    }

    pub fn resume(&mut self) {
        self.sync_output_device_now();
        self.sink.play();
        let mut state = self.state.lock().unwrap();
        state.status = PlaybackStatus::Playing;
        debug!("Resumed");
    }

    pub fn toggle_pause(&mut self) {
        let status = self.state.lock().unwrap().status;
        match status {
            PlaybackStatus::Playing => self.pause(),
            PlaybackStatus::Paused => self.resume(),
            _ => {}
        }
    }

    pub fn stop(&mut self) {
        self.cancel_queued();
        if let Some(stream) = self.stream.take() {
            stream.cancel();
        }
        // Recreate sink for future use
        if let Err(e) = self.replace_sink() {
            warn!(err = %e, "Failed to recreate sink on stop");
        }
        let mut state = self.state.lock().unwrap();
        state.status = PlaybackStatus::Stopped;
        state.current_track = None;
        state.position_secs = 0;
        state.duration_secs = 0;
        debug!("Stopped");
    }

    pub fn set_volume(&self, volume: f32) {
        let volume = volume.clamp(0.0, 1.0);
        self.sink.set_volume(volume);
        self.state.lock().unwrap().volume = volume;
    }

    pub fn volume(&self) -> f32 {
        self.state.lock().unwrap().volume
    }

    pub fn try_seek(&self, pos: Duration) -> Result<(), DeezerError> {
        self.sink
            .try_seek(pos)
            .map_err(|e| DeezerError::Playback(format!("Seek failed: {e}")))
    }

    pub fn is_finished(&self) -> bool {
        self.sink.empty()
    }

    /// Position in the track as actually played (follows seeks, and stays
    /// put while the stream waits on the network).
    pub fn position(&self) -> Duration {
        self.sink.get_pos()
    }

    /// Share of the current track downloaded so far, or `None` when it is all
    /// in memory (finished stream, offline file, podcast download).
    pub fn stream_progress(&self) -> Option<f64> {
        self.stream.as_ref()?.progress()
    }

    /// Append the next track behind the current one: playback moves on to it
    /// with no gap when the current one ends. Replaces any track queued before.
    pub fn queue_next(
        &mut self,
        audio: impl Into<AudioInput>,
        track: &TrackData,
        quality: AudioQuality,
    ) -> Result<(), DeezerError> {
        let audio = audio.into();
        let stream = audio.stream_handle();
        let source = self.decode(audio)?;
        self.cancel_queued();
        let cancelled = Arc::new(AtomicBool::new(false));
        self.sink.append(Cancellable {
            inner: source,
            cancelled: Arc::clone(&cancelled),
        });
        debug!(title = %track.title, "Queued for gapless playback");
        self.queued = Some(QueuedTrack {
            track: track.clone(),
            quality,
            stream,
            cancelled,
        });
        Ok(())
    }

    /// Id of the track queued behind the current one, if any.
    pub fn queued_track_id(&self) -> Option<&str> {
        self.queued.as_ref().map(|q| q.track.track_id.as_str())
    }

    /// Drop the queued track (the queue changed): it will end on its first
    /// sample, so the sink empties when the current track does.
    pub fn cancel_queued(&mut self) {
        if let Some(queued) = self.queued.take() {
            queued.cancelled.store(true, Ordering::Relaxed);
            if let Some(stream) = queued.stream {
                stream.cancel();
            }
        }
    }

    /// The current track has ended and the queued one is playing.
    pub fn queued_has_started(&self) -> bool {
        self.queued.is_some() && self.sink.len() == 1
    }

    /// Make the queued track current: skip to it if the current track is
    /// still playing, otherwise it already took over. Returns it.
    pub fn play_queued(&mut self) -> Option<TrackData> {
        let queued = self.queued.take()?;
        if self.sink.len() > 1 {
            self.sink.skip_one();
        }
        self.sink.play();
        // The previous download may still be running (manual skip).
        if let Some(old) = std::mem::replace(&mut self.stream, queued.stream) {
            old.cancel();
        }

        info!(
            title = %queued.track.title,
            artist = %queued.track.artist,
            quality = queued.quality.as_api_format(),
            "Now playing (gapless)"
        );
        {
            let mut state = self.state.lock().unwrap();
            state.status = PlaybackStatus::Playing;
            state.current_track = Some(queued.track.clone());
            state.duration_secs = queued.track.duration_secs();
            state.position_secs = 0;
            state.quality = queued.quality;
        }
        Some(queued.track)
    }

    /// Why the current track's download gave up (network lost beyond the
    /// resume attempts), so the track ended early. Returned once.
    pub fn take_stream_error(&mut self) -> Option<String> {
        let err = self.stream.as_ref()?.error()?;
        self.stream = None;
        Some(err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rodio::buffer::SamplesBuffer;

    #[test]
    fn switchable_source_hands_off_samples_without_loss() {
        let (sink, queue_rx) = Sink::new_idle();
        let samples = vec![0.1f32, 0.2, 0.3, 0.4, 0.5, 0.6];
        sink.append(SamplesBuffer::new(1, 44_100, samples.clone()));
        sink.play();

        let shared = Arc::new(Mutex::new(queue_rx));
        let active_a = Arc::new(AtomicBool::new(true));
        let mut consumer_a = SwitchableSource::new(Arc::clone(&shared), Arc::clone(&active_a));

        // First consumer reads the first two samples.
        let s0 = consumer_a.next().unwrap();
        let s1 = consumer_a.next().unwrap();
        assert!((s0 - 0.1).abs() < 1e-5);
        assert!((s1 - 0.2).abs() < 1e-5);

        // Simulate hot-swapping OutputStream: deactivate consumer A, attach consumer B.
        active_a.store(false, Ordering::Release);
        assert_eq!(consumer_a.next(), None);

        let active_b = Arc::new(AtomicBool::new(true));
        let mut consumer_b = SwitchableSource::new(Arc::clone(&shared), Arc::clone(&active_b));

        // Second consumer continues right at sample 3.
        let s2 = consumer_b.next().unwrap();
        let s3 = consumer_b.next().unwrap();
        assert!((s2 - 0.3).abs() < 1e-5);
        assert!((s3 - 0.4).abs() < 1e-5);
    }
}
