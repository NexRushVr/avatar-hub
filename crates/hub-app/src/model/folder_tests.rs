use std::thread;
use std::time::{Duration, Instant};

use hub_core::db::Db;
use hub_core::folders::{self, ItemRef};
use hub_core::levels::Level;
use hub_core::looks::{looks_for, save_look_from_values};
use hub_core::queries::set_avatar_colour;
use slint::platform::{PointerEventButton, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, Model, PhysicalSize};
use tempfile::tempdir_in;

use super::favourites_tests::with_snapshot_app;
use super::folder_ui::{drop_avatar, folder_page, make_rule, read_view, Navigation};
use super::{apply_level, Catalog};
use crate::{AppWindow, CatalogPane, EditorMode, FolderAction, RuleRow};

#[test]
fn minimal_hides_stats_tile() {
    let dir = tempdir_in(std::env::temp_dir()).unwrap();
    let db = Db::open_in_memory().unwrap();
    let _window = crate::snapshot::install().unwrap();
    let app = AppWindow::new().unwrap();
    let catalog = Catalog::new(dir.path().join("hub.db"), dir.path().to_owned());
    let has_stats = |level| {
        let view = read_view(&db, dir.path(), Navigation::default(), level).unwrap();
        catalog.show_view(&app, view);
        app.get_folders().iter().any(|tile| tile.id == "Stats")
    };
    assert!(!has_stats(Level::Minimal));
    assert!(has_stats(Level::Standard));
}

#[test]
fn level_drop_leaves_hidden_pane() {
    let _window = crate::snapshot::install().unwrap();
    let app = AppWindow::new().unwrap();
    for (pane, level) in [
        (CatalogPane::Stats, Level::Minimal),
        (CatalogPane::Family, Level::Standard),
        (CatalogPane::Unplaced, Level::Minimal),
    ] {
        apply_level(&app, Level::Everything);
        app.set_catalog_pane(pane);
        apply_level(&app, level);
        assert_eq!(app.get_catalog_pane(), CatalogPane::Avatars);
    }
}

fn seed(db: &Db) {
    db.conn
        .execute_batch(
            "INSERT INTO avatar (id, name, owned) VALUES
             ('avtr_white', 'OC White', 1), ('avtr_black', 'OC Black', 1),
             ('avtr_other', 'Other White', 1), ('avtr_unlisted', 'Unlisted', 0);",
        )
        .unwrap();
}

#[test]
fn new_folder_gets_next_letter_among_siblings() {
    with_snapshot_app(|app, db, parent, events| {
        folders::create_folder(db, Some(parent), "folder a").unwrap();
        folders::create_folder(db, None, "Folder B").unwrap();
        let index = app.get_active_folder();
        assert!(index >= 0);
        app.invoke_drill(index);
        events.wait_for(|| !app.get_folder_busy());
        assert_eq!(app.get_folder_path(), "Filming");

        app.invoke_folder_action(FolderAction::Create, "".into());
        events.wait_for(|| !app.get_folder_busy());
        let siblings = folders::children(db, Some(parent)).unwrap();
        assert_eq!(siblings.len(), 2);
        assert!(siblings.iter().any(|folder| folder.name == "Folder B"));
        assert!(app.get_renaming());
        assert_eq!(app.get_editor_name(), "Folder B");
    });
}

#[test]
fn empty_folder_rename_keeps_name() {
    with_snapshot_app(|app, db, folder, events| {
        db.conn
            .execute_batch(
                "CREATE TABLE folder_renames (id INTEGER);
                 CREATE TRIGGER record_folder_rename AFTER UPDATE OF name ON folder
                 BEGIN INSERT INTO folder_renames VALUES (new.id); END;",
            )
            .unwrap();
        for name in ["", "   "] {
            app.invoke_folder_context(folder.to_string().into());
            app.invoke_folder_action(FolderAction::Rename, "".into());
            assert!(app.get_renaming());
            app.invoke_folder_action(FolderAction::SaveName, name.into());
            events.wait_for(|| !app.get_folder_busy());
            assert!(!app.get_renaming());
            assert_eq!(folders::children(db, None).unwrap()[0].name, "Filming");
            let writes: i64 = db
                .conn
                .query_row("SELECT count(*) FROM folder_renames", [], |row| row.get(0))
                .unwrap();
            assert_eq!(writes, 0);
        }
    });
}

#[test]
fn menu_button_opens_avatar_menu() {
    let dir = tempdir_in(std::env::temp_dir()).unwrap();
    let db = Db::open(&dir.path().join("hub.db")).unwrap();
    seed(&db);
    folders::create_folder(&db, None, "Filming").unwrap();
    set_avatar_colour(&db, "avtr_white", Some("#abcdef")).unwrap();

    let window = crate::snapshot::install().unwrap();
    let app = AppWindow::new().unwrap();
    let _timer = super::connect(
        &app,
        dir.path().to_owned(),
        Some("Filming"),
        Some("avtr_white"),
        true,
        super::InitialNotes::None,
        Some(Level::Standard),
    )
    .unwrap();
    assert_eq!(app.get_selected_avatar(), "avtr_white");
    assert_eq!(app.get_avatars().row_count(), 0);
    window.set_size(PhysicalSize::new(1400, 820));
    let click_menu = || {
        window.take_snapshot().unwrap();
        let position = LogicalPosition::new(1349.0, 117.0);
        let button = PointerEventButton::Left;
        app.window()
            .dispatch_event(WindowEvent::PointerPressed { position, button });
        app.window()
            .dispatch_event(WindowEvent::PointerReleased { position, button });
    };

    for level in [Level::Standard, Level::Minimal] {
        apply_level(&app, level);
        click_menu();
        assert_eq!(app.get_editor_mode(), EditorMode::AvatarMenu);
        assert_eq!(app.get_editor_target(), "avtr_white");
        assert_eq!(app.get_editor_value(), "#abcdef");
        assert!(!app.get_editor_can_remove());
        app.set_editor_mode(EditorMode::Closed);
    }

    super::show_avatar(&app, "avtr_white", None);
    click_menu();
    assert_eq!(app.get_editor_mode(), EditorMode::Closed);
}

