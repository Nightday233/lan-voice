//! Desktop audio I/O built on `cpal` (WASAPI on Windows, CoreAudio on macOS, ALSA on Linux).
//!
//! Each direction (capture / playback) has its own supervisor thread that keeps retrying
//! to open a stream, so devices can be missing at launch and plugged in later (hot-plug).
//! While a stream is running a lightweight heartbeat watchdog notices when the OS silently
//! stops delivering callbacks (e.g. USB headset unplugged), reports the loss and rebuilds
//! the stream — the UI status line updates automatically through `poll_status`.
//!
//! Capture: device format -> mono f32 -> linear resample to 48 kHz -> 960-sample frames
//! into `Engine::send_pcm`. Playback: `Engine::read_playback` -> resample to the device
//! rate -> fan out to every output channel.

use callcore::{Engine, FRAME_SAMPLES, SAMPLE_RATE};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample, StreamConfig};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

/// How long to wait before trying to open a device again.
const RETRY_INTERVAL: Duration = Duration::from_millis(1200);
/// Watchdog polling interval while a stream is supposed to be running.
const WATCHDOG_INTERVAL: Duration = Duration::from_millis(250);
/// No audio callback for this long means the stream is dead (device removed, driver hang…).
const STALL_TIMEOUT: Duration = Duration::from_millis(3000);
/// Long device names are trimmed so the status line stays readable.
const NAME_MAX: u32 = 24;

pub const INPUT_DETECTING: &str = "麦克风：检测中…";
pub const OUTPUT_DETECTING: &str = "扬声器：检测中…";

pub struct AudioHandles {
    stop: Arc<AtomicBool>,
    #[allow(dead_code)]
    threads: Vec<thread::JoinHandle<()>>,
    status_rx: Receiver<(&'static str, String)>,
}

impl AudioHandles {
    /// Spawns the capture and playback supervisors. Never blocks: device probing and
    /// retries happen on the audio threads and are reported via `poll_status`.
    pub fn start(engine: Engine, input_sel: Option<String>, output_sel: Option<String>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel::<(&'static str, String)>();
        let mut threads = Vec::new();

        {
            let (engine, sel, stop, tx) = (engine.clone(), input_sel, stop.clone(), tx.clone());
            if let Ok(h) = thread::Builder::new()
                .name("audio-input".into())
                .spawn(move || run_input(engine, sel, stop, tx))
            {
                threads.push(h);
            }
        }
        {
            let (engine, sel, stop, tx) = (engine.clone(), output_sel, stop.clone(), tx.clone());
            if let Ok(h) = thread::Builder::new()
                .name("audio-output".into())
                .spawn(move || run_output(engine, sel, stop, tx))
            {
                threads.push(h);
            }
        }

        Self {
            stop,
            threads,
            status_rx: rx,
        }
    }

    /// Drains status updates ("input" / "output", text) produced since the last call.
    pub fn poll_status(&self) -> Vec<(&'static str, String)> {
        let mut out = Vec::new();
        loop {
            match self.status_rx.try_recv() {
                Ok(item) => out.push(item),
                Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => break,
            }
        }
        out
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Drop for AudioHandles {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Sleeps up to `dur`, returning `false` early when `stop` is raised.
fn sleep_interruptible(stop: &AtomicBool, dur: Duration) -> bool {
    let deadline = Instant::now() + dur;
    loop {
        if stop.load(Ordering::Relaxed) {
            return false;
        }
        let now = Instant::now();
        if now >= deadline {
            return true;
        }
        thread::sleep((deadline - now).min(Duration::from_millis(40)));
    }
}

/// Sends status lines, skipping consecutive duplicates.
struct Reporter<'a> {
    kind: &'static str,
    tx: &'a Sender<(&'static str, String)>,
    last: String,
}

impl Reporter<'_> {
    fn send(&mut self, msg: String) {
        if msg != self.last {
            self.last = msg.clone();
            let _ = self.tx.send((self.kind, msg));
        }
    }
}

fn shorten_name(name: &str) -> String {
    if name.chars().count() <= NAME_MAX as usize {
        name.to_string()
    } else {
        let mut s: String = name.chars().take(NAME_MAX as usize - 1).collect();
        s.push('…');
        s
    }
}

fn pick_device(host: &cpal::Host, want_input: bool, sel: Option<&str>) -> Result<cpal::Device, String> {
    if let Some(needle) = sel.map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()) {
        let found = if want_input {
            host.input_devices().ok().and_then(|mut it| {
                it.find(|d| d.name().map(|n| n.to_lowercase().contains(&needle)).unwrap_or(false))
            })
        } else {
            host.output_devices().ok().and_then(|mut it| {
                it.find(|d| d.name().map(|n| n.to_lowercase().contains(&needle)).unwrap_or(false))
            })
        };
        if let Some(d) = found {
            return Ok(d);
        }
        return Err(format!("未找到「{needle}」"));
    }
    let def = if want_input {
        host.default_input_device()
    } else {
        host.default_output_device()
    };
    if let Some(d) = def {
        return Ok(d);
    }
    // No system default configured: fall back to the first device that can actually
    // produce a default config for the requested direction.
    let fallback = if want_input {
        host.input_devices().ok().and_then(|mut it| {
            it.find(|d| d.default_input_config().is_ok())
        })
    } else {
        host.output_devices().ok().and_then(|mut it| {
            it.find(|d| d.default_output_config().is_ok())
        })
    };
    fallback.ok_or_else(|| {
        if want_input {
            "未检测到输入设备".to_string()
        } else {
            "未检测到输出设备".to_string()
        }
    })
}

/// Converts device-rate mono samples to 48 kHz mono samples with linear interpolation.
struct Downsampler {
    step: f64,
    t: f64,
    prev: f32,
    started: bool,
}

impl Downsampler {
    fn new(step: f64) -> Self {
        Self {
            step: step.max(0.01),
            t: 0.0,
            prev: 0.0,
            started: false,
        }
    }

