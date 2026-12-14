use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use rusqlite::OptionalExtension;

use crate::db::Db;
use crate::family::{family_line, family_of, versions_for, FamilyRow, FIELDS};
use crate::hints::twin_of;
use crate::notes::avatar_notes_markdown;
use crate::snapshots::{params_for, parse_local_avatar_data};
use crate::Result;

#[derive(Debug, PartialEq)]
pub struct VersionDiff {
    pub left: String,
    pub right: String,
    pub params_only_left: Vec<String>,
    pub params_only_right: Vec<String>,
    pub values_changed: Vec<(String, f64, f64)>,
    pub server: Vec<(String, String, String)>,
    pub family: Vec<(String, String, String)>,
}

pub fn diff_avatars(db: &Db, left_id: &str, right_id: &str) -> Result<VersionDiff> {
    let tx = db.conn.unchecked_transaction()?;
    let diff = read_diff(db, left_id, right_id)?;
    tx.commit()?;
    Ok(diff)
}

fn read_diff(db: &Db, left_id: &str, right_id: &str) -> Result<VersionDiff> {
    let (left_values, right_values) = (latest_values(db, left_id)?, latest_values(db, right_id)?);
    let left_names: BTreeSet<_> = params_for(db, left_id)?
        .into_iter()
        .map(|(name, _)| name)
        .chain(left_values.keys().cloned())
        .collect();
    let right_names: BTreeSet<_> = params_for(db, right_id)?
        .into_iter()
        .map(|(name, _)| name)
        .chain(right_values.keys().cloned())
        .collect();
    let values_changed = left_values
        .into_iter()
        .filter_map(|(name, left)| {
            let right = *right_values.get(&name)?;
            (left != right).then_some((name, left, right))
        })
        .collect();
    let server = fields_changed(
        SERVER_FIELDS,
        server_fields(db, left_id)?,
        server_fields(db, right_id)?,
    );
    let family = fields_changed(
        FIELDS,
        family_fields(family_of(db, left_id)?.unwrap_or_default()),
        family_fields(family_of(db, right_id)?.unwrap_or_default()),
    );
    Ok(VersionDiff {
        left: left_id.to_owned(),
        right: right_id.to_owned(),
        params_only_left: left_names.difference(&right_names).cloned().collect(),
        params_only_right: right_names.difference(&left_names).cloned().collect(),
        values_changed,
        server,
        family,
    })
}

fn latest_values(db: &Db, avatar_id: &str) -> Result<BTreeMap<String, f64>> {
    let raw: Option<String> = db
        .conn
        .query_row(
            "SELECT raw FROM settings_snapshot WHERE avatar_id = ?1
         ORDER BY taken_ms DESC, id DESC LIMIT 1",
            [avatar_id],
            |row| row.get(0),
        )
        .optional()?;
    match raw {
        Some(raw) => Ok(parse_local_avatar_data(raw.as_bytes())?
            .params
            .into_iter()
            .collect()),
        None => Ok(BTreeMap::new()),
    }
}

const SERVER_FIELDS: [&str; 4] = [
    "server_version",
    "release_status",
    "performance",
    "api_updated_at",
];

fn server_fields(db: &Db, id: &str) -> Result<[Option<String>; SERVER_FIELDS.len()]> {
    if db.schema_version()? < 3 {
        let release = db
            .conn
            .query_row(
                "SELECT release_status FROM avatar WHERE id = ?1",
                [id],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        return Ok([None, release, None, None]);
    }
    Ok(db
        .conn
        .query_row(
            "SELECT CAST(server_version AS TEXT), release_status, performance, api_updated_at
         FROM avatar WHERE id = ?1",
            [id],
            |row| Ok([row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?]),
        )
        .optional()?
        .unwrap_or_default())
}

fn family_fields(row: FamilyRow) -> [Option<String>; FIELDS.len()] {
    [
        row.base,
        row.version,
        row.outfit,
        row.colourway,
        row.project,
        row.unity_root,
        row.notes,
        row.parent_id,
        row.relation,
    ]
}

fn fields_changed<const N: usize>(
    fields: [&str; N],
    left: [Option<String>; N],
    right: [Option<String>; N],
) -> Vec<(String, String, String)> {
    fields
        .into_iter()
        .zip(left.into_iter().zip(right))
        .filter(|(_, (left, right))| left != right)
        .map(|(field, (left, right))| {
            (
                field.to_owned(),
                left.unwrap_or_default(),
                right.unwrap_or_default(),
            )
        })
        .collect()
}

pub fn ai_bundle_markdown(db: &Db, avatar_id: &str) -> Result<String> {
    let tx = db.conn.unchecked_transaction()?;
    let mut md = format!("# Avatar {avatar_id}\n");
    let line = family_line(db, avatar_id)?;
    if !line.is_empty() {
        let _ = writeln!(md, "\n{}\n", line.join(" › "));
    }
    let versions = versions_for(db, avatar_id)?;
    if versions.iter().any(|v| v.title.is_some()) {
        md.push_str("\n## Changelog\n\n");
        for v in versions.iter().rev() {
            if let Some(title) = &v.title {
                let _ = writeln!(md, "- {} — {title}", v.version);
            }
        }
    }
    let related = family_of(db, avatar_id)?
        .and_then(|row| row.parent_id)
        .filter(|id| !id.is_empty() && id != avatar_id);
    let related = match related {
        Some(id) => Some(id),
        None => twin_of(db, avatar_id)?.map(|(id, _)| id),
    };
    if let Some(id) = related {
        append_diff(&mut md, read_diff(db, avatar_id, &id)?);
    }
    // Use the same per-avatar open note export, including its privacy-filtered
    // captured log context. No raw game logs or presence data are queried here.
    let notes = avatar_notes_markdown(db, avatar_id)?;
    if !notes.is_empty() {
        md.push_str("\n## Open notes\n\n");
        md.push_str(&notes);
    }
    tx.commit()?;
    Ok(crate::notes::hide_profile_paths(md))
}

fn append_diff(md: &mut String, diff: VersionDiff) {
    let _ = writeln!(md, "\n## Version diff\n\n{} → {}\n", diff.left, diff.right);
    for (side, names) in [
        (&diff.left, diff.params_only_left),
        (&diff.right, diff.params_only_right),
    ] {
        if !names.is_empty() {
            let _ = writeln!(md, "- Parameters only on {side} — {}", names.join(", "));
        }
    }
    for (name, left, right) in diff.values_changed {
        let _ = writeln!(md, "- `{name}` — {left} → {right}");
    }
    for (section, changes) in [("Server", diff.server), ("Family", diff.family)] {
        for (field, left, right) in changes {
            let _ = writeln!(md, "- {section} {field} — {left} → {right}");
        }
    }
}
