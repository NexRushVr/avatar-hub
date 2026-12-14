use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use serde::Deserialize;

use crate::Result;

pub fn normalize_name(raw: &str) -> String {
    raw.trim().replace('\u{2024}', ".")
}

/// Find the first unused name with a spreadsheet-style suffix (A through Z, AA, AB, …).
pub fn next_suggestion(base: &str, taken: impl IntoIterator<Item = impl AsRef<str>>) -> String {
    let taken: HashSet<_> = taken
        .into_iter()
        .map(|name| name.as_ref().to_lowercase())
        .collect();
    for mut index in 0..=taken.len() {
        let mut letters = Vec::new();
        loop {
            letters.push(char::from(b'A' + (index % 26) as u8));
            if index < 26 {
                break;
            }
            index = index / 26 - 1;
        }
        let letters: String = letters.into_iter().rev().collect();
        let candidate = format!("{base} {letters}");
        if !taken.contains(&candidate.to_lowercase()) {
            return candidate;
        }
    }
    unreachable!("there are more candidates than taken names")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NameMatch {
    One(String),
    Many(Vec<String>),
    None,
}

#[derive(Default)]
pub struct AvatarNameIndex {
    names: HashMap<String, BTreeSet<String>>,
}

#[derive(Deserialize)]
struct OscName {
    name: String,
}

impl AvatarNameIndex {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(&mut self, name_raw: &str, avatar_id: &str) {
        self.names
            .entry(normalize_name(name_raw))
            .or_default()
            .insert(avatar_id.to_owned());
    }

    pub fn load_osc_dir(&mut self, dir: &Path) -> Result<usize> {
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error)
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) =>
            {
                return Ok(0);
            }
            Err(error) => return Err(error.into()),
        };
        let mut loaded = 0;
        for entry in entries.flatten() {
            let file_name = entry.file_name();
            let Some(avatar_id) = file_name
                .to_str()
                .and_then(|name| name.strip_suffix(".json"))
            else {
                continue;
            };
            if !avatar_id.starts_with("avtr_") || !entry.file_type().is_ok_and(|ty| ty.is_file()) {
                continue;
            }
            let Ok(raw) = fs::File::open(entry.path()).and_then(crate::read_json_bytes) else {
                continue;
            };
            let json = raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&raw);
            if let Ok(avatar) = serde_json::from_slice::<OscName>(json) {
                self.add(&avatar.name, avatar_id);
                loaded += 1;
            }
        }
        Ok(loaded)
    }

    pub fn lookup(&self, name_raw: &str) -> NameMatch {
        let Some(ids) = self.names.get(&normalize_name(name_raw)) else {
            return NameMatch::None;
        };
        match ids.first() {
            Some(id) if ids.len() == 1 => NameMatch::One(id.clone()),
            Some(_) => NameMatch::Many(ids.iter().cloned().collect()),
            None => NameMatch::None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::next_suggestion;

    #[test]
    fn suggestion_starts_at_a() {
        assert_eq!(
            next_suggestion("Folder", std::iter::empty::<&str>()),
            "Folder A"
        );
    }

    #[test]
    fn suggestion_skips_taken_case_insensitive() {
        assert_eq!(next_suggestion("Look", ["Look a"]), "Look B");
        assert_eq!(next_suggestion("Look", ["look A"]), "Look B");
    }

    #[test]
    fn suggestion_fills_gap() {
        assert_eq!(next_suggestion("Look", ["Look A", "Look C"]), "Look B");
    }

    #[test]
    fn suggestion_after_z_is_aa() {
        let names = ('A'..='Z').map(|letter| format!("Folder {letter}"));
        assert_eq!(next_suggestion("Folder", names.clone()), "Folder AA");
        assert_eq!(
            next_suggestion("Folder", names.chain(["Folder AA".into()])),
            "Folder AB"
        );
    }

    #[test]
    fn suggestion_ignores_similar_names() {
        assert_eq!(next_suggestion("Look", ["Look Alpha", "Looks A"]), "Look A");
    }
}
