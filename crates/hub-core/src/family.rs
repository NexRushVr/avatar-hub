use std::collections::{BTreeMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::db::Db;
use crate::queries::AVATAR_ROWS;
use crate::{Error, Result};

pub(crate) const FIELDS: [&str; 9] = [
    "base",
    "version",
    "outfit",
    "colourway",
    "project",
    "unity_root",
    "notes",
    "parent_id",
    "relation",
];
pub(crate) static VERSION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[0-9]+\.[0-9]+\.[0-9]+").unwrap());

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FamilyRow {
    pub avatar_id: String,
    pub base: Option<String>,
    pub version: Option<String>,
    pub outfit: Option<String>,
    pub colourway: Option<String>,
    pub project: Option<String>,
    pub unity_root: Option<String>,
    pub notes: Option<String>,
    pub parent_id: Option<String>,
    pub relation: Option<String>,
    pub typed: Vec<String>,
}

pub fn family_of(db: &Db, id: &str) -> Result<Option<FamilyRow>> {
    if db.schema_version()? < 2 {
        return Ok(None);
    }
    Ok(db
        .conn
        .query_row(
            "SELECT avatar_id, base, version, outfit, colourway, project, unity_root, notes,
                parent_id, relation, typed_fields FROM family WHERE avatar_id = ?1",
            [id],
            |row| {
                let typed: String = row.get(10)?;
                Ok(FamilyRow {
                    avatar_id: row.get(0)?,
                    base: row.get(1)?,
                    version: row.get(2)?,
                    outfit: row.get(3)?,
                    colourway: row.get(4)?,
                    project: row.get(5)?,
                    unity_root: row.get(6)?,
                    notes: row.get(7)?,
                    parent_id: row.get(8)?,
                    relation: row.get(9)?,
                    typed: typed
                        .split(',')
                        .filter(|field| !field.is_empty())
                        .map(str::to_owned)
                        .collect(),
                })
            },
        )
        .optional()?)
}

pub fn set_family_field(db: &Db, id: &str, field: &str, value: Option<&str>) -> Result<()> {
    if !FIELDS.contains(&field) {
        return Err(Error::Other(format!("unknown family field {field:?}")));
    }
    db.conn.execute(
        &format!("INSERT INTO family (avatar_id, {field}, typed_fields) VALUES (?1, ?2, ?3)
         ON CONFLICT(avatar_id) DO UPDATE SET {field} = excluded.{field},
             typed_fields = CASE
                 WHEN instr(',' || family.typed_fields || ',', ',' || ?3 || ',') > 0 THEN family.typed_fields
                 WHEN family.typed_fields = '' THEN ?3
                 ELSE family.typed_fields || ',' || ?3 END"),
        params![id, value, field],
    )?;
    Ok(())
}

#[derive(Debug)]
pub struct FamilyTree {
    pub root: String,
    pub nodes: Vec<FamilyNode>,
}

#[derive(Debug)]
pub struct FamilyNode {
    pub avatar_id: String,
    pub name: String,
    pub family: Option<FamilyRow>,
    pub versions: Vec<FamilyVersion>,
}

#[derive(Debug)]
pub struct FamilyVersion {
    pub version: String,
    pub name: Option<String>,
    pub first_ms: Option<i64>,
    pub last_ms: Option<i64>,
    pub release_date: Option<String>,
    pub title: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub(crate) struct Release {
    pub date: Option<String>,
    pub title: Option<String>,
}

pub(crate) fn releases_key(id: &str) -> String {
    format!("family_releases:{id}")
}

pub(crate) fn version_key(version: &str) -> Option<(u64, u64, u64)> {
    let mut parts = version.split('.');
    let key = (
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    );
    parts.next().is_none().then_some(key)
}

pub fn family_tree(db: &Db, id: &str) -> Result<FamilyTree> {
    let tx = db.conn.unchecked_transaction()?;
    let mut root = id.to_owned();
    let mut seen = HashSet::new();
    while let Some(parent) = family_of(db, &root)?.and_then(|row| row.parent_id) {
        if !seen.insert(root) {
            return Err(Error::Other("family parent links contain a cycle".into()));
        }
        root = parent;
    }
    let mut ids = vec![root.clone()];
    if db.schema_version()? >= 2 {
        let mut children = db.conn.prepare_cached(
            "SELECT avatar_id FROM family WHERE parent_id = ?1 ORDER BY avatar_id",
        )?;
        let mut index = 0;
        while let Some(parent) = ids.get(index) {
            let next = children
                .query_map([parent], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<String>>>()?;
            ids.extend(next);
            index += 1;
        }
    }
    let nodes = ids
        .into_iter()
        .map(|avatar_id| {
            let name = db
                .conn
                .query_row(
                    &format!("{AVATAR_ROWS} SELECT name FROM avatar_rows WHERE id = ?1"),
                    [&avatar_id],
                    |row| row.get(0),
                )
                .optional()?
                .unwrap_or_else(|| avatar_id.clone());
            Ok(FamilyNode {
                name,
                family: family_of(db, &avatar_id)?,
                versions: versions_for(db, &avatar_id)?,
                avatar_id,
            })
        })
        .collect::<Result<_>>()?;
    tx.commit()?;
    Ok(FamilyTree { root, nodes })
}

pub(crate) fn versions_for(db: &Db, id: &str) -> Result<Vec<FamilyVersion>> {
    let releases: Option<String> = db
        .conn
        .query_row(
            "SELECT value FROM meta WHERE key = ?1",
            [releases_key(id)],
            |row| row.get(0),
        )
        .optional()?;
    let releases: BTreeMap<String, Release> = releases
        .as_deref()
        .map(serde_json::from_str)
        .transpose()?
        .unwrap_or_default();
    let mut versions: BTreeMap<_, _> = releases
        .into_iter()
        .map(|(version, release)| {
            (
                version.clone(),
                FamilyVersion {
                    version,
                    name: None,
                    first_ms: None,
                    last_ms: None,
                    release_date: release.date,
                    title: release.title,
                },
            )
        })
        .collect();
    let mut query = db.conn.prepare_cached(
        "SELECT name_norm, first_seen_ms, last_seen_ms FROM avatar_name WHERE avatar_id = ?1
         ORDER BY last_seen_ms, first_seen_ms, name_norm",
    )?;
    let mut rows = query.query([id])?;
    while let Some(row) = rows.next()? {
        let name: String = row.get(0)?;
        let Some(version) = VERSION.find(&name).map(|m| m.as_str().to_owned()) else {
            continue;
        };
        let entry = versions.entry(version.clone()).or_insert(FamilyVersion {
            version,
            name: None,
            first_ms: None,
            last_ms: None,
            release_date: None,
            title: None,
        });
        let first = row.get(1)?;
        entry.first_ms = Some(entry.first_ms.map_or(first, |old| old.min(first)));
        entry.last_ms = Some(row.get(2)?);
        entry.name = Some(name);
    }
    let mut versions: Vec<_> = versions.into_values().collect();
    versions.sort_by_key(|release| version_key(&release.version));
    Ok(versions)
}

pub fn family_line(db: &Db, id: &str) -> Result<Vec<String>> {
    let Some(row) = family_of(db, id)? else {
        return Ok(Vec::new());
    };
    let parent = row
        .parent_id
        .as_deref()
        .map(|parent| family_of(db, parent))
        .transpose()?
        .flatten();
    let mut line = Vec::new();
    if let Some(base) = row
        .base
        .or_else(|| parent.as_ref().and_then(|p| p.base.clone()))
    {
        line.push(if base.ends_with(" base") {
            base
        } else {
            format!("{base} base")
        });
    }
    line.extend(row.version.or_else(|| parent.and_then(|p| p.version)));
    match row.relation.as_deref() {
        Some("recording twin of") => line.push("Recording twin".into()),
        Some("clone of") => line.push("Clone".into()),
        Some("colourway of") => line.push(row.colourway.unwrap_or_else(|| "Colourway".into())),
        _ => (),
    }
    Ok(line)
}
