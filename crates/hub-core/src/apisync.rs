use std::collections::HashSet;
use std::fs::{self, OpenOptions, TryLockError};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use image::{ImageDecoder, ImageFormat, ImageReader};
use rusqlite::{params, Transaction, TransactionBehavior};

use crate::db::{read_meta, write_meta, Db};
use crate::names::normalize_name;
use crate::queries::{thumbnail, DAY_MS};
use crate::vrcapi::{valid_avatar_id, ApiAvatar, ApiClient, OwnAvatarList};
use crate::{Error, Result};

const LAST_SYNC: &str = "api_last_sync_ms";
const PUBLIC_IDS: &str = "api_public_ids";
const AUTO_SYNC: &str = "api_auto_sync";
const THUMBNAILS: &str = "api_thumbnails";

pub struct SyncReport {
    pub avatars: usize,
    pub known_avatars: usize,
    pub new: usize,
    pub list_incomplete: bool,
    pub thumbs: usize,
    pub thumb_errors: usize,
    pub first_thumb_error: Option<String>,
    pub public_ids: Vec<String>,
}

impl SyncReport {
    pub fn list_warning(&self) -> Option<String> {
        self.list_incomplete.then(|| {
            let counts = if self.avatars < self.known_avatars {
                format!(
                    "VRChat listed {} of your {} known avatars.",
                    self.avatars, self.known_avatars
                )
            } else {
                format!(
                    "VRChat listed {} avatars. This catalog already knew about {}.",
                    self.avatars, self.known_avatars
                )
            };
            format!("{counts} Some may be missing or deleted. Try again later.")
        })
    }
}

pub fn sync_own_avatars(
    db: &Db,
    data_dir: &Path,
    api: &mut ApiClient,
    now_ms: i64,
    force: bool,
) -> Result<Option<SyncReport>> {
    sync_own_avatars_reporting(db, data_dir, api, now_ms, force, |_| {})
}

pub enum SyncUpdate {
    ListSaved,
    ThumbnailSaved { id: String, path: PathBuf },
}

pub fn last_sync(db: &Db) -> Result<Option<i64>> {
    Ok(read_meta(&db.conn, LAST_SYNC)?.and_then(|last| last.parse().ok()))
}

/// Whether the window pulls the own-avatar list by itself once a day (default on).
/// The "Get all my avatars" button pulls regardless.
pub fn auto_sync_enabled(db: &Db) -> Result<bool> {
    Ok(read_meta(&db.conn, AUTO_SYNC)?.as_deref() != Some("0"))
}

pub fn set_auto_sync(db: &Db, on: bool) -> Result<()> {
    write_meta(&db.conn, AUTO_SYNC, if on { "1" } else { "0" })
}

/// Whether a pull also downloads thumbnails (default on). Thumbnails already saved stay.
pub fn thumbnails_enabled(db: &Db) -> Result<bool> {
    Ok(read_meta(&db.conn, THUMBNAILS)?.as_deref() != Some("0"))
}

pub fn set_thumbnails(db: &Db, on: bool) -> Result<()> {
    write_meta(&db.conn, THUMBNAILS, if on { "1" } else { "0" })
}

pub fn public_ids(db: &Db) -> Result<Vec<String>> {
    if let Some(ids) = read_meta(&db.conn, PUBLIC_IDS)? {
        return Ok(serde_json::from_str(&ids)?);
    }
    // DBs synced before the list was cached have only per-avatar release status.
    let mut rows = db.conn.prepare_cached(
        "SELECT id FROM avatar WHERE owned = 1 AND release_status = 'public'
         AND instr(',' || sources || ',', ',api,') > 0 ORDER BY id",
    )?;
    let ids = rows.query_map([], |row| row.get(0))?;
    Ok(ids.collect::<rusqlite::Result<_>>()?)
}

