use std::cmp::min;
use std::fs::FileType;
use std::path::PathBuf;

use crate::avsync;
use crate::playlist::PLAYLIST;
use crate::render::ContextWrapper;
use crate::stdin::Key;
use crate::term::{TERM_DEFAULT_BG, TERM_DEFAULT_FG};

use super::{UiFeature, helper};

struct FileSelect {
    open: bool,
    path: String,
    list: Vec<(FileType, String)>,
    index: usize,
    shown: f32,
    alpha: f32,
}

impl FileSelect {
    const fn new() -> Self {
        Self {
            open: false,
            path: String::new(),
            list: Vec::new(),
            index: 0,
            shown: 0.0,
            alpha: 0.0,
        }
    }

    fn load_entries(&mut self) {
        self.list.clear();
        if let Ok(entries) = std::fs::read_dir(&self.path) {
            for entry in entries.flatten() {
                if let Ok(file_type) = entry.file_type() {
                    self.list
                        .push((file_type, entry.file_name().to_string_lossy().into_owned()));
                }
            }
        }
    }

    fn ensure_loaded(&mut self) {
        if self.path.is_empty() {
            self.path = "/".to_string();
            self.load_entries();
        }
    }

    fn tick_alpha(&mut self, dt: f32) -> f32 {
        helper::tick_anim(&mut self.alpha, self.open, dt * 2.0, 1.0)
    }

    fn tick_shown(&mut self, dt: f32, max: f32) -> f32 {
        helper::tick_anim(&mut self.shown, self.open, dt * 60.0, max)
    }

    fn move_sel(&mut self, delta: isize) {
        let len = self.list.len();
        if len == 0 {
            self.index = 0;
            return;
        }
        if delta < 0 {
            self.index = self.index.clamp(1, len) - 1;
        } else {
            self.index = (self.index + 1).clamp(0, len - 1);
        }
    }

    fn go_parent(&mut self) {
        let filename = self.path.rsplit('/').next().unwrap_or("").to_string();
        self.path = std::fs::canonicalize(&self.path)
            .unwrap_or_else(|_| PathBuf::from("/"))
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| "/".to_string());
        self.load_entries();
        self.index = self
            .list
            .iter()
            .position(|(_, name)| *name == filename)
            .unwrap_or(0);
    }

    fn enter_selected_dir(&mut self) {
        if self.list.is_empty() {
            return;
        }
        let (file_type, file_name) = &self.list[self.index];
        if !file_type.is_dir() {
            return;
        }
        let file_name = file_name.clone();
        if self.path.ends_with('/') {
            self.path.push_str(&file_name);
        } else {
            self.path.push('/');
            self.path.push_str(&file_name);
        }
        self.index = 0;
        self.load_entries();
    }

    fn selected_path(&self) -> Option<(bool, String)> {
        if self.list.is_empty() {
            return None;
        }
        let (file_type, file_name) = &self.list[self.index];
        let path = format!("{}/{}", self.path, file_name);
        let mut is_file = file_type.is_file();
        if file_type.is_symlink()
            && let Ok(target_type) = std::fs::metadata(&path).map(|m| m.file_type())
        {
            is_file = target_type.is_file();
        }
        Some((is_file, path))
    }
}

pub struct FileSelectFeature {
    state: FileSelect,
}

impl FileSelectFeature {
    pub const fn new() -> Self {
        Self {
            state: FileSelect::new(),
        }
    }

    pub fn toggle(&mut self) {
        self.state.open ^= true;
    }
}

impl UiFeature for FileSelectFeature {
    fn render(&mut self, wrap: &mut ContextWrapper) {
        let dt = wrap.delta_time.as_secs_f32();
        let alpha = self.state.tick_alpha(dt);
        if alpha == 0.0 {
            return;
        }
        if wrap.cells_width < 8 || wrap.cells_height < 8 {
            return;
        }

        let (w, h) = (wrap.cells_width / 2, wrap.cells_height / 2);
        let (x, y) = (
            (wrap.cells_width as isize - w as isize) / 2,
            (wrap.cells_height as isize - h as isize) / 2,
        );

        helper::mask(
            wrap,
            x,
            y,
            w,
            h,
            Some(TERM_DEFAULT_BG),
            TERM_DEFAULT_FG,
            alpha * 0.5,
        );

        helper::textbox(x + 1, y + 1, w - 2, h - 2, false);
        helper::textbox_default_color(Some(TERM_DEFAULT_BG), None);

        self.state.ensure_loaded();
        let shown_max = min(h.saturating_sub(5), self.state.list.len()) as f32;
        let shown = self.state.tick_shown(dt, shown_max);

        putlns_or_uflns!(wrap;
            "{}", f16n!("File Select: {}", self.state.path);
            "{}", l10n!("  > Use arrow keys to navigate, Space to select, Q to cancel.");
            "{}", "-".repeat(w - 2);
        );

        let l = h - 2;
        let max_show = (if helper::font_large_enough(wrap) {
            l
        } else {
            l / 4
        })
        .saturating_sub(3);
        let mut show_cnt = 0;
        let index = self.state.index;
        let list_len = self.state.list.len();
        for (i, (file_type, file_name)) in self.state.list.iter().enumerate() {
            if i + max_show / 2 < index && i + max_show < list_len {
                continue;
            }
            show_cnt += 1;
            if show_cnt as f32 > shown {
                break;
            }
            let text = format!(
                " {} {} ",
                if file_type.is_dir() {
                    "📁"
                } else if file_type.is_file() {
                    "📄"
                } else if file_type.is_symlink() {
                    "🔗"
                } else {
                    "❓"
                },
                file_name
            );
            if i == index {
                helper::putln_or_ufln(wrap, &text, Some(TERM_DEFAULT_FG), Some(TERM_DEFAULT_BG));
            } else {
                helper::putln_or_ufln(wrap, &text, None, None);
            }
        }
    }

    fn keys(&self) -> Vec<Key> {
        vec![
            Key::Normal('q'),
            Key::Normal(' '),
            Key::Enter,
            Key::Normal('w'),
            Key::Up,
            Key::Normal('s'),
            Key::Down,
            Key::Normal('a'),
            Key::Left,
            Key::Normal('d'),
            Key::Right,
        ]
    }

    fn on_key(&mut self, _id: i32, key: usize) -> bool {
        if key == usize::from(Key::Normal('q')) {
            if !self.state.open {
                return false;
            }
            self.state.open = false;
            true
        } else if key == usize::from(Key::Normal(' ')) || key == usize::from(Key::Enter) {
            if !self.state.open {
                return false;
            }
            match self.state.selected_path() {
                None => true,
                Some((true, path)) => {
                    self.state.open = false;
                    PLAYLIST.lock().push_and_setnext(&path);
                    avsync::notify_quit();
                    true
                }
                Some((false, path)) => {
                    error_f16n!("Cannot open non-file: {}", path);
                    true
                }
            }
        } else if key == usize::from(Key::Normal('w')) || key == usize::from(Key::Up) {
            if !self.state.open {
                return false;
            }
            self.state.move_sel(-1);
            true
        } else if key == usize::from(Key::Normal('s')) || key == usize::from(Key::Down) {
            if !self.state.open {
                return false;
            }
            self.state.move_sel(1);
            true
        } else if key == usize::from(Key::Normal('a')) || key == usize::from(Key::Left) {
            if !self.state.open {
                return false;
            }
            self.state.go_parent();
            true
        } else if key == usize::from(Key::Normal('d')) || key == usize::from(Key::Right) {
            if !self.state.open {
                return false;
            }
            self.state.enter_selected_dir();
            true
        } else {
            false
        }
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}
