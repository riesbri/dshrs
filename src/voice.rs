//! Voice key handling, audio capture, and streaming transcription.
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::time::{Duration, Instant};

#[cfg(feature = "voice")]
thread_local! {
    static IN_VOICE_WORKER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Keep a panic confined to the voice worker from writing through the process
/// panic hook into the active terminal UI. Other threads retain the normal hook.
#[cfg(feature = "voice")]
fn install_voice_panic_hook() {
    static INSTALL: std::sync::Once = std::sync::Once::new();
    INSTALL.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let in_voice_worker = IN_VOICE_WORKER.with(std::cell::Cell::get);
            if !in_voice_worker {
                previous(info);
            }
        }));
    });
}

pub const HOLD_THRESHOLD: Duration = Duration::from_millis(350);

/// How often capture publishes a level after its first non-empty buffer.
#[cfg(feature = "voice")]
const LEVEL_INTERVAL: Duration = Duration::from_millis(50);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Disabled,
    Hold,
    Tap,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum State {
    #[default]
    Disabled,
    Ready,
    Recording,
    Finalizing,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    None,
    /// Consume this Space event while deciding between a tap and a hold.
    Pending,
    InsertSpace,
    Start,
    Stop,
}

#[derive(Debug, Default)]
pub struct KeyGate {
    pressed_at: Option<Instant>,
    recording: bool,
}

impl KeyGate {
    pub fn event(&mut self, key: KeyEvent, mode: Mode, now: Instant) -> Action {
        if mode == Mode::Disabled
            || key.code != KeyCode::Char(' ')
            || key.modifiers != KeyModifiers::NONE
        {
            return Action::None;
        }
        match key.kind {
            KeyEventKind::Press => match mode {
                Mode::Tap => {
                    self.recording = !self.recording;
                    if self.recording {
                        Action::Start
                    } else {
                        Action::Stop
                    }
                }
                Mode::Hold => {
                    self.pressed_at.get_or_insert(now);
                    Action::Pending
                }
                Mode::Disabled => Action::None,
            },
            KeyEventKind::Repeat => {
                if mode == Mode::Tap {
                    Action::Pending
                } else if self.tick(now) == Action::Start {
                    Action::Start
                } else {
                    Action::Pending
                }
            }
            KeyEventKind::Release => match mode {
                Mode::Tap => Action::None,
                Mode::Hold => {
                    if self.recording {
                        self.recording = false;
                        self.pressed_at = None;
                        Action::Stop
                    } else if self.pressed_at.take().is_some() {
                        Action::InsertSpace
                    } else {
                        Action::None
                    }
                }
                Mode::Disabled => Action::None,
            },
        }
    }

    /// When a held Space becomes a recording, if one is pending.
    pub fn deadline(&self) -> Option<Instant> {
        self.pressed_at
            .filter(|_| !self.recording)
            .map(|at| at + HOLD_THRESHOLD)
    }

    pub fn tick(&mut self, now: Instant) -> Action {
        if !self.recording
            && self
                .pressed_at
                .is_some_and(|at| now.saturating_duration_since(at) >= HOLD_THRESHOLD)
        {
            self.recording = true;
            Action::Start
        } else {
            Action::None
        }
    }

