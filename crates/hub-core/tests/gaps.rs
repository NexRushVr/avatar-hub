use hub_core::db::Db;
use hub_core::gaps::{beat, combined_wear_ms, find_gaps, start_run};
use hub_core::sessions::{EndKind, IdSource, Session};
use hub_core::store::{replace_sessions, upsert_log_file};

const MINUTE: i64 = 60_000;
const HOUR: i64 = 60 * MINUTE;
const AVATAR: &str = "avtr_test";

#[test]
fn no_gap_when_covered() {
    let db = Db::open_in_memory().unwrap();
    upsert_log_file(
        &db,
        "covered.log",
        Some(10 * HOUR),
        Some(12 * HOUR),
        0,
        None,
        true,
    )
    .unwrap();
    let first = start_run(&db, 10 * HOUR).unwrap();
    beat(&db, first, 11 * HOUR - MINUTE).unwrap();
    let second = start_run(&db, 11 * HOUR).unwrap();
    beat(&db, second, 12 * HOUR - 2 * MINUTE).unwrap();
    assert!(find_gaps(&db, &[10 * HOUR, 11 * HOUR, 12 * HOUR])
        .unwrap()
        .is_empty());
}

#[test]
fn recovered_gap() {
    let db = Db::open_in_memory().unwrap();
    upsert_log_file(
        &db,
        "recovered.log",
        Some(10 * HOUR),
        Some(12 * HOUR),
        0,
        None,
        true,
    )
    .unwrap();
    let run = start_run(&db, 11 * HOUR).unwrap();
    beat(&db, run, 12 * HOUR).unwrap();
    let gaps = find_gaps(&db, &[10 * HOUR + MINUTE]).unwrap();
    assert_eq!(gaps.len(), 1);
    assert_eq!(
        (gaps[0].from_ms, gaps[0].to_ms, gaps[0].recovered),
        (10 * HOUR, 11 * HOUR, true)
    );
}

#[test]
fn lost_gap_from_evidence() {
    let db = Db::open_in_memory().unwrap();
    let gaps = find_gaps(&db, &[15 * HOUR + 20 * MINUTE, 15 * HOUR]).unwrap();
    assert_eq!(gaps.len(), 1);
    assert_eq!(
        (gaps[0].from_ms, gaps[0].to_ms, gaps[0].recovered),
        (15 * HOUR, 15 * HOUR + 20 * MINUTE, false)
    );
}

#[test]
fn combined_uses_larger_of_vrcx_and_pre_import() {
    let db = Db::open_in_memory().unwrap();
    let log_id = upsert_log_file(
        &db,
        "wear.log",
        Some(11 * HOUR),
        Some(14 * HOUR),
        0,
        None,
        true,
    )
    .unwrap();
    let session = |start_ms, end_ms| Session {
        start_ms,
        end_ms,
        end_kind: if end_ms.is_some() {
            EndKind::Switch
        } else {
            EndKind::Open
        },
        avatar_id: Some(AVATAR.into()),
        name_raw: "Test".into(),
        id_source: IdSource::LoadLine,
        candidates: Vec::new(),
        worlds: Vec::new(),
    };
    replace_sessions(
        &db,
        log_id,
        &[
            session(11 * HOUR, Some(11 * HOUR + 30 * MINUTE)),
            session(12 * HOUR, Some(12 * HOUR + 5 * MINUTE)),
            session(13 * HOUR, Some(13 * HOUR + 20 * MINUTE)),
            session(14 * HOUR, None),
        ],
    )
    .unwrap();
    db.conn
        .execute(
            "INSERT INTO vrcx_total (avatar_id, total_ms) VALUES (?1, ?2)",
            rusqlite::params![AVATAR, HOUR],
        )
        .unwrap();
    db.conn
        .execute(
            "INSERT INTO meta (key, value) VALUES ('vrcx_import_ms', ?1)",
            [(12 * HOUR).to_string()],
        )
        .unwrap();
    assert_eq!(
        combined_wear_ms(&db, AVATAR).unwrap(),
        (55 * MINUTE, 60 * MINUTE, 80 * MINUTE)
    );
}

#[test]
fn vrcx_zero_keeps_hub_time() {
    // VRCX recorded 0 ms for an avatar the hub logged for 94 minutes before the import.
    let db = Db::open_in_memory().unwrap();
    let log_id = upsert_log_file(&db, "w.log", Some(HOUR), Some(3 * HOUR), 0, None, true).unwrap();
    let s = Session {
        start_ms: HOUR,
        end_ms: Some(HOUR + 94 * MINUTE),
        end_kind: EndKind::Quit,
        avatar_id: Some(AVATAR.into()),
        name_raw: "Test".into(),
        id_source: IdSource::LoadLine,
        candidates: Vec::new(),
        worlds: Vec::new(),
    };
    replace_sessions(&db, log_id, &[s]).unwrap();
    db.conn
        .execute(
            "INSERT INTO vrcx_total (avatar_id, total_ms) VALUES (?1, 0)",
            [AVATAR],
        )
        .unwrap();
    db.conn
        .execute(
            "INSERT INTO meta (key, value) VALUES ('vrcx_import_ms', ?1)",
            [(5 * HOUR).to_string()],
        )
        .unwrap();
    assert_eq!(
        combined_wear_ms(&db, AVATAR).unwrap(),
        (94 * MINUTE, 0, 94 * MINUTE)
    );
}
