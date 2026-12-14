use std::cmp::Reverse;
use std::collections::BTreeMap;

use chrono::Utc;
use rusqlite::{params, OptionalExtension, Row, Transaction, TransactionBehavior};

use crate::db::Db;
use crate::favourites::clear_look_slots;
use crate::snapshots::parse_local_avatar_data;
use crate::{Error, Result};

pub(crate) const CLOSED_WEAR_SESSIONS: &str = "SELECT start_ms, end_ms FROM session
     WHERE avatar_id = ?1 AND end_ms > start_ms AND end_kind <> 'Open'";

#[derive(Debug, PartialEq)]
pub struct Look {
    pub id: i64,
    pub avatar_id: String,
    pub name: String,
    pub colour: Option<String>,
    pub params: Vec<(String, f64)>,
}

pub const NO_OPTIONS: &str =
    "No options to save. Wear this avatar in VRChat with OSC on, then save again.";

pub fn recorded_settings(
    db: &Db,
    avatar_id: &str,
) -> Result<(i64, crate::snapshots::SavedSettings)> {
    let (taken, raw): (i64, String) = db
        .conn
        .query_row(
            "SELECT taken_ms, raw FROM settings_snapshot WHERE avatar_id = ?1
             ORDER BY taken_ms DESC, id DESC LIMIT 1",
            [avatar_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .ok_or_else(|| Error::Other(NO_OPTIONS.into()))?;
    let settings = parse_local_avatar_data(raw.as_bytes())?;
    if settings.params.is_empty() {
        return Err(Error::Other(NO_OPTIONS.into()));
    }
    Ok((taken, settings))
}

pub fn save_look_from_snapshot(db: &Db, avatar_id: &str, name: &str, now_ms: i64) -> Result<i64> {
    let (_, settings) = recorded_settings(db, avatar_id)?;
    save_look_from_values(db, avatar_id, name, &settings.params, now_ms)
}

pub fn save_look_from_values(
    db: &Db,
    avatar_id: &str,
    name: &str,
    params: &[(String, f64)],
    now_ms: i64,
) -> Result<i64> {
    if params.is_empty() {
        return Err(Error::Other(NO_OPTIONS.into()));
    }
    let values: BTreeMap<_, _> = params.iter().map(|(name, value)| (name, value)).collect();
    if values.values().any(|value| !value.is_finite()) {
        return Err(Error::Other("look parameters must be finite".into()));
    }
    Ok(db.conn.query_row(
        "INSERT INTO look (avatar_id, name, params, created_ms, updated_ms)
         VALUES (?1, ?2, ?3, ?4, ?4) RETURNING id",
        params![avatar_id, name, serde_json::to_string(&values)?, now_ms],
        |row| row.get(0),
    )?)
}

pub fn looks_for(db: &Db, avatar_id: &str) -> Result<Vec<Look>> {
    if db.schema_version()? < 2 {
        return Ok(Vec::new());
    }
    let mut query = db.conn.prepare_cached(
        "SELECT id, avatar_id, name, colour, params FROM look WHERE avatar_id = ?1 ORDER BY id",
    )?;
    let mut rows = query.query([avatar_id])?;
    let mut looks = Vec::new();
    while let Some(row) = rows.next()? {
        looks.push(read_look(row)?);
    }
    Ok(looks)
}

pub(crate) fn look_for_avatar(db: &Db, avatar_id: &str, id: i64) -> Result<Look> {
    let mut query = db.conn.prepare_cached(
        "SELECT id, avatar_id, name, colour, params FROM look WHERE id = ?1 AND avatar_id = ?2",
    )?;
    let mut rows = query.query(params![id, avatar_id])?;
    let row = rows
        .next()?
        .ok_or_else(|| Error::Other(format!("look {id} does not exist for {avatar_id}")))?;
    read_look(row)
}

fn read_look(row: &Row<'_>) -> Result<Look> {
    let raw: String = row.get(4)?;
    let values: BTreeMap<String, f64> = serde_json::from_str(&raw)?;
    Ok(Look {
        id: row.get(0)?,
        avatar_id: row.get(1)?,
        name: row.get(2)?,
        colour: row.get(3)?,
        params: values.into_iter().collect(),
    })
}

pub fn rename_look(db: &Db, id: i64, name: &str) -> Result<()> {
    db.conn.execute(
        "UPDATE look SET name = ?2, updated_ms = max(updated_ms, ?3) WHERE id = ?1",
        params![id, name, Utc::now().timestamp_millis()],
    )?;
    Ok(())
}

pub fn recolour_look(db: &Db, id: i64, colour: Option<&str>) -> Result<()> {
    db.conn.execute(
        "UPDATE look SET colour = ?2, updated_ms = max(updated_ms, ?3) WHERE id = ?1",
        params![id, colour, Utc::now().timestamp_millis()],
    )?;
    Ok(())
}

pub fn delete_look(db: &Db, id: i64) -> Result<()> {
    let tx = db.conn.unchecked_transaction()?;
    tx.execute(
        "DELETE FROM folder_item WHERE kind = 'look' AND ref_id = ?1",
        [id.to_string()],
    )?;
    clear_look_slots(&tx, id)?;
    tx.execute("DELETE FROM look WHERE id = ?1", [id])?;
    tx.commit()?;
    Ok(())
}

pub fn remove_params_from_look(db: &Db, id: i64, names: &[String]) -> Result<()> {
    let tx = Transaction::new_unchecked(&db.conn, TransactionBehavior::Immediate)?;
    let raw: String = tx.query_row("SELECT params FROM look WHERE id = ?1", [id], |row| {
        row.get(0)
    })?;
    let mut values: BTreeMap<String, f64> = serde_json::from_str(&raw)?;
    for name in names {
        values.remove(name);
    }
    if values.is_empty() {
        return Err(Error::Other(
            "A look needs at least one option. Save a new look or delete this one.".into(),
        ));
    }
    tx.execute(
        "UPDATE look SET params = ?2, updated_ms = max(updated_ms, ?3) WHERE id = ?1",
        params![
            id,
            serde_json::to_string(&values)?,
            Utc::now().timestamp_millis()
        ],
    )?;
    tx.commit()?;
    Ok(())
}

/// The look matching the avatar's newest saved settings, i.e. the look it was last worn in.
/// `None` when it has no looks, no saved settings, or was last worn in an own mix.
pub fn last_used_look(db: &Db, avatar_id: &str) -> Result<Option<i64>> {
    let looks = looks_for(db, avatar_id)?;
    if looks.is_empty() {
        return Ok(None);
    }
    let raw: Option<String> = db
        .conn
        .query_row(
            "SELECT raw FROM settings_snapshot WHERE avatar_id = ?1
             ORDER BY taken_ms DESC, id DESC LIMIT 1",
            [avatar_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(raw) = raw else {
        return Ok(None);
    };
    let values: BTreeMap<_, _> = parse_local_avatar_data(raw.as_bytes())?
        .params
        .into_iter()
        .collect();
    Ok(matching_look(&looks, &values).map(|look| look.id))
}

/// Attribute closed session time to the last snapshot at each point in the session.
/// Prefer the most specific matching look, breaking ties by lowest id. Id 0 is own mix.
pub fn look_usage(db: &Db, avatar_id: &str) -> Result<Vec<(i64, i64)>> {
    let mut query = db.conn.prepare_cached(CLOSED_WEAR_SESSIONS)?;
    let mut sessions = query.query([avatar_id])?;
    let mut session = sessions.next()?;
    let mut totals = BTreeMap::new();
    if session.is_none() {
        return Ok(Vec::new());
    }

    // Keep the read cursor open so the sessions, looks and snapshots come from one DB state.
    let looks = looks_for(db, avatar_id)?;
    let snapshots = matching_snapshots(db, avatar_id, &looks)?;
    while let Some(row) = session {
        let start: i64 = row.get(0)?;
        let end: i64 = row.get(1)?;
        snapshot_spans(&snapshots, start, end, |snapshot, ms| {
            let look_id = snapshot.map_or(0, |&(_, id)| id);
            *totals.entry(look_id).or_insert(0) += ms;
        });
        session = sessions.next()?;
    }
    Ok(totals.into_iter().collect())
}

pub(crate) fn snapshot_spans<T>(
    snapshots: &[(i64, T)],
    start: i64,
    end: i64,
    mut attribute: impl FnMut(Option<&(i64, T)>, i64),
) {
    let first = snapshots.partition_point(|(taken, _)| *taken <= start);
    let mut current = snapshots[..first].last();
    let mut since = start;
    for next in snapshots[first..]
        .iter()
        .take_while(|(taken, _)| *taken < end)
    {
        if next.0 > since {
            attribute(current, next.0 - since);
        }
        (since, current) = (next.0, Some(next));
    }
    attribute(current, end - since);
}

fn matching_snapshots(db: &Db, avatar_id: &str, looks: &[Look]) -> Result<Vec<(i64, i64)>> {
    if looks.is_empty() {
        return Ok(Vec::new());
    }
    let mut query = db.conn.prepare_cached(
        "SELECT taken_ms, raw FROM settings_snapshot WHERE avatar_id = ?1 ORDER BY taken_ms, id",
    )?;
    let mut rows = query.query([avatar_id])?;
    let mut snapshots = Vec::new();
    while let Some(row) = rows.next()? {
        let raw: String = row.get(1)?;
        let settings = parse_local_avatar_data(raw.as_bytes())?;
        let values: BTreeMap<_, _> = settings.params.into_iter().collect();
        let id = matching_look(looks, &values).map_or(0, |look| look.id);
        snapshots.push((row.get(0)?, id));
    }
    Ok(snapshots)
}

pub(crate) fn matching_look<'a>(
    looks: &'a [Look],
    values: &BTreeMap<String, f64>,
) -> Option<&'a Look> {
    looks
        .iter()
        .filter(|look| !look.params.is_empty())
        .filter(|look| {
            look.params
                .iter()
                .all(|(name, value)| values.get(name) == Some(value))
        })
        .min_by_key(|look| (Reverse(look.params.len()), look.id))
}
