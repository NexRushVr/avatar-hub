//! Per-avatar favourites and the in-game menu's integer trigger.
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::db::{delete_meta, read_meta, write_meta, Db};
use crate::looks::last_used_look;
use crate::osc::ParamValue;
use crate::switcher::{switch_and_apply, SwitchIo, SwitchOutcome};
use crate::{Error, Result};

pub const PARAM: &str = "AvatarHub/Fav";
pub const SLOTS: u8 = 8;
const LAST_APPLIED: &str = "fav_last_applied";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FavTarget {
    Look(i64),
    Avatar(String),
}

fn slot_key(avatar_id: &str, slot: u8) -> String {
    format!("fav:{avatar_id}:{slot}")
}

pub fn slot(db: &Db, avatar_id: &str, slot: u8) -> Result<Option<FavTarget>> {
    Ok(resolve_slot(db, avatar_id, slot)?.map(|(target, _)| target))
}

fn resolve_slot(db: &Db, avatar_id: &str, slot: u8) -> Result<Option<(FavTarget, String)>> {
    if !(1..=SLOTS).contains(&slot) {
        return Ok(None);
    }
    let value = read_meta(&db.conn, &slot_key(avatar_id, slot))?;
    let Some((kind, target)) = value.as_deref().and_then(|value| value.split_once(':')) else {
        return Ok(None);
    };
    match kind {
        "look" => {
            let Ok(id) = target.parse::<i64>() else {
                return Ok(None);
            };
            let name = db
                .conn
                .prepare_cached("SELECT name FROM look WHERE id = ?1 AND avatar_id = ?2")?
                .query_row(params![id, avatar_id], |row| row.get(0))
                .optional()?;
            Ok(name.map(|name| (FavTarget::Look(id), name)))
        }
        "avatar" => {
            let name = db.conn.prepare_cached(
                "SELECT coalesce(nullif(name, ''), id) FROM avatar WHERE id = ?1 AND owned <> 0",
            )?
                .query_row([target], |row| row.get(0))
                .optional()?;
            Ok(name.map(|name| (FavTarget::Avatar(target.into()), name)))
        }
        _ => Ok(None),
    }
}

pub fn slots(db: &Db, avatar_id: &str) -> Result<[Option<FavTarget>; 8]> {
    let mut result: [Option<FavTarget>; 8] = Default::default();
    for number in 1..=SLOTS {
        result[usize::from(number - 1)] = slot(db, avatar_id, number)?;
    }
    Ok(result)
}

pub fn set_slot(db: &Db, avatar_id: &str, slot: u8, target: Option<&FavTarget>) -> Result<()> {
    if !(1..=SLOTS).contains(&slot) {
        return Err(Error::Other(format!(
            "favourite slot must be between 1 and {SLOTS}"
        )));
    }
    let key = slot_key(avatar_id, slot);
    let value = match target {
        Some(FavTarget::Look(id)) => format!("look:{id}"),
        Some(FavTarget::Avatar(id)) => format!("avatar:{id}"),
        None => return delete_meta(&db.conn, &key),
    };
    write_meta(&db.conn, &key, &value)
}

pub(crate) fn clear_look_slots(conn: &Connection, id: i64) -> Result<()> {
    // SQLite can reuse the ID of a deleted look, so clear its slots in the delete transaction.
    conn.execute(
        "DELETE FROM meta WHERE key >= 'fav:' AND key < 'fav;' AND value = ?1",
        [format!("look:{id}")],
    )?;
    Ok(())
}

pub fn has_any(db: &Db, avatar_id: &str) -> Result<bool> {
    for number in 1..=SLOTS {
        if slot(db, avatar_id, number)?.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub struct Applied {
    pub slot: u8,
    pub label: String,
    pub avatar_id: String,
    pub at_ms: i64,
}

pub fn apply(io: &mut dyn SwitchIo, db: &Db, worn: &str, slot: u8) -> Result<Option<Applied>> {
    let applied = apply_target(io, db, worn, slot)?;
    let target = applied.as_ref().map_or(worn, |a| a.avatar_id.as_str());
    match io.current_avatar().as_deref() {
        Some(id) if id == target => (),
        Some(_) => return Err(Error::Other(crate::switcher::AVATAR_CHANGED.into())),
        None => return Err(Error::Other(crate::switcher::NOT_CONFIRMED.into())),
    }
    let reset = io.send_param(PARAM, &ParamValue::Int(0));
    if let Some(applied) = &applied {
        write_meta(&db.conn, LAST_APPLIED, &serde_json::to_string(applied)?)?;
    }
    reset?;
    Ok(applied)
}

fn apply_target(io: &mut dyn SwitchIo, db: &Db, worn: &str, slot: u8) -> Result<Option<Applied>> {
    let Some((target, label)) = resolve_slot(db, worn, slot)? else {
        return Ok(None);
    };
    let (avatar_id, look) = match target {
        FavTarget::Look(id) => (worn.into(), Some(id)),
        FavTarget::Avatar(id) => {
            let look = last_used_look(db, &id)?;
            (id, look)
        }
    };
    match switch_and_apply(io, db, &avatar_id, look)? {
        SwitchOutcome::Switched { .. } | SwitchOutcome::AlreadyWearing { .. } => {
            Ok(Some(Applied {
                slot,
                label,
                avatar_id,
                at_ms: Utc::now().timestamp_millis(),
            }))
        }
        SwitchOutcome::AvatarChanged => Err(Error::Other(crate::switcher::AVATAR_CHANGED.into())),
        SwitchOutcome::NotConfirmed => Err(Error::Other(crate::switcher::NOT_CONFIRMED.into())),
        SwitchOutcome::GameNotRunning => Err(Error::Other("VRChat is not running".into())),
    }
}

pub fn last_applied(db: &Db) -> Result<Option<Applied>> {
    read_meta(&db.conn, LAST_APPLIED)?
        .map(|value| serde_json::from_str(&value).map_err(Error::from))
        .transpose()
}

#[derive(Default)]
pub struct Watcher {
    last: i32,
}

impl Watcher {
    pub fn observe(&mut self, value: i32) -> Option<u8> {
        let previous = std::mem::replace(&mut self.last, value);
        (value != previous && (1..=i32::from(SLOTS)).contains(&value)).then_some(value as u8)
    }
}
