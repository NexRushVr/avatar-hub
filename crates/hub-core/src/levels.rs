//! The window's display level, stored in meta without a schema change.

use rusqlite::OptionalExtension;

use crate::{db::Db, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum Level {
    Minimal,
    #[default]
    Standard,
    Everything,
}

impl Level {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Minimal => "minimal",
            Self::Standard => "standard",
            Self::Everything => "everything",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "minimal" => Some(Self::Minimal),
            "standard" => Some(Self::Standard),
            "everything" => Some(Self::Everything),
            _ => None,
        }
    }

    pub fn index(self) -> i32 {
        match self {
            Self::Minimal => 0,
            Self::Standard => 1,
            Self::Everything => 2,
        }
    }

    pub fn from_index(index: i32) -> Option<Self> {
        match index {
            0 => Some(Self::Minimal),
            1 => Some(Self::Standard),
            2 => Some(Self::Everything),
            _ => None,
        }
    }
}

pub fn level(db: &Db) -> Result<Level> {
    let value: Option<String> = db
        .conn
        .query_row("SELECT value FROM meta WHERE key = 'ui_level'", [], |row| {
            row.get(0)
        })
        .optional()?;
    Ok(value.as_deref().and_then(Level::parse).unwrap_or_default())
}

pub fn set_level(db: &Db, level: Level) -> Result<()> {
    db.conn.execute(
        "INSERT INTO meta (key, value) VALUES ('ui_level', ?1)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [level.as_str()],
    )?;
    Ok(())
}
