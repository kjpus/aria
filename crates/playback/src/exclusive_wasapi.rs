use std::{
    ffi::OsStr,
    fs::File,
    io::ErrorKind,
    os::windows::ffi::OsStrExt,
    path::Path,
    ptr,
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        mpsc::{self, Receiver, Sender},
        Arc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use symphonia::{
    core::{
        audio::{AudioBufferRef, Layout, SampleBuffer},
        codecs::{CodecParameters, Decoder as SymphoniaDecoder, DecoderOptions},
        errors::Error as SymphoniaError,
        formats::{FormatOptions, FormatReader, SeekMode, SeekTo},
        io::MediaSourceStream,
        meta::MetadataOptions,
        probe::Hint,
        sample::SampleFormat,
        units::Time,
    },
    default::{get_codecs, get_probe},
};
use windows::{
    core::PCWSTR,
    Win32::{
        Foundation::{self, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT},
        Media::{Audio, KernelStreaming, Multimedia},
        System::{Com, Threading},
    },
};

use super::PlaybackError;

const COMMAND_POLL_MS: u32 = 20;
const TARGET_BUFFER_DURATION_HNS: i64 = 500_000; // 50 milliseconds target for glitch-free playback
const LOOKAHEAD_QUEUE_CAPACITY: usize = 64; // ~1.5 to 2 seconds of decoded audio packets

pub struct ExclusivePlayer {
    state: Arc<ExclusiveState>,
    commands: Sender<ExclusiveCommand>,
    thread: Option<JoinHandle<()>>,
}

struct ExclusiveState {
    paused: AtomicBool,
    finished: AtomicBool,
    position_ms: AtomicU64,
    duration_ms: AtomicU64,
    volume_bits: AtomicU32,
}

enum ExclusiveCommand {
    Play,
    #[allow(dead_code)]
    Pause,
    Terminate,
}

struct ExclusiveInit {
    consumer: ExclusiveAudioConsumer,
    audio_client: Audio::IAudioClient,
    render_client: Audio::IAudioRenderClient,
    render_event: Foundation::HANDLE,
    buffer_frames: u32,
    output_format: WasapiPcmFormat,
    actual_start_position: Duration,
    duration_ms: Option<u64>,
}

struct MmcssRegistration {
    handle: Foundation::HANDLE,
}

struct ExclusiveDecoder {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn SymphoniaDecoder>,
    track_id: u32,
    stream_spec: DecodedStreamSpec,
    actual_start_position: Duration,
    duration_ms: Option<u64>,
}

enum DecodedChunk {
    Data(Vec<u8>),
    EndOfStream,
}

struct ExclusiveAudioConsumer {
    rx: Option<Receiver<Result<DecodedChunk, PlaybackError>>>,
    decode_thread: Option<JoinHandle<()>>,
    stop_flag: Arc<AtomicBool>,
    current_chunk: Option<Vec<u8>>,
    current_cursor: usize,
    exhausted: bool,
}

#[derive(Clone, Copy)]
struct DecodedStreamSpec {
    channels: u16,
    sample_rate: u32,
    channel_mask: u32,
    preferred_kind: PreferredPcmKind,
    preferred_valid_bits: u16,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PreferredPcmKind {
    Integer,
    Float,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WasapiSampleKind {
    I16,
    I32,
    F32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WasapiPcmFormat {
    kind: WasapiSampleKind,
    sample_rate: u32,
    channels: u16,
    channel_mask: u32,
    valid_bits: u16,
}

pub fn is_wasapi_device_id(device_id: &str) -> bool {
    wasapi_endpoint_id(device_id).is_some()
}

impl ExclusivePlayer {
    pub fn open(
        device_id: &str,
        path: &str,
        start_position: Duration,
        start_paused: bool,
        volume: f32,
    ) -> Result<Self, PlaybackError> {
        let endpoint_id = wasapi_endpoint_id(device_id).ok_or_else(|| {
            PlaybackError::Output(format!("unsupported Windows device id: {device_id}"))
        })?;
        let state = Arc::new(ExclusiveState {
            paused: AtomicBool::new(start_paused),
            finished: AtomicBool::new(false),
            position_ms: AtomicU64::new(start_position.as_millis() as u64),
            duration_ms: AtomicU64::new(0),
            volume_bits: AtomicU32::new(normalize_volume(volume).to_bits()),
        });
        let (command_tx, command_rx) = mpsc::channel();
        let (init_tx, init_rx) = mpsc::channel();
        let state_for_thread = state.clone();
        let endpoint_id = endpoint_id.to_string();
        let path = path.to_string();

        let thread = thread::Builder::new()
            .name("aria-wasapi-exclusive".into())
            .spawn(move || {
                run_exclusive_thread(
                    endpoint_id,
                    path,
                    start_position,
                    start_paused,
                    state_for_thread,
                    command_rx,
                    init_tx,
                );
            })
            .map_err(|error| PlaybackError::Output(error.to_string()))?;

        match init_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                state,
                commands: command_tx,
                thread: Some(thread),
            }),
            Ok(Err(error)) => {
                let _ = thread.join();
                Err(error)
            }
            Err(error) => {
                let _ = thread.join();
                Err(PlaybackError::Output(error.to_string()))
            }
        }
    }

    pub fn play(&self) {
        let _ = self.commands.send(ExclusiveCommand::Play);
    }

    #[allow(dead_code)]
    pub fn pause(&self) {
        let _ = self.commands.send(ExclusiveCommand::Pause);
    }

    pub fn is_paused(&self) -> bool {
        self.state.paused.load(Ordering::Relaxed)
    }

    pub fn empty(&self) -> bool {
        self.state.finished.load(Ordering::Relaxed)
    }

    pub fn get_pos(&self) -> Duration {
        Duration::from_millis(self.state.position_ms.load(Ordering::Relaxed))
    }

    pub fn duration_ms(&self) -> Option<u64> {
        let ms = self.state.duration_ms.load(Ordering::Relaxed);
        (ms > 0).then_some(ms)
    }

    pub fn set_volume(&self, volume: f32) {
        self.state
            .volume_bits
            .store(normalize_volume(volume).to_bits(), Ordering::Relaxed);
    }
}

impl Drop for ExclusivePlayer {
    fn drop(&mut self) {
        let _ = self.commands.send(ExclusiveCommand::Terminate);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl ExclusiveDecoder {
    fn open(path: &str, start_position: Duration) -> Result<Self, PlaybackError> {
        let file = File::open(path).map_err(|source| PlaybackError::OpenTrack {
            path: path.to_string(),
            source,
        })?;
        let stream = MediaSourceStream::new(Box::new(file), Default::default());
        let mut hint = Hint::new();
        if let Some(extension) = Path::new(path).extension().and_then(|value| value.to_str()) {
            if !extension.is_empty() {
                hint.with_extension(extension);
            }
        }

        let probed = get_probe()
            .format(
                &hint,
                stream,
                &FormatOptions::default(),
                &MetadataOptions::default(),
            )
            .map_err(|error| PlaybackError::Output(error.to_string()))?;
        let mut format = probed.format;
        let track = format
            .default_track()
            .cloned()
            .ok_or_else(|| PlaybackError::DecodeTrack {
                path: path.to_string(),
            })?;
        let mut decoder = get_codecs()
            .make(&track.codec_params, &DecoderOptions::default())
            .map_err(|error| PlaybackError::Output(error.to_string()))?;

        let mut actual_start_position = start_position;
        if start_position > Duration::ZERO {
            if let Ok(seeked) = format.seek(
                SeekMode::Accurate,
                SeekTo::Time {
                    time: Time::from(start_position.as_secs_f64()),
                    track_id: Some(track.id),
                },
            ) {
                if let Some(time_base) = track.codec_params.time_base {
                    let actual_time = time_base.calc_time(seeked.actual_ts);
                    let actual_ms = actual_time
                        .seconds
                        .saturating_mul(1000)
                        .saturating_add((actual_time.frac * 1000.0).round() as u64);
                    actual_start_position = Duration::from_millis(actual_ms);
                }
            }
            decoder.reset();
        }

        let stream_spec = decoded_stream_spec(&track.codec_params).ok_or_else(|| {
            PlaybackError::Output(format!(
                "Unable to determine the decoded stream format for exclusive playback: {path}"
            ))
        })?;
        let duration_ms = super::duration_ms_from_codec_params(&track.codec_params);

        Ok(Self {
            format,
            decoder,
            track_id: track.id,
            stream_spec,
            actual_start_position,
            duration_ms,
        })
    }

    fn stream_spec(&self) -> DecodedStreamSpec {
        self.stream_spec
    }

    fn actual_start_position(&self) -> Duration {
        self.actual_start_position
    }

    fn duration_ms(&self) -> Option<u64> {
        self.duration_ms
    }
}

impl ExclusiveAudioConsumer {
    fn new(
        decode_thread: JoinHandle<()>,
        rx: Receiver<Result<DecodedChunk, PlaybackError>>,
        stop_flag: Arc<AtomicBool>,
    ) -> Self {
        Self {
            rx: Some(rx),
            decode_thread: Some(decode_thread),
            stop_flag,
            current_chunk: None,
            current_cursor: 0,
            exhausted: false,
        }
    }

    fn prefill_lookahead(&mut self, timeout: Duration) {
        let deadline = std::time::Instant::now() + timeout;
        let Some(rx) = &self.rx else {
            return;
        };

        if self.current_chunk.is_none() && !self.exhausted {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if let Ok(result) = rx.recv_timeout(remaining) {
                match result {
                    Ok(DecodedChunk::Data(data)) => {
                        self.current_chunk = Some(data);
                        self.current_cursor = 0;
                    }
                    Ok(DecodedChunk::EndOfStream) => {
                        self.exhausted = true;
                    }
                    Err(_) => {}
                }
            }
        }
    }

    fn is_exhausted(&self) -> bool {
        self.exhausted
            && self
                .current_chunk
                .as_ref()
                .is_none_or(|c| self.current_cursor >= c.len())
    }

    fn copy_next_bytes_into(&mut self, destination: &mut [u8]) -> Result<usize, PlaybackError> {
        let mut copied = 0usize;

        while copied < destination.len() {
            if let Some(chunk) = &self.current_chunk {
                if self.current_cursor < chunk.len() {
                    let remaining = chunk.len() - self.current_cursor;
                    let to_copy = remaining.min(destination.len() - copied);
                    destination[copied..copied + to_copy]
                        .copy_from_slice(&chunk[self.current_cursor..self.current_cursor + to_copy]);
                    self.current_cursor += to_copy;
                    copied += to_copy;

                    if self.current_cursor >= chunk.len() {
                        self.current_chunk = None;
                        self.current_cursor = 0;
                    }
                    continue;
                } else {
                    self.current_chunk = None;
                    self.current_cursor = 0;
                }
            }

            if self.exhausted {
                break;
            }

            let Some(rx) = &self.rx else {
                self.exhausted = true;
                break;
            };

            // Using a 50ms timeout ensures the audio render thread never deadlocks if the decoder thread errors
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(Ok(DecodedChunk::Data(data))) => {
                    self.current_chunk = Some(data);
                    self.current_cursor = 0;
                }
                Ok(Ok(DecodedChunk::EndOfStream)) => {
                    self.exhausted = true;
                    break;
                }
                Ok(Err(err)) => return Err(err),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    // Momentary decode starvation: break so the caller can pad remainder with silence
                    break;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    self.exhausted = true;
                    break;
                }
            }
        }

        Ok(copied)
    }
}

impl Drop for ExclusiveAudioConsumer {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        drop(self.rx.take());
        if let Some(thread) = self.decode_thread.take() {
            let _ = thread.join();
        }
    }
}

