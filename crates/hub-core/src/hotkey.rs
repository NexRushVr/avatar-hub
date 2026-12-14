use rusqlite::OptionalExtension;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN, VK_F1, VK_SPACE,
};

use crate::db::Db;
use crate::{Error, Result};

pub const DEFAULT: &str = "Ctrl+Alt+A";
const INVALID: &str =
    "Use Ctrl, Alt, Shift or Win plus Space, a letter, a digit or F1–F24. Use off to disable.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hotkey {
    pub modifiers: u32,
    pub key: u32,
}

impl Hotkey {
    pub fn parse(value: &str) -> std::result::Result<Option<Self>, &'static str> {
        let value = value.trim().to_ascii_lowercase();
        if value == "off" {
            return Ok(None);
        }
        let (modifiers, key) = value.rsplit_once('+').ok_or(INVALID)?;
        let mut mask = 0;
        for modifier in modifiers.split('+').map(str::trim) {
            let bit = match modifier {
                "ctrl" => MOD_CONTROL,
                "alt" => MOD_ALT,
                "shift" => MOD_SHIFT,
                "win" => MOD_WIN,
                _ => return Err(INVALID),
            };
            if mask & bit != 0 {
                return Err(INVALID);
            }
            mask |= bit;
        }
        let key = match key.trim() {
            "space" => VK_SPACE.into(),
            key => match key.as_bytes() {
                [ch] if ch.is_ascii_alphanumeric() => ch.to_ascii_uppercase().into(),
                [b'f', ..] => {
                    let number = key[1..].parse::<u32>().map_err(|_| INVALID)?;
                    if !(1..=24).contains(&number) {
                        return Err(INVALID);
                    }
                    u32::from(VK_F1) + number - 1
                }
                _ => return Err(INVALID),
            },
        };
        Ok(Some(Self {
            modifiers: mask,
            key,
        }))
    }
}

pub fn setting(db: &Db) -> Result<String> {
    Ok(db
        .conn
        .query_row("SELECT value FROM meta WHERE key = 'hotkey'", [], |row| {
            row.get(0)
        })
        .optional()?
        .unwrap_or_else(|| DEFAULT.into()))
}

pub fn set(db: &Db, value: &str) -> Result<String> {
    let value = value.trim();
    let value = match Hotkey::parse(value).map_err(|message| Error::Other(message.into()))? {
        Some(_) => value,
        None => "off",
    };
    db.conn.execute(
        "INSERT INTO meta (key, value) VALUES ('hotkey', ?1)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [value],
    )?;
    Ok(value.into())
}
