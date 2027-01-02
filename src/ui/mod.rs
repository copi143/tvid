use parking_lot::Mutex;
use std::any::Any;
use std::collections::BTreeSet;
use std::sync::LazyLock;

use crate::render::ContextWrapper;
use crate::stdin::{self, Key, Mouse};

#[macro_use]
pub mod helper;

mod controls;
mod file_select;
mod help;
mod messages;
mod overlay;
mod playlist;
mod progressbar;
mod quit_confirm;

/// UI 功能模块接口。
///
/// 功能按注册顺序从底到顶渲染，输入事件按相反顺序分发，
/// 因此后注册的功能会覆盖先注册的功能。
pub trait UiFeature: Send {
    fn render(&mut self, wrap: &mut ContextWrapper);

    fn is_visible(&self) -> bool {
        true
    }

    fn keys(&self) -> Vec<Key> {
        Vec::new()
    }

    fn on_key(&mut self, _id: i32, _key: usize) -> bool {
        false
    }

    fn on_mouse(&mut self, _id: i32, _mouse: Mouse) -> bool {
        false
    }

    fn as_any_mut(&mut self) -> &mut dyn Any;
}

#[cfg(feature = "command")]
struct CommandFeature;

#[cfg(feature = "command")]
impl UiFeature for CommandFeature {
    fn render(&mut self, wrap: &mut ContextWrapper) {
        if wrap.cells_width < 4 || wrap.cells_height < 4 {
            return;
        }
        crate::command::render_command(wrap);
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

struct UiManager {
    features: Vec<Box<dyn UiFeature>>,
    registered_keys: BTreeSet<usize>,
    input_registered: bool,
}

impl UiManager {
    fn new() -> Self {
        let mut manager = Self {
            features: Vec::new(),
            registered_keys: BTreeSet::new(),
            input_registered: false,
        };
        manager.add(Box::new(progressbar::ProgressBarFeature::new()));
        manager.add(Box::new(overlay::OverlayFeature::new()));
        manager.add(Box::new(playlist::PlaylistFeature::new()));
        manager.add(Box::new(file_select::FileSelectFeature::new()));
        manager.add(Box::new(messages::MessagesFeature::new()));
        manager.add(Box::new(help::HelpFeature::new()));
        manager.add(Box::new(quit_confirm::QuitConfirmFeature::new()));
        manager.add(Box::new(controls::ControlsFeature::new()));
        #[cfg(feature = "command")]
        manager.add(Box::new(CommandFeature));
        manager
    }

    fn add(&mut self, feature: Box<dyn UiFeature>) {
        self.features.push(feature);
    }

    fn collect_new_keys(&mut self, keys: impl IntoIterator<Item = Key>) -> Vec<Key> {
        let mut new_keys = Vec::new();
        for key in keys {
            if self.registered_keys.insert(usize::from(key)) {
                new_keys.push(key);
            }
        }
        new_keys
    }

    fn feature_mut<T: UiFeature + 'static>(&mut self) -> Option<&mut T> {
        self.features
            .iter_mut()
            .find_map(|feature| feature.as_any_mut().downcast_mut::<T>())
    }

    fn render(&mut self, wrap: &mut ContextWrapper) {
        for feature in &mut self.features {
            if feature.is_visible() {
                feature.render(wrap);
            }
        }
    }

    fn handle_key(&mut self, id: i32, key: Key) -> bool {
        let key = usize::from(key);
        for feature in self.features.iter_mut().rev() {
            if feature.on_key(id, key) {
                return true;
            }
        }
        false
    }

    fn handle_mouse(&mut self, id: i32, mouse: Mouse) -> bool {
        for feature in self.features.iter_mut().rev() {
            if feature.on_mouse(id, mouse) {
                return true;
            }
        }
        false
    }
}

static UI: LazyLock<Mutex<UiManager>> = LazyLock::new(|| Mutex::new(UiManager::new()));

/// 注册一个额外的 UI 功能模块。
///
/// 可以在 `register_input_callbacks` 之前或之后调用；框架会自动补充注册新模块的按键。
#[allow(dead_code)]
pub fn register_feature(feature: Box<dyn UiFeature>) {
    let keys = {
        let mut ui = UI.lock();
        let keys = feature.keys();
        ui.add(feature);
        if ui.input_registered {
            ui.collect_new_keys(keys)
        } else {
            Vec::new()
        }
    };
    for key in keys {
        register_key_callback(key);
    }
}

pub fn toggle_file_select() {
    let mut ui = UI.lock();
    if let Some(feature) = ui.feature_mut::<file_select::FileSelectFeature>() {
        feature.toggle();
    }
}

pub fn request_quit_confirm() {
    let mut ui = UI.lock();
    if let Some(feature) = ui.feature_mut::<quit_confirm::QuitConfirmFeature>() {
        feature.request();
    }
}

pub fn render_ui(wrap: &mut ContextWrapper) {
    UI.lock().render(wrap);
}

fn register_key_callback(key: Key) {
    stdin::register_keypress_callback(key, |id, key| UI.lock().handle_key(id, key));
}

pub fn register_input_callbacks() {
    let keys = {
        let mut ui = UI.lock();
        if ui.input_registered {
            return;
        }
        ui.input_registered = true;
        let keys = ui
            .features
            .iter()
            .flat_map(|feature| feature.keys())
            .collect::<Vec<_>>();
        ui.collect_new_keys(keys)
    };

    for key in keys {
        register_key_callback(key);
    }
    stdin::register_mouse_callback(|id, mouse| UI.lock().handle_mouse(id, mouse));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct DummyFeature {
        id: usize,
        handled: Arc<AtomicUsize>,
    }

    impl UiFeature for DummyFeature {
        fn render(&mut self, _wrap: &mut ContextWrapper) {}

        fn keys(&self) -> Vec<Key> {
            vec![Key::Normal('a')]
        }

        fn on_key(&mut self, _id: i32, _key: usize) -> bool {
            self.handled.store(self.id, Ordering::SeqCst);
            self.id == 2
        }

        fn as_any_mut(&mut self) -> &mut dyn Any {
            self
        }
    }

    #[test]
    fn feature_input_order() {
        let mut manager = UiManager::new();
        manager.features.clear();
        let handled = Arc::new(AtomicUsize::new(0));
        manager.add(Box::new(DummyFeature {
            id: 1,
            handled: handled.clone(),
        }));
        manager.add(Box::new(DummyFeature {
            id: 2,
            handled: handled.clone(),
        }));
        assert!(manager.handle_key(0, Key::Normal('a')));
        assert_eq!(handled.load(Ordering::SeqCst), 2);
        assert!(manager.feature_mut::<DummyFeature>().is_some());
    }
}
