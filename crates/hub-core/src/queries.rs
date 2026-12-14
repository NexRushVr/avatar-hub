use std::collections::HashSet;
use std::path::{Path, PathBuf};

use chrono::Utc;
use rusqlite::{params, OptionalExtension, Row};

use crate::db::Db;
use crate::folders::unsorted_avatars;
use crate::gaps::combined_wear_ms;
use crate::names::normalize_name;
use crate::photos::picture_key;
use crate::{Error, Result};

pub(crate) const DAY_MS: i64 = 24 * 60 * 60 * 1000;
const RECENT_MS: i64 = 30 * DAY_MS;
const ALIVE_MS: i64 = 3 * 60 * 1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AvatarView {
    Recent,
    All,
    Unsorted,
}

#[derive(Debug)]
pub struct AvatarCard {
    pub id: String,
    pub name: String,
    pub owned: bool,
    pub last_worn_ms: Option<i64>,
    pub logged_ms: i64,
    pub vrcx_ms: i64,
    pub combined_ms: i64,
    pub looks: u32,
    pub thumb_path: Option<PathBuf>,
    pub colour: Option<String>,
}

#[derive(Debug)]
pub struct NameUse {
    pub name: String,
    pub first_ms: i64,
    pub last_ms: i64,
}

#[derive(Debug)]
pub struct AvatarDetail {
    pub card: AvatarCard,
    pub names: Vec<NameUse>,
    pub sessions_7d: u32,
    pub top_world: Option<String>,
}

#[derive(Debug)]
pub struct Wearing {
    pub avatar_id: Option<String>,
    pub name: String,
    pub since_ms: i64,
}

#[derive(Debug)]
pub struct LoggerStatus {
    pub last_beat_ms: Option<i64>,
    pub alive: bool,
}

// A live session can be visible before the logger writes its first avatar row.
// Keep the last local session separate from VRCX's last switch for Recent membership.
pub(crate) const AVATAR_ROWS: &str = "WITH session_activity AS (
    SELECT avatar_id, max(start_ms) AS last_session_ms
    FROM session WHERE avatar_id IS NOT NULL AND (?1 IS NULL OR avatar_id = ?1)
    GROUP BY avatar_id
), avatar_ids AS (
    SELECT avatar_id AS id FROM session_activity
    UNION SELECT avatar_id FROM vrcx_total WHERE ?1 IS NULL OR avatar_id = ?1
    UNION SELECT id FROM avatar WHERE ?1 IS NULL OR id = ?1
), avatar_rows AS (
    SELECT ids.id, coalesce(a.owned, 0) AS owned, s.last_session_ms,
           coalesce(max(s.last_session_ms, v.last_switched_ms),
                    s.last_session_ms, v.last_switched_ms) AS last_worn_ms,
           (coalesce(a.owned, 0) <> 0 OR s.avatar_id IS NOT NULL
               OR v.avatar_id IS NOT NULL) AS listed,
           coalesce(
               (SELECT name_norm FROM avatar_name WHERE avatar_id = ids.id AND name_norm <> ''
                ORDER BY last_seen_ms DESC, first_seen_ms DESC, name_norm LIMIT 1),
               nullif(trim(a.name), ''),
               (SELECT name_raw FROM session WHERE avatar_id = ids.id
                ORDER BY start_ms DESC, log_file_id DESC LIMIT 1),
               ids.id
           ) AS name
    FROM avatar_ids ids
    LEFT JOIN avatar a ON a.id = ids.id
    LEFT JOIN session_activity s ON s.avatar_id = ids.id
    LEFT JOIN vrcx_total v ON v.avatar_id = ids.id
)";

