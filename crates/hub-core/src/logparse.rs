use std::io::{self, BufRead};
use std::sync::LazyLock;

use chrono::FixedOffset;
use regex::{Captures, Regex};

use crate::time::{parse_log_ts, parse_log_ts_local};

/// Keep incomplete lines across live polls, including the discard state.
#[derive(Default)]
pub(crate) struct LogLine {
    pub bytes: Vec<u8>,
    pub oversized: bool,
    pub complete: bool,
}

impl LogLine {
    pub fn read(&mut self, reader: &mut impl BufRead) -> io::Result<u64> {
        const MAX_LINE: usize = 1024 * 1024;
        if self.complete {
            self.bytes.clear();
            self.oversized = false;
            self.complete = false;
        }
        let mut read = 0;
        while !self.complete {
            let buffer = match reader.fill_buf() {
                Ok(bytes) => bytes,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(err),
            };
            let Some(part) = buffer.split_inclusive(|b| *b == b'\n').next() else {
                break;
            };
            let len = part.len();
            self.complete = part.ends_with(b"\n");
            self.oversized |= self.bytes.len() + len > MAX_LINE;
            if !self.oversized {
                self.bytes.extend_from_slice(part);
            }
            reader.consume(len);
            read += len as u64;
        }
        Ok(read)
    }
}

static LOG_LINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^([0-9]{4}\.[0-9]{2}\.[0-9]{2} [0-9]{2}:[0-9]{2}:[0-9]{2})[ \t]+(?:[A-Za-z]+[ \t]+-[ \t]+)?(.*)$")
        .unwrap()
});
static LOGIN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:\[Authentication(?: - [^\]]+)?\] )?(?:(?:Preforming|Performing) )?post login checks for (.+) \((usr_[A-Za-z0-9_-]+)\)$")
        .unwrap()
});
static EXTRA_DELIMITER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(?:^|\s)to\s+avatar(?:\s|$)").unwrap());
static AVATAR_MENTION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)a\s*v\s*(?:a\s*t\s*a\s*r|t\s*r\s*_)").unwrap());
static AVATAR_DATA: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(Loading|Saving) Avatar Data:(avtr_[A-Za-z0-9_-]+)$").unwrap());
static JOINING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\[Behaviour\] Joining (wrld_[A-Za-z0-9_-]+):\S+.*$").unwrap());
static OSC_QUERY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^Advertising Service VRChat-Client-\S+ of type OSCQuery on ([0-9]+)$").unwrap()
});
static QUIT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^VRCApplication: HandleApplicationQuit at [0-9]+(?:\.[0-9]+)?$").unwrap()
});

#[derive(Debug, Clone, PartialEq)]
pub enum LogEvent {
    LoggedIn {
        ts: i64,
        display_name: String,
        user_id: String,
    },
    Switch {
        ts: i64,
        name_raw: String,
    },
    LoadAvatarData {
        ts: i64,
        avatar_id: String,
    },
    SaveAvatarData {
        ts: i64,
        avatar_id: String,
    },
    EnteringRoom {
        ts: i64,
        world_name: String,
    },
    Joining {
        ts: i64,
        world_id: String,
    },
    LeftRoom {
        ts: i64,
    },
    OscQueryPort {
        ts: i64,
        port: u16,
    },
    Quit {
        ts: i64,
    },
}

/// Reads one game log, line by line.
/// PRIVACY: avatar-hub records the local player's avatar use only. Lines about OTHER players' avatars
/// ("Switching <other> to avatar …", "Loading avatar for <other>", avatar download/API lines) are
/// dropped here and never become events. Until the login line identifies the local player, every switch is dropped.
pub struct LogParser {
    own_name: Option<String>,
    offset: Option<FixedOffset>,
}

impl LogParser {
    pub fn new(offset: FixedOffset) -> Self {
        Self {
            own_name: None,
            offset: Some(offset),
        }
    }

    pub fn new_local() -> Self {
        Self {
            own_name: None,
            offset: None,
        }
    }

    pub fn own_name(&self) -> Option<&str> {
        self.own_name.as_deref()
    }

