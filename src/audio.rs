use anyhow::{Context, Result};
use av::filter;
use av::util::format::{Sample, sample::Type as SampleType};
use av::util::frame::Audio as AudioFrame;
use av::{ChannelLayout, software::resampling::context::Context as Resampler};
use cpal::SampleFormat;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use parking_lot::{Condvar, Mutex};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use crate::ffmpeg::{AUDIO_TIME_BASE, DECODER_WAKEUP, DECODER_WAKEUP_MUTEX};
use crate::term::TERM_QUIT;
use crate::{avsync, ffmpeg};

use av::error::EAGAIN as AV_EAGAIN;

static PLAYED_SAMPLES: AtomicU64 = AtomicU64::new(0);
static AUDIO_SAMPLERATE: AtomicU64 = AtomicU64::new(0);
static PLAYED_MEDIA_TIME: Mutex<Duration> = Mutex::new(Duration::ZERO);
static AUDIO_OUTPUT_LATENCY_NS: AtomicU64 = AtomicU64::new(0);

const MAX_OUTPUT_LATENCY: Duration = Duration::from_secs(2);

fn output_latency() -> Duration {
    Duration::from_nanos(AUDIO_OUTPUT_LATENCY_NS.load(Ordering::Relaxed))
}

fn compensated_audio_time(media_time: Duration) -> Duration {
    media_time.saturating_sub(output_latency())
}

/// 当前播放速度 (0.25 ~ 4.0)
static SPEED: AtomicU32 = AtomicU32::new(1.0f32.to_bits());

pub fn get_speed() -> f32 {
    f32::from_bits(SPEED.load(Ordering::Relaxed))
}

fn set_speed(value: f32) {
    SPEED.store(value.to_bits(), Ordering::Relaxed);
}

pub fn adjust_speed(delta: f32) {
    let cur = get_speed();
    let new = (cur + delta).clamp(0.25, 4.0);
    set_speed(new);
}

/// 速度变化时由外部通知音频模块，以重建 atempo 滤波器
static SPEED_CHANGED: AtomicBool = AtomicBool::new(false);

pub fn hint_speed_changed() {
    SPEED_CHANGED.store(true, Ordering::SeqCst);
}

fn update_vtime(add_samples: u64) {
    if add_samples == 0 {
        return;
    }
    PLAYED_SAMPLES.fetch_add(add_samples, Ordering::SeqCst);
    let sr = AUDIO_SAMPLERATE.load(Ordering::SeqCst);
    assert!(sr > 0, "samplerate should be set before update_vtime");
    let speed = get_speed() as f64;
    let media_secs = add_samples as f64 * speed / sr as f64;
    let mut media_time = PLAYED_MEDIA_TIME.lock();
    *media_time += Duration::from_secs_f64(media_secs);
    avsync::hint_audio_played_time(compensated_audio_time(*media_time));
}

fn set_vtime(vtime: Duration) {
    *PLAYED_MEDIA_TIME.lock() = vtime;
    avsync::hint_audio_played_time(compensated_audio_time(vtime));
}

static HINT_SEEKED: AtomicBool = AtomicBool::new(false);
static SEEK_TARGET: Mutex<Option<Duration>> = Mutex::new(None);

/// 提示音频模块已经 seek 到指定时间点
pub fn hint_seeked(ts: Duration) {
    *SEEK_TARGET.lock() = Some(ts);
    HINT_SEEKED.store(true, Ordering::SeqCst);
    AUDIO_BUFFER.lock().clear();
    AUDIO_BUFFER_LEN.store(0, Ordering::SeqCst);
    *PLAYED_MEDIA_TIME.lock() = ts;
    PLAYED_SAMPLES.store(0, Ordering::SeqCst);
    avsync::hint_audio_played_time(compensated_audio_time(ts));
    AUDIO_CONSUMED.notify_one();
}

