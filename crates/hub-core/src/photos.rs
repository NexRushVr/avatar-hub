use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use chrono::{Local, NaiveDateTime, TimeZone};
use image::{ImageFormat, ImageReader, Limits};
use regex::Regex;
use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};

use crate::db::Db;
use crate::gaps::{recorded_gaps, Gap, BEAT_GRACE_MS};
use crate::names::normalize_name;
use crate::{Error, Result};

static PHOTO_NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\AVRChat_([0-9]{4}-[0-9]{2}-[0-9]{2}_[0-9]{2}-[0-9]{2}-[0-9]{2}\.[0-9]{3})_[0-9]+x[0-9]+\.png\z")
        .unwrap()
});

#[derive(Debug, PartialEq, Eq)]
pub struct Photo {
    pub path: PathBuf,
    pub taken_ms: i64,
    pub local: bool,
}

/// Default for the photo root setting. Windows can redirect Pictures to OneDrive.
pub fn default_photo_root() -> PathBuf {
    #[cfg(windows)]
    if let Some(pictures) = known_pictures() {
        return pictures.join("VRChat");
    }
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_default()
        .join("Pictures/VRChat")
}

#[cfg(windows)]
fn known_pictures() -> Option<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::ptr::null_mut;
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::{
        FOLDERID_Pictures, SHGetKnownFolderPath, KF_FLAG_DONT_VERIFY,
    };

    let mut wide = null_mut();
    // The shell supplies a nul-terminated, COM-allocated string on success.
    unsafe {
        let hr = SHGetKnownFolderPath(
            &FOLDERID_Pictures,
            KF_FLAG_DONT_VERIFY as u32,
            null_mut(),
            &mut wide,
        );
        let path = if hr >= 0 && !wide.is_null() {
            let len = (0..).find(|&offset| *wide.add(offset) == 0)?;
            Some(PathBuf::from(OsString::from_wide(
                std::slice::from_raw_parts(wide, len),
            )))
        } else {
            None
        };
        CoTaskMemFree(wide.cast());
        path
    }
}

pub fn parse_photo_name(name: &str) -> Option<i64> {
    let captures = PHOTO_NAME.captures(name)?;
    let taken = NaiveDateTime::parse_from_str(&captures[1], "%Y-%m-%d_%H-%M-%S%.3f").ok()?;
    // A name alone cannot distinguish the two occurrences of an ambiguous DST time.
    Some(
        Local
            .from_local_datetime(&taken)
            .single()?
            .timestamp_millis(),
    )
}

pub fn scan_photos(root: &Path) -> Result<Vec<Photo>> {
    let entries = match fs::read_dir(root) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        result => result?,
    };
    let mut photos = Vec::new();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let ty = entry.file_type()?;
        if ty.is_dir() && name.to_str().is_some_and(is_month_dir) {
            for child in fs::read_dir(entry.path())? {
                add_photo(child?, &mut photos)?;
            }
        } else if ty.is_file() {
            add_photo(entry, &mut photos)?;
        }
    }
    photos.sort_unstable_by(|a, b| {
        b.taken_ms
            .cmp(&a.taken_ms)
            .then_with(|| a.path.cmp(&b.path))
    });
    Ok(photos)
}

fn is_month_dir(name: &str) -> bool {
    name.len() == 7
        && name.split_once('-').is_some_and(|(year, month)| {
            year.len() == 4
                && year.bytes().all(|b| b.is_ascii_digit())
                && matches!(
                    month,
                    "01" | "02"
                        | "03"
                        | "04"
                        | "05"
                        | "06"
                        | "07"
                        | "08"
                        | "09"
                        | "10"
                        | "11"
                        | "12"
                )
        })
}

fn add_photo(entry: fs::DirEntry, photos: &mut Vec<Photo>) -> Result<()> {
    if let Some(taken_ms) = entry.file_name().to_str().and_then(parse_photo_name) {
        let metadata = match entry.metadata() {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            result => result?,
        };
        if metadata.is_file() {
            photos.push(Photo {
                path: entry.path(),
                taken_ms,
                local: is_local(&metadata),
            });
        }
    }
    Ok(())
}