pub fn avatars(db: &Db, view: AvatarView, data_dir: &Path) -> Result<Vec<AvatarCard>> {
    let styles = db.schema_version()? >= 2;
    let now_ms = Utc::now().timestamp_millis();
    let recent_since = match view {
        AvatarView::Recent => Some(now_ms - RECENT_MS),
        AvatarView::All | AvatarView::Unsorted => None,
    };
    let mut query = db.conn.prepare_cached(&format!(
        "{AVATAR_ROWS}
         SELECT id, name, owned, last_worn_ms FROM avatar_rows
         WHERE listed AND (?2 IS NULL OR last_session_ms >= ?2)"
    ))?;
    let mut rows = query.query(params![None::<&str>, recent_since])?;
    let mut cards = Vec::new();
    // The active cursor keeps the card rows and wear totals on the same WAL snapshot.
    let mut row = rows.next()?;
    let unsorted: Option<HashSet<_>> = (view == AvatarView::Unsorted)
        .then(|| unsorted_avatars(db, now_ms).map(|ids| ids.into_iter().collect()))
        .transpose()?;
    while let Some(current) = row {
        let id: String = current.get(0)?;
        if unsorted.as_ref().is_none_or(|ids| ids.contains(&id)) {
            cards.push(read_card(db, current, data_dir, styles)?);
        }
        row = rows.next()?;
    }
    match view {
        AvatarView::Recent => cards.sort_unstable_by(|a, b| {
            b.last_worn_ms
                .cmp(&a.last_worn_ms)
                .then_with(|| a.id.cmp(&b.id))
        }),
        AvatarView::All | AvatarView::Unsorted => {
            cards.sort_unstable_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)))
        }
    }
    Ok(cards)
}