fn spawn_decode_worker(
    mut decoder: ExclusiveDecoder,
    output_format: WasapiPcmFormat,
    stop_flag: Arc<AtomicBool>,
) -> (
    JoinHandle<()>,
    Receiver<Result<DecodedChunk, PlaybackError>>,
) {
    let (tx, rx) =
        mpsc::sync_channel::<Result<DecodedChunk, PlaybackError>>(LOOKAHEAD_QUEUE_CAPACITY);

    let handle = thread::Builder::new()
        .name("aria-wasapi-decode".into())
        .spawn(move || {
            let mut pending_buffer = Vec::new();
            let source_spec = decoder.stream_spec();
            let mut resampler = crate::resample::AudioResampler::new(
                source_spec.sample_rate,
                output_format.sample_rate,
                source_spec.channels as usize,
            )
            .expect("failed to create audio resampler");
            let mut resampled_f32 = Vec::new();

            loop {
                if stop_flag.load(Ordering::Relaxed) {
                    break;
                }

                let packet = match decoder.format.next_packet() {
                    Ok(packet) => packet,
                    Err(SymphoniaError::IoError(error))
                        if error.kind() == ErrorKind::UnexpectedEof =>
                    {
                        if resampler.is_resampling() {
                            resampled_f32.clear();
                            if resampler.flush(&mut resampled_f32).is_ok()
                                && !resampled_f32.is_empty()
                                && write_f32_samples_to_wasapi_bytes(
                                    &mut pending_buffer,
                                    &resampled_f32,
                                    output_format,
                                )
                                .is_ok()
                                && !pending_buffer.is_empty()
                            {
                                let chunk = std::mem::take(&mut pending_buffer);
                                let _ = tx.send(Ok(DecodedChunk::Data(chunk)));
                            }
                        }
                        let _ = tx.send(Ok(DecodedChunk::EndOfStream));
                        break;
                    }
                    Err(SymphoniaError::ResetRequired) => {
                        let _ = tx.send(Err(PlaybackError::Output(
                            "Symphonia requested a decoder reset during exclusive playback".into(),
                        )));
                        break;
                    }
                    Err(error) => {
                        let _ = tx.send(Err(PlaybackError::Output(error.to_string())));
                        break;
                    }
                };

                if packet.track_id() != decoder.track_id {
                    continue;
                }

                match decoder.decoder.decode(&packet) {
                    Ok(audio_buffer) => {
                        if !resampler.is_resampling() {
                            if let Err(error) = write_audio_buffer_bytes(
                                &mut pending_buffer,
                                audio_buffer,
                                output_format,
                            ) {
                                let _ = tx.send(Err(error));
                                break;
                            }
                        } else {
                            let mut sample_buf = SampleBuffer::<f32>::new(
                                audio_buffer.frames() as u64,
                                *audio_buffer.spec(),
                            );
                            sample_buf.copy_interleaved_ref(audio_buffer);
                            resampled_f32.clear();
                            if let Err(error) = resampler
                                .process_interleaved(sample_buf.samples(), &mut resampled_f32)
                            {
                                let _ = tx.send(Err(error));
                                break;
                            }
                            if !resampled_f32.is_empty() {
                                if let Err(error) = write_f32_samples_to_wasapi_bytes(
                                    &mut pending_buffer,
                                    &resampled_f32,
                                    output_format,
                                ) {
                                    let _ = tx.send(Err(error));
                                    break;
                                }
                            }
                        }

                        if pending_buffer.is_empty() {
                            continue;
                        }

                        let chunk = std::mem::take(&mut pending_buffer);
                        if tx.send(Ok(DecodedChunk::Data(chunk))).is_err() {
                            break;
                        }
                    }
                    Err(SymphoniaError::DecodeError(warning)) => {
                        eprintln!("exclusive decoder warning: {warning}");
                        continue;
                    }
                    Err(SymphoniaError::IoError(error))
                        if error.kind() == ErrorKind::UnexpectedEof =>
                    {
                        if resampler.is_resampling() {
                            resampled_f32.clear();
                            if resampler.flush(&mut resampled_f32).is_ok()
                                && !resampled_f32.is_empty()
                                && write_f32_samples_to_wasapi_bytes(
                                    &mut pending_buffer,
                                    &resampled_f32,
                                    output_format,
                                )
                                .is_ok()
                                && !pending_buffer.is_empty()
                            {
                                let chunk = std::mem::take(&mut pending_buffer);
                                let _ = tx.send(Ok(DecodedChunk::Data(chunk)));
                            }
                        }
                        let _ = tx.send(Ok(DecodedChunk::EndOfStream));
                        break;
                    }
                    Err(SymphoniaError::ResetRequired) => {
                        let _ = tx.send(Err(PlaybackError::Output(
                            "Symphonia requested a decoder reset during exclusive playback".into(),
                        )));
                        break;
                    }
                    Err(error) => {
                        let _ = tx.send(Err(PlaybackError::Output(error.to_string())));
                        break;
                    }
                }
            }
        })
        .expect("failed to spawn exclusive decoder thread");

    (handle, rx)
}

