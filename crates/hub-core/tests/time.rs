use chrono::FixedOffset;
use hub_core::time::{parse_log_ts, parse_log_ts_local};

#[test]
fn parses_fixed() {
    let offset = FixedOffset::west_opt(7 * 3600).unwrap();
    assert_eq!(
        parse_log_ts("2026.12.03 06:47:07", offset),
        Some(1796305627000)
    );
}

#[test]
fn rejects_garbage() {
    let offset = FixedOffset::west_opt(7 * 3600).unwrap();
    assert_eq!(parse_log_ts("  at ÎÍÌ.OnLeftRoom ()", offset), None);
}

#[test]
fn local_never_panics() {
    assert!(parse_log_ts_local("2026.11.01 01:30:00").is_some());
}
