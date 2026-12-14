use chrono::{TimeZone, Utc};
use hub_core::db::Db;
use hub_core::gaps;
use hub_core::sessions::{EndKind, IdSource, Session, WorldStint};
use hub_core::stats::Period;
use hub_core::store::{replace_sessions, upsert_log_file};

use super::stats_ui::{StatsModel, TimelineModel};

const MINUTE: i64 = 60_000;
const AVATAR: &str = "avtr_00000000-0000-0000-0000-000000000001";

fn session(db: &Db, start: i64, end: i64) {
    let log = upsert_log_file(db, "test.log", Some(start), Some(end), 0, None, true).unwrap();
    replace_sessions(
        db,
        log,
        &[Session {
            start_ms: start,
            end_ms: Some(end),
            end_kind: EndKind::EndOfLog,
            avatar_id: Some(AVATAR.into()),
            name_raw: "Main avatar".into(),
            id_source: IdSource::LoadLine,
            candidates: Vec::new(),
            worlds: vec![WorldStint {
                start_ms: start,
                end_ms: Some(end),
                world_id: None,
                world_name: Some("Studio".into()),
            }],
        }],
    )
    .unwrap();
}

#[test]
fn stats_model_week() {
    let db = Db::open_in_memory().unwrap();
    let now = Utc
        .with_ymd_and_hms(2026, 12, 4, 12, 0, 0)
        .unwrap()
        .timestamp_millis();
    session(&db, now - 120 * MINUTE, now - 60 * MINUTE);
    db.conn.execute_batch(
        "INSERT INTO avatar (id, name, owned) VALUES ('never', 'Never worn', 1), ('imported', 'Imported only', 1);
         INSERT INTO vrcx_total (avatar_id, total_ms) VALUES ('imported', 7200000);",
    ).unwrap();

    let week = StatsModel::read(&db, Period::Week, now).unwrap();
    assert_eq!(week.top.len(), 1);
    assert_eq!(week.top[0].avatar_id.as_deref(), Some(AVATAR));
    assert_eq!(week.top[0].ms, 60 * MINUTE);
    assert_eq!(week.worlds[0].0, "Studio");
    assert_eq!(week.worlds[0].1[0].avatar_id.as_deref(), Some(AVATAR));
    assert_eq!(week.never[0].0, "never");
    let all_time = StatsModel::read(&db, Period::AllTime, now).unwrap();
    assert_eq!(all_time.top[0].avatar_id.as_deref(), Some("imported"));
}

#[test]
fn timeline_model_gaps() {
    let db = Db::open_in_memory().unwrap();
    let start = Utc
        .with_ymd_and_hms(2026, 12, 3, 0, 0, 0)
        .unwrap()
        .timestamp_millis();
    let hour = 60 * MINUTE;
    session(&db, start + 6 * hour, start + 9 * hour);
    let run = gaps::start_run(&db, start + 7 * hour).unwrap();
    gaps::beat(&db, run, start + 9 * hour).unwrap();

    let day = TimelineModel::read(&db, start, start + 24 * hour).unwrap();
    assert_eq!(day.stints.len(), 1);
    let stint = &day.stints[0];
    assert_eq!(stint.avatar_id, AVATAR);
    assert_eq!(stint.offset, 0.25);
    assert_eq!(stint.span, 0.125);
    assert!(stint.estimated);
    assert_eq!(day.gaps.len(), 1);
    assert_eq!(day.gaps[0].offset, 0.25);
    assert_eq!(day.gaps[0].span, 1.0 / 24.0);
    assert!(day.gaps[0].recovered);
}
