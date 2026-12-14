use std::collections::BTreeMap;
use std::path::Path;

use rusqlite::{params, Transaction};

use crate::db::Db;
use crate::names::normalize_name;
use crate::sessions::{EndKind, IdSource, Session};
use crate::Result;

pub fn upsert_log_file(
    db: &Db,
    file_name: &str,
    first_ts: Option<i64>,
    last_ts: Option<i64>,
    size: u64,
    archived: Option<&Path>,
    closed: bool,
) -> Result<i64> {
    Ok(db.conn.query_row(
        "INSERT INTO log_file (file_name, first_ts_ms, last_ts_ms, size_bytes, archived_path, closed)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(file_name) DO UPDATE SET
             first_ts_ms = excluded.first_ts_ms,
             last_ts_ms = excluded.last_ts_ms,
             size_bytes = excluded.size_bytes,
             archived_path = coalesce(excluded.archived_path, log_file.archived_path),
             closed = excluded.closed
         RETURNING id",
        params![file_name, first_ts, last_ts, size, archived.map(Path::to_string_lossy), closed],
        |row| row.get(0),
    )?)
}

pub fn replace_sessions(db: &Db, log_file_id: i64, sessions: &[Session]) -> Result<()> {
    let tx = db.conn.unchecked_transaction()?;
    replace_session_rows(&tx, log_file_id, sessions)?;
    tx.commit()?;
    Ok(())
}

pub(crate) fn replace_session_rows(
    tx: &Transaction<'_>,
    log_file_id: i64,
    sessions: &[Session],
) -> Result<()> {
    tx.execute(
        "DELETE FROM session_world WHERE log_file_id = ?1",
        [log_file_id],
    )?;
    tx.execute("DELETE FROM session WHERE log_file_id = ?1", [log_file_id])?;
    let mut insert_session = tx.prepare_cached(
        "INSERT INTO session (log_file_id, start_ms, end_ms, end_kind, avatar_id, name_raw, id_source, candidates)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
    )?;
    let mut insert_world = tx.prepare_cached(
        "INSERT OR REPLACE INTO session_world (log_file_id, session_start_ms, start_ms, end_ms, world_id, world_name)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )?;
    let mut upsert_avatar = tx.prepare_cached(
        "INSERT INTO avatar (id, name, first_seen_ms, last_seen_ms)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(id) DO UPDATE SET
             name = coalesce(avatar.name, excluded.name),
             first_seen_ms = min(coalesce(avatar.first_seen_ms, excluded.first_seen_ms), excluded.first_seen_ms),
             last_seen_ms = max(coalesce(avatar.last_seen_ms, excluded.last_seen_ms), excluded.last_seen_ms)",
    )?;
    let mut upsert_name = tx.prepare_cached(
        "INSERT INTO avatar_name (avatar_id, name_norm, name_raw, first_seen_ms, last_seen_ms)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(avatar_id, name_norm) DO UPDATE SET
             name_raw = CASE WHEN excluded.last_seen_ms >= avatar_name.last_seen_ms
                             THEN excluded.name_raw ELSE avatar_name.name_raw END,
             first_seen_ms = min(avatar_name.first_seen_ms, excluded.first_seen_ms),
             last_seen_ms = max(avatar_name.last_seen_ms, excluded.last_seen_ms)",
    )?;

    // Distinct switches can share one second. The last switch at that timestamp wins the schema key.
    let by_start: BTreeMap<_, _> = sessions.iter().map(|s| (s.start_ms, s)).collect();
    for session in by_start.into_values() {
        let end_kind = match session.end_kind {
            EndKind::Switch => "Switch",
            EndKind::Quit => "Quit",
            EndKind::EndOfLog => "EndOfLog",
            EndKind::Open => "Open",
        };
        let id_source = match session.id_source {
            IdSource::Live => "live",
            IdSource::LoadLine => "load-line",
            IdSource::SameSession => "same-session",
            IdSource::NameMatch => "name-match",
            IdSource::Unmatched => "unmatched",
        };
        let candidates = if session.candidates.is_empty() {
            String::new()
        } else {
            serde_json::to_string(&session.candidates)?
        };
        insert_session.execute(params![
            log_file_id,
            session.start_ms,
            session.end_ms,
            end_kind,
            session.avatar_id,
            session.name_raw,
            id_source,
            candidates,
        ])?;
        for stint in &session.worlds {
            insert_world.execute(params![
                log_file_id,
                session.start_ms,
                stint.start_ms,
                stint.end_ms,
                stint.world_id,
                stint.world_name,
            ])?;
        }
        if let Some(id) = &session.avatar_id {
            let last_seen = session.end_ms.unwrap_or(session.start_ms);
            upsert_avatar.execute(params![id, session.name_raw, session.start_ms, last_seen])?;
            upsert_name.execute(params![
                id,
                normalize_name(&session.name_raw),
                session.name_raw,
                session.start_ms,
                last_seen,
            ])?;
        }
    }
    Ok(())
}
