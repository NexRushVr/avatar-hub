use std::collections::{HashMap, VecDeque};
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{BufReader, ErrorKind, Write};
use std::path::{Path, PathBuf};

use chrono::DateTime;
use rusqlite::{params, OptionalExtension, Row};
use serde::{Deserialize, Serialize};

use crate::db::Db;
use crate::logparse::{AvatarFilter, LogEvent, LogLine, LogParser};
use crate::looks::{looks_for, matching_look};
use crate::paths::{output_logs, VrchatPaths};
use crate::queries::AVATAR_ROWS;
use crate::snapshots::parse_local_avatar_data;
use crate::{Error, Result};

const LOG_TAIL_LINES: usize = 50;
const NOTE_COLUMNS: &str = "id, avatar_id, kind, text, status, fixed_in, created_ms, context,
                            audio_path, transcript, transcript_model";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NoteContext {
    pub avatar_id: Option<String>,
    pub name_as_worn: Option<String>,
    pub world: Option<String>,
    pub at_ms: i64,
    pub look_match: Option<String>,
    pub settings: Vec<(String, f64)>,
    pub log_tail: Vec<String>,
}

#[derive(Debug, PartialEq)]
pub struct NoteRow {
    pub id: i64,
    pub avatar_id: Option<String>,
    pub kind: String,
    pub text: String,
    pub status: String,
    pub fixed_in: Option<String>,
    pub created_ms: i64,
    pub context: NoteContext,
    pub audio_path: Option<PathBuf>,
    pub transcript: Option<String>,
    pub transcript_model: Option<String>,
}

