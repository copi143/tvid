use std::time::Duration;

#[cfg(feature = "audio")]
use crate::audio;
use crate::avsync;
#[cfg(feature = "audio")]
use crate::render;
use crate::render::ContextWrapper;
use crate::statistics;
use crate::stdin::Key;

use super::{UiFeature, helper};

pub struct OverlayFeature {
    show: bool,
}

impl OverlayFeature {
    pub const fn new() -> Self {
        Self { show: true }
    }
}

fn format_time(time: Option<Duration>) -> String {
    if let Some(t) = time {
        format!(
            "{:02}h {:02}m {:02}s {:03}ms",
            t.as_secs() / 3600,
            (t.as_secs() % 3600) / 60,
            t.as_secs() % 60,
            t.subsec_millis()
        )
    } else {
        "       N/A       ".to_string()
    }
}

fn format_bytes_count(count: usize) -> String {
    match count {
        _ if count >= (1 << 30) * 100 => format!("{:5.1} GiB", (count >> 20) as f64 / 1024.0),
        _ if count >= (1 << 30) * 10 => format!("{:5.2} GiB", (count >> 20) as f64 / 1024.0),
        _ if count >= (1 << 20) * 1000 => format!("{:5.3} GiB", (count >> 20) as f64 / 1024.0),
        _ if count >= (1 << 20) * 100 => format!("{:5.1} MiB", (count >> 10) as f64 / 1024.0),
        _ if count >= (1 << 20) * 10 => format!("{:5.2} MiB", (count >> 10) as f64 / 1024.0),
        _ if count >= (1 << 10) * 1000 => format!("{:5.3} KiB", (count >> 10) as f64 / 1024.0),
        _ if count >= (1 << 10) * 100 => format!("{:5.1} KiB", count as f64 / 1024.0),
        _ if count >= (1 << 10) * 10 => format!("{:5.2} KiB", count as f64 / 1024.0),
        _ if count >= 1000 => format!("{:5.3} KiB", count as f64 / 1024.0),
        _ => format!("{count:3} Bytes"),
    }
}

impl UiFeature for OverlayFeature {
    fn render(&mut self, wrap: &mut ContextWrapper) {
        if !self.show {
            return;
        }
        if wrap.cells_width < 8 || wrap.cells_height < 8 {
            return;
        }

        let playing_time_str = format_time(wrap.played_time);

        let audio_offset_str = if avsync::has_audio() {
            format!(
                "{:+07.3}ms",
                (avsync::audio_played_time_or_zero().as_secs_f64()
                    - avsync::played_time_or_zero().as_secs_f64())
                    * 1000.0
            )
        } else {
            "   N/A   ".to_string()
        };

        let video_offset_str = if avsync::has_video() {
            format!(
                "{:+07.3}ms",
                (avsync::video_played_time_or_zero().as_secs_f64()
                    - avsync::played_time_or_zero().as_secs_f64())
                    * 1000.0
            )
        } else {
            "   N/A   ".to_string()
        };

        let app_time_str = format_time(Some(wrap.app_time));

        // 这边关闭 autowrap，防止 unifont 渲染出问题
        helper::textbox(2, 1, wrap.cells_width - 4, wrap.cells_height - 2, false);

        let statistics = statistics::get(0);
        let statistics = statistics.lock();

        #[cfg(feature = "audio")]
        let visualizer_status = if render::show_audio_visualizer() {
            "ON"
        } else {
            "OFF"
        };

        let status = if avsync::is_paused() {
            l10n!("Paused")
        } else {
            l10n!("Playing")
        };

        putlns_or_uflns!(wrap;
            "tvid v{}", env!("CARGO_PKG_VERSION");
            "{}", l10n!("Press 'q' to quit, 'n' to skip to next, 'l' for playlist");
            "{}: {}", status, wrap.playing;
            "{}", f16n!("Video Time: {} (a: {}, v: {})", playing_time_str, audio_offset_str, video_offset_str);
            "{}", f16n!("App Time: {}", app_time_str);
            "{}", f16n!("Escape String Encode Time: {:.2?} (avg over last 60)", statistics.escape_string_encode_time.avg());
            "{}", f16n!("Render Time: {:.2?} (avg over last 60)", statistics.render_time.avg());
            "{}", f16n!("Output Time: {:.2?} (avg over last 60)", statistics.output_time.avg());
            "{}", f16n!("Output Bytes: {}", format_bytes_count(statistics.output_bytes.avg::<usize>()));
            "{}", f16n!("Video Skipped Frames: {}", statistics.video_skipped_frames);
            "{}", f16n!("Total Output Bytes: {}", format_bytes_count(statistics.total_output_bytes));
            "{}", f16n!("Color Mode: {}", wrap.color_mode);
            "{}", f16n!("Chroma Mode: {}", wrap.chroma_mode);
            #[cfg(feature = "audio")]
            "{}", f16n!("Volume: {}%", (audio::get_volume() * 100.0).round() as usize);
            #[cfg(feature = "audio")]
            "{}", f16n!("Speed: {:.2}x", audio::get_speed());
            #[cfg(feature = "audio")]
            "{}", f16n!("Audio Visualizer(w): {}", visualizer_status);
        );
    }

    fn keys(&self) -> Vec<Key> {
        vec![Key::Normal('o')]
    }

    fn on_key(&mut self, _id: i32, key: usize) -> bool {
        if key == usize::from(Key::Normal('o')) {
            self.show = !self.show;
            true
        } else {
            false
        }
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}
