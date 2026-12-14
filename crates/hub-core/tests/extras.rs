use std::fs;

use chrono::{Local, NaiveDate, TimeZone};
use hub_core::db::Db;
use hub_core::diff::{ai_bundle_markdown, diff_avatars};
use hub_core::family::set_family_field;
use hub_core::gaps::{beat, start_run, Gap};
use hub_core::hints::{own_mix_candidates, twin_of, world_hint};
use hub_core::looks::save_look_from_values;
use hub_core::notes::{capture_context, create_note, set_note_status};
use hub_core::paths::VrchatPaths;
use hub_core::photos::{
    make_thumbnail, match_photo, parse_photo_name, photos_for, scan_photos, set_avatar_picture,
    PhotoMatch,
};
use hub_core::queries::avatar_detail;
use hub_core::sessions::{EndKind, IdSource, Session, WorldStint};
use hub_core::snapshots::{record_snapshot, store_params, OscAvatar};
use hub_core::stats::{
    by_world, never_worn, not_worn_since, surprise_pick, timeline, top_avatars, top_versions,
    Period,
};
use hub_core::store::{replace_sessions, upsert_log_file};
use rusqlite::params;

const MINUTE: i64 = 60_000;
const DAY: i64 = 24 * 60 * MINUTE;
const NOW: i64 = 100 * DAY;
const PHOTO: &str = "VRChat_2026-12-02_06-46-00.125_3840x2160.png";

#[test]
fn photo_rejects_excessive_width_and_height() {
    let dir = tempfile::tempdir().unwrap();
    for (w, h) in [(16385, 1), (1, 16385)] {
        let path = dir.path().join(format!("test-{w}.png"));
        image::DynamicImage::new_rgb8(w, h).save(&path).unwrap();
        let photo = hub_core::photos::Photo {
            path,
            taken_ms: NOW,
            local: true,
        };
        assert!(make_thumbnail(&photo, dir.path()).is_err());
    }
}

fn session(id: &str, name: &str, start: i64, end: Option<i64>) -> Session {
    Session {
        start_ms: start,
        end_ms: end,
        end_kind: end.map_or(EndKind::Open, |_| EndKind::Quit),
        avatar_id: Some(id.into()),
        name_raw: name.into(),
        id_source: IdSource::LoadLine,
        candidates: vec![],
        worlds: vec![],
    }
}

fn world(name: &str, start_ms: i64, end_ms: Option<i64>) -> WorldStint {
    WorldStint {
        start_ms,
        end_ms,
        world_id: None,
        world_name: Some(name.into()),
    }
}

fn save_sessions(db: &Db, sessions: &[Session]) {
    let log = upsert_log_file(db, "test.log", None, None, 0, None, false).unwrap();
    replace_sessions(db, log, sessions).unwrap();
}

fn import(db: &Db, id: &str, ms: i64, last: Option<i64>) {
    db.conn
        .execute(
            "INSERT INTO vrcx_total (avatar_id, total_ms, last_switched_ms) VALUES (?1, ?2, ?3)",
            params![id, ms, last],
        )
        .unwrap();
}

#[test]
fn top_week_excludes_vrcx() {
    let db = Db::open_in_memory().unwrap();
    save_sessions(
        &db,
        &[
            session("oc", "OC", NOW - 8 * DAY, Some(NOW - 6 * DAY)),
            session("oc", "OC", NOW - DAY, Some(NOW - DAY + MINUTE)),
        ],
    );
    import(&db, "oc", 3 * DAY, Some(NOW - 5 * DAY));
    import(&db, "imported", DAY, Some(NOW - MINUTE));
    db.conn
        .execute(
            "INSERT INTO meta VALUES ('vrcx_import_ms', ?1)",
            [(NOW - 5 * DAY).to_string()],
        )
        .unwrap();

    let week = top_avatars(&db, Period::Week, NOW, 10).unwrap();
    assert_eq!(week.len(), 1);
    assert_eq!(week[0].avatar_id.as_deref(), Some("oc"));
    assert_eq!((week[0].ms, week[0].sessions), (DAY + MINUTE, 2));
    let month = top_avatars(&db, Period::Month, NOW, 10).unwrap();
    assert_eq!(month.len(), 1);
    assert_eq!(month[0].ms, 2 * DAY + MINUTE);
    let all = top_avatars(&db, Period::AllTime, NOW, 10).unwrap();
    assert_eq!((all[0].ms, all[0].sessions), (3 * DAY + MINUTE, 2));
    assert_eq!(all[1].avatar_id.as_deref(), Some("imported"));
    assert_eq!((all[1].ms, all[1].sessions), (DAY, 0));
}