/// The same names as the catalog uses, without loading wear totals or thumbnails.
pub fn avatar_names(db: &Db) -> Result<Vec<(String, String)>> {
    let mut query = db.conn.prepare_cached(&format!(
        "{AVATAR_ROWS} SELECT id, name FROM avatar_rows WHERE listed"
    ))?;
    let rows = query.query_map([None::<&str>], |row| {
        let id: String = row.get(0)?;
        let name = normalize_name(&row.get::<_, String>(1)?);
        Ok((id.clone(), if name.is_empty() { id } else { name }))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn read_card(db: &Db, row: &Row<'_>, data_dir: &Path, styles: bool) -> Result<AvatarCard> {
    let id: String = row.get(0)?;
    let raw_name: String = row.get(1)?;
    let name = normalize_name(&raw_name);
    let (logged_ms, vrcx_ms, combined_ms) = combined_wear_ms(db, &id)?;
    let picture: Option<String> = db
        .conn
        .prepare_cached("SELECT value FROM meta WHERE key = ?1")?
        .query_row([picture_key(&id)], |row| row.get(0))
        .optional()?;
    let thumb_path = picture
        .map(PathBuf::from)
        .filter(|path| path.is_file())
        .or_else(|| thumbnail(data_dir, &id));
    let colour = if styles {
        db.conn
            .prepare_cached("SELECT colour FROM avatar_style WHERE avatar_id = ?1")?
            .query_row([&id], |row| row.get(0))
            .optional()?
            .flatten()
    } else {
        None
    };
    Ok(AvatarCard {
        name: if name.is_empty() { id.clone() } else { name },
        id,
        owned: row.get(2)?,
        last_worn_ms: row.get(3)?,
        logged_ms,
        vrcx_ms,
        combined_ms,
        looks: 0,
        thumb_path,
        colour,
    })
}

pub(crate) fn thumbnail(data_dir: &Path, id: &str) -> Option<PathBuf> {
    if id.is_empty()
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return None;
    }
    let dir = data_dir.join("thumbs");
    ["png", "jpg"]
        .into_iter()
        .map(|ext| dir.join(format!("{id}.{ext}")))
        .find(|path| path.is_file())
}

pub fn avatar_detail(db: &Db, id: &str, data_dir: &Path) -> Result<Option<AvatarDetail>> {
    let styles = db.schema_version()? >= 2;
    let mut query = db.conn.prepare_cached(&format!(
        "{AVATAR_ROWS} SELECT id, name, owned, last_worn_ms FROM avatar_rows"
    ))?;
    let mut rows = query.query([id])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let card = read_card(db, row, data_dir, styles)?;
    let mut name_query = db.conn.prepare_cached(
        "SELECT name_norm, first_seen_ms, last_seen_ms FROM avatar_name
         WHERE avatar_id = ?1 ORDER BY last_seen_ms DESC, first_seen_ms DESC, name_norm",
    )?;
    let names = name_query
        .query_map([id], |row| {
            Ok(NameUse {
                name: row.get(0)?,
                first_ms: row.get(1)?,
                last_ms: row.get(2)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let sessions_7d = db.conn.query_row(
        "SELECT count(*) FROM session WHERE avatar_id = ?1 AND start_ms >= ?2",
        params![id, Utc::now().timestamp_millis() - 7 * DAY_MS],
        |row| row.get(0),
    )?;
    let top_world = db
        .conn
        .query_row(
            "SELECT w.world_name FROM session_world w
         JOIN session s ON s.log_file_id = w.log_file_id AND s.start_ms = w.session_start_ms
         WHERE s.avatar_id = ?1 AND w.world_name IS NOT NULL AND w.world_name <> ''
         GROUP BY w.world_name
         ORDER BY sum(max(coalesce(w.end_ms, w.start_ms) - w.start_ms, 0)) DESC, w.world_name
         LIMIT 1",
            [id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(Some(AvatarDetail {
        card,
        names,
        sessions_7d,
        top_world,
    }))
}

pub fn avatar_is_listed(db: &Db, id: &str) -> Result<bool> {
    Ok(db.conn.query_row(
        &format!("{AVATAR_ROWS} SELECT EXISTS (SELECT 1 FROM avatar_rows WHERE listed)"),
        [id],
        |row| row.get(0),
    )?)
}

pub fn set_avatar_colour(db: &Db, id: &str, colour: Option<&str>) -> Result<()> {
    if !avatar_is_listed(db, id)? {
        return Err(Error::Other("Avatar is unavailable".into()));
    }
    db.conn.execute(
        "INSERT INTO avatar_style (avatar_id, colour) VALUES (?1, ?2)
         ON CONFLICT (avatar_id) DO UPDATE SET colour = excluded.colour",
        params![id, colour],
    )?;
    Ok(())
}

pub fn now_wearing(db: &Db) -> Result<Option<Wearing>> {
    Ok(db
        .conn
        .query_row(
            "SELECT avatar_id, name_raw, start_ms FROM session WHERE end_kind = 'Open'
         ORDER BY start_ms DESC, log_file_id DESC LIMIT 1",
            [],
            |row| {
                let name_raw: String = row.get(1)?;
                Ok(Wearing {
                    avatar_id: row.get(0)?,
                    name: normalize_name(&name_raw),
                    since_ms: row.get(2)?,
                })
            },
        )
        .optional()?)
}

pub fn current_world(db: &Db) -> Result<Option<String>> {
    Ok(db
        .conn
        .query_row(
            "WITH current AS (
            SELECT log_file_id, start_ms FROM session WHERE end_kind = 'Open'
            ORDER BY start_ms DESC, log_file_id DESC LIMIT 1
         )
         SELECT nullif(w.world_name, '') FROM current s JOIN session_world w
           ON w.log_file_id = s.log_file_id AND w.session_start_ms = s.start_ms
         WHERE w.end_ms IS NULL ORDER BY w.start_ms DESC LIMIT 1",
            [],
            |row| row.get(0),
        )
        .optional()?
        .flatten())
}

pub fn logger_status(db: &Db, now_ms: i64) -> Result<LoggerStatus> {
    let last_beat_ms: Option<i64> =
        db.conn
            .query_row("SELECT max(last_beat_ms) FROM logger_run", [], |row| {
                row.get(0)
            })?;
    let alive = last_beat_ms.is_some_and(|beat| now_ms.saturating_sub(beat) < ALIVE_MS);
    Ok(LoggerStatus {
        last_beat_ms,
        alive,
    })
}

pub fn view_counts(db: &Db) -> Result<(usize, usize, usize)> {
    let now_ms = Utc::now().timestamp_millis();
    let (recent, all) = db.conn.query_row(
        &format!(
            "{AVATAR_ROWS}
         SELECT count(*) FILTER (WHERE last_session_ms >= ?2), count(*)
         FROM avatar_rows WHERE listed"
        ),
        params![None::<&str>, now_ms - RECENT_MS],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    Ok((recent, all, unsorted_avatars(db, now_ms)?.len()))
}
