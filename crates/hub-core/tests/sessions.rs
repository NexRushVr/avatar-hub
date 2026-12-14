use chrono::FixedOffset;
use hub_core::logparse::{event_ts, LogEvent, LogParser};
use hub_core::names::{AvatarNameIndex, NameMatch};
use hub_core::sessions::{
    EndKind, IdLookup, IdSource, LiveIds, Session, SessionBuilder, WorldStint,
};
use hub_core::time::parse_log_ts;

use EndKind::{EndOfLog, Open, Quit, Switch};
use IdSource::{Live, LoadLine, SameSession, Unmatched};

const DEC_02: &str = include_str!("fixtures/logs/output_log_2026-12-02_06-32-33.txt");
const DEC_03_0628: &str = include_str!("fixtures/logs/output_log_2026-12-03_06-28-11.txt");
const DEC_03_0646: &str = include_str!("fixtures/logs/output_log_2026-12-03_06-46-47.txt");
const HOME: &str = "Test Home ⁄ Studio";
const HOME_ID: &str = "wrld_00000015-0000-0000-0000-000000000000";
const CLUB: &str = "Test Club 4\u{2024}0";
const CLUB_ID: &str = "wrld_00000014-0000-0000-0000-000000000000";

#[derive(Default)]
struct FakeIds {
    live: Option<&'static str>,
    index: AvatarNameIndex,
}

impl FakeIds {
    fn fixture() -> Self {
        let mut ids = Self::default();
        for (name, id) in [
            ("TS-OC-Sample", "avtr_00000007-0000-0000-0000-000000000000"),
            (
                "TS-OC-XY-FaceTest",
                "avtr_00000009-0000-0000-0000-000000000000",
            ),
            ("TS-OC-XY", "avtr_00000005-0000-0000-0000-000000000000"),
            (
                "TS-Robot1-Recording",
                "avtr_00000004-0000-0000-0000-000000000000",
            ),
            ("TS-OC-3.5.4", "avtr_00000006-0000-0000-0000-000000000000"),
            (
                "Light Lime Sample FT",
                "avtr_00000003-0000-0000-0000-000000000000",
            ),
            (
                "TS-OC-3.5.4-Light",
                "avtr_00000001-0000-0000-0000-000000000000",
            ),
        ] {
            ids.index.add(name, id);
        }
        ids
    }
}

impl IdLookup for FakeIds {
    fn live_id(&mut self, _switch_ts: i64) -> Option<String> {
        self.live.map(str::to_owned)
    }

    fn by_name(&self, name_raw: &str) -> NameMatch {
        self.index.lookup(name_raw)
    }
}

fn offset() -> FixedOffset {
    FixedOffset::west_opt(7 * 3600).unwrap()
}

fn time(day: u8, hhmmss: &str) -> i64 {
    parse_log_ts(&format!("2026.12.{day:02} {hhmmss}"), offset()).unwrap()
}

fn feed_fixture(log: &str, ids: &mut FakeIds) -> (SessionBuilder, i64) {
    let mut parser = LogParser::new(offset());
    let mut builder = SessionBuilder::new();
    let mut last_ts = None;
    for event in log.lines().filter_map(|line| parser.parse(line)) {
        last_ts = Some(event_ts(&event));
        builder.feed(&event, ids);
    }
    (builder, last_ts.unwrap())
}

fn fixture_sessions(log: &str) -> Vec<Session> {
    let mut ids = FakeIds::fixture();
    let (mut builder, last_ts) = feed_fixture(log, &mut ids);
    builder.finish(last_ts, &mut ids);
    builder.sessions()
}

fn assert_sessions(
    sessions: &[Session],
    day: u8,
    expected: &[(&str, &str, EndKind, &str, IdSource)],
) {
    let actual: Vec<_> = sessions
        .iter()
        .map(|s| {
            let (prefix, _) = s.avatar_id.as_deref().unwrap().split_once('-').unwrap();
            (s.start_ms, s.end_ms, s.end_kind, prefix, s.id_source)
        })
        .collect();
    let expected: Vec<_> = expected
        .iter()
        .map(|&(start, end, kind, id, source)| {
            (time(day, start), Some(time(day, end)), kind, id, source)
        })
        .collect();
    assert_eq!(actual, expected);
}

fn assert_worlds(worlds: &[WorldStint], day: u8, expected: &[(&str, &str, &str, &str)]) {
    let actual: Vec<_> = worlds
        .iter()
        .map(|w| {
            (
                w.start_ms,
                w.end_ms,
                w.world_name.as_deref(),
                w.world_id.as_deref(),
            )
        })
        .collect();
    let expected: Vec<_> = expected
        .iter()
        .map(|&(start, end, name, id)| {
            (time(day, start), Some(time(day, end)), Some(name), Some(id))
        })
        .collect();
    assert_eq!(actual, expected);
}

