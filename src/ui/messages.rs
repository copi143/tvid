use crate::logging::get_messages;
use crate::render::ContextWrapper;
use crate::term::TERM_DEFAULT_BG;

use super::{UiFeature, helper};

pub struct MessagesFeature;

impl MessagesFeature {
    pub const fn new() -> Self {
        Self
    }
}

impl UiFeature for MessagesFeature {
    fn render(&mut self, wrap: &mut ContextWrapper) {
        if wrap.cells_width < 8 || wrap.cells_height < 8 {
            return;
        }

        let width = (wrap.cells_width * 4 / 10).max(50);
        let messages = get_messages();

        #[cfg(feature = "unifont")]
        if helper::font_large_enough(wrap) {
            for (i, message) in messages.queue.iter().rev().enumerate() {
                let y = wrap.cells_height as isize - i as isize - 1;
                if y < 0 {
                    continue;
                }
                helper::mask(wrap, 0, y, width, 1, None, message.lv.level_color(), 0.5);
                helper::textbox(0, y, width, 1, false);
                helper::textbox_default_color(Some(TERM_DEFAULT_BG), None);
                helper::putln(wrap, &message.msg, message.fg, message.bg);
            }
        } else {
            for (i, message) in messages.queue.iter().rev().enumerate() {
                let y = wrap.cells_height as isize - i as isize * 4 - 4;
                if y < 0 {
                    continue;
                }
                helper::mask(wrap, 0, y, width, 4, None, message.lv.level_color(), 0.5);
                helper::textbox(0, y, width, 4, false);
                helper::textbox_default_color(Some(TERM_DEFAULT_BG), None);
                helper::putufln(wrap, &message.msg, message.fg, message.bg);
            }
        }

        #[cfg(not(feature = "unifont"))]
        for (i, message) in messages.queue.iter().rev().enumerate() {
            let y = wrap.cells_height as isize - i as isize - 1;
            if y < 0 {
                continue;
            }
            helper::mask(wrap, 0, y, width, 1, None, message.lv.level_color(), 0.5);
            helper::textbox(0, y, width, 1, false);
            helper::textbox_default_color(Some(TERM_DEFAULT_BG), None);
            helper::putln(wrap, &message.msg, message.fg, message.bg);
        }
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}