#[cfg(windows)]
fn is_local(metadata: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN,
    };
    metadata.file_attributes()
        & (FILE_ATTRIBUTE_OFFLINE
            | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
            | FILE_ATTRIBUTE_RECALL_ON_OPEN)
        == 0
}

#[cfg(not(windows))]
fn is_local(_: &Metadata) -> bool {
    true
}

#[derive(Debug, PartialEq, Eq)]
pub enum PhotoMatch {
    Session {
        avatar_id: Option<String>,
        name: String,
        world: Option<String>,
    },
    Unmatched,
}

pub fn match_photo(db: &Db, taken_ms: i64) -> Result<PhotoMatch> {
    let tx = db.conn.unchecked_transaction()?;
    let matched = match_at(&tx, &recorded_gaps(&tx)?, taken_ms)?;
    tx.commit()?;
    Ok(matched)
}

fn match_at(conn: &Connection, gaps: &[Gap], taken_ms: i64) -> Result<PhotoMatch> {
    if gaps.iter().any(|gap| {
        gap.from_ms <= taken_ms
            && (taken_ms < gap.to_ms || (!gap.recovered && taken_ms == gap.to_ms))
    }) {
        return Ok(PhotoMatch::Unmatched);
    }
    // Choose the most recent switch first. An older open row must not win after a
    // subsequent log or after a newer session has already ended.
    let mut query = conn.prepare_cached(
        "WITH latest AS (
            SELECT * FROM session WHERE start_ms <= ?1
            ORDER BY start_ms DESC, log_file_id DESC LIMIT 1
         )
         SELECT s.avatar_id, s.name_raw, (
             SELECT coalesce(w.world_name, w.world_id) FROM session_world w
             WHERE w.log_file_id = s.log_file_id AND w.session_start_ms = s.start_ms
                 AND w.start_ms <= ?1 AND (w.end_ms IS NULL OR ?1 < w.end_ms)
             ORDER BY w.start_ms DESC LIMIT 1
         )
         FROM latest s JOIN log_file l ON l.id = s.log_file_id
         WHERE ?1 < s.end_ms OR (s.end_ms IS NULL AND s.end_kind = 'Open' AND NOT l.closed
             AND NOT EXISTS (SELECT 1 FROM log_file newer
                             WHERE newer.id <> l.id AND newer.first_ts_ms > s.start_ms
                             AND newer.first_ts_ms <= ?1)
             AND (l.last_ts_ms IS NULL OR ?1 <= l.last_ts_ms OR EXISTS (
                 SELECT 1 FROM logger_run WHERE started_ms <= ?1 AND last_beat_ms >= ?2
             )))",
    )?;
    let matched = query
        .query_row(
            params![taken_ms, taken_ms.saturating_sub(BEAT_GRACE_MS)],
            |row| {
                let raw: String = row.get(1)?;
                Ok(PhotoMatch::Session {
                    avatar_id: row.get(0)?,
                    name: normalize_name(&raw),
                    world: row.get(2)?,
                })
            },
        )
        .optional()?;
    Ok(matched.unwrap_or(PhotoMatch::Unmatched))
}

pub fn photos_for(db: &Db, root: &Path, avatar_id: &str) -> Result<Vec<Photo>> {
    let photos = scan_photos(root)?;
    let tx = db.conn.unchecked_transaction()?;
    let gaps = recorded_gaps(&tx)?;
    let mut matched = Vec::new();
    for photo in photos {
        if matches!(match_at(&tx, &gaps, photo.taken_ms)?,
            PhotoMatch::Session { avatar_id: Some(id), .. } if id == avatar_id)
        {
            matched.push(photo);
        }
    }
    tx.commit()?;
    Ok(matched)
}

pub(crate) fn image_limits(side: u32, bytes: u64) -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(side);
    limits.max_image_height = Some(side);
    limits.max_alloc = Some(bytes);
    limits
}