impl WasapiPcmFormat {
    fn container_bits(self) -> u16 {
        match self.kind {
            WasapiSampleKind::I16 => 16,
            WasapiSampleKind::I32 | WasapiSampleKind::F32 => 32,
        }
    }

    fn bytes_per_sample(self) -> u16 {
        self.container_bits() / 8
    }

    fn block_align(self) -> u16 {
        self.channels * self.bytes_per_sample()
    }

    fn subtype(self) -> windows::core::GUID {
        match self.kind {
            WasapiSampleKind::F32 => Multimedia::KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
            WasapiSampleKind::I16 | WasapiSampleKind::I32 => {
                KernelStreaming::KSDATAFORMAT_SUBTYPE_PCM
            }
        }
    }

    fn display_label(self) -> String {
        match self.kind {
            WasapiSampleKind::F32 => {
                format!("{} Hz / {} ch float32", self.sample_rate, self.channels)
            }
            WasapiSampleKind::I16 => {
                format!("{} Hz / {} ch PCM 16-bit", self.sample_rate, self.channels)
            }
            WasapiSampleKind::I32 => format!(
                "{} Hz / {} ch PCM {}-in-32",
                self.sample_rate, self.channels, self.valid_bits
            ),
        }
    }
}

fn run_exclusive_thread(
    endpoint_id: String,
    path: String,
    start_position: Duration,
    start_paused: bool,
    state: Arc<ExclusiveState>,
    commands: Receiver<ExclusiveCommand>,
    init_tx: Sender<Result<(), PlaybackError>>,
) {
    let com_initialized = unsafe { Com::CoInitializeEx(None, Com::COINIT_MULTITHREADED).is_ok() };
    let mmcss = register_current_thread_for_audio();

    let init = initialize_exclusive_output(&endpoint_id, &path, start_position);
    let mut init = match init {
        Ok(init) => {
            if let Some(duration_ms) = init.duration_ms {
                state.duration_ms.store(duration_ms, Ordering::Relaxed);
            }
            let _ = init_tx.send(Ok(()));
            init
        }
        Err(error) => {
            let _ = init_tx.send(Err(error));
            drop(mmcss);
            if com_initialized {
                unsafe {
                    Com::CoUninitialize();
                }
            }
            return;
        }
    };

    let mut playing = !start_paused;
    let mut source_finished = false;
    state.position_ms.store(
        init.actual_start_position.as_millis() as u64,
        Ordering::Relaxed,
    );
    let mut frames_rendered =
        position_to_frames(init.actual_start_position, init.output_format.sample_rate);
    let mut staging_buffer =
        vec![0u8; init.buffer_frames as usize * init.output_format.block_align() as usize];

    if !source_finished {
        match fill_render_buffer(
            &init.render_client,
            init.buffer_frames,
            init.output_format,
            &mut init.consumer,
            &state,
            &mut frames_rendered,
            &mut staging_buffer,
        ) {
            Ok(finished) => source_finished = finished,
            Err(error) => {
                eprintln!("exclusive playback prefill failed: {error}");
                state.finished.store(true, Ordering::Relaxed);
                cleanup_exclusive_output(init, mmcss, com_initialized);
                return;
            }
        }
    }

    if playing {
        if let Err(error) = unsafe { init.audio_client.Start() } {
            eprintln!("exclusive playback start failed: {error}");
            state.finished.store(true, Ordering::Relaxed);
            cleanup_exclusive_output(init, mmcss, com_initialized);
            return;
        }
    }

    loop {
        while let Ok(command) = commands.try_recv() {
            match command {
                ExclusiveCommand::Play => {
                    if !playing {
                        if let Err(error) = unsafe { init.audio_client.Start() } {
                            eprintln!("exclusive playback resume failed: {error}");
                            state.finished.store(true, Ordering::Relaxed);
                            cleanup_exclusive_output(init, mmcss, com_initialized);
                            return;
                        }
                        playing = true;
                        state.paused.store(false, Ordering::Relaxed);
                    }
                }
                ExclusiveCommand::Pause => {
                    if playing {
                        if let Err(error) = unsafe { init.audio_client.Stop() } {
                            eprintln!("exclusive playback pause failed: {error}");
                        }
                        playing = false;
                        state.paused.store(true, Ordering::Relaxed);
                    }
                }
                ExclusiveCommand::Terminate => {
                    state.finished.store(true, Ordering::Relaxed);
                    cleanup_exclusive_output(init, mmcss, com_initialized);
                    return;
                }
            }
        }

        if source_finished {
            match current_padding(&init.audio_client) {
                Ok(0) => {
                    state.finished.store(true, Ordering::Relaxed);
                    cleanup_exclusive_output(init, mmcss, com_initialized);
                    return;
                }
                Ok(_) => {}
                Err(error) => {
                    eprintln!("exclusive playback padding check failed: {error}");
                    state.finished.store(true, Ordering::Relaxed);
                    cleanup_exclusive_output(init, mmcss, com_initialized);
                    return;
                }
            }
        }

        let wait_result =
            unsafe { Threading::WaitForSingleObject(init.render_event, COMMAND_POLL_MS) };

        match wait_result {
            WAIT_OBJECT_0 if playing && !source_finished => {
                // In event-driven WASAPI exclusive mode (hnsBufferDuration == hnsPeriodicity),
                // each render event signals that a full `buffer_frames` period is ready;
                // subtracting GetCurrentPadding() under-fills the period on many drivers.
                match fill_render_buffer(
                    &init.render_client,
                    init.buffer_frames,
                    init.output_format,
                    &mut init.consumer,
                    &state,
                    &mut frames_rendered,
                    &mut staging_buffer,
                ) {
                    Ok(finished) => source_finished = finished,
                    Err(error) => {
                        eprintln!("exclusive playback render failed: {error}");
                        state.finished.store(true, Ordering::Relaxed);
                        cleanup_exclusive_output(init, mmcss, com_initialized);
                        return;
                    }
                }
            }
            WAIT_OBJECT_0 | WAIT_TIMEOUT => {}
            WAIT_FAILED => {
                let error = unsafe { Foundation::GetLastError() };
                eprintln!("exclusive playback wait failed: {error:?}");
                state.finished.store(true, Ordering::Relaxed);
                cleanup_exclusive_output(init, mmcss, com_initialized);
                return;
            }
            _ => {}
        }
    }
}