struct AudioFrameWrapper {
    /// 输出时间轴上的时间戳（用于跳帧检测）
    ts: Duration,
    /// 媒体时间轴上的时间戳（用于音画同步）
    media_ts: Duration,
    af: AudioFrame,
    cons: usize,
    prev_ts: Option<Duration>,
    next_ts: Option<Duration>,
}

impl AudioFrameWrapper {
    fn new(ts: Duration, media_ts: Duration, af: AudioFrame) -> Self {
        Self {
            ts,
            media_ts,
            af,
            cons: 0,
            prev_ts: None,
            next_ts: None,
        }
    }

    fn timestamp(&self) -> Option<Duration> {
        if self.cons == 0 { Some(self.media_ts) } else { None }
    }

    fn slice(&self) -> &[f32] {
        let data = self.af.data(0);
        let nb_samples = self.af.samples();
        let channels = self.af.channel_layout().channels() as usize;
        let len = nb_samples * channels;
        let slice = unsafe { std::slice::from_raw_parts(data.as_ptr() as *const f32, len) };
        &slice[self.cons..]
    }

    fn full_len(&self) -> usize {
        self.af.samples() * self.af.channel_layout().channels() as usize
    }

    fn consume(&mut self, n: usize) {
        self.cons += n;
    }

    fn calc_volume(&self) -> f32 {
        let data = self.af.data(0);
        let nb_samples = self.af.samples();
        let channels = self.af.channel_layout().channels() as usize;
        let len = nb_samples * channels;
        let slice = unsafe { std::slice::from_raw_parts(data.as_ptr() as *const f32, len) };
        let mut max = 0.0f32;
        for &v in slice.iter() {
            let av = v.abs();
            if av > max {
                max = av;
            }
        }
        max * max
    }
}

pub static AUDIO_VOLUME_STATISTICS: Mutex<VecDeque<f32>> = Mutex::new(VecDeque::new());
pub const AUDIO_VOLUME_STATISTICS_LEN: usize = 128;

static AUDIO_BUFFER: Mutex<VecDeque<AudioFrameWrapper>> = Mutex::new(VecDeque::new());
static AUDIO_CONSUMED: Condvar = Condvar::new();

/// 当前 CPAL 音频缓冲区长度（采样点数）
static CPAL_BUFFER_LEN: AtomicUsize = AtomicUsize::new(0);
/// 当前音频缓冲区长度（采样点数）
static AUDIO_BUFFER_LEN: AtomicUsize = AtomicUsize::new(0);

/// 当前音量（线性）
static VOLUME: AtomicU32 = AtomicU32::new(0.5f32.to_bits());
/// 当前音量的平方（用于音频处理）
static VOLUME_K: AtomicU32 = AtomicU32::new(0.25f32.to_bits());

pub fn get_volume() -> f32 {
    f32::from_bits(VOLUME.load(Ordering::Relaxed))
}

pub fn adjust_volume(delta: f32) {
    let mut cur = f32::from_bits(VOLUME.load(Ordering::Relaxed));
    cur = (cur + delta).clamp(0.0, 2.0);
    VOLUME.store(cur.to_bits(), Ordering::Relaxed);
    VOLUME_K.store((cur * cur).to_bits(), Ordering::Relaxed);
}