pub fn sync_own_avatars_reporting(
    db: &Db,
    data_dir: &Path,
    api: &mut ApiClient,
    now_ms: i64,
    force: bool,
    mut updated: impl FnMut(SyncUpdate),
) -> Result<Option<SyncReport>> {
    if !force && (!auto_sync_enabled(db)? || synced_today(db, now_ms)?) {
        return Ok(None);
    }
    fs::create_dir_all(data_dir)?;
    // Hold a process-independent lock across the list and thumbnail requests
    // without holding a SQLite write transaction while the logger is running.
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(data_dir.join(".api-sync.lock"))?;
    match lock.try_lock() {
        Ok(()) => (),
        Err(TryLockError::WouldBlock) => {
            return Err(Error::Other("avatar sync is already running".into()))
        }
        Err(TryLockError::Error(error)) => return Err(error.into()),
    }
    if !force && synced_today(db, now_ms)? {
        return Ok(None);
    }

    let OwnAvatarList {
        avatars,
        incomplete,
    } = api
        .own_avatars()
        .map_err(|error| Error::Other(error.to_string()))?;
    let known_avatars: usize = db.conn.query_row(
        "SELECT count(*) FROM avatar WHERE owned = 1
         AND instr(',' || sources || ',', ',api,') > 0",
        [],
        |row| row.get(0),
    )?;
    let seen: HashSet<_> = avatars.iter().map(|avatar| avatar.id.as_str()).collect();
    let mut current_public_ids: Vec<_> = avatars
        .iter()
        .filter(|avatar| avatar.release_status == "public")
        .map(|avatar| avatar.id.clone())
        .collect();
    // Omitted avatars keep their last known public warning even if the total grew.
    current_public_ids.extend(
        public_ids(db)?
            .into_iter()
            .filter(|id| !seen.contains(id.as_str())),
    );
    api.check_active()?;
    let new = store_avatars(db, &avatars, &current_public_ids, now_ms)?;
    let mut report = SyncReport {
        avatars: avatars.len(),
        known_avatars,
        new,
        list_incomplete: incomplete || avatars.len() < known_avatars,
        thumbs: 0,
        thumb_errors: 0,
        first_thumb_error: None,
        public_ids: current_public_ids,
    };
    updated(SyncUpdate::ListSaved);
    if !thumbnails_enabled(db)? {
        return Ok(Some(report));
    }
    let mut fetch_thumbnail =
        |api: &mut ApiClient, id: &str, url: &str| match sync_thumbnail(db, data_dir, api, id, url)
        {
            Ok(Some(path)) => {
                report.thumbs += 1;
                updated(SyncUpdate::ThumbnailSaved {
                    id: id.to_owned(),
                    path,
                });
            }
            Ok(None) => (),
            Err(error) => {
                report.thumb_errors += 1;
                report
                    .first_thumb_error
                    .get_or_insert_with(|| error.to_string());
            }
        };
    for avatar in &avatars {
        api.check_active()?;
        if let Some(url) = &avatar.thumbnail_url {
            fetch_thumbnail(api, &avatar.id, url);
        }
    }
    for (id, url) in missing_owned_thumbnails(db, data_dir, &seen)? {
        api.check_active()?;
        api.allow_stored_thumbnail(&url);
        fetch_thumbnail(api, &id, &url);
    }
    Ok(Some(report))
}

fn missing_owned_thumbnails(
    db: &Db,
    data_dir: &Path,
    listed: &HashSet<&str>,
) -> Result<Vec<(String, String)>> {
    let mut query = db.conn.prepare_cached(
        "SELECT id, thumbnail_url FROM avatar WHERE owned = 1 AND thumbnail_url IS NOT NULL
         ORDER BY id",
    )?;
    let rows = query.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get(1)?)))?;
    let mut missing = Vec::new();
    for row in rows {
        let (id, url) = row?;
        if valid_avatar_id(&id)
            && !listed.contains(id.as_str())
            && thumbnail(data_dir, &id).is_none()
        {
            missing.push((id, url));
        }
    }
    Ok(missing)
}

fn synced_today(db: &Db, now_ms: i64) -> Result<bool> {
    Ok(last_sync(db)?.is_some_and(|last| now_ms.saturating_sub(last) < DAY_MS))
}

