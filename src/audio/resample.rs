use anyhow::{Context, Result};
use std::sync::Once;

use crate::audio::{AudioBuffer, AudioFrame};

/// 音频重采样后端
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    Ffmpeg,
    Rubato,
}

impl Backend {
    pub const fn name(self) -> &'static str {
        match self {
            Backend::Ffmpeg => "ffmpeg",
            Backend::Rubato => "rubato",
        }
    }

    const fn enabled(self) -> bool {
        match self {
            Backend::Ffmpeg => cfg!(feature = "ffmpeg"),
            Backend::Rubato => cfg!(feature = "rubato"),
        }
    }
}

/// 可插拔的音频重采样器
///
/// 输入为平面 f32 帧，输出目标采样率、目标声道数的交错 f32 缓冲
pub trait AudioResampler {
    /// 处理一帧音频，返回 0 个或多个重采样后的缓冲
    fn process(&mut self, frame: &AudioFrame) -> Result<Vec<AudioBuffer>>;
    /// 内部尚未输出的输入采样帧数
    fn buffered_frames(&self) -> usize;
}

/// 选择重采样后端
///
/// 默认优先使用 ffmpeg，其次 rubato；可用环境变量 `TVID_AUDIO_RESAMPLER=ffmpeg|rubato` 指定
pub fn selected_backend() -> Option<Backend> {
    let default = [Backend::Ffmpeg, Backend::Rubato]
        .into_iter()
        .find(|backend| backend.enabled());
    let Ok(value) = std::env::var("TVID_AUDIO_RESAMPLER") else {
        return default;
    };
    let value = value.trim().to_ascii_lowercase();
    if value.is_empty() {
        return default;
    }
    let requested = match value.as_str() {
        "ffmpeg" => Backend::Ffmpeg,
        "rubato" => Backend::Rubato,
        other => {
            warning!("Unknown audio resampler backend: {}", other);
            return default;
        }
    };
    if requested.enabled() {
        Some(requested)
    } else {
        warning!(
            "Audio resampler backend '{}' is not enabled in this build, falling back to {}",
            requested.name(),
            default.map(Backend::name).unwrap_or("none")
        );
        default
    }
}

/// 创建重采样器
pub fn create_resampler(
    input_rate: u32,
    input_channels: usize,
    output_rate: u32,
    output_channels: usize,
) -> Result<Box<dyn AudioResampler>> {
    let backend = selected_backend().context("no audio resampler backend is enabled")?;
    static LOGGED: Once = Once::new();
    LOGGED.call_once(|| info!("Audio resampler backend: {}", backend.name()));
    match backend {
        #[cfg(feature = "ffmpeg")]
        Backend::Ffmpeg => Ok(Box::new(ffmpeg::FfmpegResampler::new(
            input_rate,
            input_channels,
            output_rate,
            output_channels,
        )?)),
        #[cfg(feature = "rubato")]
        Backend::Rubato => Ok(Box::new(rubato_backend::RubatoResampler::new(
            input_rate,
            input_channels,
            output_rate,
            output_channels,
        )?)),
        #[allow(unreachable_patterns)]
        _ => anyhow::bail!(
            "audio resampler backend '{}' is not enabled",
            backend.name()
        ),
    }
}

#[cfg(feature = "ffmpeg")]
mod ffmpeg {
    use anyhow::{Context, Result};
    use av::software::resampling::context::Context as AvResampler;
    use av::util::format::{Sample, sample::Type as SampleType};
    use av::util::frame::Audio as AvAudioFrame;

    use super::AudioResampler;
    use crate::audio::{AudioBuffer, AudioFrame, channel_layout};

    pub struct FfmpegResampler {
        ctx: AvResampler,
        output_rate: u32,
        output_channels: usize,
        output_layout: av::ChannelLayout,
    }

    impl FfmpegResampler {
        pub fn new(
            input_rate: u32,
            input_channels: usize,
            output_rate: u32,
            output_channels: usize,
        ) -> Result<Self> {
            let input_layout = channel_layout(input_channels)
                .with_context(|| format!("unsupported input channel count: {input_channels}"))?;
            let output_layout = channel_layout(output_channels)
                .with_context(|| format!("unsupported output channel count: {output_channels}"))?;
            let ctx = AvResampler::get(
                Sample::F32(SampleType::Planar),
                input_layout,
                input_rate,
                Sample::F32(SampleType::Packed),
                output_layout,
                output_rate,
            )
            .context("could not create ffmpeg resampler")?;
            Ok(Self {
                ctx,
                output_rate,
                output_channels,
                output_layout,
            })
        }
    }

