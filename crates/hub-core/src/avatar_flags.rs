//! Ignore an avatar or mark it for manual cleanup. Neither action deletes it from VRChat.
//! Stored in `meta` as `avatar_flag:<id>`, so no schema change is needed and older builds ignore it.
use std::collections::{HashMap, HashSet};

use crate::db::{delete_meta, read_meta, write_meta, Db};
use crate::gaps::combined_wear_ms;
use crate::names::normalize_name;
use crate::placement::is_unplaced;
use crate::queries::AVATAR_ROWS;
use crate::Result;

const PREFIX: &str = "avatar_flag:";
// The key range just past every "avatar_flag:" key (':' + 1 = ';'), so the lookup uses the key index.
const PREFIX_END: &str = "avatar_flag;";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AvatarFlag {
    Ignored,
    Cleanup,
}

impl AvatarFlag {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ignored => "ignored",
            Self::Cleanup => "cleanup",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "ignored" => Some(Self::Ignored),
            "cleanup" => Some(Self::Cleanup),
            _ => None,
        }
    }
}

pub fn set_flag(db: &Db, avatar_id: &str, flag: Option<AvatarFlag>) -> Result<()> {
    let key = format!("{PREFIX}{avatar_id}");
    match flag {
        Some(flag) => write_meta(&db.conn, &key, flag.as_str()),
        None => delete_meta(&db.conn, &key),
    }
}

pub fn flag_of(db: &Db, avatar_id: &str) -> Result<Option<AvatarFlag>> {
    let value = read_meta(&db.conn, &format!("{PREFIX}{avatar_id}"))?;
    Ok(value.as_deref().and_then(AvatarFlag::parse))
}

pub fn flags(db: &Db) -> Result<HashMap<String, AvatarFlag>> {
    let mut query = db
        .conn
        .prepare_cached("SELECT key, value FROM meta WHERE key >= ?1 AND key < ?2")?;
    let mut rows = query.query([PREFIX, PREFIX_END])?;
    let mut flags = HashMap::new();
    while let Some(row) = rows.next()? {
        let key: String = row.get(0)?;
        let value: String = row.get(1)?;
        if let (Some(id), Some(flag)) = (key.strip_prefix(PREFIX), AvatarFlag::parse(&value)) {
            flags.insert(id.to_owned(), flag);
        }
    }
    Ok(flags)
}

/// Avatars with any flag. They are left out of Unplaced, Unsorted and Surprise me.
pub fn hidden_ids(db: &Db) -> Result<HashSet<String>> {
    Ok(flags(db)?.into_keys().collect())
}

#[derive(Clone, Debug, PartialEq)]
pub struct ListedAvatar {
    pub id: String,
    pub name: String,
    /// Logged plus VRCX-imported wear time.
    pub wear_ms: i64,
}

#[derive(Debug, Default)]
pub struct AvatarLists {
    pub unplaced: Vec<ListedAvatar>,
    pub ignored: Vec<ListedAvatar>,
    pub cleanup: Vec<ListedAvatar>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListSort {
    Name,
    MostUsed,
    LeastUsed,
}

/// The Unplaced list (no family yet, not flagged) and the Ignored and Cleanup lists, sorted by name.
pub fn avatar_lists(db: &Db) -> Result<AvatarLists> {
    let flags = flags(db)?;
    let mut query = db.conn.prepare_cached(&format!(
        "{AVATAR_ROWS} SELECT id, name FROM avatar_rows WHERE listed ORDER BY name, id"
    ))?;
    let mut rows = query.query([None::<&str>])?;
    let mut lists = AvatarLists::default();
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let list = match flags.get(&id) {
            Some(AvatarFlag::Ignored) => &mut lists.ignored,
            Some(AvatarFlag::Cleanup) => &mut lists.cleanup,
            None if is_unplaced(db, &id)? => &mut lists.unplaced,
            None => continue,
        };
        let name: String = row.get(1)?;
        let wear_ms = combined_wear_ms(db, &id)?.2;
        list.push(ListedAvatar {
            id,
            name: normalize_name(&name),
            wear_ms,
        });
    }
    for list in [&mut lists.unplaced, &mut lists.ignored, &mut lists.cleanup] {
        sort_list(list, ListSort::Name);
    }
    Ok(lists)
}

/// Name order is case-insensitive; ties in wear time fall back to name order.
pub fn sort_list(list: &mut [ListedAvatar], sort: ListSort) {
    let name = |avatar: &ListedAvatar| (avatar.name.to_lowercase(), avatar.id.clone());
    match sort {
        ListSort::Name => list.sort_by_cached_key(name),
        ListSort::MostUsed => {
            list.sort_by_cached_key(|avatar| (std::cmp::Reverse(avatar.wear_ms), name(avatar)))
        }
        ListSort::LeastUsed => list.sort_by_cached_key(|avatar| (avatar.wear_ms, name(avatar))),
    }
}