fn store_avatars(
    db: &Db,
    avatars: &[ApiAvatar],
    public_ids: &[String],
    now_ms: i64,
) -> Result<usize> {
    let tx = Transaction::new_unchecked(&db.conn, TransactionBehavior::Immediate)?;
    let mut new = 0;
    {
        let mut exists = tx.prepare_cached("SELECT EXISTS (SELECT 1 FROM avatar WHERE id = ?1)")?;
        let mut upsert = tx.prepare_cached(
            "INSERT INTO avatar (
                id, name, owned, release_status, thumbnail_url, sources, server_version, performance, api_updated_at
             ) VALUES (?1, ?2, 1, ?3, ?4, 'api', ?5, ?6, ?7)
             ON CONFLICT(id) DO UPDATE SET
                 name = excluded.name,
                 owned = 1,
                 release_status = excluded.release_status,
                 thumbnail_url = excluded.thumbnail_url,
                 server_version = excluded.server_version,
                 performance = excluded.performance,
                 api_updated_at = excluded.api_updated_at,
                 sources = CASE WHEN avatar.sources = '' THEN 'api'
                                WHEN instr(',' || avatar.sources || ',', ',api,') > 0 THEN avatar.sources
                                ELSE avatar.sources || ',api' END",
        )?;
        // The existing avatar queries prefer the newest observed name from avatar_name.
        let mut name = tx.prepare_cached(
            "INSERT INTO avatar_name (avatar_id, name_norm, name_raw, first_seen_ms, last_seen_ms)
             VALUES (?1, ?2, ?3, ?4, ?4)
             ON CONFLICT(avatar_id, name_norm) DO UPDATE SET
                 name_raw = CASE WHEN excluded.last_seen_ms >= avatar_name.last_seen_ms
                                 THEN excluded.name_raw ELSE avatar_name.name_raw END,
                 first_seen_ms = min(avatar_name.first_seen_ms, excluded.first_seen_ms),
                 last_seen_ms = max(avatar_name.last_seen_ms, excluded.last_seen_ms)",
        )?;
        for avatar in avatars {
            new += usize::from(!exists.query_row([&avatar.id], |row| row.get::<_, bool>(0))?);
            upsert.execute(params![
                avatar.id,
                avatar.name,
                avatar.release_status,
                avatar.thumbnail_url,
                avatar.version,
                avatar.performance,
                avatar.updated_at,
            ])?;
            name.execute(params![
                avatar.id,
                normalize_name(&avatar.name),
                avatar.name,
                now_ms
            ])?;
        }
    }
    // Record the successful list refresh even if a later thumbnail needs a manual retry.
    let previous = read_meta(&tx, LAST_SYNC)?.and_then(|last| last.parse::<i64>().ok());
    let stamp = previous.map_or(now_ms, |last| last.max(now_ms));
    write_meta(&tx, LAST_SYNC, &stamp.to_string())?;
    write_meta(&tx, PUBLIC_IDS, &serde_json::to_string(public_ids)?)?;
    tx.commit()?;
    Ok(new)
}

fn sync_thumbnail(
    db: &Db,
    data_dir: &Path,
    api: &mut ApiClient,
    id: &str,
    url: &str,
) -> Result<Option<PathBuf>> {
    let key = format!("api_thumb_url:{id}");
    if read_meta(&db.conn, &key)?.as_deref() == Some(url) && thumbnail(data_dir, id).is_some() {
        return Ok(None);
    }
    let bytes = api
        .image(url)
        .map_err(|error| Error::Other(error.to_string()))?;
    let format = image::guess_format(&bytes)
        .map_err(|_| Error::Other("Unsupported VRChat thumbnail format".into()))?;
    let (extension, previous) = match format {
        ImageFormat::Png | ImageFormat::WebP => ("png", "jpg"),
        ImageFormat::Jpeg => ("jpg", "png"),
        _ => return Err(Error::Other("Unsupported VRChat thumbnail format".into())),
    };
    let dir = data_dir.join("thumbs");
    fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{id}.{extension}"));
    let mut file = tempfile::NamedTempFile::new_in(&dir)?;
    let mut reader = ImageReader::with_format(std::io::Cursor::new(&bytes), format);
    let mut limits = crate::photos::image_limits(4096, 96 * 1024 * 1024);
    reader.limits(limits.clone());
    if format == ImageFormat::WebP {
        let image = reader
            .decode()
            .map_err(|error| Error::Other(format!("could not decode WebP thumbnail: {error}")))?;
        image
            .write_to(&mut file, ImageFormat::Png)
            .map_err(|error| Error::Other(format!("could not save thumbnail as PNG: {error}")))?;
    } else {
        // Slint decodes these later. Validate the output size before caching.
        let decoder = reader
            .into_decoder()
            .map_err(|e| Error::Other(e.to_string()))?;
        limits
            .reserve(decoder.total_bytes())
            .map_err(|e| Error::Other(e.to_string()))?;
        file.write_all(&bytes)?;
    }
    api.check_active()?;
    file.persist(&path).map_err(|error| error.error)?;
    // Remove the previous format so the tile sees the fresh image.
    match fs::remove_file(dir.join(format!("{id}.{previous}"))) {
        Ok(()) => (),
        Err(error) if error.kind() == ErrorKind::NotFound => (),
        Err(error) => return Err(error.into()),
    }
    write_meta(&db.conn, &key, url)?;
    Ok(Some(path))
}
