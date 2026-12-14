use std::borrow::Borrow;
use std::collections::BTreeMap;

use rusqlite::{params, OptionalExtension, Transaction, TransactionBehavior};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::db::Db;
use crate::names::normalize_name;
use crate::Result;

pub struct SavedSettings {
    pub params: Vec<(String, f64)>,
    pub eye_height: Option<f64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LocalAvatarData {
    animation_parameters: Vec<SavedParameter>,
    eye_height: Option<f64>,
}

#[derive(Deserialize)]
struct SavedParameter {
    name: String,
    value: f64,
}

pub fn parse_local_avatar_data(raw: &[u8]) -> Result<SavedSettings> {
    crate::check_json_size(raw)?;
    let data: LocalAvatarData = serde_json::from_slice(raw)?;
    Ok(SavedSettings {
        params: data
            .animation_parameters
            .into_iter()
            .map(|p| (p.name, p.value))
            .collect(),
        eye_height: data.eye_height,
    })
}

#[derive(Debug, PartialEq, Eq)]
pub enum SnapshotOutcome {
    Inserted { diff: String },
    Unchanged,
    Invalid,
}

pub fn record_snapshot(
    db: &Db,
    avatar_id: &str,
    taken_ms: i64,
    raw: &[u8],
) -> Result<SnapshotOutcome> {
    let Ok(settings) = parse_local_avatar_data(raw) else {
        return Ok(SnapshotOutcome::Invalid);
    };
    // Check the full byte sequence before storing it as SQLite TEXT.
    let Ok(raw_text) = std::str::from_utf8(raw) else {
        return Ok(SnapshotOutcome::Invalid);
    };
    let sha256 = hex::encode(Sha256::digest(raw));
    let tx = Transaction::new_unchecked(&db.conn, TransactionBehavior::Immediate)?;
    let newest: Option<(String, String)> = tx
        .query_row(
            "SELECT sha256, raw FROM settings_snapshot WHERE avatar_id = ?1
             ORDER BY taken_ms DESC, id DESC LIMIT 1",
            [avatar_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let diff = match newest {
        Some((hash, _)) if hash == sha256 => return Ok(SnapshotOutcome::Unchanged),
        Some((_, previous)) => {
            settings_diff(&parse_local_avatar_data(previous.as_bytes())?, &settings)
        }
        None => String::new(),
    };
    tx.execute(
        "INSERT INTO settings_snapshot (avatar_id, taken_ms, sha256, raw, diff)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![avatar_id, taken_ms, sha256, raw_text, diff],
    )?;
    tx.commit()?;
    Ok(SnapshotOutcome::Inserted { diff })
}

fn settings_diff(previous: &SavedSettings, current: &SavedSettings) -> String {
    let previous: BTreeMap<_, _> = previous
        .params
        .iter()
        .map(|(n, v)| (n.as_str(), *v))
        .collect();
    let current: BTreeMap<_, _> = current
        .params
        .iter()
        .map(|(n, v)| (n.as_str(), *v))
        .collect();
    let mut changed = Vec::new();
    let mut added = Vec::new();
    for (&name, &value) in &current {
        match previous.get(name) {
            Some(&old) if old != value => changed.push(format!("{name} {old}→{value}")),
            Some(_) => (),
            None => added.push(name),
        }
    }
    let removed: Vec<_> = previous
        .keys()
        .copied()
        .filter(|name| !current.contains_key(name))
        .collect();
    format!(
        "changed: {}; removed: {}; added: {}",
        diff_list(&changed),
        diff_list(&removed),
        diff_list(&added),
    )
}

fn diff_list(items: &[impl Borrow<str>]) -> String {
    if items.is_empty() {
        "-".into()
    } else {
        items.join(", ")
    }
}

pub struct OscAvatar {
    pub id: String,
    pub name: String,
    pub params: Vec<(String, String)>,
}

#[derive(Deserialize)]
struct OscAvatarFile {
    id: String,
    name: String,
    #[serde(default)]
    parameters: Vec<OscParameter>,
}

#[derive(Deserialize)]
struct OscParameter {
    name: String,
    input: Option<OscEndpoint>,
    output: Option<OscEndpoint>,
}

#[derive(Deserialize)]
struct OscEndpoint {
    #[serde(rename = "type")]
    ty: Option<String>,
}

pub fn parse_osc_avatar_file(raw: &[u8]) -> Result<OscAvatar> {
    crate::check_json_size(raw)?;
    let json = raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(raw);
    let file: OscAvatarFile = serde_json::from_slice(json)?;
    let params = file
        .parameters
        .into_iter()
        .filter_map(|p| {
            let ty = p
                .input
                .and_then(|e| e.ty)
                .or_else(|| p.output.and_then(|e| e.ty))?;
            matches!(ty.as_str(), "Bool" | "Int" | "Float").then_some((p.name, ty))
        })
        .collect();
    Ok(OscAvatar {
        id: file.id,
        name: file.name,
        params,
    })
}

pub fn params_for(db: &Db, avatar_id: &str) -> Result<Vec<(String, String)>> {
    let json: Option<String> = db
        .conn
        .query_row(
            "SELECT params FROM param_set WHERE avatar_id = ?1",
            [avatar_id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(json
        .as_deref()
        .map(serde_json::from_str)
        .transpose()?
        .unwrap_or_default())
}

pub fn store_params(db: &Db, a: &OscAvatar, seen_ms: i64) -> Result<()> {
    // Match the original primary key for duplicate names within one OSC definition.
    let definitions: BTreeMap<_, _> = a.params.iter().map(|(name, ty)| (name, ty)).collect();
    let json = serde_json::to_string(&definitions.into_iter().collect::<Vec<_>>())?;
    let tx = db.conn.unchecked_transaction()?;
    tx.execute(
        "INSERT INTO param_set (avatar_id, params, seen_ms) VALUES (?1, ?2, ?3)
         ON CONFLICT(avatar_id) DO UPDATE SET params = excluded.params, seen_ms = excluded.seen_ms
         WHERE excluded.seen_ms >= param_set.seen_ms",
        params![a.id, json, seen_ms],
    )?;
    tx.execute(
        "INSERT INTO avatar_name (avatar_id, name_norm, name_raw, first_seen_ms, last_seen_ms)
         VALUES (?1, ?2, ?3, ?4, ?4)
         ON CONFLICT(avatar_id, name_norm) DO UPDATE SET
             name_raw = CASE WHEN excluded.last_seen_ms >= avatar_name.last_seen_ms
                             THEN excluded.name_raw ELSE avatar_name.name_raw END,
             first_seen_ms = min(avatar_name.first_seen_ms, excluded.first_seen_ms),
             last_seen_ms = max(avatar_name.last_seen_ms, excluded.last_seen_ms)",
        params![a.id, normalize_name(&a.name), a.name, seen_ms],
    )?;
    tx.commit()?;
    Ok(())
}