    impl AudioResampler for FfmpegResampler {
        fn process(&mut self, frame: &AudioFrame) -> Result<Vec<AudioBuffer>> {
            if frame.samples() == 0 || frame.channels() == 0 {
                return Ok(Vec::new());
            }
            let input = frame.to_av_frame()?;
            let in_rate = frame.rate().max(1) as u64;
            let out_rate = self.output_rate as u64;
            let delay_out = self
                .ctx
                .delay()
                .map(|d| d.output.max(0) as u64)
                .unwrap_or(0);
            let out_samples = (((frame.samples() as u64 * out_rate + in_rate - 1) / in_rate
                + delay_out
                + 1) as usize)
                .max(1);
            let mut converted = AvAudioFrame::new(
                Sample::F32(SampleType::Packed),
                out_samples,
                self.output_layout,
            );
            self.ctx
                .run(&input, &mut converted)
                .context("ffmpeg resampler run failed")?;
            let samples = converted.samples();
            if samples == 0 {
                return Ok(Vec::new());
            }
            let data = converted.data(0);
            let len = samples * self.output_channels;
            if data.len() < len * std::mem::size_of::<f32>() {
                anyhow::bail!("ffmpeg resampler output buffer is too small");
            }
            let data = unsafe { std::slice::from_raw_parts(data.as_ptr() as *const f32, len) };
            Ok(vec![AudioBuffer::new(data.to_vec(), self.output_channels)])
        }

        fn buffered_frames(&self) -> usize {
            0
        }
    }
}

#[cfg(feature = "rubato")]
mod rubato_backend {
    use anyhow::Result;
    use rubato::audioadapter_buffers::direct::SequentialSliceOfVecs;
    use rubato::{Fft, FixedSync, Resampler as _};

    use super::AudioResampler;
    use crate::audio::{AudioBuffer, AudioFrame};

    /// rubato 以固定输入块工作，默认每次处理 1024 帧（常见解码帧大小）
    const CHUNK_SIZE: usize = 1024;

    pub struct RubatoResampler {
        resampler: Fft<f32>,
        output_channels: usize,
        pending: Vec<Vec<f32>>,
        scratch: Vec<Vec<f32>>,
    }

    fn gcd(mut a: usize, mut b: usize) -> usize {
        while b != 0 {
            (a, b) = (b, a % b);
        }
        a.max(1)
    }

    impl RubatoResampler {
        pub fn new(
            input_rate: u32,
            input_channels: usize,
            output_rate: u32,
            output_channels: usize,
        ) -> Result<Self> {
            if input_channels == 0 || output_channels == 0 {
                anyhow::bail!("audio channel count must be greater than 0");
            }
            let in_rate = input_rate.max(1) as usize;
            let out_rate = output_rate.max(1) as usize;
            // 某些采样率组合的最小 FFT 块大于 1024 帧，此时提高块大小以保证能产出数据
            let chunk_size = CHUNK_SIZE.max(in_rate / gcd(in_rate, out_rate));
            let resampler = Fft::<f32>::new(
                in_rate,
                out_rate,
                chunk_size,
                output_channels,
                FixedSync::Input,
            )
            .map_err(|err| anyhow::anyhow!("could not create rubato resampler: {err:?}"))?;
            let output_frames_max = resampler.output_frames_max().max(1);
            let scratch = vec![vec![0.0f32; output_frames_max]; output_channels];
            let pending = vec![Vec::with_capacity(chunk_size + CHUNK_SIZE); output_channels];
            Ok(Self {
                resampler,
                output_channels,
                pending,
                scratch,
            })
        }
    }