macro_rules! data_callback {
    ($channels:expr, $ty:ty, $default:expr, $expr:expr) => {
        move |data: &mut [$ty], info: &cpal::OutputCallbackInfo| {
            let channels = $channels;
            assert!(data.len() != 0);
            assert!(data.len() % channels as usize == 0);
            let timestamp = info.timestamp();
            let latency = timestamp
                .playback
                .saturating_duration_since(timestamp.callback)
                .min(MAX_OUTPUT_LATENCY);
            AUDIO_OUTPUT_LATENCY_NS.store(
                latency.as_nanos().min(u64::MAX as u128) as u64,
                Ordering::Relaxed,
            );
            CPAL_BUFFER_LEN.store(data.len() / channels as usize, Ordering::SeqCst);
            if avsync::is_paused() {
                data.fill($default);
                return;
            }
            let volume_k = f32::from_bits(VOLUME_K.load(Ordering::Relaxed));
            let sr = AUDIO_SAMPLERATE.load(Ordering::SeqCst);
            let mut dur = None;
            let mut add = None;
            let mut i = 0;
            let mut buf = AUDIO_BUFFER.lock();
            while let Some(mut wrap) = buf.pop_front() {
                let wrap_ptr = &mut wrap as *mut AudioFrameWrapper;
                if let Some(d) = wrap.timestamp() {
                    dur = Some(d);
                    add = None;
                }
                let slice_full_len = wrap.full_len();
                assert!(slice_full_len % channels as usize == 0);
                let slice_time = slice_full_len as f64 / channels as f64 / sr as f64;
                // 上一个帧到当前是否被跳过了一些内容
                let prev_skiped = if wrap.prev_ts.is_some() {
                    (wrap.ts.as_secs_f64() - wrap.prev_ts.unwrap().as_secs_f64()).abs()
                        > slice_time * 2.0
                } else {
                    false
                };
                // 当前帧到下一个是否会跳过一些内容
                let next_skiped = if wrap.next_ts.is_some() {
                    (wrap.ts.as_secs_f64() - wrap.next_ts.unwrap().as_secs_f64()).abs()
                        > slice_time * 2.0
                } else {
                    false
                };
                let slice_begin = wrap.cons;
                assert!(slice_begin % channels as usize == 0);
                if prev_skiped || next_skiped {
                    for (j, &v) in wrap.slice().iter().enumerate() {
                        let k = (slice_begin + j) as f32 / slice_full_len as f32;
                        let mut v = v * volume_k;
                        if prev_skiped {
                            v *= k;
                        }
                        if next_skiped {
                            v *= 1.0 - k;
                        }
                        data[i] = ($expr)(v);
                        i += 1;
                        if i == data.len() {
                            let n = j + 1;
                            wrap.consume(n);
                            add = Some(n as u64 / channels as u64);
                            buf.push_front(wrap);
                            break;
                        }
                    }
                } else {
                    for (j, &v) in wrap.slice().iter().enumerate() {
                        data[i] = ($expr)(v * volume_k);
                        i += 1;
                        if i == data.len() {
                            let n = j + 1;
                            wrap.consume(n);
                            add = Some(n as u64 / channels as u64);
                            buf.push_front(wrap);
                            break;
                        }
                    }
                }
                if i == data.len() {
                    break;
                }
                let vol = unsafe { (*wrap_ptr).calc_volume() };
                let mut stat = AUDIO_VOLUME_STATISTICS.lock();
                while stat.len() >= AUDIO_VOLUME_STATISTICS_LEN {
                    stat.pop_front();
                }
                stat.push_back(vol);
            }
            assert!(i <= data.len() && i % channels as usize == 0);
            AUDIO_BUFFER_LEN.fetch_sub(i / channels as usize, Ordering::SeqCst);
            while i < data.len() {
                data[i] = $default;
                i += 1;
            }
            dur.map(|dur| set_vtime(dur));
            add.map(|add| update_vtime(add));
            AUDIO_CONSUMED.notify_one();
        }
    };
}

/// 构建 CPAL 音频输出流（辅助宏）
macro_rules! build_output_stream {
    ($device:expr, $config:expr, $ty:ty, $default:expr, $expr:expr) => {{
        let channels = $config.channels();
        let config = $config.config();
        $device.build_output_stream(
            config,
            data_callback!(channels, $ty, $default, $expr),
            |_| { /* ignore */ },
            None,
        )
    }};
}