#[test]
fn versions_by_name_as_worn() {
    let db = Db::open_in_memory().unwrap();
    save_sessions(
        &db,
        &[
            session("oc", " TS-OC-3․5․4", 1, Some(11)),
            session("oc", "TS-OC-3.5.4", 21, Some(31)),
            session("oc", "TS-OC-3․6․5", 41, Some(46)),
        ],
    );
    let versions = top_versions(&db, "oc", Period::AllTime, NOW).unwrap();
    assert_eq!(
        versions
            .iter()
            .map(|v| (v.name.as_str(), v.ms, v.sessions))
            .collect::<Vec<_>>(),
        [("TS-OC-3.5.4", 20, 2), ("TS-OC-3.6.5", 5, 1)]
    );
    assert!(versions
        .iter()
        .all(|v| v.avatar_id.as_deref() == Some("oc")));
}

#[test]
fn by_world_top3() {
    let db = Db::open_in_memory().unwrap();
    let mut sessions = Vec::new();
    for (index, (id, ms)) in [("a", 40), ("b", 30), ("c", 20), ("d", 10)]
        .into_iter()
        .enumerate()
    {
        let start = NOW - DAY + index as i64 * 100;
        let end = start + ms;
        let mut s = session(id, id, start, Some(end + 10));
        s.worlds = vec![
            world("Studio", start, Some(start + 2)),
            world("Studio", start + 2, Some(end)),
            world("Lobby", end, Some(end + 10)),
        ];
        sessions.push(s);
    }
    save_sessions(&db, &sessions);
    let rows = by_world(&db, Period::Week, NOW, 1).unwrap();
    let [(name, top, total)] = rows.as_slice() else {
        panic!("expected one world")
    };
    assert_eq!((name.as_str(), *total), ("Studio", 100));
    assert_eq!(
        top.iter()
            .map(|a| (a.name.as_str(), a.ms, a.sessions))
            .collect::<Vec<_>>(),
        [("a", 40, 1), ("b", 30, 1), ("c", 20, 1)]
    );
}

#[test]
fn never_worn_list() {
    let db = Db::open_in_memory().unwrap();
    db.conn
        .execute_batch(
            "INSERT INTO avatar (id, owned) VALUES
         ('new', 1), ('logged', 1), ('imported', 1), ('unowned', 0);",
        )
        .unwrap();
    save_sessions(&db, &[session("logged", "Logged", NOW - DAY, Some(NOW))]);
    import(&db, "new", 0, None);
    import(&db, "imported", DAY, Some(NOW - 91 * DAY));
    assert_eq!(never_worn(&db).unwrap(), ["new"]);
    assert_eq!(
        not_worn_since(&db, 90, NOW).unwrap(),
        [("imported".into(), NOW - 91 * DAY)]
    );
}

#[test]
fn timeline_includes_gaps() {
    let db = Db::open_in_memory().unwrap();
    let log = upsert_log_file(&db, "test.log", Some(100), Some(200), 0, None, true).unwrap();
    let run = start_run(&db, 160).unwrap();
    beat(&db, run, 200).unwrap();
    let mut s = session("oc", "OC", 110, Some(190));
    s.end_kind = EndKind::EndOfLog;
    s.worlds = vec![world("Studio", 120, Some(170))];
    replace_sessions(&db, log, &[s]).unwrap();
    let (stints, gaps) = timeline(&db, 115, 195).unwrap();
    assert_eq!(
        gaps,
        [Gap {
            from_ms: 115,
            to_ms: 160,
            recovered: true
        }]
    );
    assert_eq!(
        stints
            .iter()
            .map(|s| (s.start_ms, s.end_ms, s.world.as_deref(), s.estimated_end))
            .collect::<Vec<_>>(),
        [
            (115, 120, None, false),
            (120, 170, Some("Studio"), false),
            (170, 190, None, true)
        ]
    );
    assert!(stints
        .iter()
        .all(|s| s.avatar_id.as_deref() == Some("oc") && s.name == "OC"));
    assert!(timeline(&db, 160, 195).unwrap().1.is_empty());

    let now = chrono::Utc::now().timestamp_millis();
    save_sessions(&db, &[session("oc", "OC", now - MINUTE, None)]);
    let (live, _) = timeline(&db, now - MINUTE, now + DAY).unwrap();
    assert_eq!(live.len(), 1);
    assert!((now..=chrono::Utc::now().timestamp_millis()).contains(&live[0].end_ms));
}

