use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use hub_core::db::Db;
use hub_core::favourites::Applied;
use hub_core::folders;
use slint::platform::{self, Key, PointerEventButton, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, PhysicalSize, SharedString};
use tempfile::tempdir_in;

use crate::{model, snapshot, AppWindow, FolderAction, VrKeyboard, VrMode};

use super::{
    done_events, finish_keyboard, mouse_position, next_notice, overlay_instance, stop_overlay,
};

#[test]
fn done_events_for_single_line() {
    assert_eq!(
        done_events("Rosé 🌸".into(), false),
        [
            WindowEvent::KeyPressed {
                text: Key::Control.into(),
            },
            WindowEvent::KeyPressed { text: "a".into() },
            WindowEvent::KeyReleased { text: "a".into() },
            WindowEvent::KeyReleased {
                text: Key::Control.into(),
            },
            WindowEvent::KeyPressed {
                text: "Rosé 🌸".into()
            },
            WindowEvent::KeyReleased {
                text: "Rosé 🌸".into()
            },
            WindowEvent::KeyPressed {
                text: Key::Return.into(),
            },
            WindowEvent::KeyReleased {
                text: Key::Return.into(),
            },
        ]
    );
}

#[test]
fn done_events_for_multiline() {
    let text = "Rosé 🌸\nSecond line";
    assert_eq!(
        done_events(text.into(), true),
        [
            WindowEvent::KeyPressed {
                text: Key::Control.into(),
            },
            WindowEvent::KeyPressed { text: "a".into() },
            WindowEvent::KeyReleased { text: "a".into() },
            WindowEvent::KeyReleased {
                text: Key::Control.into(),
            },
            WindowEvent::KeyPressed { text: text.into() },
            WindowEvent::KeyReleased { text: text.into() },
        ]
    );
}

#[test]
fn vr_keyboard_replaces_field_text() {
    let dir = tempdir_in(std::env::temp_dir()).unwrap();
    let db = Db::open(&dir.path().join("hub.db")).unwrap();
    let folder = folders::create_folder(&db, None, "Old name").unwrap();
    let window = snapshot::install().unwrap();
    let app = AppWindow::new().unwrap();
    app.global::<VrMode>().set_on(true);
    let (send, requests) = mpsc::channel::<(SharedString, bool)>();
    app.global::<VrKeyboard>().on_open(move |text, multiline| {
        send.send((text, multiline)).unwrap();
    });
    let _timer = model::connect(
        &app,
        dir.path().to_owned(),
        None,
        None,
        true,
        model::InitialNotes::None,
        None,
    )
    .unwrap();
    app.show().unwrap();
    window.set_size(PhysicalSize::new(1400, 820));
    window.take_snapshot().unwrap();
    let click = |x, y| {
        let position = LogicalPosition::new(x, y);
        let button = PointerEventButton::Left;
        window.dispatch_event(WindowEvent::PointerPressed { position, button });
        window.dispatch_event(WindowEvent::PointerReleased { position, button });
        platform::update_timers_and_animations();
    };
    click(1100.0, 34.0); // Search avatars
    assert_eq!(requests.try_recv().unwrap(), ("".into(), false));
    finish_keyboard(&app, Some(("Rosé 🌸".into(), false)));
    assert_eq!(app.get_search(), "Rosé 🌸");
    click(1100.0, 34.0);
    assert_eq!(requests.try_recv().unwrap(), ("Rosé 🌸".into(), false));
    finish_keyboard(&app, Some(("".into(), false)));
    assert_eq!(app.get_search(), "");

    app.invoke_folder_context(folder.to_string().into());
    app.invoke_folder_action(FolderAction::Rename, "".into());
    window.take_snapshot().unwrap();
    platform::update_timers_and_animations();
    assert_eq!(requests.try_recv().unwrap(), ("".into(), false));

    finish_keyboard(&app, None);
    assert_eq!(folders::children(&db, None).unwrap()[0].name, "Old name");
    assert!(!app.get_folder_busy());
    click(80.0, 739.0); // Folder name
    assert_eq!(requests.try_recv().unwrap(), ("".into(), false));

    let name = "Rosé 🌸";
    finish_keyboard(&app, Some((name.into(), false)));
    let deadline = Instant::now() + Duration::from_secs(3);
    while folders::children(&db, None).unwrap()[0].name != name {
        assert!(Instant::now() < deadline, "VR keyboard name was not saved");
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn mouse_maps_with_flip_y() {
    assert_eq!(
        mouse_position(52.0, 0.0, 820.0, 1.0),
        LogicalPosition::new(52.0, 820.0)
    );
}

#[test]
fn notice_only_new_entries() {
    let applied = |at_ms| {
        Some(Applied {
            slot: 3,
            label: "Red dress".into(),
            avatar_id: "avtr_owned".into(),
            at_ms,
        })
    };
    assert_eq!(next_notice(None, 100, None), None);
    assert_eq!(next_notice(None, 100, applied(99)), None);
    assert_eq!(next_notice(None, 100, applied(100)), None);
    assert_eq!(next_notice(Some(120), 100, applied(119)), None);
    assert_eq!(next_notice(Some(120), 100, applied(120)), None);
    assert_eq!(
        next_notice(Some(120), 100, applied(121)),
        Some("Favourite 3: Red dress".into())
    );
}

#[test]
fn second_instance_exits() {
    let name = format!(r"Local\avatar-hub-test-overlay-{}", std::process::id());
    let first = overlay_instance(&name).unwrap().unwrap();
    assert!(overlay_instance(&name).unwrap().is_none());
    drop(first);
    assert!(overlay_instance(&name).unwrap().is_some());
}

#[test]
fn stop_without_overlay_returns_at_once() {
    let name = format!(
        r"Local\avatar-hub-test-absent-overlay-{}",
        std::process::id()
    );
    let start = Instant::now();
    stop_overlay(&name, &format!("{name}-stop")).unwrap();
    assert!(start.elapsed() < Duration::from_secs(1));
}
