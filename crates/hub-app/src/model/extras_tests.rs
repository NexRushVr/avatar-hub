use std::fs;
use std::path::Path;
use std::sync::Arc;

use chrono::Utc;
use hub_core::db::Db;
use hub_core::family::set_family_field;
use hub_core::levels::Level;
use hub_core::looks::looks_for;
use hub_core::sessions::{EndKind, IdSource, Session, WorldStint};
use hub_core::snapshots::record_snapshot;
use hub_core::steamvr::{tile_setting, SteamPaths};
use hub_core::store::{replace_sessions, upsert_log_file};
use serde_json::{json, Value};
use tempfile::tempdir_in;

use super::extras_ui::{
    compare_avatars, comparison_default, current_hint, own_mix, remember_mix_dismissal,
    save_mix_look, twin_button, world_hint, ExtraSettings, TileRegistration,
};
use super::favourites_tests::with_refresh_app;
use super::{apply_level, Catalog};

const MAIN: &str = "avtr_00000000-0000-0000-0000-000000000001";
const TWIN: &str = "avtr_00000000-0000-0000-0000-000000000002";
const WORN_MS: i64 = 72 * 60_000;

fn seed_family(db: &Db) {
    db.conn.execute(
        "INSERT INTO avatar (id, name, owned) VALUES (?1, 'TS-OC-3.6.5', 1), (?2, 'TS-OC-3.6.5-Rec', 1)",
        [MAIN, TWIN],
    ).unwrap();
    set_family_field(db, TWIN, "parent_id", Some(MAIN)).unwrap();
    set_family_field(db, TWIN, "relation", Some("recording twin of")).unwrap();
}

fn seed_wear(db: &Db) {
    let log = upsert_log_file(db, "test.log", Some(0), Some(WORN_MS), 0, None, true).unwrap();
    replace_sessions(
        db,
        log,
        &[Session {
            start_ms: 0,
            end_ms: Some(WORN_MS),
            end_kind: EndKind::Switch,
            avatar_id: Some(MAIN.into()),
            name_raw: "TS-OC-3.6.5".into(),
            id_source: IdSource::LoadLine,
            candidates: Vec::new(),
            worlds: vec![WorldStint {
                start_ms: 0,
                end_ms: Some(WORN_MS),
                world_id: None,
                world_name: Some("Studio".into()),
            }],
        }],
    )
    .unwrap();
}

#[test]
fn twin_button_shown() {
    let db = Db::open_in_memory().unwrap();
    assert!(twin_button(&db, MAIN).unwrap().is_none());
    seed_family(&db);
    let main = twin_button(&db, MAIN).unwrap().unwrap();
    assert_eq!(main.id, TWIN);
    assert_eq!(main.label, "Switch to Recording twin");
    let rec = twin_button(&db, TWIN).unwrap().unwrap();
    assert_eq!(rec.id, MAIN);
    assert_eq!(rec.label, "Switch to main");
}

#[test]
fn diff_dialog_model() {
    let db = Db::open_in_memory().unwrap();
    seed_family(&db);
    record_snapshot(
        &db,
        MAIN,
        1,
        br#"{"animationParameters":[{"name":"Tint","value":1},{"name":"Main only","value":0}]}"#,
    )
    .unwrap();
    record_snapshot(
        &db,
        TWIN,
        2,
        br#"{"animationParameters":[{"name":"Tint","value":2},{"name":"Rec only","value":0}]}"#,
    )
    .unwrap();
    assert_eq!(
        comparison_default(&db, MAIN).unwrap().as_deref(),
        Some(TWIN)
    );
    assert_eq!(
        comparison_default(&db, TWIN).unwrap().as_deref(),
        Some(MAIN)
    );

    let rows = compare_avatars(&db, MAIN, TWIN).unwrap();
    assert!(rows
        .iter()
        .any(|r| r.field == "Main only" && r.left == "Present" && r.right == "—"));
    assert!(rows
        .iter()
        .any(|r| r.field == "Rec only" && r.left == "—" && r.right == "Present"));
    assert!(rows
        .iter()
        .any(|r| r.field == "Tint" && r.left == "1" && r.right == "2"));
    assert!(rows
        .iter()
        .any(|r| r.field == "Relation" && r.right == "recording twin of"));
}

#[test]
fn hint_chip_muted() {
    let db = Db::open_in_memory().unwrap();
    seed_wear(&db);
    let hint = world_hint(&db, "Studio", WORN_MS).unwrap().unwrap();
    assert_eq!(hint.id, MAIN);
    assert_eq!(hint.label, "Here you usually wear TS-OC-3.6.5 · 1 h 12 m");
    ExtraSettings::set_hint_muted(&db, true).unwrap();
    assert!(world_hint(&db, "Studio", WORN_MS).unwrap().is_none());
    ExtraSettings::set_hint_muted(&db, false).unwrap();
    assert!(world_hint(&db, "Studio", WORN_MS).unwrap().is_some());
    assert!(world_hint(&db, "Unknown world", WORN_MS).unwrap().is_none());
    assert!(current_hint(&db).unwrap().is_none());

    let start = Utc::now().timestamp_millis();
    let log = upsert_log_file(&db, "new.log", Some(start), Some(start), 0, None, false).unwrap();
    replace_sessions(
        &db,
        log,
        &[Session {
            start_ms: start,
            end_ms: None,
            end_kind: EndKind::Open,
            avatar_id: Some(MAIN.into()),
            name_raw: "TS-OC-3.6.5".into(),
            id_source: IdSource::LoadLine,
            candidates: Vec::new(),
            worlds: vec![WorldStint {
                start_ms: start,
                end_ms: None,
                world_id: None,
                world_name: Some("Studio".into()),
            }],
        }],
    )
    .unwrap();
    assert_eq!(current_hint(&db).unwrap().unwrap().id, MAIN);
    db.conn
        .execute(
            "UPDATE session_world SET world_name = 'Unknown world' WHERE log_file_id = ?1",
            [log],
        )
        .unwrap();
    assert!(current_hint(&db).unwrap().is_none());
}

