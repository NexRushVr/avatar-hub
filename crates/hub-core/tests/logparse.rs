use chrono::FixedOffset;
use hub_core::logparse::{event_ts, is_other_player_avatar_line, LogEvent, LogParser};
use hub_core::time::parse_log_ts;

const DEC_02: &[u8] = include_bytes!("fixtures/logs/output_log_2026-12-02_06-32-33.txt");
const DEC_03_EARLY: &[u8] = include_bytes!("fixtures/logs/output_log_2026-12-03_06-28-11.txt");
const DEC_03_LATE: &[u8] = include_bytes!("fixtures/logs/output_log_2026-12-03_06-46-47.txt");
const SWITCH: &str =
    "2026.12.03 07:21:43 Debug      -  [Behaviour] Switching Tester to avatar Light Lime Sample FT";
const OTHER_SWITCH: &str =
    "2026.12.02 06:54:13 Debug      -  [Behaviour] Switching Player4 to avatar Some Avatar 0";

fn fixture_line(fixture: &[u8], line_number: usize) -> &str {
    std::str::from_utf8(fixture)
        .unwrap()
        .lines()
        .nth(line_number - 1)
        .unwrap()
}

fn offset() -> FixedOffset {
    FixedOffset::west_opt(7 * 3600).unwrap()
}

fn logged_in_parser() -> LogParser {
    let mut parser = LogParser::new(offset());
    assert!(matches!(
        parser.parse(fixture_line(DEC_03_LATE, 4)),
        Some(LogEvent::LoggedIn { .. })
    ));
    parser
}

#[test]
fn parses_switch() {
    let mut parser = logged_in_parser();
    let expected = Some(LogEvent::Switch {
        ts: parse_log_ts("2026.12.03 07:21:43", offset()).unwrap(),
        name_raw: "Light Lime Sample FT".into(),
    });
    assert_eq!(parser.parse(SWITCH), expected);
    assert_eq!(parser.parse(&format!("{SWITCH}\r")), expected);
}

#[test]
fn switch_before_login_dropped() {
    assert_eq!(LogParser::new(offset()).parse(SWITCH), None);
    assert!(is_other_player_avatar_line(SWITCH, None));
}

#[test]
fn switches_require_one_delimiter_and_the_current_login_name() {
    let mut parser = logged_in_parser();
    for line in [
        format!("{SWITCH} to avatar Private"),
        SWITCH.replace("Tester", "Tester to avatar"),
        SWITCH.replace("Tester", "tester"),
        SWITCH.replace("Tester", "Tester "),
        SWITCH.replace("Tester", "Tester2"),
    ] {
        assert_eq!(parser.parse(&line), None);
        assert!(is_other_player_avatar_line(&line, parser.own_name()));
    }
    parser.parse("2026.12.03 07:21:42 Log - post login checks for Tester2 (usr_other)");
    assert_eq!(parser.parse(SWITCH), None);
    assert!(matches!(
        parser.parse(&SWITCH.replace("Tester", "Tester2")),
        Some(LogEvent::Switch { .. })
    ));
}

#[test]
fn keeps_lookalike_dots() {
    assert!(matches!(
        logged_in_parser().parse(fixture_line(DEC_03_LATE, 11)),
        Some(LogEvent::Switch { name_raw, .. }) if name_raw == "TS-OC-3\u{2024}5\u{2024}4"
    ));
}

#[test]
fn parses_login() {
    let mut parser = LogParser::new(offset());
    let event = parser.parse(fixture_line(DEC_03_LATE, 4)).unwrap();
    let ts = parse_log_ts("2026.12.03 06:46:54", offset()).unwrap();
    assert_eq!(event_ts(&event), ts);
    assert_eq!(
        event,
        LogEvent::LoggedIn {
            ts,
            display_name: "Tester".into(),
            user_id: "usr_00000013-0000-0000-0000-000000000000".into(),
        }
    );
    assert_eq!(parser.own_name(), Some("Tester"));
}

