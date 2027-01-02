use crate::render::{self, ContextWrapper};
use crate::stdin::{Mouse, MouseAction};
use crate::util::Color;
use crate::{avsync, ffmpeg};

use super::UiFeature;

const PROGRESSBAR_HEIGHT_PX: f32 = 16.0;

pub struct ProgressBarFeature {
    first_rendered: bool,
    dragging: bool,
}

impl ProgressBarFeature {
    pub const fn new() -> Self {
        Self {
            first_rendered: false,
            dragging: false,
        }
    }
}

fn calc_bar_size(cells_width: usize, cells_height: usize, font_height: f32) -> (usize, usize) {
    let bar_w = cells_width as f64 * avsync::playback_progress() + 0.5;
    let bar_h = PROGRESSBAR_HEIGHT_PX / font_height * 2.0;
    let bar_w = (bar_w as usize).clamp(0, cells_width);
    let bar_h = (bar_h as usize).clamp(1, cells_height * 2);
    (bar_w, bar_h)
}

impl UiFeature for ProgressBarFeature {
    fn render(&mut self, wrap: &mut ContextWrapper) {
        self.first_rendered = true;
        if wrap.cells_width < 4 || wrap.cells_height < 4 {
            return;
        }

        let (bar_w, bar_h) = calc_bar_size(wrap.cells_width, wrap.cells_height, wrap.font_height);

        for y in wrap.cells_height * 2 - bar_h..wrap.cells_height * 2 {
            for x in 0..bar_w {
                let i = y / 2 * wrap.cells_pitch + x;
                if y % 2 == 0 {
                    wrap.cells[i].bg = Color::halfhalf(wrap.cells[i].bg, Color::new(0, 128, 255));
                } else {
                    wrap.cells[i].fg = Color::halfhalf(wrap.cells[i].fg, Color::new(0, 128, 255));
                }
            }
        }
    }

    fn on_mouse(&mut self, _id: i32, mouse: Mouse) -> bool {
        if !self.first_rendered {
            return false;
        }
        let ctx = render::RENDER_CONTEXT.lock();

        let term_h = ctx.cells_height;
        let (_, bar_h) = calc_bar_size(ctx.cells_width, ctx.cells_height, ctx.font_height);
        let bar_h = bar_h.div_ceil(2);

        if self.dragging {
            if mouse.left {
                let p = mouse.pos.0 as f64 / ctx.cells_width as f64;
                ffmpeg::seek_request_absolute(p * avsync::total_duration().as_secs_f64());
            } else {
                self.dragging = false;
            }
            true
        } else if (term_h - bar_h..term_h).contains(&(mouse.pos.1 as usize)) {
            if mouse.action != MouseAction::LeftDown {
                return false;
            }
            self.dragging = true;
            let p = mouse.pos.0 as f64 / ctx.cells_width as f64;
            ffmpeg::seek_request_absolute(p * avsync::total_duration().as_secs_f64());
            true
        } else {
            false
        }
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}
