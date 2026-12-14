use std::cell::Cell;
use std::rc::Rc;

use hub_core::db::Db;
use hub_core::looks::{looks_for, save_look_from_values};
use hub_core::snapshots::record_snapshot;
use hub_core::switcher::SwitchOutcome;
use slint::platform::{PointerEventButton, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, Model, PhysicalSize, VecModel};

use super::favourites_tests::with_snapshot_app;
use super::look_ui::{remove_missing, LookAvailability, MissingParams, SwitchResult};
use crate::{snapshot, AppWindow, AvatarInfo, AvatarTile, FolderTile, LookAction, LookEditorMode};

#[test]
fn empty_look_save_uses_suggestion() {
    with_snapshot_app(|app, db, _, events| {
        let avatar = app.get_selected_avatar();
        save_look_from_values(db, &avatar, "look A", &[("Glasses".into(), 1.0)], 0).unwrap();
        save_look_from_values(db, &avatar, "Look C", &[("Glasses".into(), 1.0)], 0).unwrap();
        save_look_from_values(db, "avtr_a", "Look B", &[("Glasses".into(), 1.0)], 0).unwrap();
        record_snapshot(
            db,
            &avatar,
            1,
            br#"{"animationParameters":[{"name":"Coat","value":1}]}"#,
        )
        .unwrap();
        app.invoke_select_avatar(avatar.clone());
        events.wait_for(|| app.get_look_catalog().row_count() == 3);

        for (entry, expected) in [("", "Look B"), ("   ", "Look D")] {
            app.invoke_open_look_save(false);
            events.wait_for(|| !app.get_look_busy());
            assert_eq!(app.get_look_editor_mode(), LookEditorMode::Save);
            let stamp = super::local_time(1)
                .unwrap()
                .format("%Y-%m-%d %H:%M")
                .to_string();
            assert!(app.get_look_source().contains(&stamp));
            assert_eq!(app.get_look_suggestion(), expected);
            app.invoke_look_action(LookAction::Save, entry.into());
            events.wait_for(|| !app.get_look_busy());
            let looks = looks_for(db, &avatar).unwrap();
            let saved = looks.last().unwrap();
            assert_eq!(saved.name, expected);
            assert_eq!(saved.params, [("Coat".into(), 1.0)]);
            assert_eq!(app.get_look_editor_mode(), LookEditorMode::Closed);
        }
    });
}

#[test]
fn save_keeps_the_recording_shown_in_the_dialog() {
    with_snapshot_app(|app, db, _, events| {
        let avatar = app.get_selected_avatar();
        app.invoke_open_look_save(false);
        events.wait_for(|| !app.get_look_busy());
        assert!(app.get_look_source().contains("Wear this avatar"));
        assert!(!app.get_look_ready());
        app.set_look_editor_mode(LookEditorMode::Closed);
        record_snapshot(
            db,
            &avatar,
            1,
            br#"{"animationParameters":[{"name":"Hat","value":1}]}"#,
        )
        .unwrap();
        app.invoke_open_look_save(false);
        events.wait_for(|| !app.get_look_busy());
        assert!(app.get_look_ready());
        record_snapshot(
            db,
            &avatar,
            2,
            br#"{"animationParameters":[{"name":"Hat","value":0}]}"#,
        )
        .unwrap();
        app.invoke_look_action(LookAction::Save, "Test".into());
        events.wait_for(|| !app.get_look_busy());
        assert_eq!(
            looks_for(db, &avatar).unwrap().last().unwrap().params,
            [("Hat".into(), 1.0)]
        );
    });
}

