use chrono::{FixedOffset, Local, MappedLocalTime, NaiveDateTime, TimeDelta, TimeZone};

const LOG_TIMESTAMP_FORMAT: &str = "%Y.%m.%d %H:%M:%S";

pub fn parse_log_ts(s: &str, offset: FixedOffset) -> Option<i64> {
    let time = NaiveDateTime::parse_from_str(s, LOG_TIMESTAMP_FORMAT).ok()?;
    Some(
        offset
            .from_local_datetime(&time)
            .single()?
            .timestamp_millis(),
    )
}

pub fn parse_log_ts_local(s: &str) -> Option<i64> {
    let time = NaiveDateTime::parse_from_str(s, LOG_TIMESTAMP_FORMAT).ok()?;
    let local = match Local.from_local_datetime(&time) {
        MappedLocalTime::None => {
            Local.from_local_datetime(&time.checked_add_signed(TimeDelta::hours(1))?)
        }
        local => local,
    };
    Some(local.earliest()?.timestamp_millis())
}
