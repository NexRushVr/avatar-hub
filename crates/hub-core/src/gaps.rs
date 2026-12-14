use rusqlite::{params, Connection};

use crate::db::Db;
use crate::{Error, Result};

pub(crate) const BEAT_GRACE_MS: i64 = 120_000;
const EVIDENCE_WINDOW_MS: i64 = 30 * 60_000;

pub fn start_run(db: &Db, now_ms: i64) -> Result<i64> {
    Ok(db.conn.query_row(
        "INSERT INTO logger_run (started_ms, last_beat_ms) VALUES (?1, ?1) RETURNING id",
        [now_ms],
        |row| row.get(0),
    )?)
}

pub fn beat(db: &Db, run_id: i64, now_ms: i64) -> Result<()> {
    db.conn.execute(
        "UPDATE logger_run SET last_beat_ms = max(last_beat_ms, ?2) WHERE id = ?1",
        params![run_id, now_ms],
    )?;
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
pub struct Gap {
    pub from_ms: i64,
    pub to_ms: i64,
    pub recovered: bool,
}

type TimeRange = (i64, i64);

pub fn find_gaps(db: &Db, evidence_ms: &[i64]) -> Result<Vec<Gap>> {
    let tx = db.conn.unchecked_transaction()?;
    let gaps = gaps_with_evidence(&tx, evidence_ms)?;
    tx.commit()?;
    Ok(gaps)
}

/// Saved settings timestamps are game activity evidence already in the database.
pub(crate) fn recorded_gaps(conn: &Connection) -> Result<Vec<Gap>> {
    let mut query = conn.prepare_cached("SELECT DISTINCT taken_ms FROM settings_snapshot")?;
    let evidence = query
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    gaps_with_evidence(conn, &evidence)
}

fn gaps_with_evidence(conn: &Connection, evidence_ms: &[i64]) -> Result<Vec<Gap>> {
    let game = read_ranges(
        conn,
        "SELECT first_ts_ms, last_ts_ms FROM log_file
         WHERE first_ts_ms IS NOT NULL AND last_ts_ms IS NOT NULL",
        0,
    )?;
    let logger = read_ranges(
        conn,
        "SELECT started_ms, last_beat_ms FROM logger_run",
        BEAT_GRACE_MS,
    )?;

    let mut gaps = Vec::new();
    for range in &game {
        append_recovered_gaps(&mut gaps, *range, &logger);
    }

    let mut evidence = evidence_ms.to_vec();
    evidence.sort_unstable();
    for ts in evidence {
        if covers(&game, ts) || covers(&logger, ts) {
            continue;
        }
        if let Some(previous) = gaps
            .last_mut()
            .filter(|gap| !gap.recovered && ts.saturating_sub(gap.to_ms) <= EVIDENCE_WINDOW_MS)
        {
            previous.to_ms = ts;
        } else {
            gaps.push(Gap {
                from_ms: ts,
                to_ms: ts,
                recovered: false,
            });
        }
    }
    gaps.sort_by_key(|gap| (gap.from_ms, gap.to_ms));
    Ok(gaps)
}

fn read_ranges(conn: &Connection, sql: &str, grace_ms: i64) -> Result<Vec<TimeRange>> {
    let mut query = conn.prepare(sql)?;
    let mut ranges = query
        .query_map([], |row| {
            let end: i64 = row.get(1)?;
            Ok((row.get(0)?, end.saturating_add(grace_ms)))
        })?
        .collect::<rusqlite::Result<Vec<TimeRange>>>()?;
    ranges.sort_unstable();
    let mut merged: Vec<TimeRange> = Vec::new();
    for (start, end) in ranges {
        if start > end {
            continue;
        }
        if let Some(last) = merged.last_mut().filter(|last| start <= last.1) {
            last.1 = last.1.max(end);
        } else {
            merged.push((start, end));
        }
    }
    Ok(merged)
}

fn covers(ranges: &[TimeRange], ts: i64) -> bool {
    let first = ranges.partition_point(|&(_, end)| end < ts);
    ranges.get(first).is_some_and(|&(start, _)| start <= ts)
}

fn append_recovered_gaps(gaps: &mut Vec<Gap>, (start, end): TimeRange, logger: &[TimeRange]) {
    let mut from_ms = start;
    let first = logger.partition_point(|&(_, logger_end)| logger_end < start);
    for &(logger_start, logger_end) in &logger[first..] {
        if logger_start > end {
            break;
        }
        if from_ms < logger_start {
            gaps.push(Gap {
                from_ms,
                to_ms: logger_start,
                recovered: true,
            });
        }
        if logger_end >= end {
            return;
        }
        from_ms = logger_end;
    }
    gaps.push(Gap {
        from_ms,
        to_ms: end,
        recovered: true,
    });
}

/// Wear time for one avatar: (logged, vrcx, combined).
/// - logged = every closed hub session (all of the hub's own time).
/// - vrcx = VRCX's imported running total.
/// - combined = max(vrcx, hub time before the import) + hub time after the import.
///   Use the larger total for the overlap because VRCX may have missed some sessions.
pub fn combined_wear_ms(db: &Db, avatar_id: &str) -> Result<(i64, i64, i64)> {
    let (pre, post, vrcx): (i64, i64, i64) = db.conn.query_row(
        "WITH t AS (SELECT coalesce((SELECT CAST(value AS INTEGER) FROM meta WHERE key = 'vrcx_import_ms'), 0) AS t)
         SELECT coalesce(sum(CASE WHEN start_ms <= t.t THEN end_ms - start_ms END), 0),
                coalesce(sum(CASE WHEN start_ms > t.t THEN end_ms - start_ms END), 0),
                coalesce((SELECT total_ms FROM vrcx_total WHERE avatar_id = ?1), 0)
         FROM t LEFT JOIN session
           ON avatar_id = ?1 AND end_ms IS NOT NULL AND end_kind <> 'Open'",
        [avatar_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let overflow = || Error::Other("wear total overflowed milliseconds".into());
    let logged = pre.checked_add(post).ok_or_else(overflow)?;
    let combined = vrcx.max(pre).checked_add(post).ok_or_else(overflow)?;
    Ok((logged, vrcx, combined))
}