fn initialize_exclusive_output(
    endpoint_id: &str,
    path: &str,
    start_position: Duration,
) -> Result<ExclusiveInit, PlaybackError> {
    let decoder = ExclusiveDecoder::open(path, start_position)?;
    let stream_spec = decoder.stream_spec();
    let actual_start_position = decoder.actual_start_position();
    let duration_ms = decoder.duration_ms();

    let enumerator = unsafe {
        Com::CoCreateInstance::<_, Audio::IMMDeviceEnumerator>(
            &Audio::MMDeviceEnumerator,
            None,
            Com::CLSCTX_ALL,
        )
        .map_err(|error| PlaybackError::Output(error.to_string()))?
    };

    let endpoint_wide = wide_null(endpoint_id);
    let endpoint_pcwstr = PCWSTR(endpoint_wide.as_ptr());
    let device = unsafe {
        enumerator
            .GetDevice(endpoint_pcwstr)
            .map_err(|error| PlaybackError::Output(error.to_string()))?
    };

    let mut audio_client = activate_audio_client(&device)?;

    let output_format = choose_supported_format(&audio_client, stream_spec).ok_or_else(|| {
        PlaybackError::Output(format!(
            "WASAPI exclusive does not support a compatible PCM layout for {} Hz / {} ch",
            stream_spec.sample_rate, stream_spec.channels
        ))
    })?;

    let wave_format = build_wave_format(output_format);

    let mut default_period = 0_i64;
    let mut minimum_period = 0_i64;
    unsafe {
        audio_client
            .GetDevicePeriod(Some(&mut default_period), Some(&mut minimum_period))
            .map_err(|error| PlaybackError::Output(error.to_string()))?;
    }

    // Target a robust 50ms buffer to absorb DPC latency spikes and OS scheduling jitter.
    // Fall back to default_period, and only as an absolute last resort to minimum_period.
    let target_period = default_period.max(TARGET_BUFFER_DURATION_HNS);
    let mut candidate_periods = Vec::new();
    candidate_periods.push(target_period);
    if default_period > 0 && !candidate_periods.contains(&default_period) {
        candidate_periods.push(default_period);
    }
    if minimum_period > 0 && !candidate_periods.contains(&minimum_period) {
        candidate_periods.push(minimum_period);
    }

    struct EventHandleGuard(Option<Foundation::HANDLE>);
    impl Drop for EventHandleGuard {
        fn drop(&mut self) {
            if let Some(handle) = self.0.take() {
                let _ = unsafe { Foundation::CloseHandle(handle) };
            }
        }
    }

    let mut render_event_guard = EventHandleGuard(Some(unsafe {
        Threading::CreateEventA(None, false, false, windows::core::PCSTR(ptr::null()))
            .map_err(|error| PlaybackError::Output(error.to_string()))?
    }));
    let render_event = render_event_guard.0.unwrap();

    initialize_audio_client_exclusive(
        &device,
        &mut audio_client,
        &candidate_periods,
        output_format,
        &wave_format,
    )?;

    unsafe {
        audio_client
            .SetEventHandle(render_event)
            .map_err(|error| PlaybackError::Output(error.to_string()))?;
    }

    let buffer_frames = unsafe {
        audio_client
            .GetBufferSize()
            .map_err(|error| PlaybackError::Output(error.to_string()))?
    };

    let render_client = unsafe {
        audio_client
            .GetService::<Audio::IAudioRenderClient>()
            .map_err(|error| PlaybackError::Output(error.to_string()))?
    };

    let stop_flag = Arc::new(AtomicBool::new(false));
    let (decode_thread, chunk_rx) =
        spawn_decode_worker(decoder, output_format, stop_flag.clone());

    let mut consumer = ExclusiveAudioConsumer::new(decode_thread, chunk_rx, stop_flag);
    consumer.prefill_lookahead(Duration::from_millis(500));

    let render_event = render_event_guard.0.take().unwrap();
    Ok(ExclusiveInit {
        consumer,
        audio_client,
        render_client,
        render_event,
        buffer_frames,
        output_format,
        actual_start_position,
        duration_ms,
    })
}