#[test]
fn fixture_12_02() {
    let sessions = fixture_sessions(DEC_02);
    assert_sessions(
        &sessions,
        2,
        &[
            ("06:33:02", "06:41:08", Switch, "avtr_00000007", LoadLine),
            ("06:41:08", "06:42:59", Switch, "avtr_00000009", LoadLine),
            ("06:42:59", "06:58:05", Switch, "avtr_00000005", LoadLine),
            ("06:58:05", "07:35:06", Switch, "avtr_00000009", SameSession),
            ("07:35:06", "07:38:41", Switch, "avtr_00000004", LoadLine),
            ("07:38:41", "08:04:26", Quit, "avtr_00000009", SameSession),
        ],
    );
    assert_worlds(
        &sessions[2].worlds,
        2,
        &[
            ("06:42:59", "06:53:45", HOME, HOME_ID),
            ("06:53:46", "06:58:05", CLUB, CLUB_ID),
        ],
    );
}

#[test]
fn fixture_12_03_0628() {
    assert_sessions(
        &fixture_sessions(DEC_03_0628),
        3,
        &[
            ("06:28:30", "06:29:43", Switch, "avtr_00000009", LoadLine),
            ("06:29:43", "06:32:07", Switch, "avtr_00000006", LoadLine),
            ("06:32:07", "06:32:15", Switch, "avtr_00000009", SameSession),
            ("06:32:15", "06:39:55", Quit, "avtr_00000006", SameSession),
        ],
    );
}

#[test]
fn fixture_12_03_0646() {
    let sessions = fixture_sessions(DEC_03_0646);
    assert_sessions(
        &sessions,
        3,
        &[
            ("06:47:07", "07:21:43", Switch, "avtr_00000006", LoadLine),
            ("07:21:43", "07:23:07", Switch, "avtr_00000003", LoadLine),
            ("07:23:07", "07:27:51", Switch, "avtr_00000006", SameSession),
            ("07:27:51", "07:32:22", Switch, "avtr_00000001", LoadLine),
            ("07:32:22", "08:17:15", Quit, "avtr_00000006", SameSession),
        ],
    );
    assert_worlds(
        &sessions[0].worlds,
        3,
        &[
            ("06:47:07", "06:51:57", HOME, HOME_ID),
            ("06:51:58", "06:54:55", CLUB, CLUB_ID),
            ("06:54:56", "07:21:43", CLUB, CLUB_ID),
        ],
    );
    assert_worlds(
        &sessions[4].worlds,
        3,
        &[("07:32:22", "08:17:15", HOME, HOME_ID)],
    );
}

#[test]
fn live_id_wins_over_name_match() {
    for expected in [Live, LoadLine] {
        let mut builder = SessionBuilder::new();
        let mut ids = FakeIds {
            live: Some("avtr_live"),
            ..FakeIds::default()
        };
        ids.index.add("Deer", "avtr_by_name");
        builder.feed(
            &LogEvent::Switch {
                ts: 0,
                name_raw: "Deer".into(),
            },
            &mut ids,
        );
        if expected == LoadLine {
            builder.feed(
                &LogEvent::LoadAvatarData {
                    ts: 3_000,
                    avatar_id: "avtr_live".into(),
                },
                &mut ids,
            );
        }
        builder.finish(3_000, &mut ids);
        let sessions = builder.sessions();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].avatar_id.as_deref(), Some("avtr_live"));
        assert_eq!(sessions[0].id_source, expected);
    }
}

#[test]
fn slow_download_resolves_by_load_line() {
    let mut builder = SessionBuilder::new();
    let mut ids = FakeIds::default();
    ids.index.add("TestOptimized", "avtr_name_match");
    builder.feed(
        &LogEvent::Switch {
            ts: time(4, "00:31:41"),
            name_raw: "TestOptimized".into(),
        },
        &mut ids,
    );
    builder.feed(
        &LogEvent::LoadAvatarData {
            ts: time(4, "00:31:57"),
            avatar_id: "avtr_download".into(),
        },
        &mut ids,
    );

    let sessions = builder.sessions();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].id_source, LoadLine);
    assert_eq!(sessions[0].avatar_id.as_deref(), Some("avtr_download"));
}