#[test]
fn parses_load_save_room_join_quit_port() {
    let mut parser = LogParser::new(offset());
    assert!(matches!(
        parser.parse(fixture_line(DEC_03_LATE, 12)),
        Some(LogEvent::LoadAvatarData { avatar_id, .. })
            if avatar_id == "avtr_00000006-0000-0000-0000-000000000000"
    ));
    assert!(matches!(
        parser.parse(fixture_line(DEC_03_LATE, 14)),
        Some(LogEvent::SaveAvatarData { avatar_id, .. })
            if avatar_id == "avtr_00000006-0000-0000-0000-000000000000"
    ));
    assert!(matches!(
        parser.parse(fixture_line(DEC_03_LATE, 8)),
        Some(LogEvent::EnteringRoom { world_name, .. }) if world_name == "Test Home ⁄ Studio"
    ));
    assert!(matches!(
        parser.parse(fixture_line(DEC_03_LATE, 9)),
        Some(LogEvent::Joining { world_id, .. }) if world_id == "wrld_00000015-0000-0000-0000-000000000000"
    ));
    assert!(matches!(
        parser.parse(fixture_line(DEC_03_LATE, 16)),
        Some(LogEvent::LeftRoom { .. })
    ));
    assert!(matches!(
        parser.parse(fixture_line(DEC_03_LATE, 60)),
        Some(LogEvent::Quit { .. })
    ));
    assert!(matches!(
        parser.parse(fixture_line(DEC_03_LATE, 3)),
        Some(LogEvent::OscQueryPort { port: 51003, .. })
    ));
}

#[test]
fn other_players_dropped() {
    let mut parser = logged_in_parser();
    assert_eq!(parser.parse(OTHER_SWITCH), None);
    for line in [
        OTHER_SWITCH,
        fixture_line(DEC_02, 34),
        fixture_line(DEC_02, 5),
    ] {
        assert!(
            is_other_player_avatar_line(line, parser.own_name()),
            "{line}"
        );
    }
    for line in [
        fixture_line(DEC_02, 11),
        fixture_line(DEC_02, 12),
        fixture_line(DEC_02, 9),
        SWITCH,
    ] {
        assert!(
            !is_other_player_avatar_line(line, parser.own_name()),
            "{line}"
        );
    }
}

#[test]
fn no_other_names_in_events() {
    for fixture in [DEC_02, DEC_03_EARLY, DEC_03_LATE] {
        let mut parser = LogParser::new(offset());
        for line in String::from_utf8_lossy(fixture).lines() {
            if let Some(event) = parser.parse(line) {
                let debug = format!("{event:?}");
                assert!(
                    !debug.contains("Player") && !debug.contains("Some Avatar"),
                    "{debug}"
                );
            }
        }
    }
}

#[test]
fn ignores_noise() {
    let mut parser = logged_in_parser();
    let garbled = String::from_utf8_lossy(b"2026.12.02 06:54:13 Debug      -  \xff\x80");
    for line in [
        fixture_line(DEC_02, 34),
        fixture_line(DEC_02, 6),
        fixture_line(DEC_02, 5),
        "  at ÎÍÌ.OnLeftRoom () [0x00000]",
        &garbled,
    ] {
        assert_eq!(parser.parse(line), None, "{line}");
    }
}

#[test]
fn whole_fixture_never_panics() {
    for (fixture, own_switches, other_switches) in
        [(DEC_02, 12, 4), (DEC_03_EARLY, 5, 0), (DEC_03_LATE, 9, 4)]
    {
        let mut parser = LogParser::new(offset());
        let mut switches = 0;
        let mut dropped = 0;
        for line in String::from_utf8_lossy(fixture).lines() {
            let event = parser.parse(line);
            if line.contains("[Behaviour] Switching Player") {
                assert_eq!(event, None, "{line}");
                dropped += 1;
            }
            if matches!(event, Some(LogEvent::Switch { .. })) {
                switches += 1;
            }
        }
        assert_eq!(switches, own_switches);
        assert_eq!(dropped, other_switches);
    }
}

#[test]
fn download_manager_avatar_lines_dropped() {
    // Download messages can carry other players'
    // avatar names without an avtr_ id.
    let parser = logged_in_parser();
    for line in [
        "2026.12.03 07:05:26 Debug      -  [AssetBundleDownloadManager] [12] Unpacking Avatar (Some Avatar by Someone)",
        "2026.12.03 07:05:26 Debug      -  [AssetBundleDownloadManager] Starting download of Avatar @ 41 MB, 3 still queued.",
        "2026.12.03 07:05:26 Debug      -  [AssetBundleDownloadManager] Download for avatar (Worn:1 Dist:2.5) (41.0 MB) started 3 seconds ago",
        "2026.12.03 07:05:26 Debug      -  [AssetBundleDownloadManager] Starting download of AvatarPart @ 1 MB, 0 still queued.",
    ] {
        assert!(is_other_player_avatar_line(line, parser.own_name()), "{line}");
    }
}