fn activate_audio_client(device: &Audio::IMMDevice) -> Result<Audio::IAudioClient, PlaybackError> {
    unsafe {
        device
            .Activate(Com::CLSCTX_ALL, None)
            .map_err(|error| PlaybackError::Output(error.to_string()))
    }
}

fn initialize_audio_client_exclusive(
    device: &Audio::IMMDevice,
    audio_client: &mut Audio::IAudioClient,
    candidate_periods: &[i64],
    output_format: WasapiPcmFormat,
    wave_format: &Audio::WAVEFORMATEXTENSIBLE,
) -> Result<(), PlaybackError> {
    let mut last_error = None;

    for &period in candidate_periods {
        if period <= 0 {
            continue;
        }

        let initialize = |client: &Audio::IAudioClient, p: i64| unsafe {
            client.Initialize(
                Audio::AUDCLNT_SHAREMODE_EXCLUSIVE,
                Audio::AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                p,
                p,
                &wave_format.Format,
                None,
            )
        };

        match initialize(audio_client, period) {
            Ok(()) => return Ok(()),
            Err(error) if error.code() == Audio::AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED => {
                let aligned_frames = match unsafe { audio_client.GetBufferSize() } {
                    Ok(frames) => frames,
                    Err(buffer_err) => {
                        last_error = Some(PlaybackError::Output(buffer_err.to_string()));
                        match activate_audio_client(device) {
                            Ok(new_client) => *audio_client = new_client,
                            Err(activate_err) => return Err(activate_err),
                        }
                        continue;
                    }
                };

                let aligned_period =
                    frames_to_reference_time(aligned_frames, output_format.sample_rate);

                match activate_audio_client(device) {
                    Ok(new_client) => *audio_client = new_client,
                    Err(activate_err) => return Err(activate_err),
                }

                match initialize(audio_client, aligned_period) {
                    Ok(()) => return Ok(()),
                    Err(retry_err) => {
                        last_error = Some(PlaybackError::Output(retry_err.to_string()));
                        match activate_audio_client(device) {
                            Ok(new_client) => *audio_client = new_client,
                            Err(activate_err) => return Err(activate_err),
                        }
                    }
                }
            }
            Err(error) => {
                last_error = Some(PlaybackError::Output(error.to_string()));
                match activate_audio_client(device) {
                    Ok(new_client) => *audio_client = new_client,
                    Err(activate_err) => return Err(activate_err),
                }
            }
        }
    }

    Err(last_error.unwrap_or_else(|| {
        PlaybackError::Output("No valid device period supported by WASAPI exclusive".into())
    }))
}

fn fill_render_buffer(
    render_client: &Audio::IAudioRenderClient,
    frames_available: u32,
    output_format: WasapiPcmFormat,
    consumer: &mut ExclusiveAudioConsumer,
    state: &ExclusiveState,
    frames_rendered: &mut u64,
    staging: &mut Vec<u8>,
) -> Result<bool, PlaybackError> {
    let byte_count = frames_available as usize * output_format.block_align() as usize;
    // Pull and process PCM bytes BEFORE acquiring the hardware WASAPI render buffer
    // so the real-time thread never blocks on decoder IPC while holding GetBuffer
    // and never leaks the render buffer if decoding fails.
    if staging.len() != byte_count {
        staging.resize(byte_count, 0);
    }
    staging.fill(0);
    let bytes_written = consumer.copy_next_bytes_into(staging)?;

    let volume = current_volume(state);
    if bytes_written > 0 && volume < 0.999_9 {
        apply_volume_to_bytes(&mut staging[..bytes_written], output_format, volume);
    }

    let buffer = unsafe {
        render_client
            .GetBuffer(frames_available)
            .map_err(|error| PlaybackError::Output(error.to_string()))?
    };
    let bytes = unsafe { std::slice::from_raw_parts_mut(buffer, byte_count) };
    bytes.copy_from_slice(staging);

    unsafe {
        render_client
            .ReleaseBuffer(frames_available, 0)
            .map_err(|error| PlaybackError::Output(error.to_string()))?;
    }

    let frames_written_now = bytes_written / output_format.block_align() as usize;
    *frames_rendered += frames_written_now as u64;
    state.position_ms.store(
        frames_to_millis(*frames_rendered, output_format.sample_rate),
        Ordering::Relaxed,
    );

    Ok(bytes_written < byte_count && consumer.is_exhausted())
}