#[test]
fn own_mix_prompt_not_offered_below_everything() {
    let db = Db::open_in_memory().unwrap();
    seed_wear(&db);
    record_snapshot(
        &db,
        MAIN,
        0,
        br#"{"animationParameters":[{"name":"Tint","value":1}]}"#,
    )
    .unwrap();
    assert!(own_mix(&db, MAIN, Level::Standard).unwrap().is_none());
    assert!(own_mix(&db, MAIN, Level::Everything).unwrap().is_some());
}

#[test]
fn own_mix_dismiss_remembered() {
    let dir = tempdir_in(std::env::temp_dir()).unwrap();
    let path = dir.path().join("hub.db");
    let db = Db::open(&path).unwrap();
    seed_wear(&db);
    record_snapshot(
        &db,
        MAIN,
        0,
        br#"{"animationParameters":[{"name":"Tint","value":1}]}"#,
    )
    .unwrap();
    let mix = own_mix(&db, MAIN, Level::Everything).unwrap().unwrap();
    assert_eq!(mix.worn_ms, WORN_MS);
    assert_eq!(mix.values, vec![("Tint".into(), 1.0)]);
    save_mix_look(&db, MAIN, "Studio mix", &mix).unwrap();
    assert_eq!(looks_for(&db, MAIN).unwrap()[0].params, mix.values);
    assert!(own_mix(&db, MAIN, Level::Everything).unwrap().is_none());
    hub_core::looks::delete_look(&db, looks_for(&db, MAIN).unwrap()[0].id).unwrap();
    assert!(own_mix(&db, MAIN, Level::Everything).unwrap().is_some());
    remember_mix_dismissal(&db, MAIN).unwrap();
    drop(db);

    let reopened = Db::open(&path).unwrap();
    assert!(own_mix(&reopened, MAIN, Level::Everything)
        .unwrap()
        .is_none());
    assert!(!reopened
        .conn
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM meta WHERE key = ?1)",
            [format!("own_mix_dismissed:{TWIN}")],
            |row| row.get::<_, bool>(0),
        )
        .unwrap());
}

#[test]
fn tile_switch_registers_in_temp_steam() {
    with_refresh_app(|app, db, _, events| {
        let path = Path::new(db.conn.path().unwrap());
        let data_dir = path.parent().unwrap();
        let config = data_dir.join("steam config");
        let exe = data_dir.join("programs/hub-app.exe");
        fs::create_dir(&config).unwrap();
        fs::create_dir(exe.parent().unwrap()).unwrap();
        let manifest = exe.with_file_name("avatar-hub.vrmanifest");
        let appconfig = config.join("appconfig.json");
        let vrappconfig = config.join("vrappconfig/avatar-hub.overlay.vrappconfig");
        let original = json!({"manifest_paths": ["other.vrmanifest"], "keep": true});
        fs::write(&appconfig, original.to_string()).unwrap();

        let catalog = Arc::new(Catalog::new(path.to_owned(), data_dir.to_owned()));
        catalog.bind_tile_switch(app, move || {
            Ok(TileRegistration::for_test(
                SteamPaths {
                    config: config.clone(),
                },
                exe.clone(),
            ))
        });
        apply_level(app, Level::Minimal);
        let flip = |on| {
            app.set_steamvr_tile_choice(on);
            app.invoke_change_steamvr_tile(on);
            assert!(app.get_steamvr_tile_busy());
            events.wait_for(|| !app.get_steamvr_tile_busy());
        };
        let read =
            |path: &Path| -> Value { serde_json::from_slice(&fs::read(path).unwrap()).unwrap() };
        assert!(!app.get_steamvr_tile());
        flip(true);
        assert!(tile_setting(db).unwrap());
        assert!(app.get_steamvr_tile());
        assert!(app.get_steamvr_tile_choice());
        assert!(manifest.is_file());
        let registered = json!({"manifest_paths": ["other.vrmanifest", manifest], "keep": true});
        assert_eq!(read(&appconfig), registered);
        assert_eq!(read(&vrappconfig)["autolaunch"], true);

        // Uninstall removes registration but retains the library preference.
        fs::remove_file(&manifest).unwrap();
        fs::write(&appconfig, original.to_string()).unwrap();
        fs::remove_file(&vrappconfig).unwrap();
        ExtraSettings::read(db).unwrap().show(app);
        assert!(!app.get_steamvr_tile_choice());
        flip(true);
        assert!(manifest.is_file());
        assert_eq!(read(&appconfig), registered);
        assert_eq!(read(&vrappconfig)["autolaunch"], true);

        fs::write(&appconfig, "[]").unwrap();
        flip(false);
        assert!(tile_setting(db).unwrap());
        assert!(app.get_steamvr_tile_choice());
        assert_eq!(read(&appconfig), json!([]));

        fs::write(&appconfig, registered.to_string()).unwrap();
        flip(false);
        assert!(!tile_setting(db).unwrap());
        assert!(!app.get_steamvr_tile_choice());
        assert!(manifest.is_file());
        assert_eq!(read(&appconfig), original);
        assert_eq!(read(&vrappconfig)["autolaunch"], false);
    });
}
