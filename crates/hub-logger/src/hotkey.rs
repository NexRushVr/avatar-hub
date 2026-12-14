use std::ptr::null_mut;

use hub_core::hotkey::Hotkey;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, MOD_NOREPEAT,
};

pub const ID: i32 = 1;

#[derive(Default)]
pub struct Registration {
    setting: Option<String>,
    active: Option<Hotkey>,
}

impl Registration {
    /// The tray thread owns both the registration and its message queue.
    pub fn apply(&mut self, value: &str) -> Option<Option<String>> {
        self.update(value, register, unregister)
    }

    /// No outer value means the tray keeps its current warning. An empty inner value clears it.
    pub fn update(
        &mut self,
        value: &str,
        register: impl FnOnce(Hotkey) -> bool,
        unregister: impl FnOnce(),
    ) -> Option<Option<String>> {
        if self.setting.as_deref() == Some(value) {
            return None;
        }
        self.setting = Some(value.to_owned());
        let key = Hotkey::parse(value);
        if let Ok(key) = key {
            if key == self.active && key.is_some() {
                return Some(None);
            }
        }
        if self.active.take().is_some() {
            unregister();
        }
        let warning = match key {
            Ok(Some(key)) if register(key) => {
                self.active = Some(key);
                None
            }
            Ok(Some(_)) => Some(format!(
                "Hotkey {value} unavailable. Choose another in Settings."
            )),
            Ok(None) => None,
            Err(_) => Some("Invalid hotkey. Choose another in Settings.".into()),
        };
        Some(warning)
    }
}

// Win32 removes this thread's registration when the tray thread exits.
fn register(key: Hotkey) -> bool {
    unsafe { RegisterHotKey(null_mut(), ID, key.modifiers | MOD_NOREPEAT, key.key) != 0 }
}

fn unregister() {
    unsafe { UnregisterHotKey(null_mut(), ID) };
}