pub fn make_thumbnail(photo: &Photo, data_dir: &Path) -> Result<PathBuf> {
    if !photo.local {
        return Err(Error::CloudOnly);
    }
    let source = std::path::absolute(&photo.path)?;
    let metadata = source_metadata(&source)?;
    require_local_file(&metadata)?;
    let mut hash = Sha256::new();
    hash.update(source.as_os_str().as_encoded_bytes());
    hash.update(metadata.len().to_le_bytes());
    if let Ok(modified) = metadata.modified() {
        hash.update(format!("{modified:?}"));
    }
    let dir = data_dir.join("thumbs");
    let dest = dir.join(format!("photo-{}.jpg", hex::encode(hash.finalize())));
    if dest.is_file() {
        return Ok(dest);
    }

    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_NO_RECALL, FILE_SHARE_READ};
        options
            .custom_flags(FILE_FLAG_OPEN_NO_RECALL)
            .share_mode(FILE_SHARE_READ);
    }
    let mut file = options.open(source)?;
    require_local_file(&file.metadata()?)?;
    let png = pixel_chunks(&mut file)?;
    let image_error = |error: image::ImageError| Error::Other(format!("photo thumbnail: {error}"));
    let mut reader = ImageReader::with_format(Cursor::new(png), ImageFormat::Png);
    reader.limits(image_limits(8192, 384 * 1024 * 1024));
    let image = reader.decode().map_err(image_error)?;
    let image = if image.width().max(image.height()) > 512 {
        image.thumbnail(512, 512)
    } else {
        image
    };
    fs::create_dir_all(&dir)?;
    let mut staging = tempfile::NamedTempFile::new_in(&dir)?;
    image
        .write_to(&mut staging, ImageFormat::Jpeg)
        .map_err(image_error)?;
    match staging.persist_noclobber(&dest) {
        Ok(_) => (),
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => (),
        Err(error) => return Err(error.error.into()),
    }
    Ok(dest)
}

#[cfg(windows)]
fn source_metadata(path: &Path) -> io::Result<Metadata> {
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    // Use directory-entry attributes again. Recall-on-open can be visible only
    // during enumeration, and a placeholder's status may have changed since scan.
    for entry in fs::read_dir(parent)? {
        let entry = entry?;
        if entry.file_name() == name {
            return entry.metadata();
        }
    }
    Err(io::ErrorKind::NotFound.into())
}

#[cfg(not(windows))]
fn source_metadata(path: &Path) -> io::Result<Metadata> {
    fs::symlink_metadata(path)
}

fn require_local_file(metadata: &Metadata) -> Result<()> {
    if !is_local(metadata) {
        return Err(Error::CloudOnly);
    }
    if !metadata.is_file() {
        return Err(Error::Other("photo path must be a regular file".into()));
    }
    Ok(())
}

/// The image crate reads PNG text chunks by default. Seek past ancillary
/// chunks other than pixel transparency so EXIF, XMP and text remain unread.
fn pixel_chunks(file: &mut File) -> Result<Vec<u8>> {
    const SIGNATURE: [u8; 8] = *b"\x89PNG\r\n\x1a\n";
    const MAX_ENCODED_BYTES: u64 = 256 * 1024 * 1024;
    let mut header = [0; 8];
    file.read_exact(&mut header)?;
    if header != SIGNATURE {
        return Err(Error::Other("photo is not a PNG".into()));
    }
    let mut bytes = SIGNATURE.to_vec();
    loop {
        file.read_exact(&mut header)?;
        let len = u64::from(u32::from_be_bytes(header[..4].try_into().unwrap())) + 4; // CRC
        let kind = &header[4..];
        if kind[0].is_ascii_uppercase() || kind == b"tRNS" {
            if bytes.len() as u64 + 8 + len > MAX_ENCODED_BYTES {
                return Err(Error::Other(
                    "photo PNG data exceeds the thumbnail limit".into(),
                ));
            }
            bytes.extend_from_slice(&header);
            if io::copy(&mut file.take(len), &mut bytes)? != len {
                return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
            }
        } else {
            file.seek(SeekFrom::Current(len as i64))?;
        }
        if kind == b"IEND" {
            return Ok(bytes);
        }
    }
}

pub(crate) fn picture_key(avatar_id: &str) -> String {
    format!("picture:{avatar_id}")
}

pub fn set_avatar_picture(db: &Db, avatar_id: &str, thumb: &Path) -> Result<()> {
    let thumb = std::path::absolute(thumb)?;
    let path = thumb
        .to_str()
        .ok_or_else(|| Error::Other("photo thumbnail path is not Unicode".into()))?;
    db.conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![picture_key(avatar_id), path],
    )?;
    Ok(())
}