#[test]
fn blank_look_rename_keeps_name() {
    with_snapshot_app(|app, db, _, events| {
        let avatar = app.get_selected_avatar();
        let look = looks_for(db, &avatar).unwrap().remove(0);
        app.invoke_look_context(look.id.to_string().into());
        assert_eq!(app.get_look_name(), "Everyday");
        app.set_look_editor_mode(LookEditorMode::Rename);
        app.invoke_look_action(LookAction::Rename, "   ".into());
        events.wait_for(|| !app.get_look_busy());

        assert_eq!(app.get_look_editor_mode(), LookEditorMode::Closed);
        assert_eq!(looks_for(db, &avatar).unwrap(), [look]);
        let updated: i64 = db
            .conn
            .query_row("SELECT updated_ms FROM look", [], |row| row.get(0))
            .unwrap();
        assert_eq!(updated, 0);
    });
}

#[test]
fn looks_fill_pane_and_history_collapses() {
    let window = snapshot::install().unwrap();
    let app = AppWindow::new().unwrap();
    app.set_avatar_info(AvatarInfo {
        card: AvatarTile {
            id: "avtr_test".into(),
            name: "Test avatar".into(),
            ..Default::default()
        },
        ..Default::default()
    });
    app.set_look_tiles(VecModel::from_slice(&[FolderTile {
        name: "Everyday".into(),
        ..Default::default()
    }]));
    let gem_height = Rc::new(Cell::new(0.0f32));
    let height = gem_height.clone();
    app.on_gem_shapes(move |count, _, h| {
        if count == 1 {
            height.set(h);
        }
        Default::default()
    });
    window.set_size(PhysicalSize::new(1400, 820));
    window.take_snapshot().unwrap();
    let standard_height = gem_height.get();
    assert!(standard_height >= 320.0, "Gem height: {standard_height}");
    assert!(!app.get_history_expanded());

    // History sits in the footer of the right pane when it is collapsed.
    let position = LogicalPosition::new(1210.0, 770.0);
    let button = PointerEventButton::Left;
    app.window()
        .dispatch_event(WindowEvent::PointerPressed { position, button });
    app.window()
        .dispatch_event(WindowEvent::PointerReleased { position, button });
    assert!(app.get_history_expanded());
    let mut avatar = app.get_avatar_info();
    avatar.card.id = "avtr_another".into();
    app.set_avatar_info(avatar);
    window.take_snapshot().unwrap();
    assert!(app.get_history_expanded());

    app.set_history_expanded(false);
    window.set_size(PhysicalSize::new(1400, 1020));
    window.take_snapshot().unwrap();
    assert!(gem_height.get() > standard_height);
}

#[test]
fn missing_params_banner() {
    let db = Db::open_in_memory().unwrap();
    let avatar = "avtr_test";
    let id = save_look_from_values(
        &db,
        avatar,
        "Filming",
        &[
            ("Keep".into(), 1.0),
            ("Old A".into(), 2.0),
            ("Old B".into(), 3.0),
        ],
        0,
    )
    .unwrap();
    let outcome = SwitchResult::Local(SwitchOutcome::Switched {
        sent_params: 1,
        missing: vec!["Old A".into(), "Old B".into()],
    });
    let banner = MissingParams::from_result(avatar, Some(id), &outcome).unwrap();
    assert_eq!(banner.message(), "2 options no longer exist on this avatar");
    assert_eq!(looks_for(&db, avatar).unwrap()[0].params.len(), 3);
    remove_missing(&db, &banner).unwrap();
    assert_eq!(
        looks_for(&db, avatar).unwrap()[0].params,
        [("Keep".into(), 1.0)]
    );
}

#[test]
fn switch_failures_offer_a_manual_retry() {
    for failure in [SwitchOutcome::NotConfirmed, SwitchOutcome::GameNotRunning] {
        let (message, kind) = SwitchResult::Local(failure).message();
        assert_ne!(kind, crate::ToastKind::Ok);
        assert!(
            message.contains("Wear")
                && message.contains("VRChat")
                && message.contains("click the look")
        );
    }
}

#[test]
fn dimmed_without_game() {
    assert!(LookAvailability::Offline.dimmed());
    assert_eq!(
        LookAvailability::Offline.message(),
        "Start VRChat to use looks"
    );
    assert!(!LookAvailability::Ready.dimmed());
    assert_eq!(LookAvailability::Ready.message(), "");
}