/// 构建 CPAL 音频输出流
fn build_cpal_stream(
    device: &cpal::Device,
    config: &cpal::SupportedStreamConfig,
) -> Result<cpal::Stream> {
    macro_rules! inorm {
        ($v:expr) => {
            $v.clamp(-1.0, 1.0)
        };
    }
    macro_rules! unorm {
        ($v:expr) => {
            $v.clamp(-1.0, 1.0) * 0.5 + 0.5
        };
    }
    match config.sample_format() {
        SampleFormat::F32 => build_output_stream!(device, config, f32, 0.0, |v: f32| v),
        SampleFormat::F64 => build_output_stream!(device, config, f64, 0.0, |v: f32| v as f64),
        SampleFormat::I8 => build_output_stream!(device, config, i8, 0, |v: f32| {
            (inorm!(v) * i8::MAX as f32) as i8
        }),
        SampleFormat::U8 => build_output_stream!(device, config, u8, 128, |v: f32| {
            (unorm!(v) * u8::MAX as f32) as u8
        }),
        SampleFormat::I16 => build_output_stream!(device, config, i16, 0, |v: f32| {
            (inorm!(v) * i16::MAX as f32) as i16
        }),
        SampleFormat::U16 => build_output_stream!(device, config, u16, 32768, |v: f32| {
            (unorm!(v) * u16::MAX as f32) as u16
        }),
        SampleFormat::I32 => build_output_stream!(device, config, i32, 0, |v: f32| {
            (inorm!(v) * i32::MAX as f32) as i32
        }),
        SampleFormat::U32 => build_output_stream!(device, config, u32, 2147483648, |v: f32| {
            (unorm!(v) * u32::MAX as f32) as u32
        }),
        _ => unimplemented!(
            "{}",
            f16n!("Unsupported sample format: {:?}", config.sample_format())
        ),
    }
    .map_err(|e| e.into())
}

fn pts_to_duration(pts: i64, base: av::Rational) -> Duration {
    let pts = pts.max(0) as u64;
    let base_num = base.0.max(0) as u64;
    let base_den = base.1.max(1) as u64;
    Duration::new(
        pts * base_num / base_den,
        (pts * base_num % base_den * 1_000_000_000 / base_den) as u32,
    )
}

/// 创建 atempo 滤波器图
fn create_atempo_graph(
    speed: f32,
    sample_rate: u32,
    sample_fmt: &str,
    channel_layout_bits: u64,
    time_base: av::Rational,
) -> Option<filter::Graph> {
    let mut graph = filter::Graph::new();
    let abuffer = filter::find("abuffer")?;
    let aformat = filter::find("aformat")?;
    let atempo = filter::find("atempo")?;
    let abuffersink = filter::find("abuffersink")?;

    let args = format!(
        "time_base={tb_num}/{tb_den}:sample_rate={sr}:sample_fmt={fmt}:channel_layout=0x{layout:x}",
        tb_num = time_base.0,
        tb_den = time_base.1,
        sr = sample_rate,
        fmt = sample_fmt,
        layout = channel_layout_bits,
    );
    let mut src = graph.add(&abuffer, "src", &args).ok()?;
    // atempo 只原生支持 packed 格式，强制转换为 f32 packed，避免被自动转换成 s16
    let mut fmt_filter = graph.add(&aformat, "fmt", "sample_fmts=flt").ok()?;

    // 计算需要几个 atempo 级联（单级 0.5~2.0，总范围 0.25~4.0）
    let (tempo1, tempo2) = if speed < 0.5 {
        (0.5, (speed / 0.5).clamp(0.5, 1.0))
    } else if speed > 2.0 {
        (2.0, (speed / 2.0).clamp(1.0, 2.0))
    } else {
        (speed, 1.0)
    };

    let mut t1 = graph.add(&atempo, "t1", &format!("tempo={}", tempo1)).ok()?;
    let mut sink = graph.add(&abuffersink, "sink", "").ok()?;

    if (tempo2 - 1.0).abs() > 0.01 {
        let mut t2 = graph.add(&atempo, "t2", &format!("tempo={}", tempo2)).ok()?;
        src.link(0, &mut fmt_filter, 0);
        fmt_filter.link(0, &mut t1, 0);
        t1.link(0, &mut t2, 0);
        t2.link(0, &mut sink, 0);
    } else {
        src.link(0, &mut fmt_filter, 0);
        fmt_filter.link(0, &mut t1, 0);
        t1.link(0, &mut sink, 0);
    }

    graph.validate().ok()?;
    Some(graph)
}