#[test]
fn drop_adds_item() {
    let db = Db::open_in_memory().unwrap();
    seed(&db);
    let id = folders::create_folder(&db, None, "Filming").unwrap();
    assert_eq!(
        drop_avatar(&db, id, "avtr_white").unwrap(),
        "Added to Filming"
    );
    drop_avatar(&db, id, "avtr_white").unwrap();
    assert!(drop_avatar(&db, id, "avtr_unlisted").is_err());
    assert_eq!(
        folders::folder_contents(&db, id, 0).unwrap(),
        vec![ItemRef::Avatar("avtr_white".into())]
    );
}

#[test]
fn delete_asks_twice() {
    let dir = tempdir_in(std::env::temp_dir()).unwrap();
    let db = Db::open(&dir.path().join("hub.db")).unwrap();
    seed(&db);
    let root = folders::create_folder(&db, None, "Parent").unwrap();
    let child = folders::create_folder(&db, Some(root), "Child").unwrap();
    let other = folders::create_folder(&db, None, "Keep").unwrap();
    let avatar = ItemRef::Avatar("avtr_white".into());
    let look = save_look_from_values(
        &db,
        "avtr_white",
        "Keep this look",
        &[("Glasses".into(), 1.0)],
        0,
    )
    .unwrap();
    folders::add_item(&db, child, &avatar).unwrap();
    folders::add_item(&db, root, &ItemRef::Look(look)).unwrap();
    let other_avatar = ItemRef::Avatar("avtr_other".into());
    folders::add_item(&db, other, &other_avatar).unwrap();

    let _window = crate::snapshot::install().unwrap();
    let app = AppWindow::new().unwrap();
    let _timer = super::connect(
        &app,
        dir.path().to_owned(),
        None,
        None,
        true,
        super::InitialNotes::None,
        None,
    )
    .unwrap();
    app.invoke_folder_context(root.to_string().into());
    app.invoke_folder_action(FolderAction::Delete, "".into());
    assert_eq!(app.get_delete_label(), "Delete with contents?");
    assert_eq!(folders::folder_contents(&db, root, 0).unwrap().len(), 2);
    assert!(!folders::unsorted_avatars(&db, 0)
        .unwrap()
        .contains(&"avtr_white".into()));

    app.invoke_expire_delete();
    assert_eq!(app.get_delete_label(), "Delete");
    app.invoke_folder_action(FolderAction::Delete, "".into());
    assert_eq!(app.get_delete_label(), "Delete with contents?");
    assert_eq!(folders::folder_contents(&db, root, 0).unwrap().len(), 2);

    app.invoke_folder_action(FolderAction::Delete, "".into());
    let deadline = Instant::now() + Duration::from_secs(3);
    while !folders::children(&db, Some(root)).unwrap().is_empty() {
        assert!(Instant::now() < deadline, "confirmed delete did not run");
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(folders::children(&db, None).unwrap()[0].id, other);
    assert!(folders::unsorted_avatars(&db, 0)
        .unwrap()
        .contains(&"avtr_white".into()));
    assert_eq!(looks_for(&db, "avtr_white").unwrap()[0].id, look);
    assert_eq!(
        folders::folder_contents(&db, other, 0).unwrap(),
        vec![other_avatar]
    );
}

#[test]
fn pages_over_ten() {
    assert_eq!(folder_page(10, 0), (vec![10], 0, 0..10));
    assert_eq!(folder_page(11, 0), (vec![6, 5], 0, 0..6));
    assert_eq!(folder_page(11, 1), (vec![6, 5], 1, 6..11));
    assert_eq!(folder_page(21, 8), (vec![7, 7, 7], 2, 14..21));
}

#[test]
fn rule_preview_count() {
    let db = Db::open_in_memory().unwrap();
    seed(&db);
    let mut rows = vec![RuleRow {
        kind: 1,
        value: "OC".into(),
    }];
    let rule = make_rule(rows.clone()).unwrap().unwrap();
    assert_eq!(folders::rule_preview_count(&db, &rule, 0).unwrap(), 2);
    rows.push(RuleRow {
        kind: 0,
        value: "White".into(),
    });
    let rule = make_rule(rows).unwrap().unwrap();
    assert_eq!(folders::rule_preview_count(&db, &rule, 0).unwrap(), 1);
    assert!(folders::children(&db, None).unwrap().is_empty());
}
