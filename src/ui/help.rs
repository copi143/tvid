use crate::render::ContextWrapper;
use crate::stdin::Key;
use crate::term::{TERM_DEFAULT_BG, TERM_DEFAULT_FG};

use super::{UiFeature, helper};

pub struct HelpFeature {
    show: bool,
}

impl HelpFeature {
    pub const fn new() -> Self {
        Self { show: false }
    }
}

impl UiFeature for HelpFeature {
    fn render(&mut self, wrap: &mut ContextWrapper) {
        if wrap.cells_width < 8 || wrap.cells_height < 8 {
            return;
        }
        if !self.show {
            return;
        }

        let w = if helper::font_large_enough(wrap) {
            54
        } else {
            204
        };
        let h = if helper::font_large_enough(wrap) {
            12
        } else {
            42
        };
        let x = (wrap.cells_width as isize - w as isize) / 2;
        let y = (wrap.cells_height as isize - h as isize) / 2;
        helper::mask(
            wrap,
            x,
            y,
            w,
            h,
            Some(TERM_DEFAULT_BG),
            TERM_DEFAULT_FG,
            0.7,
        );
        helper::textbox(x + 2, y + 1, w - 4, h - 2, false);
        helper::textbox_default_color(Some(TERM_DEFAULT_BG), None);
        putlns_or_uflns!(wrap;
            "{}", l10n!("        Help Information (press h to close)       ");
            "{}",       "--------------------------------------------------";
            "{}", l10n!("     q:            Quit the program               ");
            "{}", l10n!("     n:            Next item                      ");
            "{}", l10n!("     l:            Open/close playlist            ");
            "{}", l10n!("     Space/Enter:  Select file                    ");
            "{}", l10n!("     w/s/↑/↓:      Move up/down                   ");
            "{}", l10n!("     a/d/←/→:      Enter/return directory         ");
            "{}", l10n!("     h:            Open/close help                ");
            "{}",       "--------------------------------------------------";
        );
    }

    fn keys(&self) -> Vec<Key> {
        vec![Key::Normal('h')]
    }

    fn on_key(&mut self, _id: i32, key: usize) -> bool {
        if key == usize::from(Key::Normal('h')) {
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