#[test]
fn surprise_weighted() {
    let db = Db::open_in_memory().unwrap();
    save_sessions(
        &db,
        &[
            session(
                "older",
                "Older",
                NOW - 90 * DAY,
                Some(NOW - 90 * DAY + MINUTE),
            ),
            session("recent", "Recent", NOW - MINUTE, Some(NOW)),
        ],
    );
    let ids = ["recent".into(), "older".into()];
    assert_eq!(surprise_pick(&db, &ids, NOW, 42).as_deref(), Some("older"));
    let choices: Vec<_> = (0..64)
        .map(|seed| surprise_pick(&db, &ids, NOW, seed).unwrap())
        .collect();
    let recent = choices.iter().filter(|id| *id == "recent").count();
    assert!((1..32).contains(&recent));
    assert_eq!(surprise_pick(&db, &[], NOW, 42), None);
}

#[test]
fn parse_photo_name_real() {
    let local = NaiveDate::from_ymd_opt(2026, 12, 2)
        .unwrap()
        .and_hms_milli_opt(6, 46, 0, 125)
        .unwrap();
    assert_eq!(
        parse_photo_name(PHOTO),
        Local
            .from_local_datetime(&local)
            .earliest()
            .map(|t| t.timestamp_millis())
    );
    assert!(parse_photo_name("VRChat_2026-12-02_06-46-00.12_3840x2160.png").is_none());
    assert!(parse_photo_name("VRChat_2026-02-30_06-46-00.125_3840x2160.png").is_none());
}

#[test]
fn photo_in_gap_unmatched() {
    let db = Db::open_in_memory().unwrap();
    let log = upsert_log_file(&db, "test.log", Some(100), Some(200), 0, None, true).unwrap();
    start_run(&db, 150).unwrap();
    replace_sessions(
        &db,
        log,
        &[
            session("oc", "OC", 110, Some(170)),
            session("oc", "OC", 180, Some(190)),
        ],
    )
    .unwrap();
    for taken in [120, 170, 175, 191] {
        assert_eq!(match_photo(&db, taken).unwrap(), PhotoMatch::Unmatched);
    }
    assert!(matches!(
        match_photo(&db, 160).unwrap(),
        PhotoMatch::Session { .. }
    ));
}

#[cfg(windows)]
#[test]
fn cloud_only_not_opened() {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{SetFileAttributesW, FILE_ATTRIBUTE_OFFLINE};

    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let month = dir.path().join("2026-12");
    fs::create_dir(&month).unwrap();
    let path = month.join(PHOTO);
    fs::write(&path, b"invalid PNG, must never reach the decoder").unwrap();
    let mut stale = scan_photos(dir.path()).unwrap().pop().unwrap();
    assert!(stale.local);
    let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    // The UTF-16 path is terminated and points to this test's synthetic file.
    assert_ne!(
        unsafe { SetFileAttributesW(wide.as_ptr(), FILE_ATTRIBUTE_OFFLINE) },
        0,
        "{}",
        std::io::Error::last_os_error()
    );
    let photos = scan_photos(dir.path()).unwrap();
    assert_eq!(photos.len(), 1);
    assert!(!photos[0].local);
    assert!(matches!(
        make_thumbnail(&photos[0], dir.path()),
        Err(hub_core::Error::CloudOnly)
    ));
    assert!(matches!(
        make_thumbnail(&stale, dir.path()),
        Err(hub_core::Error::CloudOnly)
    ));
    assert!(!dir.path().join("thumbs").exists());
    stale.local = false;
    fs::remove_file(&path).unwrap();
    assert!(matches!(
        make_thumbnail(&stale, dir.path()),
        Err(hub_core::Error::CloudOnly)
    ));
}

