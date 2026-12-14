use std::collections::{HashMap, HashSet};

use chrono::Utc;
use rusqlite::{params, Row, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};

use crate::db::Db;
use crate::names::normalize_name;
use crate::queries::{AVATAR_ROWS, DAY_MS};
use crate::{Error, Result};

pub struct Folder {
    pub id: i64,
    pub parent_id: Option<i64>,
    pub name: String,
    pub colour: Option<String>,
    pub icon: Option<String>,
    pub sort: i64,
    pub rule: Option<Rule>,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Rule {
    pub all: Vec<Cond>,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Cond {
    NameContains { text: String },
    NameStartsWith { text: String },
    Family { field: String, equals: String },
    WornWithinDays { days: u32 },
    NeverWorn,
    HasLookNamed { text: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ItemRef {
    Avatar(String),
    Look(i64),
}

pub struct FolderItem {
    pub item: ItemRef,
    pub from_rule: bool,
}

impl ItemRef {
    fn as_row(&self) -> (&'static str, std::borrow::Cow<'_, str>) {
        match self {
            Self::Avatar(id) => ("avatar", id.as_str().into()),
            Self::Look(id) => ("look", id.to_string().into()),
        }
    }
}

const SUBTREE: &str = "WITH RECURSIVE subtree(id) AS (
    SELECT id FROM folder WHERE id = ?1
    UNION
    SELECT f.id FROM folder f JOIN subtree s ON f.parent_id = s.id
)";

pub fn create_folder(db: &Db, parent: Option<i64>, name: &str) -> Result<i64> {
    Ok(db.conn.query_row(
        "INSERT INTO folder (parent_id, name, created_ms)
         SELECT ?1, ?2, ?3 WHERE ?1 IS NULL OR EXISTS (SELECT 1 FROM folder WHERE id = ?1)
         RETURNING id",
        params![parent, name, Utc::now().timestamp_millis()],
        |row| row.get(0),
    )?)
}

pub fn update_folder(
    db: &Db,
    id: i64,
    name: Option<&str>,
    colour: Option<Option<&str>>,
    icon: Option<Option<&str>>,
    rule: Option<Option<&Rule>>,
) -> Result<()> {
    let rule_json = rule.flatten().map(serde_json::to_string).transpose()?;
    db.conn.execute(
        "UPDATE folder SET name = coalesce(?2, name),
             colour = CASE WHEN ?3 THEN ?4 ELSE colour END,
             icon = CASE WHEN ?5 THEN ?6 ELSE icon END,
             rule = CASE WHEN ?7 THEN ?8 ELSE rule END
         WHERE id = ?1",
        params![
            id,
            name,
            colour.is_some(),
            colour.flatten(),
            icon.is_some(),
            icon.flatten(),
            rule.is_some(),
            rule_json,
        ],
    )?;
    Ok(())
}

pub fn move_folder(db: &Db, id: i64, new_parent: Option<i64>, sort: i64) -> Result<()> {
    let changed = db.conn.execute(
        &format!(
            "{SUBTREE} UPDATE folder SET parent_id = ?2, sort = ?3
             WHERE id = ?1 AND (?2 IS NULL OR (
                 EXISTS (SELECT 1 FROM folder WHERE id = ?2)
                 AND NOT EXISTS (SELECT 1 FROM subtree WHERE id = ?2)
             ))"
        ),
        params![id, new_parent, sort],
    )?;
    if changed == 0 {
        return Err(Error::Other(
            "folder move has a cycle or a missing folder".into(),
        ));
    }
    Ok(())
}

pub fn delete_folder(db: &Db, id: i64, with_children: bool) -> Result<()> {
    let tx = Transaction::new_unchecked(&db.conn, TransactionBehavior::Immediate)?;
    if !with_children
        && tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM folder WHERE parent_id = ?1)",
            [id],
            |row| row.get::<_, bool>(0),
        )?
    {
        return Err(Error::Other("folder has children".into()));
    }
    tx.execute(
        &format!("{SUBTREE} DELETE FROM folder_item WHERE folder_id IN subtree"),
        [id],
    )?;
    tx.execute(
        &format!("{SUBTREE} DELETE FROM folder WHERE id IN subtree"),
        [id],
    )?;
    tx.commit()?;
    Ok(())
}

pub fn children(db: &Db, parent: Option<i64>) -> Result<Vec<Folder>> {
    let mut query = db.conn.prepare_cached(
        "SELECT id, parent_id, name, colour, icon, sort, rule
         FROM folder WHERE parent_id IS ?1 ORDER BY sort, name, id",
    )?;
    let mut rows = query.query([parent])?;
    let mut folders = Vec::new();
    while let Some(row) = rows.next()? {
        folders.push(Folder {
            id: row.get(0)?,
            parent_id: row.get(1)?,
            name: row.get(2)?,
            colour: row.get(3)?,
            icon: row.get(4)?,
            sort: row.get(5)?,
            rule: read_rule(row, 6)?,
        });
    }
    Ok(folders)
}

fn read_rule(row: &Row<'_>, column: usize) -> Result<Option<Rule>> {
    let json: Option<String> = row.get(column)?;
    Ok(json.as_deref().map(serde_json::from_str).transpose()?)
}

pub fn add_item(db: &Db, folder: i64, item: &ItemRef) -> Result<()> {
    let (kind, id) = item.as_row();
    let changed = db.conn.execute(
        "INSERT INTO folder_item (folder_id, kind, ref_id)
         SELECT id, ?2, ?3 FROM folder WHERE id = ?1
         ON CONFLICT(folder_id, kind, ref_id) DO UPDATE SET excluded = 0",
        params![folder, kind, id.as_ref()],
    )?;
    if changed == 0 {
        return Err(Error::Other("folder does not exist".into()));
    }
    Ok(())
}

pub fn remove_item(db: &Db, folder: i64, item: &ItemRef) -> Result<()> {
    let tx = Transaction::new_unchecked(&db.conn, TransactionBehavior::Immediate)?;
    let mut query = tx.prepare_cached("SELECT rule FROM folder WHERE id = ?1")?;
    let mut rows = query.query([folder])?;
    let row = rows
        .next()?
        .ok_or_else(|| Error::Other("folder does not exist".into()))?;
    let rule = read_rule(row, 0)?;
    drop(rows);
    drop(query);

    let (kind, id) = item.as_row();
    let excluded = match (rule, item) {
        (Some(rule), ItemRef::Avatar(id)) => candidates(db, Some(id))?
            .iter()
            .any(|avatar| avatar.matches(&rule, Utc::now().timestamp_millis())),
        _ => false,
    };
    let sql = if excluded {
        "INSERT INTO folder_item (folder_id, kind, ref_id, excluded) VALUES (?1, ?2, ?3, 1)
         ON CONFLICT(folder_id, kind, ref_id) DO UPDATE SET excluded = 1"
    } else {
        "DELETE FROM folder_item WHERE folder_id = ?1 AND kind = ?2 AND ref_id = ?3"
    };
    tx.execute(sql, params![folder, kind, id.as_ref()])?;
    tx.commit()?;
    Ok(())
}

pub fn folder_contents(db: &Db, folder: i64, now_ms: i64) -> Result<Vec<ItemRef>> {
    Ok(folder_items(db, folder, now_ms)?
        .into_iter()
        .map(|entry| entry.item)
        .collect())
}

pub fn folder_items(db: &Db, folder: i64, now_ms: i64) -> Result<Vec<FolderItem>> {
    Ok(membership(db, Some(folder), now_ms)?.1)
}

pub fn rule_preview_count(db: &Db, rule: &Rule, now_ms: i64) -> Result<usize> {
    Ok(candidates(db, None)?
        .iter()
        .filter(|avatar| avatar.matches(rule, now_ms))
        .count())
}

pub fn unsorted_avatars(db: &Db, now_ms: i64) -> Result<Vec<String>> {
    // The window can open an older database before the logger upgrades it.
    if db.schema_version()? < 2 {
        let mut query = db.conn.prepare_cached(&format!(
            "{AVATAR_ROWS} SELECT id FROM avatar_rows WHERE listed ORDER BY id"
        ))?;
        let ids = query.query_map([None::<&str>], |row| row.get(0))?;
        return Ok(ids.collect::<rusqlite::Result<_>>()?);
    }
    let (avatars, filed) = membership(db, None, now_ms)?;
    let mut skip: HashSet<_> = filed
        .into_iter()
        .filter_map(|entry| match entry.item {
            ItemRef::Avatar(id) => Some(id),
            ItemRef::Look(_) => None,
        })
        .collect();
    // Ignored and marked-for-cleanup avatars have been dealt with, so they are not "unsorted".
    skip.extend(crate::avatar_flags::hidden_ids(db)?);
    Ok(avatars
        .into_iter()
        .map(|avatar| avatar.id)
        .filter(|id| !skip.contains(id))
        .collect())
}

fn membership(
    db: &Db,
    root: Option<i64>,
    now_ms: i64,
) -> Result<(Vec<RuleAvatar>, Vec<FolderItem>)> {
    let mut query = db.conn.prepare_cached(&format!(
        "{SUBTREE} SELECT id, rule FROM folder WHERE ?1 IS NULL OR id IN subtree
         ORDER BY id IS NOT ?1, sort, name, id"
    ))?;
    let mut rows = query.query([root])?;
    let mut row = rows.next()?;
    // Keep the folder rows, candidates and memberships on one SQLite read snapshot.
    let avatars = candidates(db, None)?;
    let mut all_items: Vec<FolderItem> = Vec::new();
    let mut indices: HashMap<ItemRef, usize> = HashMap::new();
    while let Some(current) = row {
        let id = current.get(0)?;
        let rule = read_rule(current, 1)?;
        for entry in items_in_folder(db, id, rule.as_ref(), &avatars, now_ms)? {
            let index = *indices.entry(entry.item.clone()).or_insert(all_items.len());
            if index == all_items.len() {
                all_items.push(entry);
            } else {
                all_items[index].from_rule &= entry.from_rule;
            }
        }
        row = rows.next()?;
    }
    Ok((avatars, all_items))
}

fn items_in_folder(
    db: &Db,
    folder: i64,
    rule: Option<&Rule>,
    avatars: &[RuleAvatar],
    now_ms: i64,
) -> Result<Vec<FolderItem>> {
    let mut query = db.conn.prepare_cached(
        "SELECT kind, ref_id, excluded FROM folder_item WHERE folder_id = ?1
         ORDER BY sort, kind, ref_id",
    )?;
    let mut rows = query.query([folder])?;
    let mut stored = HashSet::new();
    let mut items = Vec::new();
    while let Some(row) = rows.next()? {
        let kind: String = row.get(0)?;
        let id: String = row.get(1)?;
        let item = match kind.as_str() {
            "avatar" => ItemRef::Avatar(id),
            "look" => ItemRef::Look(
                id.parse()
                    .map_err(|_| Error::Other("invalid look id".into()))?,
            ),
            _ => return Err(Error::Other("invalid folder item kind".into())),
        };
        if !row.get::<_, bool>(2)? {
            items.push(FolderItem {
                item: item.clone(),
                from_rule: false,
            });
        }
        // Both hand-added and excluded rows override the rule in this folder.
        stored.insert(item);
    }
    if let Some(rule) = rule {
        for avatar in avatars.iter().filter(|avatar| avatar.matches(rule, now_ms)) {
            let item = ItemRef::Avatar(avatar.id.clone());
            if !stored.contains(&item) {
                items.push(FolderItem {
                    item,
                    from_rule: true,
                });
            }
        }
    }
    Ok(items)
}

struct RuleAvatar {
    id: String,
    name: String,
    last_worn_ms: Option<i64>,
    imported_wear: bool,
    family: [Option<String>; 5],
    look_names: Vec<String>,
}

impl RuleAvatar {
    fn matches(&self, rule: &Rule, now_ms: i64) -> bool {
        rule.all.iter().all(|cond| match cond {
            Cond::NameContains { text } => self.name.contains(&normalize_name(text)),
            Cond::NameStartsWith { text } => self.name.starts_with(&normalize_name(text)),
            Cond::Family { field, equals } => ["base", "version", "outfit", "colourway", "project"]
                .iter()
                .position(|&name| name == field)
                .is_some_and(|index| self.family[index].as_ref() == Some(equals)),
            Cond::WornWithinDays { days } => self.last_worn_ms.is_some_and(|last| {
                (now_ms.saturating_sub(i64::from(*days) * DAY_MS)..=now_ms).contains(&last)
            }),
            Cond::NeverWorn => self.last_worn_ms.is_none() && !self.imported_wear,
            Cond::HasLookNamed { text } => self.look_names.contains(text),
        })
    }
}

fn candidates(db: &Db, id: Option<&str>) -> Result<Vec<RuleAvatar>> {
    let mut query = db.conn.prepare_cached(&format!(
        "{AVATAR_ROWS}
         SELECT a.id, a.name, a.last_worn_ms, coalesce(v.total_ms > 0, 0),
                f.base, f.version, f.outfit, f.colourway, f.project,
                (SELECT json_group_array(name) FROM look WHERE avatar_id = a.id)
         FROM avatar_rows a LEFT JOIN family f ON f.avatar_id = a.id
         LEFT JOIN vrcx_total v ON v.avatar_id = a.id
         WHERE a.listed ORDER BY a.id"
    ))?;
    let mut rows = query.query([id])?;
    let mut avatars = Vec::new();
    while let Some(row) = rows.next()? {
        avatars.push(RuleAvatar {
            id: row.get(0)?,
            name: normalize_name(row.get_ref(1)?.as_str().map_err(rusqlite::Error::from)?),
            last_worn_ms: row.get(2)?,
            imported_wear: row.get(3)?,
            family: [
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
                row.get(7)?,
                row.get(8)?,
            ],
            look_names: serde_json::from_str(&row.get::<_, String>(9)?)?,
        });
    }
    Ok(avatars)
}