#[test]
fn load_line_overrides_live() {
    let mut ids = FakeIds {
        live: Some("avtr_wrong"),
        ..FakeIds::fixture()
    };
    let (mut builder, last_ts) = feed_fixture(DEC_03_0628, &mut ids);
    builder.finish(last_ts, &mut ids);
    let sessions = builder.sessions();
    assert_eq!(
        sessions[0].avatar_id.as_deref(),
        Some("avtr_00000009-0000-0000-0000-000000000000")
    );
    assert_eq!(sessions[0].id_source, LoadLine);
    assert_eq!(sessions[2].start_ms, time(3, "06:32:07"));
    assert_eq!(
        sessions[2].avatar_id.as_deref(),
        Some("avtr_00000009-0000-0000-0000-000000000000")
    );
    assert_eq!(sessions[2].id_source, SameSession);
}

#[test]
fn live_disagrees_with_same_session_keeps_log() {
    let mut builder = SessionBuilder::new();
    let mut ids = FakeIds::default();
    for (ts, name, avatar_id) in [(0, "Deer 1․2", "avtr_deer"), (20_000, "Fox", "avtr_fox")] {
        builder.feed(
            &LogEvent::Switch {
                ts,
                name_raw: name.into(),
            },
            &mut ids,
        );
        builder.feed(
            &LogEvent::LoadAvatarData {
                ts: ts + 1_000,
                avatar_id: avatar_id.into(),
            },
            &mut ids,
        );
    }

    ids.live = Some("avtr_fox");
    builder.feed(
        &LogEvent::Switch {
            ts: 40_000,
            name_raw: "Deer 1.2".into(),
        },
        &mut ids,
    );
    builder.finish(51_000, &mut ids);
    let sessions = builder.sessions();
    assert_eq!(sessions.len(), 3);
    assert_eq!(sessions[2].avatar_id.as_deref(), Some("avtr_deer"));
    assert_eq!(sessions[2].id_source, SameSession);
}

#[test]
fn ignores_other_players() {
    assert!(DEC_02.contains("Switching Player4 to avatar "));
    let sessions = fixture_sessions(DEC_02);
    assert_eq!(sessions.len(), 6);
    assert!(sessions.iter().all(|s| !s.name_raw.contains("Some Avatar")));
}

#[test]
fn stale_switch_never_live() {
    let index = AvatarNameIndex::new();
    let switch_ts = 1_000;
    let mut ids = LiveIds {
        port: Some(1),
        now_ms: Box::new(|| switch_ts + 60_000),
        index: &index,
    };
    assert_eq!(ids.live_id(switch_ts), None);
    ids.port = None;
    ids.now_ms = Box::new(|| switch_ts);
    assert_eq!(ids.live_id(switch_ts), None);
}

#[test]
fn duplicate_name_unmatched() {
    let mut ids = FakeIds::default();
    ids.index.add("Deer", "avtr_first");
    ids.index.add("Deer", "avtr_second");
    let mut builder = SessionBuilder::new();
    builder.feed(
        &LogEvent::Switch {
            ts: 0,
            name_raw: "Deer".into(),
        },
        &mut ids,
    );
    builder.finish(12_000, &mut ids);
    let sessions = builder.sessions();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].id_source, Unmatched);
    assert_eq!(sessions[0].avatar_id, None);
    assert_eq!(sessions[0].candidates, ["avtr_first", "avtr_second"]);
}

#[test]
fn crash_without_quit() {
    let last_ts = time(3, "07:32:22");
    let mut lines: Vec<_> = DEC_03_0646
        .lines()
        .take_while(|line| !line.starts_with("2026.12.03 07:32:22"))
        .collect();
    lines.push(
        DEC_03_0646
            .lines()
            .find(|line| line.starts_with("2026.12.03 07:32:22"))
            .unwrap(),
    );
    let mut ids = FakeIds::fixture();
    let (mut builder, last_event_ts) = feed_fixture(&lines.join("\n"), &mut ids);
    assert_eq!(last_event_ts, last_ts);
    builder.finish(last_event_ts, &mut ids);
    let sessions = builder.sessions();
    let last = sessions.last().unwrap();
    assert_eq!(last.start_ms, last_ts);
    assert_eq!(last.end_kind, EndOfLog);
    assert_eq!(last.end_ms, Some(last_ts));
}

#[test]
fn open_session() {
    let log = DEC_03_0628.split_once("2026.12.03 06:29:43").unwrap().0;
    let (builder, _) = feed_fixture(log, &mut FakeIds::fixture());
    let sessions = builder.sessions();
    let last = sessions.last().unwrap();
    assert_eq!(last.end_kind, Open);
    assert_eq!(last.end_ms, None);
}