    pub fn parse(&mut self, line: &str) -> Option<LogEvent> {
        let log = log_line(line)?;
        let message = log.get(2)?.as_str();
        let ts = match self.offset {
            Some(offset) => parse_log_ts(&log[1], offset),
            None => parse_log_ts_local(&log[1]),
        }?;

        if let Some(login) = LOGIN.captures(message) {
            let display_name = login[1].to_owned();
            self.own_name = Some(display_name.clone());
            return Some(LogEvent::LoggedIn {
                ts,
                display_name,
                user_id: login[2].to_owned(),
            });
        }
        if let Some(name) = message
            .strip_prefix("[Behaviour] ")
            .and_then(|text| own_switch(text, self.own_name()))
        {
            return Some(LogEvent::Switch {
                ts,
                name_raw: name.to_owned(),
            });
        }
        if let Some(avatar_data) = AVATAR_DATA.captures(message) {
            let avatar_id = avatar_data[2].to_owned();
            return Some(match &avatar_data[1] {
                "Loading" => LogEvent::LoadAvatarData { ts, avatar_id },
                _ => LogEvent::SaveAvatarData { ts, avatar_id },
            });
        }
        if let Some(world_name) = message.strip_prefix("[Behaviour] Entering Room: ") {
            return Some(LogEvent::EnteringRoom {
                ts,
                world_name: world_name.to_owned(),
            });
        }
        if let Some(joining) = JOINING.captures(message) {
            return Some(LogEvent::Joining {
                ts,
                world_id: joining[1].to_owned(),
            });
        }
        if message == "[Behaviour] OnLeftRoom" {
            return Some(LogEvent::LeftRoom { ts });
        }
        if let Some(osc) = OSC_QUERY.captures(message) {
            return Some(LogEvent::OscQueryPort {
                ts,
                port: osc[1].parse().ok()?,
            });
        }
        QUIT.is_match(message).then_some(LogEvent::Quit { ts })
    }
}

/// Only complete, recognized local messages may carry avatar details into copies.
pub fn is_other_player_avatar_line(line: &str, own_name: Option<&str>) -> bool {
    if !AVATAR_MENTION.is_match(line) {
        return false;
    }
    let (Some(name), Some(log)) = (own_name, log_line(line)) else {
        return true;
    };
    let message = &log[2];
    if AVATAR_DATA.is_match(message) {
        return false;
    }
    let Some(text) = message.strip_prefix("[Behaviour] ") else {
        return true;
    };
    own_switch(text, Some(name)).is_none() && text.strip_prefix("Loading avatar for ") != Some(name)
}

fn own_switch<'a>(text: &'a str, own_name: Option<&str>) -> Option<&'a str> {
    let (player, avatar) = text.strip_prefix("Switching ")?.split_once(" to avatar ")?;
    // A second delimiter could be part of another player's display name.
    (player == own_name? && !EXTRA_DELIMITER.is_match(avatar)).then_some(avatar)
}

#[derive(Default)]
pub(crate) struct AvatarFilter {
    skipping: bool,
}

impl AvatarFilter {
    pub fn skip_message(&mut self) {
        self.skipping = true;
    }

    pub fn keep(&mut self, line: &str, own_name: Option<&str>) -> bool {
        // A dropped message can continue across any number of untimestamped lines.
        if self.skipping && log_line(line).is_none() {
            return false;
        }
        self.skipping = is_other_player_avatar_line(line, own_name);
        !self.skipping
    }
}

fn log_line(line: &str) -> Option<Captures<'_>> {
    LOG_LINE.captures(line.trim_end_matches(['\r', '\n']))
}

pub fn event_ts(ev: &LogEvent) -> i64 {
    match ev {
        LogEvent::LoggedIn { ts, .. }
        | LogEvent::Switch { ts, .. }
        | LogEvent::LoadAvatarData { ts, .. }
        | LogEvent::SaveAvatarData { ts, .. }
        | LogEvent::EnteringRoom { ts, .. }
        | LogEvent::Joining { ts, .. }
        | LogEvent::LeftRoom { ts }
        | LogEvent::OscQueryPort { ts, .. }
        | LogEvent::Quit { ts } => *ts,
    }
}