pub fn capture_context(
    db: &Db,
    vrchat: Option<&VrchatPaths>,
    avatar_id: Option<&str>,
    now_ms: i64,
) -> Result<NoteContext> {
    let mut query = db.conn.prepare_cached(
        "SELECT s.avatar_id, s.name_raw,
            (SELECT coalesce(w.world_name, w.world_id) FROM session_world w
             WHERE w.log_file_id = s.log_file_id AND w.session_start_ms = s.start_ms
             AND w.start_ms <= ?2 ORDER BY w.start_ms DESC LIMIT 1)
         FROM session s WHERE (?1 IS NULL OR s.avatar_id = ?1) AND s.start_ms <= ?2
         ORDER BY (s.end_kind = 'Open') DESC, s.start_ms DESC, s.log_file_id DESC LIMIT 1",
    )?;
    // Keep the cursor open through the settings reads for a consistent SQLite snapshot.
    let mut rows = query.query(params![avatar_id, now_ms])?;
    let (worn_id, name_as_worn, world) = match rows.next()? {
        Some(row) => (row.get(0)?, Some(row.get(1)?), row.get(2)?),
        None => (None, None, None),
    };
    let avatar_id = avatar_id.map(str::to_owned).or(worn_id);
    let mut settings = Vec::new();
    let mut look_match = None;
    if let Some(id) = &avatar_id {
        let raw: Option<String> = db
            .conn
            .query_row(
                "SELECT raw FROM settings_snapshot WHERE avatar_id = ?1 AND taken_ms <= ?2
             ORDER BY taken_ms DESC, id DESC LIMIT 1",
                params![id, now_ms],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(raw) = raw {
            settings = parse_local_avatar_data(raw.as_bytes())?.params;
            let looks = looks_for(db, id)?;
            let values = settings.iter().cloned().collect();
            look_match = matching_look(&looks, &values).map(|look| look.name.clone());
        }
    }
    drop(rows);
    Ok(NoteContext {
        avatar_id,
        name_as_worn,
        world,
        at_ms: now_ms,
        look_match,
        settings,
        log_tail: vrchat
            .map(private_log_tail)
            .transpose()?
            .unwrap_or_default(),
    })
}

pub fn capture_general_context(vrchat: Option<&VrchatPaths>, now_ms: i64) -> Result<NoteContext> {
    Ok(NoteContext {
        avatar_id: None,
        name_as_worn: None,
        world: None,
        at_ms: now_ms,
        look_match: None,
        settings: Vec::new(),
        log_tail: vrchat
            .map(private_log_tail)
            .transpose()?
            .unwrap_or_default(),
    })
}

/// True if the line contains a `usr_` id other than the local player's.
fn mentions_other_user(line: &str, own_user_id: &str) -> bool {
    line.match_indices("usr_")
        .any(|(at, _)| !line[at..].starts_with(own_user_id))
}

fn private_log_tail(vrchat: &VrchatPaths) -> Result<Vec<String>> {
    let logs = match output_logs(&vrchat.root) {
        Err(Error::Io(err)) if err.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        result => result?,
    };
    let Some(path) = logs.last() else {
        return Ok(Vec::new());
    };
    let file = match File::open(path) {
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        result => result?,
    };
    let mut reader = BufReader::new(file);
    let mut raw = LogLine::default();
    let mut parser = LogParser::new_local();
    let mut filter = AvatarFilter::default();
    let mut own_name = None;
    let mut tail = VecDeque::with_capacity(LOG_TAIL_LINES);
    while raw.read(&mut reader)? != 0 && raw.complete {
        if tail.len() == LOG_TAIL_LINES {
            tail.pop_front();
        }
        if raw.oversized {
            filter.skip_message();
            tail.push_back(None);
            continue;
        }
        let line = String::from_utf8_lossy(&raw.bytes);
        let line = line.trim_end_matches(['\r', '\n']);
        if let Some(LogEvent::LoggedIn {
            user_id,
            display_name,
            ..
        }) = parser.parse(line)
        {
            own_name = (user_id == vrchat.user_id).then_some(display_name);
        }
        // Count physical lines before filtering, and omit players' presence from note exports too.
        // Notes are meant to be pasted into an AI: also drop notifications (friends' names) and
        // any line naming another user id.
        let keep = filter.keep(line, own_name.as_deref())
            && !line.contains("OnPlayerJoined")
            && !line.contains("OnPlayerLeft")
            && !line.contains("Received Notification")
            && !mentions_other_user(line, &vrchat.user_id);
        tail.push_back(keep.then(|| line.to_owned()));
    }
    Ok(tail.into_iter().flatten().collect())
}

pub fn create_note(
    db: &Db,
    avatar_id: Option<&str>,
    kind: &str,
    text: &str,
    ctx: &NoteContext,
    now_ms: i64,
) -> Result<i64> {
    Ok(db.conn.query_row(
        "INSERT INTO note (avatar_id, kind, text, context, created_ms)
         VALUES (?1, ?2, ?3, ?4, ?5) RETURNING id",
        params![avatar_id, kind, text, serde_json::to_string(ctx)?, now_ms],
        |row| row.get(0),
    )?)
}

pub fn set_note_status(db: &Db, id: i64, done: bool, fixed_in: Option<&str>) -> Result<()> {
    db.conn.execute(
        "UPDATE note SET status = ?2, fixed_in = ?3 WHERE id = ?1",
        params![
            id,
            if done { "done" } else { "open" },
            fixed_in.filter(|_| done)
        ],
    )?;
    Ok(())
}

pub fn update_note_text(db: &Db, id: i64, text: &str) -> Result<()> {
    db.conn
        .execute("UPDATE note SET text = ?2 WHERE id = ?1", params![id, text])?;
    Ok(())
}

pub fn attach_audio(db: &Db, id: i64, path: &Path) -> Result<()> {
    let path = path
        .to_str()
        .ok_or_else(|| Error::Other("note audio path is not Unicode".into()))?;
    db.conn.execute(
        "UPDATE note SET audio_path = ?2 WHERE id = ?1",
        params![id, path],
    )?;
    Ok(())
}

pub fn set_transcript(db: &Db, id: i64, transcript: &str, model: &str) -> Result<()> {
    db.conn.execute(
        "UPDATE note SET transcript = ?2, transcript_model = ?3 WHERE id = ?1",
        params![id, transcript, model],
    )?;
    Ok(())
}

fn read_note(row: &Row<'_>) -> Result<NoteRow> {
    let context: String = row.get(7)?;
    Ok(NoteRow {
        id: row.get(0)?,
        avatar_id: row.get(1)?,
        kind: row.get(2)?,
        text: row.get(3)?,
        status: row.get(4)?,
        fixed_in: row.get(5)?,
        created_ms: row.get(6)?,
        context: serde_json::from_str(&context)?,
        audio_path: row.get::<_, Option<String>>(8)?.map(PathBuf::from),
        transcript: row.get(9)?,
        transcript_model: row.get(10)?,
    })
}

pub type NoteGroup = (Option<String>, Vec<NoteRow>);

pub fn open_notes(db: &Db) -> Result<Vec<NoteGroup>> {
    grouped_notes(db, false)
}

pub fn grouped_notes(db: &Db, include_done: bool) -> Result<Vec<NoteGroup>> {
    if db.schema_version()? < 2 {
        return Ok(Vec::new());
    }
    let mut query = db.conn.prepare_cached(&format!(
        "SELECT {NOTE_COLUMNS} FROM note WHERE status = 'open' OR ?1 ORDER BY created_ms DESC, id DESC"
    ))?;
    let mut rows = query.query([include_done])?;
    let mut indexes = HashMap::new();
    let mut groups: Vec<NoteGroup> = Vec::new();
    while let Some(row) = rows.next()? {
        let note = read_note(row)?;
        let index = *indexes.entry(note.avatar_id.clone()).or_insert_with(|| {
            groups.push((note.avatar_id.clone(), Vec::new()));
            groups.len() - 1
        });
        groups[index].1.push(note);
    }
    Ok(groups)
}

pub fn note_by_id(db: &Db, id: i64) -> Result<NoteRow> {
    let mut query = db
        .conn
        .prepare_cached(&format!("SELECT {NOTE_COLUMNS} FROM note WHERE id = ?1"))?;
    let mut rows = query.query([id])?;
    read_note(rows.next()?.ok_or(rusqlite::Error::QueryReturnedNoRows)?)
}

pub fn note_markdown(db: &Db, id: i64) -> Result<String> {
    Ok(render_markdown(&note_by_id(db, id)?))
}

pub fn avatar_notes_markdown(db: &Db, avatar_id: &str) -> Result<String> {
    if db.schema_version()? < 2 {
        return Ok(String::new());
    }
    let mut query = db.conn.prepare_cached(&format!(
        "SELECT {NOTE_COLUMNS} FROM note WHERE avatar_id = ?1 AND status = 'open'
         ORDER BY created_ms DESC, id DESC"
    ))?;
    let mut rows = query.query([avatar_id])?;
    let mut notes = Vec::new();
    while let Some(row) = rows.next()? {
        notes.push(render_markdown(&read_note(row)?));
    }
    Ok(notes.join("\n---\n\n"))
}

fn render_markdown(note: &NoteRow) -> String {
    let ctx = &note.context;
    let mut md = format!(
        "# {} #{}\n\n- Status: {}\n",
        note.kind, note.id, note.status
    );
    let timestamp = DateTime::from_timestamp_millis(ctx.at_ms)
        .map_or_else(|| ctx.at_ms.to_string(), |dt| dt.to_rfc3339());
    let fields = [
        ("Fixed in", note.fixed_in.as_deref()),
        ("Time", Some(timestamp.as_str())),
        (
            "Avatar",
            ctx.avatar_id.as_deref().or(note.avatar_id.as_deref()),
        ),
        ("Name as worn", ctx.name_as_worn.as_deref()),
        ("World", ctx.world.as_deref()),
        ("Look", ctx.look_match.as_deref()),
    ];
    for (label, value) in fields {
        if let Some(value) = value {
            let _ = writeln!(md, "- {label}: {value}");
        }
    }
    let _ = writeln!(md, "\n## Note\n\n{}", note.text);
    if let Some(transcript) = &note.transcript {
        let _ = writeln!(md, "\n## Transcript\n\n{transcript}");
    }
    if let Some(path) = &note.audio_path {
        let _ = writeln!(md, "\nAudio: `{}`", path.display());
    }
    if !ctx.settings.is_empty() {
        md.push_str("\n## Saved settings\n\n");
        for (name, value) in &ctx.settings {
            let _ = writeln!(md, "    {name} = {value}");
        }
    }
    if !ctx.log_tail.is_empty() {
        md.push_str("\n## Game log tail\n\n");
        for line in &ctx.log_tail {
            let _ = writeln!(md, "    {line}");
        }
    }
    hide_profile_paths(md)
}

// Only change shared text. Playback still needs the original path in SQLite.
pub(crate) fn hide_profile_paths(mut text: String) -> String {
    use regex::Regex;
    use std::sync::LazyLock;

    static ROOTS: LazyLock<Vec<(Regex, String)>> = LazyLock::new(|| {
        ["LOCALAPPDATA", "USERPROFILE"]
            .into_iter()
            .filter_map(|key| {
                let root = std::env::var(key).ok()?;
                let root = root.trim_end_matches(['/', '\\']);
                if root.is_empty() {
                    return None;
                }
                let path = root
                    .split(['/', '\\'])
                    .map(regex::escape)
                    .collect::<Vec<_>>()
                    .join(r"[\\/]+");
                // Escaped separators and a path that ends at the folder itself count too.
                let pattern = Regex::new(&format!(r"(?i){path}(\W|$)")).ok()?;
                Some((pattern, format!("%{key}%$1")))
            })
            // A recording can predate a Windows account rename. A name may contain spaces when
            // a separator follows it; otherwise it ends at the first space or quote.
            .chain([
                (
                    Regex::new(r#"(?i)[a-z]:[\\/]+Users[\\/]+[^\\/\r\n"'`<>|:*?]+([\\/])"#)
                        .unwrap(),
                    "%USERPROFILE%$1".into(),
                ),
                (
                    Regex::new(r#"(?i)[a-z]:[\\/]+Users[\\/]+[^\\/\s"'`<>|:*?]+"#).unwrap(),
                    "%USERPROFILE%".into(),
                ),
            ])
            .collect()
    });
    for (pattern, replacement) in ROOTS.iter() {
        if pattern.is_match(&text) {
            text = pattern
                .replace_all(&text, replacement.as_str())
                .into_owned();
        }
    }
    text
}

pub fn default_notes_root() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_default()
        .join("Documents/avatar-hub/notes")
}

pub fn export_note_file(db: &Db, id: i64, notes_root: &Path) -> Result<PathBuf> {
    let note = note_by_id(db, id)?;
    let avatar = note.avatar_id.as_deref();
    let name: Option<String> = match avatar {
        Some(avatar) => db
            .conn
            .query_row(
                &format!("{AVATAR_ROWS} SELECT name FROM avatar_rows WHERE id = ?1"),
                [avatar],
                |row| row.get(0),
            )
            .optional()?,
        None => None,
    };
    let folder = name
        .as_deref()
        .or(note.context.name_as_worn.as_deref())
        .and_then(safe_folder_name)
        .or_else(|| avatar.and_then(safe_folder_name))
        .unwrap_or_else(|| "General".into());
    let date = DateTime::from_timestamp_millis(note.created_ms)
        .ok_or_else(|| Error::Other("note creation time is out of range".into()))?;
    let dir = notes_root.join(folder);
    fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{}-{id}.md", date.format("%Y-%m-%d")));
    let mut staging = tempfile::NamedTempFile::new_in(&dir)?;
    staging.write_all(render_markdown(&note).as_bytes())?;
    staging.persist(&path).map_err(|error| error.error)?;
    Ok(path)
}

fn safe_folder_name(raw: &str) -> Option<String> {
    let name: String = raw
        .chars()
        .take(120)
        .map(|ch| {
            if ch.is_control() || "<>:\"/\\|?*".contains(ch) {
                '_'
            } else {
                ch
            }
        })
        .collect();
    let name = name.trim().trim_end_matches(['.', ' ']);
    let stem = name.split('.').next()?.trim_end().to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ["COM", "LPT"].iter().any(|prefix| {
            stem.strip_prefix(prefix).is_some_and(|suffix| {
                matches!(
                    suffix,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            })
        });
    (!name.is_empty() && !reserved).then(|| name.to_owned())
}
