use std::cell::RefCell;

use hub_core::hotkey::{Hotkey, DEFAULT};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    MOD_ALT, MOD_CONTROL, MOD_SHIFT, VK_F12, VK_SPACE,
};

use crate::hotkey::Registration;

#[test]
fn hotkey_parse() {
    let space = Hotkey {
        modifiers: MOD_CONTROL | MOD_ALT,
        key: VK_SPACE.into(),
    };
    let f12 = Hotkey {
        modifiers: MOD_CONTROL | MOD_SHIFT,
        key: VK_F12.into(),
    };
    assert_eq!(Hotkey::parse("Ctrl+Alt+Space"), Ok(Some(space)));
    assert_eq!(Hotkey::parse("Ctrl+Shift+F12"), Ok(Some(f12)));
    assert_eq!(Hotkey::parse("off"), Ok(None));
    let default = Hotkey {
        modifiers: MOD_CONTROL | MOD_ALT,
        key: u32::from(b'A'),
    };
    assert_eq!(Hotkey::parse(DEFAULT), Ok(Some(default)));
    assert!(Hotkey::parse("Ctrl+Ctrl+Space").is_err());
    assert!(Hotkey::parse("Alt+F13?").is_err());

    let calls = RefCell::new(Vec::new());
    let mut registration = Registration::default();
    let mut update = |value| {
        registration.update(
            value,
            |key| {
                calls.borrow_mut().push(Some(key));
                key == space
            },
            || calls.borrow_mut().push(None),
        )
    };
    assert_eq!(update("Ctrl+Alt+Space"), Some(None));
    assert_eq!(update("Ctrl+Alt+Space"), None);
    assert!(update("Ctrl+Shift+F12")
        .unwrap()
        .unwrap()
        .contains("Settings"));
    assert_eq!(update("off"), Some(None));
    assert_eq!(*calls.borrow(), [Some(space), None, Some(f12)]);
}