    /// Forget the current gesture without emitting a normal (finalizing) stop.
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

#[cfg(feature = "voice")]
#[derive(Debug)]
pub enum VoiceEvent {
    /// Local input RMS, reported by capture before transcription connects.
    Level(f32),
    Partial(String),
    Final(String),
    Error(String),
    Stopped,
    Tagged {
        generation: u64,
        event: Box<VoiceEvent>,
    },
}

/// Accumulate microphone energy between UI reports. The first non-empty
/// buffer is reported immediately; later reports are paced so the meter does
/// not redraw once per audio callback.
#[cfg(feature = "voice")]
#[derive(Default)]
struct LevelWindow {
    since: Option<Instant>,
    energy: f64,
    samples: u64,
}

#[cfg(feature = "voice")]
impl LevelWindow {
    fn observe(&mut self, samples: &[i16], now: Instant) -> Option<f32> {
        for sample in samples {
            let value = f64::from(*sample) / 32768.0;
            self.energy += value * value;
        }
        self.samples += samples.len() as u64;
        if self.samples == 0 {
            return None;
        }
        if self
            .since
            .is_some_and(|at| now.saturating_duration_since(at) < LEVEL_INTERVAL)
        {
            return None;
        }
        let level = (self.energy / self.samples as f64).sqrt() as f32;
        self.energy = 0.0;
        self.samples = 0;
        self.since = Some(now);
        Some(level)
    }
}

/// The capture callback's two destinations: local levels for the UI and PCM
/// for the transcription worker.
#[cfg(feature = "voice")]
struct CaptureFeed {
    audio: std::sync::mpsc::SyncSender<Vec<i16>>,
    ui: UiSender,
    generation: u64,
    level: LevelWindow,
}

#[cfg(feature = "voice")]
impl CaptureFeed {
    fn new(audio: std::sync::mpsc::SyncSender<Vec<i16>>, ui: UiSender, generation: u64) -> Self {
        Self {
            audio,
            ui,
            generation,
            level: LevelWindow::default(),
        }
    }

    fn push(&mut self, mono: Vec<i16>, now: Instant) {
        if let Some(level) = self.level.observe(&mono, now) {
            emit(&self.ui, self.generation, VoiceEvent::Level(level));
        }
        // Never block CPAL's realtime callback. The level above already
        // reached the UI; an overloaded transcription queue drops this batch.
        let _ = self.audio.try_send(mono);
    }
}

/// Averages interleaved frames into 16-bit mono.
#[cfg(feature = "voice")]
fn mono_pcm<T>(data: &[T], channels: usize) -> Vec<i16>
where
    T: cpal::Sample,
    f32: cpal::FromSample<T>,
{
    data.chunks(channels)
        .map(|frame| {
            let sum: f32 = frame
                .iter()
                .map(|sample| <f32 as cpal::FromSample<T>>::from_sample_(*sample))
                .sum();
            ((sum / channels as f32).clamp(-1.0, 1.0) * 32767.0) as i16
        })
        .collect()
}

#[cfg(feature = "voice")]
fn capture_stream<T>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    channels: usize,
    mut feed: CaptureFeed,
) -> Result<cpal::Stream, cpal::Error>
where
    T: cpal::SizedSample,
    f32: cpal::FromSample<T>,
{
    use cpal::traits::DeviceTrait;

    device.build_input_stream(
        config,
        move |data: &[T], _| feed.push(mono_pcm(data, channels), Instant::now()),
        |_| {},
        None,
    )
}

/// Capture from the host's default input device. This captures on the machine
/// running dshrs; over SSH that is the remote host, not the SSH client.
/// Levels are reported locally, independently of the transcription worker.
#[cfg(feature = "voice")]
pub fn capture(
    audio: std::sync::mpsc::SyncSender<Vec<i16>>,
    ui: UiSender,
    generation: u64,
) -> Result<(cpal::Stream, u32), String> {
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

    let device = cpal::default_host()
        .default_input_device()
        .ok_or("No microphone input device")?;
    let config = device
        .default_input_config()
        .map_err(|error| format!("Microphone unavailable: {error}"))?;
    let rate = config.sample_rate();
    let channels = config.channels() as usize;
    let stream_config: cpal::StreamConfig = config.into();
    let feed = CaptureFeed::new(audio, ui, generation);
    // Devices without F32 may default to any integer width.
    let stream = match config.sample_format() {
        cpal::SampleFormat::F32 => capture_stream::<f32>(&device, stream_config, channels, feed),
        cpal::SampleFormat::F64 => capture_stream::<f64>(&device, stream_config, channels, feed),
        cpal::SampleFormat::I16 => capture_stream::<i16>(&device, stream_config, channels, feed),
        cpal::SampleFormat::U16 => capture_stream::<u16>(&device, stream_config, channels, feed),
        cpal::SampleFormat::I24 => {
            capture_stream::<cpal::I24>(&device, stream_config, channels, feed)
        }
        cpal::SampleFormat::U24 => {
            capture_stream::<cpal::U24>(&device, stream_config, channels, feed)
        }
        cpal::SampleFormat::I32 => capture_stream::<i32>(&device, stream_config, channels, feed),
        cpal::SampleFormat::U32 => capture_stream::<u32>(&device, stream_config, channels, feed),
        format => return Err(format!("Microphone format unsupported: {format:?}")),
    }
    .map_err(|error| format!("Could not open microphone: {error}"))?;
    stream
        .play()
        .map_err(|error| format!("Could not start microphone: {error}"))?;
    Ok((stream, rate))
}

