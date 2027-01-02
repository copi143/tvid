use crate::render::ContextWrapper;
use crate::stdin::Key;
use crate::term::{self, TERM_DEFAULT_BG, TERM_DEFAULT_FG};

use super::{UiFeature, helper};

pub struct QuitConfirmFeature {
    active: bool,
}

impl QuitConfirmFeature {
    pub const fn new() -> Self {
        Self { active: false }
    }

    pub fn request(&mut self) {
        self.active = true;
    }
}

impl UiFeature for QuitConfirmFeature {
    fn render(&mut self, wrap: &mut ContextWrapper) {
        if !self.active {
            return;
        }
        if wrap.cells_width < 8 || wrap.cells_height < 8 {
            return;
        }

        let large = helper::font_large_enough(wrap);
        let w = if large { 25 } else { 100 };
        let h = if large { 3 } else { 12 };
        let x = (wrap.cells_width as isize - w as isize) / 2;
        let y = (wrap.cells_height as isize - h as isize) / 2;
        helper::mask(
            wrap,
            x - if large { 10 } else { 40 },
            y - if large { 2 } else { 8 },
            w + if large { 20 } else { 80 },
            h + if large { 4 } else { 16 },
            Some(TERM_DEFAULT_BG),
            TERM_DEFAULT_FG,
            0.5,
        );
        helper::textbox(x, y, w, h, false);
        helper::textbox_default_color(Some(TERM_DEFAULT_BG), None);
        putln_or_ufln!(wrap, "{}", l10n!("      Confirm Quit?      "));
        putln_or_ufln!(wrap, "-------------------------");
        putln_or_ufln!(wrap, "        q   /   c        ");
    }

    fn keys(&self) -> Vec<Key> {
        vec![Key::Normal('q'), Key::Normal('c')]
    }

    fn on_key(&mut self, id: i32, key: usize) -> bool {
        if !self.active {
            return false;
        }
        if id == 0 {
            if key == usize::from(Key::Normal('q')) {
                term::request_quit();
            } else if key == usize::from(Key::Normal('c')) {
                self.active = false;
            }
        }
        true
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}
