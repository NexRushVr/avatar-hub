use std::cmp::Reverse;
use std::collections::BTreeMap;

use rusqlite::OptionalExtension;

use crate::db::Db;
use crate::family::family_of;
use crate::looks::{looks_for, matching_look, snapshot_spans, CLOSED_WEAR_SESSIONS};
use crate::snapshots::parse_local_avatar_data;
use crate::stats::{world_totals, Period};
use crate::Result;

type ParamValues = Vec<(String, f64)>;
const WORLD_HINT_MIN_MS: i64 = 10 * 60_000;

pub fn world_hint(db: &Db, world_name: &str, now_ms: i64) -> Result<Option<(String, String, i64)>> {
    Ok(world_totals(db, Period::AllTime, now_ms, Some(world_name))?
        .pop()
        .filter(|(_, _, total)| *total >= WORLD_HINT_MIN_MS)
        .and_then(|(_, avatars, _)| {
            avatars
                .into_iter()
                .find_map(|a| Some((a.avatar_id?, a.name, a.ms)))
        }))
}

pub fn own_mix_candidates(db: &Db, avatar_id: &str, min_ms: i64) -> Result<Vec<ParamValues>> {
    Ok(own_mix_candidates_with_time(db, avatar_id, min_ms)?
        .into_iter()
        .map(|mix| mix.values)
        .collect())
}

#[derive(Clone, Debug, PartialEq)]
pub struct OwnMix {
    pub values: ParamValues,
    pub worn_ms: i64,
}

/// The candidate parameters and the time actually attributed to each mix.
pub fn own_mix_candidates_with_time(db: &Db, avatar_id: &str, min_ms: i64) -> Result<Vec<OwnMix>> {
    let tx = db.conn.unchecked_transaction()?;
    let looks = looks_for(db, avatar_id)?;
    let mut mixes: Vec<(ParamValues, i64, i64)> = Vec::new();
    {
        let mut indexes = BTreeMap::new();
        let mut snapshots = Vec::new();
        let mut query = tx.prepare_cached(
            "SELECT taken_ms, raw FROM settings_snapshot WHERE avatar_id = ?1 ORDER BY taken_ms, id",
        )?;
        let mut rows = query.query([avatar_id])?;
        while let Some(row) = rows.next()? {
            let taken: i64 = row.get(0)?;
            let raw: String = row.get(1)?;
            let values: BTreeMap<_, _> = parse_local_avatar_data(raw.as_bytes())?
                .params
                .into_iter()
                .collect();
            let mix = if matching_look(&looks, &values).is_some() {
                None
            } else {
                // Group equal parameter sets even when VRChat reordered the saved names.
                let key: Vec<_> = values
                    .iter()
                    .map(|(name, &value)| {
                        (name.clone(), if value == 0.0 { 0 } else { value.to_bits() })
                    })
                    .collect();
                let index = *indexes.entry(key).or_insert_with(|| {
                    let index = mixes.len();
                    mixes.push((values.into_iter().collect(), 0, i64::MIN));
                    index
                });
                Some(index)
            };
            snapshots.push((taken, mix));
        }
        let mut sessions = tx.prepare_cached(CLOSED_WEAR_SESSIONS)?;
        let mut rows = sessions.query([avatar_id])?;
        while let Some(row) = rows.next()? {
            snapshot_spans(&snapshots, row.get(0)?, row.get(1)?, |snapshot, ms| {
                if let Some(&(taken, Some(index))) = snapshot {
                    let (_, worn, newest) = &mut mixes[index];
                    *worn += ms;
                    *newest = (*newest).max(taken);
                }
            });
        }
    }
    tx.commit()?;
    mixes.retain(|(_, ms, _)| *ms > 0 && *ms >= min_ms);
    mixes.sort_by_key(|(_, _, newest)| Reverse(*newest));
    Ok(mixes
        .into_iter()
        .map(|(values, worn_ms, _)| OwnMix { values, worn_ms })
        .collect())
}

pub fn twin_of(db: &Db, avatar_id: &str) -> Result<Option<(String, String)>> {
    if db.schema_version()? < 2 {
        return Ok(None);
    }
    if let Some(row) = family_of(db, avatar_id)? {
        if row.relation.as_deref() == Some("recording twin of") {
            return Ok(row
                .parent_id
                .filter(|id| !id.is_empty() && id != avatar_id)
                .map(|id| (id, "main".into())));
        }
    }
    let child = db
        .conn
        .query_row(
            "SELECT avatar_id FROM family WHERE relation = 'recording twin of'
         AND parent_id = ?1 AND avatar_id <> ?1 ORDER BY avatar_id LIMIT 1",
            [avatar_id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(child.map(|id| (id, "recording twin".into())))
}