/// Spawn the cloud transcription worker. All network and TLS work stays off
/// the UI thread; output events carry a generation token for stale-event
/// rejection by App. Capture reports levels separately, so audio here is PCM
/// only.
/// The worker's channel to the UI, and the doorbell that wakes the UI loop.
#[cfg(feature = "voice")]
#[derive(Clone)]
pub struct UiSender {
    pub tx: std::sync::mpsc::SyncSender<VoiceEvent>,
    pub waker: crate::wake::Waker,
}

#[cfg(feature = "voice")]
fn contain_voice_panic(ui: &UiSender, generation: u64, worker: impl FnOnce()) {
    IN_VOICE_WORKER.with(|in_worker| in_worker.set(true));
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(worker));
    IN_VOICE_WORKER.with(|in_worker| in_worker.set(false));
    if result.is_err() {
        emit(
            ui,
            generation,
            VoiceEvent::Error("Voice worker failed".into()),
        );
    }
}

#[cfg(feature = "voice")]
pub fn start_deepgram(
    audio: std::sync::mpsc::Receiver<Vec<i16>>,
    ui: UiSender,
    rate: u32,
    generation: u64,
) -> Result<std::thread::JoinHandle<()>, String> {
    let key = std::env::var("DEEPGRAM_API_KEY").map_err(|_| "DEEPGRAM_API_KEY is not set")?;
    let model = std::env::var("DSHRS_VOICE_MODEL").unwrap_or_else(|_| "nova-3".into());
    install_voice_panic_hook();
    std::thread::Builder::new()
        .name("voice-transcription".into())
        .spawn(move || {
            let panic_ui = ui.clone();
            contain_voice_panic(&panic_ui, generation, || {
                use futures_util::{SinkExt, StreamExt};
            use serde_json::Value;
            use tokio_tungstenite::{
                connect_async,
                tungstenite::{
                    client::IntoClientRequest,
                    http::header::AUTHORIZATION,
                    Message,
                },
            };

            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(_) => {
                    emit(
                        &ui,
                        generation,
                        VoiceEvent::Error("Voice worker could not start".into()),
                    );
                    return;
                }
            };

            runtime.block_on(async move {
                let url = format!(
                    "wss://api.deepgram.com/v1/listen?model={model}&encoding=linear16&sample_rate={rate}&channels=1&interim_results=true&smart_format=true"
                );
                let mut request = match url.into_client_request() {
                    Ok(request) => request,
                    Err(_) => {
                        emit(
                            &ui,
                            generation,
                            VoiceEvent::Error("Voice worker could not start".into()),
                        );
                        return;
                    }
                };
                let authorization = match format!("Token {key}").parse() {
                    Ok(value) => value,
                    Err(_) => {
                        emit(
                            &ui,
                            generation,
                            VoiceEvent::Error("Invalid Deepgram credential".into()),
                        );
                        return;
                    }
                };
                request.headers_mut().insert(AUTHORIZATION, authorization);
                let (mut socket, _) = match tokio::time::timeout(
                    Duration::from_secs(15),
                    connect_async(request),
                )
                .await
                {
                    Ok(Ok(connection)) => connection,
                    Ok(Err(tokio_tungstenite::tungstenite::Error::Http(response)))
                        if matches!(response.status().as_u16(), 401 | 403) =>
                    {
                        emit(
                            &ui,
                            generation,
                            VoiceEvent::Error("Deepgram authentication failed".into()),
                        );
                        return;
                    }
                    Ok(Err(_)) => {
                        emit(
                            &ui,
                            generation,
                            VoiceEvent::Error("Deepgram connection failed".into()),
                        );
                        return;
                    }
                    Err(_) => {
                        emit(
                            &ui,
                            generation,
                            VoiceEvent::Error("Deepgram connection timed out".into()),
                        );
                        return;
                    }
                };

                let mut stopped_at = None;
                loop {
                    if stopped_at.is_none() {
                        match audio.try_recv() {
                            Ok(samples) => {
                                let bytes = samples
                                    .into_iter()
                                    .flat_map(i16::to_le_bytes)
                                    .collect::<Vec<_>>();
                                if socket.send(Message::Binary(bytes.into())).await.is_err() {
                                    emit(
                                        &ui,
                                        generation,
                                        VoiceEvent::Error("Deepgram audio send failed".into()),
                                    );
                                    break;
                                }
                            }
                            // Dropping the capture stream (stop, mode change or
                            // capture failure) is the stop signal.
                            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                                let _ = socket
                                    .send(Message::Text(r#"{"type":"Finalize"}"#.into()))
                                    .await;
                                stopped_at = Some(Instant::now());
                            }
                            Err(std::sync::mpsc::TryRecvError::Empty) => {}
                        }
                    }

                    match tokio::time::timeout(Duration::from_millis(2), socket.next()).await {
                        Ok(Some(Ok(Message::Text(message)))) => {
                            if let Ok(value) = serde_json::from_str::<Value>(&message)
                                && value["type"] == "Results"
                            {
                                let transcript = value["channel"]["alternatives"][0]["transcript"]
                                    .as_str()
                                    .unwrap_or("")
                                    .to_owned();
                                if !transcript.is_empty() {
                                    let event = if value["is_final"] == true {
                                        VoiceEvent::Final(transcript)
                                    } else {
                                        VoiceEvent::Partial(transcript)
                                    };
                                    emit(&ui, generation, event);
                                }
                            }
                        }
                        Ok(Some(Ok(Message::Close(_)))) | Ok(None) => break,
                        Ok(Some(Err(_))) => {
                            emit(
                                &ui,
                                generation,
                                VoiceEvent::Error("Deepgram connection failed".into()),
                            );
                            break;
                        }
                        _ => {}
                    }

                    if stopped_at
                        .is_some_and(|at: Instant| at.elapsed() >= Duration::from_millis(1200))
                    {
                        let _ = socket.close(None).await;
                        break;
                    }
                }
                emit(&ui, generation, VoiceEvent::Stopped);
            });
            });
        })
        .map_err(|_| "Could not start STT worker".to_owned())
}