#[test]
fn photo_matches_open_session() {
    let db = Db::open_in_memory().unwrap();
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let path = dir.path().join(PHOTO);
    let taken = parse_photo_name(PHOTO).unwrap();
    let mut s = session("oc", " TS-OC-3․6․5 ", taken - 100, None);
    s.worlds = vec![world("Studio", taken - 50, None)];
    save_sessions(&db, &[s]);
    assert_eq!(
        match_photo(&db, taken).unwrap(),
        PhotoMatch::Session {
            avatar_id: Some("oc".into()),
            name: "TS-OC-3.6.5".into(),
            world: Some("Studio".into()),
        }
    );
    image::RgbaImage::new(800, 600).save(&path).unwrap();
    let mut png = fs::read(&path).unwrap();
    // A malformed text chunk would fail decoding if it reached the PNG decoder.
    png.splice(33..33, *b"\0\0\0\x03tEXtkey\0\0\0\0");
    fs::write(&path, png).unwrap();
    let photos = photos_for(&db, dir.path(), "oc").unwrap();
    assert_eq!(photos.len(), 1);
    assert_eq!(photos[0].path, path);
    let thumb = make_thumbnail(&photos[0], dir.path()).unwrap();
    assert_eq!(thumb.extension().unwrap(), "jpg");
    assert_eq!(image::image_dimensions(&thumb).unwrap(), (512, 384));
    assert_eq!(make_thumbnail(&photos[0], dir.path()).unwrap(), thumb);
    fs::write(dir.path().join("thumbs/oc.png"), b"previous thumbnail").unwrap();
    set_avatar_picture(&db, "oc", &thumb).unwrap();
    assert_eq!(
        avatar_detail(&db, "oc", dir.path())
            .unwrap()
            .unwrap()
            .card
            .thumb_path,
        Some(thumb)
    );
}

#[test]
fn world_hint_threshold() {
    let db = Db::open_in_memory().unwrap();
    let start = NOW - 20 * MINUTE;
    let mut short = session("short", "Short", start, Some(start + 9 * MINUTE));
    short.worlds = vec![world("Studio", short.start_ms, short.end_ms)];
    save_sessions(&db, std::slice::from_ref(&short));
    assert_eq!(world_hint(&db, "Unknown", NOW).unwrap(), None);
    assert_eq!(world_hint(&db, "Studio", NOW).unwrap(), None);
    let mut long = session("oc", "OC", NOW - 10 * MINUTE, Some(NOW));
    long.worlds = vec![world("Studio", long.start_ms, long.end_ms)];
    save_sessions(&db, &[short, long]);
    assert_eq!(
        world_hint(&db, "Studio", NOW).unwrap(),
        Some(("oc".into(), "OC".into(), 10 * MINUTE))
    );
}

fn snapshot(db: &Db, avatar: &str, at: i64, values: &[(&str, f64)]) {
    let raw = serde_json::json!({
        "animationParameters": values.iter().map(|(name, value)| {
            serde_json::json!({ "name": name, "value": value })
        }).collect::<Vec<_>>()
    });
    record_snapshot(db, avatar, at, raw.to_string().as_bytes()).unwrap();
}

#[test]
fn own_mix_found() {
    let db = Db::open_in_memory().unwrap();
    save_sessions(&db, &[session("oc", "OC", 100, Some(600))]);
    save_look_from_values(&db, "oc", "Saved", &[("Hat".into(), 1.0)], 90).unwrap();
    snapshot(&db, "oc", 90, &[("Hat", 0.0), ("Coat", 1.0)]);
    snapshot(&db, "oc", 180, &[("Hat", 1.0), ("Coat", 1.0)]);
    snapshot(&db, "oc", 220, &[("Coat", 1.0), ("Hat", 0.0)]);
    snapshot(&db, "oc", 250, &[("Hat", 0.0), ("Coat", 2.0)]);
    snapshot(&db, "oc", 400, &[("Hat", 0.0), ("Coat", 3.0)]);
    snapshot(&db, "oc", 580, &[("Hat", 0.0), ("Coat", 4.0)]);
    snapshot(&db, "oc", 700, &[("Hat", 0.0), ("Coat", 5.0)]);
    assert_eq!(
        own_mix_candidates(&db, "oc", 100).unwrap(),
        [
            vec![("Coat".into(), 3.0), ("Hat".into(), 0.0)],
            vec![("Coat".into(), 2.0), ("Hat".into(), 0.0)],
            vec![("Coat".into(), 1.0), ("Hat".into(), 0.0)],
        ]
    );
}

fn recording_twin(db: &Db) {
    set_family_field(db, "rec", "parent_id", Some("oc")).unwrap();
    set_family_field(db, "rec", "relation", Some("recording twin of")).unwrap();
}