fn decoded_stream_spec(codec_params: &CodecParameters) -> Option<DecodedStreamSpec> {
    let sample_rate = codec_params.sample_rate?;
    let channels = codec_params
        .channels
        .or_else(|| codec_params.channel_layout.map(Layout::into_channels))?;
    let channel_count = channels.count() as u16;
    if channel_count == 0 {
        return None;
    }

    let (preferred_kind, default_valid_bits) = match codec_params.sample_format {
        Some(SampleFormat::F32 | SampleFormat::F64) => (PreferredPcmKind::Float, 32),
        Some(SampleFormat::S24 | SampleFormat::U24) => (PreferredPcmKind::Integer, 24),
        Some(SampleFormat::S32 | SampleFormat::U32) => (PreferredPcmKind::Integer, 32),
        Some(SampleFormat::S16 | SampleFormat::U16) => (PreferredPcmKind::Integer, 16),
        Some(SampleFormat::S8 | SampleFormat::U8) => (PreferredPcmKind::Integer, 16),
        None => {
            let inferred_bits = codec_params
                .bits_per_sample
                .or(codec_params.bits_per_coded_sample)
                .unwrap_or(16) as u16;
            if inferred_bits > 24 {
                (PreferredPcmKind::Integer, 32)
            } else if inferred_bits > 16 {
                (PreferredPcmKind::Integer, 24)
            } else {
                (PreferredPcmKind::Integer, 16)
            }
        }
    };

    let preferred_valid_bits = codec_params
        .bits_per_sample
        .or(codec_params.bits_per_coded_sample)
        .map(|bits| bits as u16)
        .unwrap_or(default_valid_bits);

    Some(DecodedStreamSpec {
        channels: channel_count,
        sample_rate,
        channel_mask: channels.bits(),
        preferred_kind,
        preferred_valid_bits,
    })
}

fn choose_supported_format(
    audio_client: &Audio::IAudioClient,
    stream_spec: DecodedStreamSpec,
) -> Option<WasapiPcmFormat> {
    // 1. Exact match test:
    // "if and only if a track has bit width or bit rate not supported by the DAC/bluetooth earbuds,
    //  it should be re-sampled."
    // First, test if the device supports the track's native sample rate and bit depth.
    let native_candidates = format_candidates(stream_spec);
    let mut native_fallback = None;

    for &candidate in &native_candidates {
        let wave_format = build_wave_format(candidate);
        let result = unsafe {
            audio_client.IsFormatSupported(
                Audio::AUDCLNT_SHAREMODE_EXCLUSIVE,
                &wave_format.Format,
                None,
            )
        };

        if result.is_ok() {
            // If the candidate preserves the track's bit depth, we have an exact match:
            // Native sample rate and bit depth supported! Bit-perfect, no resampling.
            if candidate.valid_bits >= stream_spec.preferred_valid_bits {
                return Some(candidate);
            }
            if native_fallback.is_none() {
                native_fallback = Some(candidate);
            }
        }
    }

    // 2. Discover supported sample rates on this endpoint (DAC / Bluetooth earbuds).
    let default_rate = unsafe {
        audio_client.GetMixFormat().ok().map(|fmt_ptr| {
            let rate = (*fmt_ptr).nSamplesPerSec;
            windows::Win32::System::Com::CoTaskMemFree(Some(fmt_ptr as *const _ as *const std::ffi::c_void));
            rate
        })
    };

    let mut rates_to_probe = Vec::new();
    if let Some(def) = default_rate {
        rates_to_probe.push(def);
    }
    const PROBE_RATES: &[u32] = &[
        44100, 48000, 88200, 96000, 176400, 192000, 352800, 384000, 32000, 24000, 22050, 16000, 11025, 8000,
    ];
    for &r in PROBE_RATES {
        if !rates_to_probe.contains(&r) {
            rates_to_probe.push(r);
        }
    }

    let mut supported_rates_preserving_bits = Vec::new();
    let mut all_supported_rates = Vec::new();

    for &rate in &rates_to_probe {
        let candidates_at_rate = format_candidates_at_rate(stream_spec, rate);
        for &candidate in &candidates_at_rate {
            let wave_format = build_wave_format(candidate);
            let result = unsafe {
                audio_client.IsFormatSupported(
                    Audio::AUDCLNT_SHAREMODE_EXCLUSIVE,
                    &wave_format.Format,
                    None,
                )
            };
            if result.is_ok() {
                if !all_supported_rates.contains(&rate) {
                    all_supported_rates.push(rate);
                }
                if candidate.valid_bits >= stream_spec.preferred_valid_bits
                    && !supported_rates_preserving_bits.contains(&rate)
                {
                    supported_rates_preserving_bits.push(rate);
                }
                break;
            }
        }
    }

    // If native rate is supported and no other rate can preserve bit depth better,
    // use native rate without resampling.
    if supported_rates_preserving_bits.is_empty() {
        if let Some(native) = native_fallback {
            return Some(native);
        }
    }

    // 3. Select target sample rate according to rules:
    // "up sampling is preferred, but if only lower bit-rate is supported, use down-sampling.
    //  re-sample to the nearest supported sample rate."
    let target_rate = if !supported_rates_preserving_bits.is_empty() {
        crate::resample::select_resample_rate(
            stream_spec.sample_rate,
            &supported_rates_preserving_bits,
        )
    } else if !all_supported_rates.is_empty() {
        crate::resample::select_resample_rate(stream_spec.sample_rate, &all_supported_rates)
    } else {
        return native_fallback;
    };

    // 4. Return the best supported format candidate at target_rate
    let candidates_at_target = format_candidates_at_rate(stream_spec, target_rate);
    for candidate in candidates_at_target {
        let wave_format = build_wave_format(candidate);
        let result = unsafe {
            audio_client.IsFormatSupported(
                Audio::AUDCLNT_SHAREMODE_EXCLUSIVE,
                &wave_format.Format,
                None,
            )
        };
        if result.is_ok() {
            return Some(candidate);
        }
    }

    native_fallback
}

fn format_candidates(stream_spec: DecodedStreamSpec) -> Vec<WasapiPcmFormat> {
    format_candidates_at_rate(stream_spec, stream_spec.sample_rate)
}

