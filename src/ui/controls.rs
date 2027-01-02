use data_classes::{ToNext, ToPrev};

use crate::render::{self, ContextWrapper};
#[cfg(feature = "audio")]
use crate::stdin::MouseAction;
use crate::stdin::{Key, Mouse};

#[cfg(feature = "audio")]
use crate::audio;

use super::UiFeature;

pub struct ControlsFeature;

impl ControlsFeature {
    pub const fn new() -> Self {
        Self
    }
}

impl UiFeature for ControlsFeature {
    fn render(&mut self, _wrap: &mut ContextWrapper) {}

    fn keys(&self) -> Vec<Key> {
        vec![Key::Lower('x'), Key::Upper('x'), Key::Normal('t')]
    }

    fn on_key(&mut self, _id: i32, key: usize) -> bool {
        if key == usize::from(Key::Lower('x')) {
            render::RENDER_CONTEXT.lock().chroma_mode.switch_to_next();
            true
        } else if key == usize::from(Key::Upper('x')) {
            render::RENDER_CONTEXT.lock().chroma_mode.switch_to_prev();
            true
        } else if key == usize::from(Key::Normal('t')) {
            debug_l10n!("This is a test debug message.");
            info_l10n!("This is a test message.");
            warning_l10n!("This is a test warning.");
            error_l10n!("This is a test error.");
            true
        } else {
            false
        }
    }

    fn on_mouse(&mut self, _id: i32, mouse: Mouse) -> bool {
        #[cfg(feature = "audio")]
        {
            match mouse.action {
                MouseAction::ScrollUp => {
                    audio::adjust_volume(0.05);
                    true
                }
                MouseAction::ScrollDown => {
                    audio::adjust_volume(-0.05);
                    true
                }
                _ => false,
            }
        }
        #[cfg(not(feature = "audio"))]
        {
            let _ = mouse;
            false
        }
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}
