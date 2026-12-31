use anyhow::Result;

use crate::audio::{AudioBuffer, AudioFrame};

/// 可插拔的音频重采样器
///
/// 输入为平面 f32 帧，输出目标采样率、目标声道数的交错 f32 缓冲
pub trait AudioResampler {
    /// 处理一帧音频，返回 0 个或多个重采样后的缓冲
    fn process(&mut self, frame: &AudioFrame) -> Result<Vec<AudioBuffer>>;
    /// 内部尚未输出的输入采样帧数
    fn buffered_frames(&self) -> usize;
}

/// 创建重采样器
pub fn create_resampler(
    input_rate: u32,
    input_channels: usize,
    output_rate: u32,
    output_channels: usize,
) -> Result<Box<dyn AudioResampler>> {
    #[cfg(feature = "ffmpeg")]
    {
        Ok(Box::new(ffmpeg::FfmpegResampler::new(
            input_rate,
            input_channels,
            output_rate,
            output_channels,
        )?))
    }
    #[cfg(not(feature = "ffmpeg"))]
    {
        let _ = (input_rate, input_channels, output_rate, output_channels);
        anyhow::bail!("no audio resampler backend is enabled")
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

    #[cfg(feature = "ffmpeg")]
    #[test]
    fn ffmpeg_resample_44k_to_48k() {
        let mut r = ffmpeg::FfmpegResampler::new(44100, 2, 48000, 2).unwrap();
        check_resample(&mut r, 44100, 48000);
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
}