fn format_candidates_at_rate(
    stream_spec: DecodedStreamSpec,
    sample_rate: u32,
) -> Vec<WasapiPcmFormat> {
    let base = |kind, valid_bits| WasapiPcmFormat {
        kind,
        sample_rate,
        channels: stream_spec.channels,
        channel_mask: stream_spec.channel_mask,
        valid_bits,
    };

    let mut candidates = Vec::new();
    match stream_spec.preferred_kind {
        PreferredPcmKind::Float => {
            candidates.push(base(WasapiSampleKind::F32, 32));
            candidates.push(base(WasapiSampleKind::I32, 32));
            candidates.push(base(WasapiSampleKind::I32, 24));
            candidates.push(base(WasapiSampleKind::I16, 16));
        }
        PreferredPcmKind::Integer if stream_spec.preferred_valid_bits <= 16 => {
            candidates.push(base(WasapiSampleKind::I16, 16));
            candidates.push(base(WasapiSampleKind::I32, 16));
            candidates.push(base(WasapiSampleKind::I32, 32));
            candidates.push(base(WasapiSampleKind::F32, 32));
        }
        PreferredPcmKind::Integer if stream_spec.preferred_valid_bits <= 24 => {
            candidates.push(base(WasapiSampleKind::I32, 24));
            candidates.push(base(WasapiSampleKind::I32, 32));
            candidates.push(base(WasapiSampleKind::F32, 32));
            candidates.push(base(WasapiSampleKind::I16, 16));
        }
        PreferredPcmKind::Integer => {
            candidates.push(base(WasapiSampleKind::I32, 32));
            candidates.push(base(WasapiSampleKind::F32, 32));
            candidates.push(base(WasapiSampleKind::I32, 24));
            candidates.push(base(WasapiSampleKind::I16, 16));
        }
    }

    let mut deduped = Vec::new();
    for candidate in candidates {
        if !deduped.contains(&candidate) {
            deduped.push(candidate);
        }
    }
    deduped
}

fn write_audio_buffer_bytes(
    destination: &mut Vec<u8>,
    audio_buffer: AudioBufferRef<'_>,
    output_format: WasapiPcmFormat,
) -> Result<(), PlaybackError> {
    destination.clear();

    match output_format.kind {
        WasapiSampleKind::I16 => {
            let mut buffer =
                SampleBuffer::<i16>::new(audio_buffer.frames() as u64, *audio_buffer.spec());
            buffer.copy_interleaved_ref(audio_buffer);
            destination.extend_from_slice(as_bytes(buffer.samples()));
        }
        WasapiSampleKind::I32 => {
            let mut buffer =
                SampleBuffer::<i32>::new(audio_buffer.frames() as u64, *audio_buffer.spec());
            buffer.copy_interleaved_ref(audio_buffer);
            destination.extend_from_slice(as_bytes(buffer.samples()));
        }
        WasapiSampleKind::F32 => {
            let mut buffer =
                SampleBuffer::<f32>::new(audio_buffer.frames() as u64, *audio_buffer.spec());
            buffer.copy_interleaved_ref(audio_buffer);
            destination.extend_from_slice(as_bytes(buffer.samples()));
        }
    }

    if !destination
        .len()
        .is_multiple_of(output_format.block_align() as usize)
    {
        return Err(PlaybackError::Output(format!(
            "decoded packet does not align to WASAPI block size for {}",
            output_format.display_label()
        )));
    }

    Ok(())
}

fn write_f32_samples_to_wasapi_bytes(
    destination: &mut Vec<u8>,
    samples: &[f32],
    output_format: WasapiPcmFormat,
) -> Result<(), PlaybackError> {
    destination.clear();

    match output_format.kind {
        WasapiSampleKind::F32 => {
            destination.extend_from_slice(as_bytes(samples));
        }
        WasapiSampleKind::I16 => {
            for &sample in samples {
                let clamped = (sample * 32767.0).round().clamp(-32768.0, 32767.0) as i16;
                destination.extend_from_slice(&clamped.to_ne_bytes());
            }
        }
        WasapiSampleKind::I32 => {
            match output_format.valid_bits {
                24 => {
                    for &sample in samples {
                        let clamped =
                            (sample * 8388607.0).round().clamp(-8388608.0, 8388607.0) as i32;
                        let s32 = clamped << 8;
                        destination.extend_from_slice(&s32.to_ne_bytes());
                    }
                }
                16 => {
                    for &sample in samples {
                        let clamped = (sample * 32767.0).round().clamp(-32768.0, 32767.0) as i32;
                        let s32 = clamped << 16;
                        destination.extend_from_slice(&s32.to_ne_bytes());
                    }
                }
                _ => {
                    for &sample in samples {
                        let clamped =
                            (sample * 2147483647.0).round().clamp(-2147483648.0, 2147483647.0) as i32;
                        destination.extend_from_slice(&clamped.to_ne_bytes());
                    }
                }
            }
        }
    }

    if !destination
        .len()
        .is_multiple_of(output_format.block_align() as usize)
    {
        return Err(PlaybackError::Output(format!(
            "resampled packet does not align to WASAPI block size for {}",
            output_format.display_label()
        )));
    }

    Ok(())
}

fn apply_volume_to_bytes(bytes: &mut [u8], format: WasapiPcmFormat, volume: f32) {
    if volume >= 0.999_9 {
        return;
    }

    if volume <= 0.000_1 {
        bytes.fill(0);
        return;
    }

    match format.kind {
        WasapiSampleKind::I16 => {
            for chunk in bytes.chunks_exact_mut(2) {
                let sample = i16::from_ne_bytes([chunk[0], chunk[1]]);
                let scaled = (sample as f32 * volume)
                    .round()
                    .clamp(i16::MIN as f32, i16::MAX as f32) as i16;
                chunk.copy_from_slice(&scaled.to_ne_bytes());
            }
        }
        WasapiSampleKind::I32 => {
            let factor = volume as f64;
            for chunk in bytes.chunks_exact_mut(4) {
                let sample = i32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                let scaled = (sample as f64 * factor)
                    .round()
                    .clamp(i32::MIN as f64, i32::MAX as f64) as i32;
                chunk.copy_from_slice(&scaled.to_ne_bytes());
            }
        }
        WasapiSampleKind::F32 => {
            for chunk in bytes.chunks_exact_mut(4) {
                let sample = f32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                let scaled = (sample * volume).clamp(-1.0, 1.0);
                chunk.copy_from_slice(&scaled.to_ne_bytes());
            }
        }
    }
}

