use hub_core::db::Db;
use hub_core::folders::{add_item, create_folder, folder_contents, ItemRef};
use hub_core::looks::{
    delete_look, last_used_look, look_usage, looks_for, recolour_look, remove_params_from_look,
    rename_look, save_look_from_snapshot, save_look_from_values,
};
use hub_core::sessions::{EndKind, IdSource, Session};
use hub_core::snapshots::record_snapshot;
use hub_core::store::{replace_sessions, upsert_log_file};

const AVATAR: &str = "avtr_00000000-0000-0000-0000-000000000001";
const OTHER: &str = "avtr_00000000-0000-0000-0000-000000000002";
const A: &[u8] = include_bytes!("fixtures/lad/a.json");
const B: &[u8] = include_bytes!("fixtures/lad/b.json");

#[test]
fn empty_options_never_create_a_look() {
    let db = Db::open_in_memory().unwrap();
    let check = |result: hub_core::Result<i64>| {
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("Wear this avatar in VRChat with OSC on, then save again."));
    };
    check(save_look_from_snapshot(&db, AVATAR, "Test", 0));
    record_snapshot(&db, AVATAR, 1, br#"{"animationParameters":[]}"#).unwrap();
    check(save_look_from_snapshot(&db, AVATAR, "Test", 2));
    check(save_look_from_values(&db, AVATAR, "Test", &[], 2));
    assert!(looks_for(&db, AVATAR).unwrap().is_empty());
}

#[test]
fn save_from_snapshot() {
    let db = Db::open_in_memory().unwrap();
    assert!(save_look_from_snapshot(&db, AVATAR, "Glasses", 50).is_err());
    record_snapshot(&db, AVATAR, 100, B).unwrap();
    record_snapshot(&db, AVATAR, 200, A).unwrap();
    record_snapshot(&db, OTHER, 300, B).unwrap();

    let id = save_look_from_snapshot(&db, AVATAR, "Glasses", 400).unwrap();
    let looks = looks_for(&db, AVATAR).unwrap();
    assert_eq!(looks.len(), 1);
    let look = &looks[0];
    assert_eq!(look.id, id);
    assert_eq!(look.avatar_id, AVATAR);
    assert_eq!(look.name, "Glasses");
    assert_eq!(look.colour, None);
    let raw: String = db
        .conn
        .query_row("SELECT params FROM look WHERE id = ?1", [id], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&raw).unwrap(),
        serde_json::json!({"Glasses": 1.0, "Hair/Color": 0.0, "Bangs": 1.0})
    );
    assert_eq!(
        look.params
            .iter()
            .cloned()
            .collect::<std::collections::BTreeMap<_, _>>(),
        [
            ("Glasses".into(), 1.0),
            ("Hair/Color".into(), 0.0),
            ("Bangs".into(), 1.0)
        ]
        .into()
    );
    assert!(looks_for(&db, OTHER).unwrap().is_empty());

    rename_look(&db, id, "Bangs").unwrap();
    recolour_look(&db, id, Some("#123456")).unwrap();
    remove_params_from_look(&db, id, &["Glasses".into(), "Hair/Color".into()]).unwrap();
    let edited = looks_for(&db, AVATAR).unwrap().pop().unwrap();
    assert_eq!(edited.name, "Bangs");
    assert_eq!(edited.colour.as_deref(), Some("#123456"));
    assert_eq!(edited.params, [("Bangs".into(), 1.0)]);
    recolour_look(&db, id, None).unwrap();
    assert_eq!(looks_for(&db, AVATAR).unwrap()[0].colour, None);

    let folder = create_folder(&db, None, "Looks").unwrap();
    add_item(&db, folder, &ItemRef::Look(id)).unwrap();
    delete_look(&db, id).unwrap();
    assert!(looks_for(&db, AVATAR).unwrap().is_empty());
    assert!(folder_contents(&db, folder, 500).unwrap().is_empty());
}

#[test]
fn usage_matches_exact_params() {
    let db = Db::open_in_memory().unwrap();
    let id =
        save_look_from_values(&db, AVATAR, "Glasses", &[("Hair/Color".into(), 0.0)], 0).unwrap();
    save_look_from_values(
        &db,
        AVATAR,
        "Almost matches B",
        &[("Hair/Color".into(), 1.000_001)],
        0,
    )
    .unwrap();
    save_look_from_values(
        &db,
        AVATAR,
        "Needs a missing setting",
        &[("Hair/Color".into(), 1.0), ("Bangs".into(), 1.0)],
        0,
    )
    .unwrap();
    let scale = f64::from(0.03_f32);
    let float_look =
        save_look_from_values(&db, AVATAR, "Scale", &[("Scale".into(), scale)], 0).unwrap();
    assert_eq!(
        looks_for(&db, AVATAR).unwrap()[3].params,
        [("Scale".into(), scale)]
    );

    let log = upsert_log_file(&db, "fixture.log", Some(100), Some(3000), 0, None, false).unwrap();
    let session = |avatar: &str, start_ms, end_ms| Session {
        start_ms,
        end_ms,
        end_kind: if end_ms.is_some() {
            EndKind::Switch
        } else {
            EndKind::Open
        },
        avatar_id: Some(avatar.into()),
        name_raw: "Fixture".into(),
        id_source: IdSource::LoadLine,
        candidates: Vec::new(),
        worlds: Vec::new(),
    };
    replace_sessions(
        &db,
        log,
        &[
            session(AVATAR, 100, Some(1000)),
            session(OTHER, 1000, Some(2000)),
            session(AVATAR, 2000, Some(2600)),
            session(AVATAR, 3000, None),
        ],
    )
    .unwrap();
    record_snapshot(&db, AVATAR, 200, A).unwrap();
    record_snapshot(&db, AVATAR, 500, B).unwrap();
    record_snapshot(&db, OTHER, 2000, A).unwrap();
    record_snapshot(&db, AVATAR, 2300, A).unwrap();
    record_snapshot(
        &db,
        AVATAR,
        2500,
        br#"{"animationParameters":[{"name":"Scale","value":0.029999999329447746}]}"#,
    )
    .unwrap();

    // A matches for 200..500 and 2300..2500. Scale matches for 2500..2600.
    assert_eq!(
        look_usage(&db, AVATAR).unwrap(),
        [(0, 900), (id, 500), (float_look, 100)]
    );
}

#[test]
fn last_used_look_follows_newest_snapshot() {
    let db = Db::open_in_memory().unwrap();
    assert_eq!(last_used_look(&db, AVATAR).unwrap(), None);
    record_snapshot(&db, AVATAR, 100, A).unwrap();
    let look_a = save_look_from_snapshot(&db, AVATAR, "A", 150).unwrap();
    record_snapshot(&db, AVATAR, 200, B).unwrap();
    let look_b = save_look_from_snapshot(&db, AVATAR, "B", 250).unwrap();
    assert_eq!(last_used_look(&db, AVATAR).unwrap(), Some(look_b));
    record_snapshot(&db, AVATAR, 300, A).unwrap();
    assert_eq!(last_used_look(&db, AVATAR).unwrap(), Some(look_a));
    // Another avatar's newer settings don't count, and an avatar without looks has none.
    record_snapshot(&db, OTHER, 400, B).unwrap();
    assert_eq!(last_used_look(&db, AVATAR).unwrap(), Some(look_a));
    assert_eq!(last_used_look(&db, OTHER).unwrap(), None);
}