    fn push(&mut self, x: f32, out: &mut Vec<f32>) {
        if !self.started {
            self.prev = x;
            self.started = true;
            self.t = 0.0;
            return;
        }
        while self.t < 1.0 {
            let frac = self.t as f32;
            out.push(self.prev + (x - self.prev) * frac);
            self.t += self.step;
        }
        self.t -= 1.0;
        self.prev = x;
    }
}

fn build_input<T>(
    device: &cpal::Device,
    config: &StreamConfig,
    engine: Engine,
    device_rate: u32,
    channels: usize,
    beat: Arc<AtomicU64>,
) -> Result<cpal::Stream, String>
where
    T: SizedSample + Send + 'static,
    f32: FromSample<T>,
{
    let mut down = Downsampler::new(device_rate as f64 / SAMPLE_RATE as f64);
    let mut scratch: Vec<f32> = Vec::with_capacity(4096);
    let mut frame = [0i16; FRAME_SAMPLES];
    let mut fill = 0usize;
    let channels = channels.max(1);
    let stream = device
        .build_input_stream::<T, _, _>(
            config,
            move |data: &[T], _info: &cpal::InputCallbackInfo| {
                beat.fetch_add(1, Ordering::Relaxed);
                scratch.clear();
                for chunk in data.chunks(channels) {
                    let mut sum = 0f32;
                    for s in chunk {
                        sum += s.to_sample::<f32>();
                    }
                    down.push(sum / channels as f32, &mut scratch);
                }
                for &v in &scratch {
                    frame[fill] = (v.clamp(-1.0, 1.0) * 32767.0) as i16;
                    fill += 1;
                    if fill == FRAME_SAMPLES {
                        engine.send_pcm(&frame);
                        fill = 0;
                    }
                }
            },
            |_err: cpal::StreamError| {},
            None,
        )
        .map_err(|e| format!("启动失败（{e}）"))?;
    Ok(stream)
}

struct LiveInput {
    /// Kept alive for as long as the supervisor watches this stream.
    #[allow(dead_code)]
    stream: cpal::Stream,
    name: String,
    beat: Arc<AtomicU64>,
}

fn start_input(host: &cpal::Host, sel: Option<&str>, engine: &Engine) -> Result<LiveInput, String> {
    let device = pick_device(host, true, sel)?;
    let name = device
        .name()
        .map(|n| shorten_name(&n))
        .unwrap_or_else(|_| "未知输入设备".into());
    let supported = device
        .default_input_config()
        .map_err(|_| "设备没有可用的输入格式".to_string())?;
    let format = supported.sample_format();
    let config: StreamConfig = supported.config();
    let device_rate = config.sample_rate.0;
    let channels = config.channels as usize;
    let beat = Arc::new(AtomicU64::new(0));
    let stream = match format {
        SampleFormat::F32 => {
            build_input::<f32>(&device, &config, engine.clone(), device_rate, channels, beat.clone())
        }
        SampleFormat::I16 => {
            build_input::<i16>(&device, &config, engine.clone(), device_rate, channels, beat.clone())
        }
        SampleFormat::U16 => {
            build_input::<u16>(&device, &config, engine.clone(), device_rate, channels, beat.clone())
        }
        other => Err(format!("不支持的采样格式 {other:?}")),
    }?;
    stream
        .play()
        .map_err(|e| format!("无法开始采集（{e}）"))?;
    Ok(LiveInput { stream, name, beat })
}

/// Watches a live stream's heartbeat. Returns `true` while the stream keeps producing
/// callbacks, or `false` when the supervisor was asked to stop. On stall the loss is
/// reported and the caller rebuilds the stream.
fn supervise(label: &str, beat: &AtomicU64, stop: &AtomicBool, rep: &mut Reporter) -> bool {
    let mut last_beat = beat.load(Ordering::Relaxed);
    let mut progress = Instant::now();
    loop {
        if stop.load(Ordering::Relaxed) {
            return false;
        }
        thread::sleep(WATCHDOG_INTERVAL);
        let now_beat = beat.load(Ordering::Relaxed);
        if now_beat != last_beat {
            last_beat = now_beat;
            progress = Instant::now();
        } else if progress.elapsed() >= STALL_TIMEOUT {
            rep.send(format!("{label}已断开 · 正在重连…"));
            return true;
        }
    }
}

fn run_input(
    engine: Engine,
    sel: Option<String>,
    stop: Arc<AtomicBool>,
    status: Sender<(&'static str, String)>,
) {
    let host = cpal::default_host();
    let mut rep = Reporter {
        kind: "input",
        tx: &status,
        last: String::new(),
    };
    while !stop.load(Ordering::Relaxed) {
        match start_input(&host, sel.as_deref(), &engine) {
            Ok(live) => {
                rep.send(format!("麦克风：{}", live.name));
                let keep_going = supervise("麦克风", &live.beat, &stop, &mut rep);
                drop(live); // closing the stream before rebuilding is required on WASAPI
                if !keep_going {
                    break;
                }
                if !sleep_interruptible(&stop, Duration::from_millis(300)) {
                    break;
                }
            }
            Err(e) => {
                rep.send(format!("麦克风不可用：{e} · 重试中"));
                if !sleep_interruptible(&stop, RETRY_INTERVAL) {
                    break;
                }
            }
        }
    }
}

struct Player {
    engine: Engine,
    fifo: VecDeque<f32>,
    step: f64,
    t: f64,
    tmp: [i16; FRAME_SAMPLES],
}

impl Player {
    fn new(engine: Engine, device_rate: u32) -> Self {
        Self {
            engine,
            fifo: VecDeque::with_capacity(2048),
            step: SAMPLE_RATE as f64 / device_rate.max(1) as f64,
            t: 0.0,
            tmp: [0i16; FRAME_SAMPLES],
        }
    }

    fn ensure(&mut self) {
        while self.fifo.len() < 2 {
            self.engine.read_playback(&mut self.tmp);
            self.fifo.extend(self.tmp.iter().map(|&s| s as f32 / 32768.0));
        }
    }

    fn next_sample(&mut self) -> f32 {
        self.ensure();
        let s0 = self.fifo[0];
        let s1 = self.fifo[1];
        let frac = self.t as f32;
        let value = s0 + (s1 - s0) * frac;
        self.t += self.step;
        while self.t >= 1.0 && self.fifo.len() > 2 {
            self.fifo.pop_front();
            self.t -= 1.0;
        }
        if self.t >= 1.0 {
            self.fifo.pop_front();
            self.t -= 1.0;
        }
        value
    }

    fn fill<T: SizedSample + FromSample<f32>>(&mut self, data: &mut [T], channels: usize) {
        let channels = channels.max(1);
        for frame in data.chunks_mut(channels) {
            let value = self.next_sample().clamp(-1.0, 1.0);
            let sample = T::from_sample(value);
            for out in frame.iter_mut() {
                *out = sample;
            }
        }
    }
}

fn build_output<T>(
    device: &cpal::Device,
    config: &StreamConfig,
    engine: Engine,
    device_rate: u32,
    channels: usize,
    beat: Arc<AtomicU64>,
) -> Result<cpal::Stream, String>
where
    T: SizedSample + FromSample<f32> + Send + 'static,
{
    let mut player = Player::new(engine, device_rate);
    let channels = channels.max(1);
    let stream = device
        .build_output_stream::<T, _, _>(
            config,
            move |data: &mut [T], _info: &cpal::OutputCallbackInfo| {
                beat.fetch_add(1, Ordering::Relaxed);
                player.fill(data, channels);
            },
            |_err: cpal::StreamError| {},
            None,
        )
        .map_err(|e| format!("启动失败（{e}）"))?;
    Ok(stream)
}

struct LiveOutput {
    #[allow(dead_code)]
    stream: cpal::Stream,
    name: String,
    beat: Arc<AtomicU64>,
}

fn start_output(host: &cpal::Host, sel: Option<&str>, engine: &Engine) -> Result<LiveOutput, String> {
    let device = pick_device(host, false, sel)?;
    let name = device
        .name()
        .map(|n| shorten_name(&n))
        .unwrap_or_else(|_| "未知输出设备".into());
    let supported = device
        .default_output_config()
        .map_err(|_| "设备没有可用的输出格式".to_string())?;
    let format = supported.sample_format();
    let config: StreamConfig = supported.config();
    let device_rate = config.sample_rate.0;
    let channels = config.channels as usize;
    let beat = Arc::new(AtomicU64::new(0));
    let stream = match format {
        SampleFormat::F32 => {
            build_output::<f32>(&device, &config, engine.clone(), device_rate, channels, beat.clone())
        }
        SampleFormat::I16 => {
            build_output::<i16>(&device, &config, engine.clone(), device_rate, channels, beat.clone())
        }
        SampleFormat::U16 => {
            build_output::<u16>(&device, &config, engine.clone(), device_rate, channels, beat.clone())
        }
        other => Err(format!("不支持的采样格式 {other:?}")),
    }?;
    stream
        .play()
        .map_err(|e| format!("无法开始播放（{e}）"))?;
    Ok(LiveOutput { stream, name, beat })
}

fn run_output(
    engine: Engine,
    sel: Option<String>,
    stop: Arc<AtomicBool>,
    status: Sender<(&'static str, String)>,
) {
    let host = cpal::default_host();
    let mut rep = Reporter {
        kind: "output",
        tx: &status,
        last: String::new(),
    };
    while !stop.load(Ordering::Relaxed) {
        match start_output(&host, sel.as_deref(), &engine) {
            Ok(live) => {
                rep.send(format!("扬声器：{}", live.name));
                let keep_going = supervise("扬声器", &live.beat, &stop, &mut rep);
                drop(live);
                if !keep_going {
                    break;
                }
                if !sleep_interruptible(&stop, Duration::from_millis(300)) {
                    break;
                }
            }
            Err(e) => {
                rep.send(format!("扬声器不可用：{e} · 重试中"));
                if !sleep_interruptible(&stop, RETRY_INTERVAL) {
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_device_names_are_trimmed() {
        let long = "Microphone (Realtek(R) Audio Array) Extra Long Suffix";
        let s = shorten_name(long);
        assert_eq!(s.chars().count(), NAME_MAX as usize);
        assert!(s.ends_with('…'));
        assert_eq!(shorten_name("Stereo Mix"), "Stereo Mix");
    }
}