fn current_padding(audio_client: &Audio::IAudioClient) -> Result<u32, PlaybackError> {
    unsafe {
        audio_client
            .GetCurrentPadding()
            .map_err(|error| PlaybackError::Output(error.to_string()))
    }
}

fn cleanup_exclusive_output(
    init: ExclusiveInit,
    mmcss: Option<MmcssRegistration>,
    com_initialized: bool,
) {
    let _ = unsafe { init.audio_client.Stop() };
    let _ = unsafe { init.audio_client.Reset() };
    let render_event = init.render_event;
    drop(init.render_client);
    drop(init.audio_client);
    let _ = unsafe { Foundation::CloseHandle(render_event) };
    drop(init.consumer);
    drop(mmcss);

    if com_initialized {
        unsafe {
            Com::CoUninitialize();
        }
    }
}

impl Drop for MmcssRegistration {
    fn drop(&mut self) {
        let _ = unsafe { Threading::AvRevertMmThreadCharacteristics(self.handle) };
    }
}

fn register_current_thread_for_audio() -> Option<MmcssRegistration> {
    let mut task_index = 0u32;
    let task_name = wide_null("Pro Audio");
    let handle = match unsafe {
        Threading::AvSetMmThreadCharacteristicsW(PCWSTR(task_name.as_ptr()), &mut task_index)
    } {
        Ok(handle) => handle,
        Err(error) => {
            eprintln!("failed to register exclusive playback thread with MMCSS: {error}");
            return None;
        }
    };

    if let Err(error) = unsafe { Threading::AvSetMmThreadPriority(handle, Threading::AVRT_PRIORITY_HIGH) } {
        eprintln!("failed to raise exclusive playback MMCSS priority: {error}");
        let _ = unsafe { Threading::AvRevertMmThreadCharacteristics(handle) };
        return None;
    }

    Some(MmcssRegistration { handle })
}

fn wasapi_endpoint_id(device_id: &str) -> Option<&str> {
    device_id.strip_prefix("wasapi:")
}

fn wide_null(value: &str) -> Vec<u16> {
    OsStr::new(value)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn position_to_frames(position: Duration, sample_rate: u32) -> u64 {
    (position.as_secs_f64() * sample_rate as f64).round() as u64
}

fn frames_to_millis(frames: u64, sample_rate: u32) -> u64 {
    ((frames as f64 / sample_rate as f64) * 1000.0).round() as u64
}

fn frames_to_reference_time(frames: u32, sample_rate: u32) -> i64 {
    let numerator = frames as u64 * 10_000_000u64;
    let denominator = sample_rate.max(1) as u64;
    numerator.div_ceil(denominator).max(1) as i64
}

fn build_wave_format(output_format: WasapiPcmFormat) -> Audio::WAVEFORMATEXTENSIBLE {
    let bits_per_sample = output_format.container_bits();
    let block_align = output_format.block_align();
    let cb_size = (std::mem::size_of::<Audio::WAVEFORMATEXTENSIBLE>()
        - std::mem::size_of::<Audio::WAVEFORMATEX>()) as u16;
    let channel_mask = if output_format.channel_mask == 0 {
        KernelStreaming::KSAUDIO_SPEAKER_DIRECTOUT
    } else {
        output_format.channel_mask
    };

    Audio::WAVEFORMATEXTENSIBLE {
        Format: Audio::WAVEFORMATEX {
            wFormatTag: KernelStreaming::WAVE_FORMAT_EXTENSIBLE as u16,
            nChannels: output_format.channels,
            nSamplesPerSec: output_format.sample_rate,
            nAvgBytesPerSec: output_format.sample_rate * u32::from(block_align),
            nBlockAlign: block_align,
            wBitsPerSample: bits_per_sample,
            cbSize: cb_size,
        },
        Samples: Audio::WAVEFORMATEXTENSIBLE_0 {
            wValidBitsPerSample: output_format.valid_bits,
        },
        dwChannelMask: channel_mask,
        SubFormat: output_format.subtype(),
    }
}

fn as_bytes<T>(samples: &[T]) -> &[u8] {
    unsafe {
        std::slice::from_raw_parts(
            samples.as_ptr() as *const u8,
            std::mem::size_of_val(samples),
        )
    }
}

fn current_volume(state: &ExclusiveState) -> f32 {
    f32::from_bits(state.volume_bits.load(Ordering::Relaxed))
}

fn normalize_volume(volume: f32) -> f32 {
    if !volume.is_finite() {
        return 1.0;
    }

    volume.clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_format(kind: WasapiSampleKind) -> WasapiPcmFormat {
        WasapiPcmFormat {
            sample_rate: 48_000,
            channels: 2,
            channel_mask: 0,
            valid_bits: match kind {
                WasapiSampleKind::I16 => 16,
                WasapiSampleKind::I32 | WasapiSampleKind::F32 => 32,
            },
            kind,
        }
    }

    #[test]
    fn apply_volume_to_bytes_handles_unaligned_slices_safely() {
        // Offset by 1 byte to guarantee unaligned pointer for i16/i32/f32
        let mut raw_i16 = vec![0xAAu8];
        raw_i16.extend_from_slice(&1000i16.to_ne_bytes());
        raw_i16.extend_from_slice(&(-2000i16).to_ne_bytes());
        apply_volume_to_bytes(&mut raw_i16[1..], test_format(WasapiSampleKind::I16), 0.5);
        assert_eq!(i16::from_ne_bytes([raw_i16[1], raw_i16[2]]), 500);
        assert_eq!(i16::from_ne_bytes([raw_i16[3], raw_i16[4]]), -1000);

        let mut raw_i32 = vec![0xBBu8];
        raw_i32.extend_from_slice(&1_000_000i32.to_ne_bytes());
        apply_volume_to_bytes(&mut raw_i32[1..], test_format(WasapiSampleKind::I32), 0.25);
        assert_eq!(
            i32::from_ne_bytes([raw_i32[1], raw_i32[2], raw_i32[3], raw_i32[4]]),
            250_000
        );

        let mut raw_f32 = vec![0xCCu8];
        raw_f32.extend_from_slice(&0.8f32.to_ne_bytes());
        apply_volume_to_bytes(&mut raw_f32[1..], test_format(WasapiSampleKind::F32), 0.5);
        let scaled = f32::from_ne_bytes([raw_f32[1], raw_f32[2], raw_f32[3], raw_f32[4]]);
        assert!((scaled - 0.4).abs() < 1e-6);
    }
}