#[test]
fn twin_both_ways() {
    let db = Db::open_in_memory().unwrap();
    recording_twin(&db);
    set_family_field(&db, "clone", "parent_id", Some("oc")).unwrap();
    set_family_field(&db, "clone", "relation", Some("clone of")).unwrap();
    assert_eq!(
        twin_of(&db, "rec").unwrap(),
        Some(("oc".into(), "main".into()))
    );
    assert_eq!(
        twin_of(&db, "oc").unwrap(),
        Some(("rec".into(), "recording twin".into()))
    );
    assert_eq!(twin_of(&db, "clone").unwrap(), None);
}

#[test]
fn diff_lists_param_and_value_changes() {
    let db = Db::open_in_memory().unwrap();
    for (id, only) in [("oc", "LeftOnly"), ("rec", "RightOnly")] {
        store_params(
            &db,
            &OscAvatar {
                id: id.into(),
                name: id.into(),
                params: vec![(only.into(), "Bool".into()), ("Hat".into(), "Float".into())],
            },
            10,
        )
        .unwrap();
    }
    snapshot(&db, "oc", 10, &[("Hat", 0.0)]);
    snapshot(&db, "oc", 20, &[("Hat", 1.0)]);
    snapshot(&db, "rec", 20, &[("Hat", 2.0)]);
    recording_twin(&db);
    db.conn
        .execute_batch(
            "INSERT INTO avatar (id, server_version, release_status) VALUES
         ('oc', 2, 'private'), ('rec', 3, 'private');",
        )
        .unwrap();
    let diff = diff_avatars(&db, "oc", "rec").unwrap();
    assert_eq!((diff.left.as_str(), diff.right.as_str()), ("oc", "rec"));
    assert_eq!(diff.params_only_left, ["LeftOnly"]);
    assert_eq!(diff.params_only_right, ["RightOnly"]);
    assert_eq!(diff.values_changed, [("Hat".into(), 1.0, 2.0)]);
    assert_eq!(
        diff.server,
        [("server_version".into(), "2".into(), "3".into())]
    );
    assert!(diff
        .family
        .contains(&("relation".into(), String::new(), "recording twin of".into())));
}

#[test]
fn ai_bundle_private() {
    let db = Db::open_in_memory().unwrap();
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    fs::create_dir_all(dir.path().join("OSC/usr_owner/Avatars")).unwrap();
    fs::write(dir.path().join("output_log_2026-12-03_06-00-00.txt"), concat!(
        "2026.12.03 06:00:01 Log - [Authentication] Performing post login checks for Owner (usr_owner)\n",
        "2026.12.03 06:00:02 Log - [Behaviour] Switching Other to avatar OtherAvatar\n",
        "2026.12.03 06:00:03 Log - [Behaviour] OnPlayerJoined Friend (usr_friend)\n",
        "2026.12.03 06:00:04 Log - [Behaviour] Entering Room: Studio\n",
    )).unwrap();
    recording_twin(&db);
    set_family_field(&db, "oc", "base", Some("TS-OC-3.x")).unwrap();
    db.conn
        .execute(
            "INSERT INTO meta VALUES ('family_releases:oc', ?1)",
            [r#"{"3.6.5":{"title":"Improved sleeves"}}"#],
        )
        .unwrap();
    snapshot(&db, "oc", 100, &[("Hat", 1.0)]);
    snapshot(&db, "rec", 100, &[("Hat", 2.0)]);
    let paths = VrchatPaths::discover(dir.path()).unwrap();
    let ctx = capture_context(&db, Some(&paths), Some("oc"), NOW).unwrap();
    create_note(&db, Some("oc"), "bug", "Fix clipping", &ctx, NOW).unwrap();
    let done = create_note(&db, Some("oc"), "idea", "Old closed note", &ctx, NOW).unwrap();
    set_note_status(&db, done, true, None).unwrap();
    create_note(&db, Some("rec"), "idea", "Other avatar note", &ctx, NOW).unwrap();
    let bundle = ai_bundle_markdown(&db, "oc").unwrap();
    for expected in [
        "Fix clipping",
        "Entering Room: Studio",
        "TS-OC-3.x base",
        "3.6.5",
        "Improved sleeves",
        "rec",
        "Hat",
    ] {
        assert!(
            bundle.contains(expected),
            "missing {expected:?} in {bundle}"
        );
    }
    for private in [
        "OtherAvatar",
        "Friend",
        "usr_friend",
        "Old closed note",
        "Other avatar note",
    ] {
        assert!(
            !bundle.contains(private),
            "unexpected {private:?} in {bundle}"
        );
    }
}