/// 将解码后的音频帧通过 atempo 滤波器处理
fn filter_audio_frame(
    graph: &mut filter::Graph,
    frame: &AudioFrame,
    output_frames: &mut Vec<AudioFrame>,
) -> bool {
    let mut src = graph.get("src").expect("atempo graph missing src");
    let mut sink = graph.get("sink").expect("atempo graph missing sink");

    if src.source().add(&*frame).is_err() {
        return false;
    }

    loop {
        let mut out = AudioFrame::empty();
        match sink.sink().frame(&mut *out) {
            Ok(()) => {
                output_frames.push(out);
            }
            Err(av::Error::Eof)
            | Err(av::Error::Other { errno: AV_EAGAIN }) => break,
            Err(_) => break,
        }
    }
    true
}

/// 下一个要播放的音频帧
///
/// ASSUME 永远只能在解码器处插入音频帧
pub static AUDIO_FRAME: Mutex<Option<AudioFrame>> = Mutex::new(None);
pub static AUDIO_FRAME_SIG: Condvar = Condvar::new();

pub fn audio_main() {
    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .context(l10n!("No default output audio device"))
        .unwrap();
    let config = device.default_output_config().unwrap();
    let target_channels = config.channels();
    let target_sample_fmt = Sample::F32(SampleType::Packed);
    let target_sample_rate = config.sample_rate();
    let cpal_stream = build_cpal_stream(&device, &config).unwrap();
    if target_sample_rate == 0 {
        error_l10n!("Invalid audio sample rate: 0");
        error_l10n!("Quiting audio thread");
        ffmpeg::notify_quit();
        return;
    }
    PLAYED_SAMPLES.store(0, Ordering::SeqCst);
    AUDIO_SAMPLERATE.store(target_sample_rate as u64, Ordering::SeqCst);
    AUDIO_BUFFER.lock().clear();
    AUDIO_BUFFER_LEN.store(0, Ordering::SeqCst);
    cpal_stream.play().unwrap();
    set_vtime(Duration::ZERO);

    let target_channel_layout = match target_channels {
        1 => ChannelLayout::MONO,
        2 => ChannelLayout::STEREO,
        3 => ChannelLayout::SURROUND,
        4 => ChannelLayout::QUAD,
        5 => ChannelLayout::_4POINT1,
        6 => ChannelLayout::_5POINT1,
        7 => ChannelLayout::_6POINT1,
        8 => ChannelLayout::_7POINT1,
        _ => {
            error_f16n!("Unsupported channel count: {}", target_channels);
            error_l10n!("Quiting audio thread");
            ffmpeg::notify_quit();
            return;
        }
    };

    let mut resampler: Option<Resampler> = None;

    let mut resampler_format = None;
    let mut resampler_layout = None;
    let mut resampler_rate = None;

    let mut last_frametime = None;
    let mut seek_target: Option<Duration> = None;

    // atempo 滤波器图状态
    let mut atempo_graph: Option<filter::Graph> = None;
    let mut last_filter_speed: f32 = 1.0;
    let mut last_filter_fmt: Option<(u32, av::format::Sample, u64)> = None;
    let mut filter_start_media: Option<Duration> = None;

    let audio_time_base = AUDIO_TIME_BASE
        .lock()
        .unwrap_or(av::Rational(1, target_sample_rate as i32));

    while TERM_QUIT.load(Ordering::SeqCst) == false {
        let frame = {
            let mut lock = AUDIO_FRAME.lock();
            while lock.is_none() && TERM_QUIT.load(Ordering::SeqCst) == false {
                if avsync::decode_ended() {
                    break;
                }
                AUDIO_FRAME_SIG.wait_for(&mut lock, Duration::from_millis(100));
            }
            if lock.is_none() {
                break;
            }
            lock.take().unwrap()
        };
        *DECODER_WAKEUP_MUTEX.lock() = true;
        DECODER_WAKEUP.notify_one();

        if HINT_SEEKED.swap(false, Ordering::SeqCst) {
            AUDIO_BUFFER.lock().clear();
            AUDIO_BUFFER_LEN.store(0, Ordering::SeqCst);
            atempo_graph = None;
            last_filter_speed = 0.0;
            filter_start_media = None;
            resampler = None;
            resampler_format = None;
            resampler_layout = None;
            resampler_rate = None;
            seek_target = *SEEK_TARGET.lock();
        }

        if SPEED_CHANGED.swap(false, Ordering::SeqCst) {
            atempo_graph = None;
            last_filter_speed = 0.0;
            filter_start_media = None;
            resampler = None;
            resampler_format = None;
            resampler_layout = None;
            resampler_rate = None;
        }

        // 需要时重建 atempo 滤波器图
        let speed = get_speed();
        let use_filter = (speed - 1.0).abs() > 0.001;
        let fmt = (frame.rate(), frame.format(), frame.channel_layout().bits());
        if !use_filter {
            atempo_graph = None;
            last_filter_speed = speed;
            last_filter_fmt = Some(fmt);
            filter_start_media = None;
        } else if atempo_graph.is_none()
            || speed != last_filter_speed
            || Some(fmt) != last_filter_fmt
        {
            last_filter_speed = speed;
            last_filter_fmt = Some(fmt);
            filter_start_media = None;
            atempo_graph = create_atempo_graph(
                speed,
                frame.rate(),
                frame.format().name(),
                fmt.2,
                audio_time_base,
            );
            if atempo_graph.is_none() {
                warning_l10n!("Failed to create atempo filter graph, playing at normal speed");
                set_speed(1.0);
                last_filter_speed = 1.0;
            }
        }

        // 将解码后的帧通过 atempo 滤波器处理，并计算输出时间轴与媒体时间轴的时间戳
        let mut filtered_frames: Vec<(AudioFrame, Duration, Duration)> = Vec::new();
        let mut filter_failed = false;
        if let Some(graph) = atempo_graph.as_mut() {
            let mut outputs = Vec::new();
            if filter_audio_frame(graph, &frame, &mut outputs) {
                let in_pts = frame.pts().map(|pts| pts_to_duration(pts, audio_time_base));
                if filter_start_media.is_none() {
                    filter_start_media = Some(in_pts.unwrap_or(Duration::ZERO));
                }
                let start = filter_start_media.unwrap();
                let mut fallback_elapsed = Duration::ZERO;
                for out in outputs {
                    let out_duration = Duration::from_secs_f64(
                        out.samples() as f64 / out.rate().max(1) as f64,
                    );
                    let output_ts = match out.pts() {
                        Some(pts) => pts_to_duration(pts, audio_time_base),
                        None => start + fallback_elapsed,
                    };
                    let elapsed = output_ts.saturating_sub(start);
                    let media_ts =
                        start + Duration::from_secs_f64(elapsed.as_secs_f64() * speed as f64);
                    fallback_elapsed = elapsed + out_duration;
                    filtered_frames.push((out, output_ts, media_ts));
                }
            } else {
                filter_failed = true;
            }
        }
        if filter_failed || atempo_graph.is_none() {
            if filter_failed {
                warning_l10n!("Failed to create atempo filter graph, playing at normal speed");
                atempo_graph = None;
                set_speed(1.0);
                last_filter_speed = 1.0;
                filter_start_media = None;
            }
            let ts = frame
                .pts()
                .map(|pts| pts_to_duration(pts, audio_time_base))
                .unwrap_or(Duration::ZERO);
            filtered_frames.push((frame, ts, ts));
        }

        for (filtered, output_ts, media_ts) in &filtered_frames {
            if let Some(target) = seek_target {
                let media_duration = Duration::from_secs_f64(
                    filtered.samples() as f64 / filtered.rate().max(1) as f64 * speed as f64,
                );
                if *media_ts + media_duration <= target {
                    continue;
                }
            }

            if resampler.is_none()
                || Some(filtered.format()) != resampler_format
                || Some(filtered.channel_layout()) != resampler_layout
                || Some(filtered.rate()) != resampler_rate
            {
                resampler = Some(
                    Resampler::get(
                        filtered.format(),
                        filtered.channel_layout(),
                        filtered.rate(),
                        target_sample_fmt,
                        target_channel_layout,
                        target_sample_rate,
                    )
                    .context(l10n!("Could not create resampler"))
                    .unwrap(),
                );
                resampler_format = Some(filtered.format());
                resampler_layout = Some(filtered.channel_layout());
                resampler_rate = Some(filtered.rate());
            }

            let resampler = resampler.as_mut().unwrap();
            let in_rate = filtered.rate().max(1) as u64;
            let out_rate = target_sample_rate as u64;
            let delay_out = resampler
                .delay()
                .map(|d| d.output.max(0) as u64)
                .unwrap_or(0);
            let out_samples = (((filtered.samples() as u64 * out_rate + in_rate - 1) / in_rate
                + delay_out
                + 1) as usize)
                .max(1);
            let mut converted =
                AudioFrame::new(target_sample_fmt, out_samples, target_channel_layout);
            resampler
                .run(filtered, &mut converted)
                .context(l10n!("resampler run failed"))
                .unwrap();

            let mut wrapper = AudioFrameWrapper::new(*output_ts, *media_ts, converted);
            let mut added_samples = wrapper.af.samples();
            if let Some(target) = seek_target {
                if *media_ts < target {
                    let offset_media = target - *media_ts;
                    let offset_samples = (offset_media.as_secs_f64() * target_sample_rate as f64
                        / speed as f64)
                        .round() as usize;
                    if offset_samples >= wrapper.af.samples() {
                        continue;
                    }
                    wrapper.cons = offset_samples * target_channels as usize;
                    added_samples -= offset_samples;
                }
                seek_target = None;
            }

            let mut buf = AUDIO_BUFFER.lock();
            if HINT_SEEKED.load(Ordering::SeqCst) {
                break;
            }
            AUDIO_BUFFER_LEN.fetch_add(added_samples, Ordering::SeqCst);
            buf.back_mut().map(|w| w.next_ts = Some(*output_ts));
            buf.push_back(wrapper);
            buf.back_mut().map(|w| w.prev_ts = last_frametime);
            last_frametime = Some(*output_ts);

            let buflen = || AUDIO_BUFFER_LEN.load(Ordering::SeqCst);
            let maxbuf = || (CPAL_BUFFER_LEN.load(Ordering::SeqCst) * 2).max(1024);
            while buflen() > maxbuf() && TERM_QUIT.load(Ordering::SeqCst) == false {
                AUDIO_CONSUMED.wait_for(&mut buf, Duration::from_millis(20));
            }
        }
    }

    while AUDIO_BUFFER.lock().len() > 0 && TERM_QUIT.load(Ordering::SeqCst) == false {
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latency_compensation() {
        AUDIO_OUTPUT_LATENCY_NS.store(
            Duration::from_millis(30).as_nanos() as u64,
            Ordering::SeqCst,
        );
        assert_eq!(
            compensated_audio_time(Duration::from_millis(100)),
            Duration::from_millis(70)
        );
        assert_eq!(
            compensated_audio_time(Duration::from_millis(10)),
            Duration::ZERO
        );
        AUDIO_OUTPUT_LATENCY_NS.store(0, Ordering::SeqCst);
    }
}
