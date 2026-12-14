use hub_core::db::Db;
use hub_core::snapshots::{
    params_for, parse_local_avatar_data, parse_osc_avatar_file, record_snapshot, store_params,
    SnapshotOutcome,
};

const AVATAR_ID: &str = "avtr_00000000-0000-0000-0000-000000000001";
const A: &[u8] = include_bytes!("fixtures/lad/a.json");
const B: &[u8] = include_bytes!("fixtures/lad/b.json");
const TRUNCATED: &[u8] = include_bytes!("fixtures/lad/truncated.json");
const OSC: &[u8] = include_bytes!("fixtures/osc/avtr_00000000-0000-0000-0000-000000000001.json");

#[test]
fn oversized_settings_are_rejected_before_parsing() {
    let mut bytes = A.to_vec();
    bytes.resize(16 * 1024 * 1024 + 1, b' ');
    assert!(parse_local_avatar_data(&bytes).is_err());
    bytes.clear();
    bytes.extend_from_slice(OSC);
    bytes.resize(16 * 1024 * 1024 + 1, b' ');
    assert!(parse_osc_avatar_file(&bytes).is_err());
}

fn snapshot_count(db: &Db) -> i64 {
    db.conn
        .query_row("SELECT count(*) FROM settings_snapshot", [], |row| {
            row.get(0)
        })
        .unwrap()
}

#[test]
fn first_snapshot_inserted() {
    let db = Db::open_in_memory().unwrap();
    let saved = parse_local_avatar_data(A).unwrap();
    assert_eq!(saved.eye_height, Some(1.5));
    assert_eq!(
        saved.params,
        vec![
            ("Glasses".into(), 1.0),
            ("Hair/Color".into(), 0.0),
            ("Bangs".into(), 1.0)
        ]
    );
    assert!(matches!(
        record_snapshot(&db, AVATAR_ID, 100, A).unwrap(),
        SnapshotOutcome::Inserted { diff } if diff.is_empty()
    ));
    let row: (String, i64, String, String) = db
        .conn
        .query_row(
            "SELECT avatar_id, taken_ms, raw, diff FROM settings_snapshot",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    assert_eq!(
        row,
        (
            AVATAR_ID.into(),
            100,
            String::from_utf8(A.to_vec()).unwrap(),
            String::new()
        )
    );
}

#[test]
fn same_again_unchanged() {
    let db = Db::open_in_memory().unwrap();
    record_snapshot(&db, AVATAR_ID, 100, A).unwrap();
    assert!(matches!(
        record_snapshot(&db, AVATAR_ID, 200, A).unwrap(),
        SnapshotOutcome::Unchanged
    ));
    assert_eq!(snapshot_count(&db), 1);
}

#[test]
fn diff_lists_changes() {
    let db = Db::open_in_memory().unwrap();
    record_snapshot(&db, AVATAR_ID, 100, A).unwrap();
    let SnapshotOutcome::Inserted { diff } = record_snapshot(&db, AVATAR_ID, 200, B).unwrap()
    else {
        panic!("expected a new snapshot");
    };
    assert!(diff.contains("changed: Hair/Color 0→1"), "{diff}");
    assert!(diff.contains("removed: Bangs"), "{diff}");
}

#[test]
fn truncated_is_invalid() {
    let db = Db::open_in_memory().unwrap();
    record_snapshot(&db, AVATAR_ID, 100, A).unwrap();
    let before = snapshot_count(&db);
    assert!(matches!(
        record_snapshot(&db, AVATAR_ID, 200, TRUNCATED).unwrap(),
        SnapshotOutcome::Invalid
    ));
    assert_eq!(snapshot_count(&db), before);
}

#[test]
fn param_set_roundtrip() {
    let db = Db::open_in_memory().unwrap();
    let mut avatar = parse_osc_avatar_file(OSC).unwrap();
    assert!(params_for(&db, AVATAR_ID).unwrap().is_empty());
    store_params(&db, &avatar, 100).unwrap();
    let read = || {
        let (raw, seen_ms): (String, i64) = db
            .conn
            .query_row(
                "SELECT params, seen_ms FROM param_set WHERE avatar_id = ?1",
                [AVATAR_ID],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        let params = serde_json::from_str::<Vec<(String, String)>>(&raw).unwrap();
        (params, seen_ms)
    };
    assert_eq!(read(), (avatar.params.clone(), 100));
    assert_eq!(params_for(&db, AVATAR_ID).unwrap(), avatar.params);

    let updated = vec![("Glasses".into(), "Int".into())];
    avatar.params = updated.clone();
    store_params(&db, &avatar, 200).unwrap();
    avatar.params[0].1 = "Bool".into();
    store_params(&db, &avatar, 150).unwrap();
    assert_eq!(params_for(&db, AVATAR_ID).unwrap(), updated);
    assert_eq!(read(), (updated, 200));
}

#[test]
fn osc_params_parsed() {
    let db = Db::open_in_memory().unwrap();
    let avatar = parse_osc_avatar_file(OSC).unwrap();
    assert_eq!(avatar.id, AVATAR_ID);
    assert_eq!(avatar.name, "TS-OC-3\u{2024}5\u{2024}4");
    assert_eq!(
        avatar.params,
        vec![
            ("Glasses".into(), "Bool".into()),
            ("Hair/Color".into(), "Int".into())
        ]
    );
    store_params(&db, &avatar, 100).unwrap();
    let name: (String, String, i64, i64) = db.conn.query_row(
        "SELECT name_norm, name_raw, first_seen_ms, last_seen_ms FROM avatar_name WHERE avatar_id = ?1",
        [AVATAR_ID],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    ).unwrap();
    assert_eq!(name, ("TS-OC-3.5.4".into(), avatar.name, 100, 100));
}