    impl AudioResampler for RubatoResampler {
        fn process(&mut self, frame: &AudioFrame) -> Result<Vec<AudioBuffer>> {
            if frame.samples() == 0 || frame.channels() == 0 {
                return Ok(Vec::new());
            }
            if frame.channels() == self.output_channels {
                for (ch, plane) in frame.planes().iter().enumerate() {
                    self.pending[ch].extend_from_slice(plane);
                }
            } else {
                let mixed = mix_channels(frame.planes(), self.output_channels);
                for (ch, plane) in mixed.into_iter().enumerate() {
                    self.pending[ch].extend_from_slice(&plane);
                }
            }

            let chunk_size = self.resampler.input_frames_next();
            let mut outputs = Vec::new();
            while self.pending[0].len() >= chunk_size {
                let (n_in, n_out) = {
                    let in_adapter =
                        SequentialSliceOfVecs::new(&self.pending, self.output_channels, chunk_size)
                            .map_err(|err| anyhow::anyhow!("rubato input adapter error: {err:?}"))?;
                    let out_cap = self.scratch[0].len();
                    let mut out_adapter = SequentialSliceOfVecs::new_mut(
                        &mut self.scratch,
                        self.output_channels,
                        out_cap,
                    )
                    .map_err(|err| anyhow::anyhow!("rubato output adapter error: {err:?}"))?;
                    self.resampler
                        .process_into_buffer(&in_adapter, &mut out_adapter, None)
                        .map_err(|err| anyhow::anyhow!("rubato resample error: {err:?}"))?
                };
                for plane in self.pending.iter_mut() {
                    plane.drain(..n_in.min(plane.len()));
                }
                if n_out == 0 {
                    continue;
                }
                let mut data = vec![0.0f32; n_out * self.output_channels];
                for (ch, plane) in self.scratch.iter().enumerate() {
                    for (i, &v) in plane.iter().enumerate().take(n_out) {
                        data[i * self.output_channels + ch] = v;
                    }
                }
                outputs.push(AudioBuffer::new(data, self.output_channels));
            }
            Ok(outputs)
        }

        fn buffered_frames(&self) -> usize {
            self.pending.first().map(|p| p.len()).unwrap_or(0)
        }
    }

    fn mix_channels(input: &[Vec<f32>], out_channels: usize) -> Vec<Vec<f32>> {
        let in_channels = input.len();
        let samples = input.first().map(|p| p.len()).unwrap_or(0);
        let mut out = vec![vec![0.0f32; samples]; out_channels];
        if in_channels == 0 || out_channels == 0 || samples == 0 {
            return out;
        }
        if in_channels == out_channels {
            for (dst, src) in out.iter_mut().zip(input) {
                dst.copy_from_slice(src);
            }
            return out;
        }
        match out_channels {
            1 => {
                let k = 1.0 / in_channels as f32;
                for src in input {
                    for (dst, &v) in out[0].iter_mut().zip(src.iter()) {
                        *dst += v * k;
                    }
                }
            }
            2 => {
                if in_channels == 1 {
                    out[0].copy_from_slice(&input[0]);
                    out[1].copy_from_slice(&input[0]);
                } else {
                    const MIX: f32 = std::f32::consts::FRAC_1_SQRT_2;
                    let (left_part, right_part) = out.split_at_mut(1);
                    let left = &mut left_part[0];
                    let right = &mut right_part[0];
                    add_scaled(left, &input[0], 1.0);
                    add_scaled(right, &input[1], 1.0);
                    match in_channels {
                        // FL FR FC
                        3 => {
                            add_scaled(left, &input[2], MIX);
                            add_scaled(right, &input[2], MIX);
                        }
                        // FL FR BL BR
                        4 => {
                            add_scaled(left, &input[2], MIX);
                            add_scaled(right, &input[3], MIX);
                        }
                        // FL FR FC BL BR
                        5 => {
                            add_scaled(left, &input[2], MIX);
                            add_scaled(right, &input[2], MIX);
                            add_scaled(left, &input[3], MIX);
                            add_scaled(right, &input[4], MIX);
                        }
                        // FL FR FC LFE 环绕声道对
                        _ => {
                            add_scaled(left, &input[2], MIX);
                            add_scaled(right, &input[2], MIX);
                            add_scaled(left, &input[3], 0.5);
                            add_scaled(right, &input[3], 0.5);
                            let mut idx = 4;
                            while idx + 1 < in_channels {
                                add_scaled(left, &input[idx], MIX);
                                add_scaled(right, &input[idx + 1], MIX);
                                idx += 2;
                            }
                            if idx < in_channels {
                                add_scaled(left, &input[idx], MIX);
                                add_scaled(right, &input[idx], MIX);
                            }
                        }
                    }
                }
            }
            _ => {
                if in_channels == 1 {
                    out[0].copy_from_slice(&input[0]);
                    if out_channels > 1 {
                        out[1].copy_from_slice(&input[0]);
                    }
                } else {
                    for (dst, src) in out.iter_mut().zip(input) {
                        dst.copy_from_slice(src);
                    }
                }
            }
        }
        out
    }

