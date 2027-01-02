use std::sync::atomic::Ordering;

use crate::playlist::{PLAYLIST, PLAYLIST_SELECTED_INDEX, SHOW_PLAYLIST};
use crate::render::ContextWrapper;
use crate::term::{TERM_DEFAULT_BG, TERM_DEFAULT_FG};

use super::{UiFeature, helper};

pub struct PlaylistFeature {
    pos: f32,
}

impl PlaylistFeature {
    pub const fn new() -> Self {
        Self { pos: 0.0 }
    }
}

impl UiFeature for PlaylistFeature {
    fn render(&mut self, wrap: &mut ContextWrapper) {
        if wrap.cells_width < 8 || wrap.cells_height < 8 {
            return;
        }

        let playlist_width = if helper::font_large_enough(wrap) {
            62.min(wrap.cells_width)
        } else {
            482.min(wrap.cells_width)
        };

        let speed = wrap.delta_time.as_secs_f32() * 3000.0 / wrap.font_width;
        let playlist_pos = helper::tick_anim(
            &mut self.pos,
            SHOW_PLAYLIST.load(Ordering::SeqCst),
            speed,
            playlist_width as f32,
        ) as usize;
        if playlist_pos == 0 {
            return;
        }

        helper::mask(
            wrap,
            wrap.cells_width.saturating_sub(playlist_pos) as isize,
            0,
            playlist_width,
            wrap.cells_height,
            Some(TERM_DEFAULT_BG),
            TERM_DEFAULT_FG,
            0.5,
        );

        helper::textbox(
            wrap.cells_width.saturating_sub(playlist_pos) as isize + 1,
            1,
            playlist_width - 2,
            wrap.cells_height - 2,
            false,
        );

        helper::textbox_default_color(Some(TERM_DEFAULT_BG), None);

        let len = PLAYLIST.lock().len();
        putln_or_ufln!(wrap, "{}", f16n!("Playlist ({} items):", len));

        let selected_index = *PLAYLIST_SELECTED_INDEX.lock();
        let playlist = PLAYLIST.lock();
        let playing_index = playlist.get_pos();
        for (i, item) in playlist.get_items().iter().enumerate() {
            // 这边的 U+2000 是故意占位的，因为 ▶ 符号在终端上渲染宽度是 2
            let icon = if i == playing_index { "▶ " } else { "  " };
            if i as isize == selected_index {
                helper::putln_or_ufln(
                    wrap,
                    &format!("{icon}{item}"),
                    Some(TERM_DEFAULT_FG),
                    Some(TERM_DEFAULT_BG),
                );
            } else {
                putln_or_ufln!(wrap, "{icon}{item}");
            }
        }
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}