#[cfg(feature = "voice")]
fn emit(ui: &UiSender, generation: u64, event: VoiceEvent) {
    let tx = &ui.tx;
    let critical = matches!(
        event,
        VoiceEvent::Final(_) | VoiceEvent::Error(_) | VoiceEvent::Stopped
    );
    let tagged = VoiceEvent::Tagged {
        generation,
        event: Box::new(event),
    };
    if critical {
        let _ = tx.send(tagged);
    } else {
        let _ = tx.try_send(tagged);
    }
    ui.waker.ring();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(kind: KeyEventKind) -> KeyEvent {
        KeyEvent {
            code: KeyCode::Char(' '),
            modifiers: KeyModifiers::NONE,
            kind,
            state: crossterm::event::KeyEventState::NONE,
        }
    }

    #[test]
    fn short_and_long_hold_preserve_space_and_start_only_after_threshold() {
        let now = Instant::now();
        let mut gate = KeyGate::default();
        assert_eq!(
            gate.event(key(KeyEventKind::Press), Mode::Hold, now),
            Action::Pending
        );
        assert_eq!(
            gate.event(
                key(KeyEventKind::Release),
                Mode::Hold,
                now + Duration::from_millis(100),
            ),
            Action::InsertSpace
        );
        assert_eq!(
            gate.event(key(KeyEventKind::Press), Mode::Hold, now),
            Action::Pending
        );
        assert_eq!(
            gate.deadline(),
            Some(now + HOLD_THRESHOLD),
            "the loop wakes for it"
        );
        assert_eq!(gate.tick(now + HOLD_THRESHOLD), Action::Start);
        assert_eq!(
            gate.deadline(),
            None,
            "nothing left to wait for once recording"
        );
        assert_eq!(
            gate.event(key(KeyEventKind::Release), Mode::Hold, now + HOLD_THRESHOLD),
            Action::Stop
        );
    }

    #[cfg(feature = "voice")]
    #[test]
    fn unexpected_worker_panics_do_not_leak_to_stderr() {
        const CHILD_TEST: &str = "voice::tests::panic_containment_subprocess_probe";
        const CHILD_ENV: &str = "DSHRS_VOICE_PANIC_STDERR_PROBE";
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", CHILD_TEST, "--nocapture"])
            .env(CHILD_ENV, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "probe failed; stdout: {}; stderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!stderr.contains("voice-panic-sentinel"), "{stderr}");
        assert!(!stderr.contains("panicked at"), "{stderr}");
    }

    #[cfg(feature = "voice")]
    #[test]
    fn panic_containment_subprocess_probe() {
        if std::env::var_os("DSHRS_VOICE_PANIC_STDERR_PROBE").is_none() {
            return;
        }
        install_voice_panic_hook();
        let (tx, rx) = std::sync::mpsc::sync_channel(2);
        let ui = UiSender {
            tx,
            waker: crate::wake::Waker::detached(),
        };
        std::thread::spawn(move || {
            contain_voice_panic(&ui, 17, || panic!("voice-panic-sentinel"));
        })
        .join()
        .unwrap();

        let VoiceEvent::Tagged { generation, event } = rx.try_recv().unwrap() else {
            panic!("worker did not emit a tagged event");
        };
        assert_eq!(generation, 17);
        assert!(matches!(
            *event,
            VoiceEvent::Error(message) if message == "Voice worker failed"
        ));
    }

    #[cfg(feature = "voice")]
    #[test]
    fn every_capture_format_becomes_the_same_mono_pcm() {
        let half = [16_383, 16_384];
        let near = |pcm: Vec<i16>| pcm.len() == 1 && half.contains(&pcm[0]);
        // One stereo frame: full scale (or close to it) and silence.
        assert!(near(mono_pcm(&[1.0_f32, 0.0], 2)));
        assert!(near(mono_pcm(&[1.0_f64, 0.0], 2)));
        assert!(near(mono_pcm(&[i16::MAX, 0], 2)));
        assert!(near(mono_pcm(&[u16::MAX, 1 << 15], 2)));
        assert!(near(mono_pcm(&[i32::MAX, 0], 2)));
        assert!(near(mono_pcm(&[u32::MAX, 1 << 31], 2)));
        let i24 = |value| cpal::I24::new(value).unwrap();
        assert!(near(mono_pcm(&[i24((1 << 23) - 1), i24(0)], 2)));
        let u24 = |value| cpal::U24::new(value).unwrap();
        assert!(near(mono_pcm(&[u24((1 << 24) - 1), u24(1 << 23)], 2)));
        assert_eq!(mono_pcm(&[i16::MIN, i16::MIN], 2), [-32_767]);
    }

    #[cfg(feature = "voice")]
    #[test]
    #[allow(deprecated)] // Rustls deprecates the ring provider for lacking post-quantum support.
    fn rustls_tls_configuration_uses_the_selected_ring_provider() {
        let config = rustls::ClientConfig::builder_with_provider(std::sync::Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(rustls::RootCertStore::empty())
        .with_no_client_auth();
        assert!(!config.crypto_provider().cipher_suites.is_empty());
    }

    #[cfg(feature = "voice")]
    #[test]
    fn first_nonempty_buffer_reports_immediately_before_the_cadence() {
        let mut window = LevelWindow::default();
        let start = Instant::now();
        assert_eq!(window.observe(&[], start), None);
        assert_eq!(window.observe(&[], start + Duration::from_millis(10)), None);
        assert_eq!(
            window.observe(&[16384; 480], start + Duration::from_millis(20)),
            Some(0.5),
            "the first real buffer must not wait for the 50 ms window"
        );
        assert_eq!(
            window.observe(&[16384; 480], start + Duration::from_millis(30)),
            None,
            "the following buffer stays inside the cadence"
        );
    }

    #[cfg(feature = "voice")]
    #[test]
    fn level_window_reports_at_most_twenty_times_a_second() {
        let mut window = LevelWindow::default();
        let start = Instant::now();
        let mut reports = 0;
        for step in 0..100 {
            let now = start + Duration::from_millis(step * 10);
            if window.observe(&[16384; 160], now).is_some() {
                reports += 1;
            }
        }
        assert_eq!(reports, 20);
    }

    #[cfg(feature = "voice")]
    #[test]
    fn level_window_averages_quiet_and_loud_buffers_in_one_report() {
        let mut window = LevelWindow::default();
        let start = Instant::now();
        assert_eq!(window.observe(&[16384; 100], start), Some(0.5));
        assert_eq!(
            window.observe(&[0; 100], start + Duration::from_millis(10)),
            None
        );
        assert_eq!(
            window.observe(&[0; 100], start + Duration::from_millis(20)),
            None
        );
        let level = window
            .observe(&[16384; 100], start + Duration::from_millis(50))
            .unwrap();
        assert!(
            (level - (1.0 / 12.0_f32).sqrt()).abs() < 1e-6,
            "the report must cover all three buffers: {level}"
        );
    }

    #[cfg(feature = "voice")]
    #[test]
    fn levels_are_reported_before_any_transcription_worker_exists() {
        let (audio_tx, audio_rx) = std::sync::mpsc::sync_channel(4);
        let (ui_tx, ui_rx) = std::sync::mpsc::sync_channel(4);
        let ui = UiSender {
            tx: ui_tx,
            waker: crate::wake::Waker::detached(),
        };
        let mut feed = CaptureFeed::new(audio_tx, ui, 7);
        let pcm = vec![16384; 16];
        feed.push(pcm.clone(), Instant::now());

        let VoiceEvent::Tagged { generation, event } = ui_rx.try_recv().unwrap() else {
            panic!("capture did not emit a tagged level");
        };
        assert_eq!(generation, 7);
        assert!(matches!(*event, VoiceEvent::Level(level) if (level - 0.5).abs() < 1e-6));
        assert_eq!(audio_rx.try_recv().unwrap(), pcm);
    }

    #[cfg(feature = "voice")]
    #[test]
    fn a_full_ui_queue_drops_a_level_without_blocking_audio() {
        let (audio_tx, audio_rx) = std::sync::mpsc::sync_channel(2);
        let (ui_tx, ui_rx) = std::sync::mpsc::sync_channel(1);
        ui_tx
            .try_send(VoiceEvent::Tagged {
                generation: 1,
                event: Box::new(VoiceEvent::Stopped),
            })
            .unwrap();
        let ui = UiSender {
            tx: ui_tx,
            waker: crate::wake::Waker::detached(),
        };
        let mut feed = CaptureFeed::new(audio_tx, ui, 2);
        feed.push(vec![1, 2, 3], Instant::now());

        assert_eq!(audio_rx.try_recv().unwrap(), vec![1, 2, 3]);
        assert!(matches!(
            ui_rx.try_recv().unwrap(),
            VoiceEvent::Tagged { generation: 1, .. }
        ));
        assert!(ui_rx.try_recv().is_err(), "the level was dropped");
    }

    #[cfg(feature = "voice")]
    #[test]
    fn dropping_capture_disconnects_the_pcm_channel_that_triggers_finalize() {
        let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<i16>>(1);
        drop(tx);
        assert!(matches!(
            rx.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Disconnected)
        ));
    }

    #[test]
    fn tap_ignores_repeats_and_cancel_stops_recording() {
        let now = Instant::now();
        let mut gate = KeyGate::default();
        assert_eq!(
            gate.event(key(KeyEventKind::Press), Mode::Tap, now),
            Action::Start
        );
        assert_eq!(
            gate.event(key(KeyEventKind::Repeat), Mode::Tap, now),
            Action::Pending
        );
        assert_eq!(
            gate.event(key(KeyEventKind::Press), Mode::Tap, now),
            Action::Stop
        );
        gate.event(key(KeyEventKind::Press), Mode::Hold, now);
        gate.tick(now + HOLD_THRESHOLD);
        gate.reset();
        assert_eq!(
            gate.event(key(KeyEventKind::Release), Mode::Hold, now + HOLD_THRESHOLD),
            Action::None
        );
    }
}
