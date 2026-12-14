use std::cmp::Reverse;
use std::collections::BTreeMap;

use chrono::Utc;
use rusqlite::{params, OptionalExtension};

use crate::db::Db;
use crate::gaps::{combined_wear_ms, recorded_gaps, Gap};
use crate::names::normalize_name;
use crate::queries::{AVATAR_ROWS, DAY_MS};
use crate::Result;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Period {
    Week,
    Month,
    AllTime,
}

impl Period {
    fn start_ms(self, now_ms: i64) -> i64 {
        match self {
            Self::Week => now_ms.saturating_sub(7 * DAY_MS),
            Self::Month => now_ms.saturating_sub(30 * DAY_MS),
            Self::AllTime => i64::MIN,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct AvatarTotal {
    pub avatar_id: Option<String>,
    pub name: String,
    pub ms: i64,
    pub sessions: u32,
}

type Totals = BTreeMap<(Option<String>, String), (i64, u32)>;
type WorldTotal = (String, Vec<AvatarTotal>, i64);

// All dated queries use the intersection with the requested half-open period.
const RANGED_SESSIONS: &str = "ranged_sessions AS (
    SELECT log_file_id, start_ms, end_ms, end_kind, avatar_id, name_raw,
           max(start_ms, ?2) AS from_ms, min(coalesce(end_ms, ?4), ?3) AS to_ms
    FROM session
    WHERE (?1 IS NULL OR avatar_id = ?1)
      AND min(coalesce(end_ms, ?4), ?3) > max(start_ms, ?2)
)";

pub fn top_avatars(db: &Db, p: Period, now_ms: i64, limit: usize) -> Result<Vec<AvatarTotal>> {
    let tx = db.conn.unchecked_transaction()?;
    let mut totals = read_totals(
        db,
        &format!(
            "{AVATAR_ROWS}, {RANGED_SESSIONS}
             SELECT s.avatar_id, coalesce(a.name, s.name_raw), sum(s.to_ms - s.from_ms), count(*)
             FROM ranged_sessions s LEFT JOIN avatar_rows a ON a.id = s.avatar_id
             WHERE NOT ?5 OR s.end_kind <> 'Open'
             GROUP BY s.avatar_id, coalesce(a.name, s.name_raw)"
        ),
        params![
            None::<&str>,
            p.start_ms(now_ms),
            now_ms,
            now_ms,
            p == Period::AllTime
        ],
    )?;
    if p == Period::AllTime {
        let mut query = tx.prepare_cached(&format!(
            "{AVATAR_ROWS}
             SELECT a.id, a.name FROM avatar_rows a JOIN vrcx_total v ON v.avatar_id = a.id
             WHERE v.total_ms > 0"
        ))?;
        let imported = query.query_map([None::<&str>], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        for row in imported {
            let (id, name) = row?;
            let name = avatar_name(Some(&id), &name);
            totals.entry((Some(id), name)).or_default();
        }
        for ((id, _), (ms, _)) in &mut totals {
            if let Some(id) = id {
                *ms = combined_wear_ms(db, id)?.2;
            }
        }
        totals.retain(|_, (ms, _)| *ms > 0);
    }
    tx.commit()?;
    let mut ranked = rank(totals);
    ranked.truncate(limit);
    Ok(ranked)
}

pub fn top_versions(db: &Db, avatar_id: &str, p: Period, now_ms: i64) -> Result<Vec<AvatarTotal>> {
    let totals = read_totals(
        db,
        &format!(
            "WITH {RANGED_SESSIONS}
             SELECT avatar_id, name_raw, sum(to_ms - from_ms), count(*)
             FROM ranged_sessions GROUP BY avatar_id, name_raw"
        ),
        params![avatar_id, p.start_ms(now_ms), now_ms, now_ms],
    )?;
    Ok(rank(totals))
}

fn read_totals(db: &Db, sql: &str, params: impl rusqlite::Params) -> Result<Totals> {
    let mut query = db.conn.prepare_cached(sql)?;
    let mut rows = query.query(params)?;
    let mut totals = Totals::new();
    while let Some(row) = rows.next()? {
        add_total(
            &mut totals,
            row.get(0)?,
            row.get(1)?,
            row.get(2)?,
            row.get(3)?,
        );
    }
    Ok(totals)
}

fn avatar_name(id: Option<&str>, name: &str) -> String {
    let name = normalize_name(name);
    if name.is_empty() {
        return id.unwrap_or_default().to_owned();
    }
    name
}

fn add_total(totals: &mut Totals, id: Option<String>, name: String, ms: i64, sessions: u32) {
    let name = avatar_name(id.as_deref(), &name);
    let total = totals.entry((id, name)).or_default();
    total.0 += ms;
    total.1 += sessions;
}

fn rank(totals: Totals) -> Vec<AvatarTotal> {
    let mut ranked: Vec<_> = totals
        .into_iter()
        .map(|((avatar_id, name), (ms, sessions))| AvatarTotal {
            avatar_id,
            name,
            ms,
            sessions,
        })
        .collect();
    ranked.sort_unstable_by(|a, b| {
        b.ms.cmp(&a.ms)
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.avatar_id.cmp(&b.avatar_id))
    });
    ranked
}

pub fn by_world(db: &Db, p: Period, now_ms: i64, limit: usize) -> Result<Vec<WorldTotal>> {
    let mut worlds = world_totals(db, p, now_ms, None)?;
    worlds.sort_by_key(|(_, _, ms)| Reverse(*ms));
    worlds.truncate(limit);
    for (_, top, _) in &mut worlds {
        top.truncate(3);
    }
    Ok(worlds)
}

pub(crate) fn world_totals(
    db: &Db,
    p: Period,
    now_ms: i64,
    world: Option<&str>,
) -> Result<Vec<WorldTotal>> {
    let mut query = db.conn.prepare_cached(&format!(
        "{AVATAR_ROWS}, {RANGED_SESSIONS}, world_intervals AS (
            SELECT w.world_name, s.log_file_id, s.start_ms, s.avatar_id, s.name_raw,
                   max(w.start_ms, s.from_ms) AS start,
                   min(coalesce(w.end_ms, s.to_ms), s.to_ms) AS end
            FROM ranged_sessions s JOIN session_world w
              ON w.log_file_id = s.log_file_id AND w.session_start_ms = s.start_ms
            WHERE w.world_name <> '' AND (?5 IS NULL OR w.world_name = ?5)
         ), world_sessions AS (
            SELECT world_name, avatar_id, name_raw, sum(end - start) AS ms
            FROM world_intervals WHERE start < end GROUP BY world_name, log_file_id, start_ms
         )
         SELECT w.world_name, w.avatar_id, coalesce(a.name, w.name_raw), sum(w.ms), count(*)
         FROM world_sessions w LEFT JOIN avatar_rows a ON a.id = w.avatar_id
         GROUP BY w.world_name, w.avatar_id, coalesce(a.name, w.name_raw)"
    ))?;
    let mut rows = query.query(params![
        None::<&str>,
        p.start_ms(now_ms),
        now_ms,
        now_ms,
        world
    ])?;
    let mut totals = BTreeMap::<String, Totals>::new();
    while let Some(row) = rows.next()? {
        add_total(
            totals.entry(row.get(0)?).or_default(),
            row.get(1)?,
            row.get(2)?,
            row.get(3)?,
            row.get(4)?,
        );
    }
    Ok(totals
        .into_iter()
        .map(|(name, avatars)| {
            let ms = avatars.values().map(|(ms, _)| ms).sum();
            (name, rank(avatars), ms)
        })
        .collect())
}

pub fn never_worn(db: &Db) -> Result<Vec<String>> {
    let mut query = db.conn.prepare_cached(
        "SELECT id FROM avatar a WHERE owned = 1
         AND NOT EXISTS (SELECT 1 FROM session WHERE avatar_id = a.id)
         AND NOT EXISTS (SELECT 1 FROM vrcx_total WHERE avatar_id = a.id AND total_ms > 0)
         ORDER BY id",
    )?;
    let ids = query.query_map([], |row| row.get(0))?;
    Ok(ids.collect::<rusqlite::Result<_>>()?)
}

pub fn not_worn_since(db: &Db, days: u32, now_ms: i64) -> Result<Vec<(String, i64)>> {
    let since = now_ms.saturating_sub(i64::from(days) * DAY_MS);
    let mut query = db.conn.prepare_cached(&format!(
        "{AVATAR_ROWS} SELECT id, last_worn_ms FROM avatar_rows
         WHERE listed AND last_worn_ms < ?2 ORDER BY last_worn_ms, id"
    ))?;
    let rows = query.query_map(params![None::<&str>, since], |row| {
        Ok((row.get(0)?, row.get(1)?))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

#[derive(Debug, PartialEq, Eq)]
pub struct Stint {
    pub start_ms: i64,
    pub end_ms: i64,
    pub avatar_id: Option<String>,
    pub name: String,
    pub world: Option<String>,
    pub estimated_end: bool,
}

pub fn timeline(db: &Db, from_ms: i64, to_ms: i64) -> Result<(Vec<Stint>, Vec<Gap>)> {
    if from_ms >= to_ms {
        return Ok((Vec::new(), Vec::new()));
    }
    let tx = db.conn.unchecked_transaction()?;
    let mut gaps = recorded_gaps(&tx)?;
    gaps.retain(|gap| (gap.to_ms > from_ms || gap.from_ms == from_ms) && gap.from_ms < to_ms);
    for gap in &mut gaps {
        gap.from_ms = gap.from_ms.max(from_ms);
        gap.to_ms = gap.to_ms.min(to_ms);
    }
    let mut stints = Vec::new();
    {
        let mut sessions = tx.prepare_cached(&format!(
            "WITH {RANGED_SESSIONS}
             SELECT log_file_id, start_ms, from_ms, to_ms, end_ms, end_kind, avatar_id, name_raw
             FROM ranged_sessions ORDER BY start_ms, log_file_id"
        ))?;
        let mut worlds = tx.prepare_cached(
            "SELECT start_ms, end_ms, coalesce(world_name, world_id) FROM session_world
             WHERE log_file_id = ?1 AND session_start_ms = ?2 ORDER BY start_ms",
        )?;
        let mut rows = sessions.query(params![
            None::<&str>,
            from_ms,
            to_ms,
            Utc::now().timestamp_millis()
        ])?;
        while let Some(row) = rows.next()? {
            let mut start: i64 = row.get(2)?;
            let end: i64 = row.get(3)?;
            let actual_end: Option<i64> = row.get(4)?;
            let estimated = row.get_ref(5)?.as_str().map_err(rusqlite::Error::from)? == "EndOfLog";
            let id: Option<String> = row.get(6)?;
            let name = avatar_name(id.as_deref(), &row.get::<_, String>(7)?);
            let mut push = |start_ms, end_ms, world| {
                if start_ms < end_ms {
                    stints.push(Stint {
                        start_ms,
                        end_ms,
                        avatar_id: id.clone(),
                        name: name.clone(),
                        world,
                        estimated_end: estimated && actual_end == Some(end_ms),
                    });
                }
            };
            let mut world_rows =
                worlds.query(params![row.get::<_, i64>(0)?, row.get::<_, i64>(1)?])?;
            while let Some(world) = world_rows.next()? {
                let world_start: i64 = world.get(0)?;
                let world_end = world.get::<_, Option<i64>>(1)?.unwrap_or(end).min(end);
                let overlap_start = world_start.max(start);
                if overlap_start < world_end {
                    push(start, overlap_start, None);
                    push(overlap_start, world_end, world.get(2)?);
                    start = world_end;
                }
            }
            push(start, end, None);
        }
    }
    tx.commit()?;
    stints.sort_by_key(|s| s.start_ms);
    Ok((stints, gaps))
}

pub fn surprise_pick(db: &Db, candidates: &[String], now_ms: i64, seed: u64) -> Option<String> {
    pick(db, candidates, now_ms, seed).ok().flatten()
}

fn pick(db: &Db, candidates: &[String], now_ms: i64, seed: u64) -> Result<Option<String>> {
    let tx = db.conn.unchecked_transaction()?;
    let mut weights = Vec::with_capacity(candidates.len());
    {
        let mut query = tx.prepare_cached(&format!(
            "{AVATAR_ROWS} SELECT last_worn_ms FROM avatar_rows"
        ))?;
        for id in candidates {
            let last: Option<i64> = query
                .query_row([id], |row| row.get(0))
                .optional()?
                .flatten();
            // Logarithmic weights favor older picks while keeping recent ones in rotation.
            let weight = last.map(|last| {
                let days = now_ms.saturating_sub(last).max(0) / DAY_MS;
                u64::from((days + 1).ilog2()) + 1
            });
            weights.push(weight);
        }
    }
    tx.commit()?;
    let never_worn = weights.iter().flatten().copied().max().unwrap_or(0) + 1;
    let weight_sum: u64 = weights.iter().map(|w| w.unwrap_or(never_worn)).sum();
    if weight_sum == 0 {
        return Ok(None);
    }
    // SplitMix64 finalization keeps sequential seeds from producing sequential picks.
    let mut bits = seed.wrapping_add(0x9e3779b97f4a7c15);
    bits = (bits ^ (bits >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    bits = (bits ^ (bits >> 27)).wrapping_mul(0x94d049bb133111eb);
    let mut pick = (bits ^ (bits >> 31)) % weight_sum;
    for (id, weight) in candidates.iter().zip(weights) {
        let weight = weight.unwrap_or(never_worn);
        if pick < weight {
            return Ok(Some(id.clone()));
        }
        pick -= weight;
    }
    Ok(None)
}