    fn add_scaled(dst: &mut [f32], src: &[f32], scale: f32) {
        for (d, &s) in dst.iter_mut().zip(src.iter()) {
            *d += s * scale;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::AudioFrame;

    fn sine_frame(rate: u32, channels: usize, samples: usize, freq: f32, amp: f32) -> AudioFrame {
        let mut planes = Vec::with_capacity(channels);
        for _ in 0..channels {
            let mut plane = Vec::with_capacity(samples);
            for i in 0..samples {
                let t = i as f32 / rate as f32;
                plane.push((2.0 * std::f32::consts::PI * freq * t).sin() * amp);
            }
            planes.push(plane);
        }
        AudioFrame::new(None, rate, planes)
    }

    fn run(
        resampler: &mut dyn AudioResampler,
        rate: u32,
        channels: usize,
        total_samples: usize,
    ) -> Vec<AudioBuffer> {
        let mut outputs = Vec::new();
        let mut pos = 0;
        let mut pts = 0i64;
        while pos < total_samples {
            let n = (total_samples - pos).min(1024);
            let mut planes = Vec::with_capacity(channels);
            for _ in 0..channels {
                let mut plane = Vec::with_capacity(n);
                for i in 0..n {
                    let t = (pos + i) as f32 / rate as f32;
                    plane.push((2.0 * std::f32::consts::PI * 440.0 * t).sin() * 0.5);
                }
                planes.push(plane);
            }
            let frame = AudioFrame::new(Some(pts), rate, planes);
            pts += n as i64;
            outputs.extend(resampler.process(&frame).unwrap());
            pos += n;
        }
        outputs
    }

    fn channel_rms(outputs: &[AudioBuffer], channels: usize) -> (Vec<f32>, usize) {
        let mut sums = vec![0.0f64; channels];
        let mut total = 0usize;
        for buf in outputs {
            let data = buf.data();
            let n = data.len() / channels;
            for i in 0..n {
                for ch in 0..channels {
                    let v = data[i * channels + ch] as f64;
                    sums[ch] += v * v;
                }
            }
            total += n;
        }
        let rms = sums
            .into_iter()
            .map(|s| (s / total.max(1) as f64).sqrt() as f32)
            .collect();
        (rms, total)
    }

    fn check_resample(resampler: &mut dyn AudioResampler, in_rate: u32, out_rate: u32) {
        let outputs = run(resampler, in_rate, 2, in_rate as usize);
        let (rms, total) = channel_rms(&outputs, 2);
        let expected = out_rate as f32;
        assert!(
            (total as f32 - expected).abs() < expected * 0.05,
            "output samples {total} not close to {expected}"
        );
        let expected_rms = 0.5 / std::f32::consts::SQRT_2;
        for (ch, r) in rms.iter().enumerate() {
            assert!(
                (r - expected_rms).abs() < expected_rms * 0.25,
                "channel {ch} rms {r} not close to {expected_rms}"
            );
        }
        assert!((rms[0] - rms[1]).abs() < 1e-3, "stereo channels differ");
    }

    #[cfg(feature = "rubato")]
    #[test]
    fn rubato_resample_44k_to_48k() {
        let mut r = rubato_backend::RubatoResampler::new(44100, 2, 48000, 2).unwrap();
        check_resample(&mut r, 44100, 48000);
    }

    #[cfg(feature = "ffmpeg")]
    #[test]
    fn ffmpeg_resample_44k_to_48k() {
        let mut r = ffmpeg::FfmpegResampler::new(44100, 2, 48000, 2).unwrap();
        check_resample(&mut r, 44100, 48000);
    }

    #[cfg(feature = "rubato")]
    #[test]
    fn rubato_downmix_and_upmix() {
        // mono -> stereo
        let mut r = rubato_backend::RubatoResampler::new(48000, 1, 48000, 2).unwrap();
        let frame = sine_frame(48000, 1, 1024, 440.0, 0.5);
        let mut outputs = Vec::new();
        for _ in 0..10 {
            outputs.extend(r.process(&frame).unwrap());
        }
        let (rms, total) = channel_rms(&outputs, 2);
        assert!(total >= 9 * 1024);
        assert!((rms[0] - rms[1]).abs() < 1e-3);
        assert!((rms[0] - 0.5 / std::f32::consts::SQRT_2).abs() < 0.05);

        // 6 声道 -> 2 声道：仅中置声道有信号，左右应各得到 0.707 倍
        let mut r = rubato_backend::RubatoResampler::new(48000, 6, 48000, 2).unwrap();
        let mut planes = vec![vec![0.0f32; 1024]; 6];
        for (i, v) in planes[2].iter_mut().enumerate() {
            let t = i as f32 / 48000.0;
            *v = (2.0 * std::f32::consts::PI * 440.0 * t).sin() * 0.5;
        }
        let frame = AudioFrame::new(None, 48000, planes);
        let mut outputs = Vec::new();
        for _ in 0..10 {
            outputs.extend(r.process(&frame).unwrap());
        }
        let (rms, _) = channel_rms(&outputs, 2);
        let expected = 0.5 * std::f32::consts::FRAC_1_SQRT_2 / std::f32::consts::SQRT_2;
        assert!((rms[0] - expected).abs() < expected * 0.25);
        assert!((rms[1] - expected).abs() < expected * 0.25);
    }

    #[cfg(feature = "ffmpeg")]
    #[test]
    fn ffmpeg_downmix() {
        let mut r = ffmpeg::FfmpegResampler::new(48000, 6, 48000, 2).unwrap();
        let mut planes = vec![vec![0.0f32; 1024]; 6];
        for (i, v) in planes[0].iter_mut().enumerate() {
            let t = i as f32 / 48000.0;
            *v = (2.0 * std::f32::consts::PI * 440.0 * t).sin() * 0.5;
        }
        let frame = AudioFrame::new(None, 48000, planes);
        let outputs = r.process(&frame).unwrap();
        let (rms, _) = channel_rms(&outputs, 2);
        let expected = 0.5 / std::f32::consts::SQRT_2;
        assert!(rms[0] > expected * 0.5);
        assert!(rms[1] < 1e-3);
    }

    #[cfg(feature = "ffmpeg")]
    #[test]
    fn audio_frame_av_roundtrip() {
        let frame = sine_frame(48000, 2, 1024, 440.0, 0.5);
        let av_frame = frame.to_av_frame().unwrap();
        let back = AudioFrame::from_av_frame(&av_frame).unwrap();
        assert_eq!(back.rate(), 48000);
        assert_eq!(back.channels(), 2);
        assert_eq!(back.samples(), 1024);
        for ch in 0..2 {
            assert_eq!(frame.planes()[ch], back.planes()[ch]);
        }
    }

    #[cfg(all(feature = "ffmpeg", feature = "rubato"))]
    #[test]
    fn av_s16_frame_to_rubato_resample() {
        use av::util::format::{Sample, sample::Type as SampleType};

        let samples = 4096;
        let mut av_frame = av::util::frame::Audio::new(
            Sample::I16(SampleType::Planar),
            samples,
            crate::audio::channel_layout(2).unwrap(),
        );
        av_frame.set_rate(44100);
        for ch in 0..2 {
            let plane = av_frame.plane_mut::<i16>(ch);
            for (i, v) in plane.iter_mut().enumerate() {
                let t = i as f32 / 44100.0;
                *v = ((2.0 * std::f32::consts::PI * 440.0 * t).sin() * 0.5 * 32767.0) as i16;
            }
        }
        let frame = AudioFrame::from_av_frame(&av_frame).unwrap();
        let mut r = rubato_backend::RubatoResampler::new(44100, 2, 48000, 2).unwrap();
        let mut outputs = Vec::new();
        for _ in 0..12 {
            outputs.extend(r.process(&frame).unwrap());
        }
        let (rms, total) = channel_rms(&outputs, 2);
        let expected = 48000.0 * (samples * 12) as f32 / 44100.0;
        assert!(
            (total as f32 - expected).abs() < expected * 0.05,
            "output samples {total} not close to {expected}"
        );
        let expected_rms = 0.5 / std::f32::consts::SQRT_2;
        assert!((rms[0] - expected_rms).abs() < expected_rms * 0.25);
    }
}
