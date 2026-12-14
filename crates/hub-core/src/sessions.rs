use std::collections::HashMap;
use std::time::Duration;

use crate::logparse::{event_ts, LogEvent};
use crate::names::{normalize_name, AvatarNameIndex, NameMatch};
use crate::oscquery::current_avatar_id;

const LOAD_WINDOW_MS: i64 = 30_000;
const JOIN_WINDOW_MS: i64 = 2_000;
const LIVE_SETTLE_MS: i64 = 3_000;
// Allow a live fallback after the load window, with a little room for the next log line.
const LIVE_STALE_MS: i64 = LOAD_WINDOW_MS + 5_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IdSource {
    Live,
    LoadLine,
    SameSession,
    NameMatch,
    Unmatched,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EndKind {
    Switch,
    Quit,
    EndOfLog,
    Open,
}

#[derive(Clone, Debug)]
pub struct WorldStint {
    pub start_ms: i64,
    pub end_ms: Option<i64>,
    pub world_id: Option<String>,
    pub world_name: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Session {
    pub start_ms: i64,
    pub end_ms: Option<i64>,
    pub end_kind: EndKind,
    pub avatar_id: Option<String>,
    pub name_raw: String,
    pub id_source: IdSource,
    pub candidates: Vec<String>,
    pub worlds: Vec<WorldStint>,
}

pub trait IdLookup {
    fn live_id(&mut self, switch_ts: i64) -> Option<String>;
    fn by_name(&self, name_raw: &str) -> NameMatch;
    fn set_oscquery_port(&mut self, _port: u16) {}
}

pub struct LiveIds<'a> {
    pub port: Option<u16>,
    pub now_ms: Box<dyn Fn() -> i64 + 'a>,
    pub index: &'a AvatarNameIndex,
}

impl IdLookup for LiveIds<'_> {
    fn set_oscquery_port(&mut self, port: u16) {
        self.port = Some(port);
    }

    fn live_id(&mut self, switch_ts: i64) -> Option<String> {
        let port = self.port?;
        if (self.now_ms)().saturating_sub(switch_ts) > LIVE_STALE_MS {
            return None;
        }
        current_avatar_id(port, Duration::from_secs(1))
    }

    fn by_name(&self, name_raw: &str) -> NameMatch {
        self.index.lookup(name_raw)
    }
}

struct PendingSwitch {
    ts: i64,
    name_raw: String,
    name_norm: String,
    avatar_id: Option<String>,
    id_source: IdSource,
    candidates: Vec<String>,
    room_events: Vec<LogEvent>,
}

impl PendingSwitch {
    fn close_to(&self, ts: i64) -> bool {
        (0..=LOAD_WINDOW_MS).contains(&ts.saturating_sub(self.ts))
    }
}

#[derive(Clone, Default)]
struct Timeline {
    closed: Vec<Session>,
    current: Option<Session>,
    room: Option<WorldStint>,
}

impl Timeline {
    fn start(&mut self, switch: &PendingSwitch) {
        if switch.avatar_id.is_some()
            && self
                .current
                .as_ref()
                .is_some_and(|current| current.avatar_id == switch.avatar_id)
        {
            return;
        }

        self.end(switch.ts, EndKind::Switch);
        let worlds = self
            .room
            .iter()
            .map(|room| WorldStint {
                start_ms: switch.ts,
                ..room.clone()
            })
            .collect();
        self.current = Some(Session {
            start_ms: switch.ts,
            end_ms: None,
            end_kind: EndKind::Open,
            avatar_id: switch.avatar_id.clone(),
            name_raw: switch.name_raw.clone(),
            id_source: switch.id_source,
            candidates: switch.candidates.clone(),
            worlds,
        });
    }

    fn end(&mut self, ts: i64, kind: EndKind) {
        if let Some(mut session) = self.current.take() {
            session.end_ms = Some(ts);
            session.end_kind = kind;
            if let Some(stint) = session.worlds.last_mut().filter(|w| w.end_ms.is_none()) {
                stint.end_ms = Some(ts);
            }
            self.closed.push(session);
        }
    }

    fn leave_room(&mut self, ts: i64) {
        self.room = None;
        if let Some(stint) = self
            .current
            .as_mut()
            .and_then(|session| session.worlds.last_mut())
            .filter(|w| w.end_ms.is_none())
        {
            stint.end_ms = Some(ts);
        }
    }

    fn room_event(&mut self, ev: &LogEvent) {
        match ev {
            LogEvent::EnteringRoom { ts, world_name } => {
                self.leave_room(*ts);
                let room = WorldStint {
                    start_ms: *ts,
                    end_ms: None,
                    world_id: None,
                    world_name: Some(world_name.clone()),
                };
                if let Some(session) = &mut self.current {
                    session.worlds.push(room.clone());
                }
                self.room = Some(room);
            }
            LogEvent::Joining { ts, world_id } => {
                if let Some(room) = self.room.as_mut().filter(|room| {
                    room.world_id.is_none()
                        && (0..=JOIN_WINDOW_MS).contains(&ts.saturating_sub(room.start_ms))
                }) {
                    room.world_id = Some(world_id.clone());
                    if let Some(stint) = self
                        .current
                        .as_mut()
                        .and_then(|s| s.worlds.last_mut())
                        .filter(|w| w.end_ms.is_none())
                    {
                        stint.world_id = room.world_id.clone();
                    }
                }
            }
            LogEvent::LeftRoom { ts } => self.leave_room(*ts),
            _ => (),
        }
    }
}

struct DeferredLoadCheck {
    switch_ts: i64,
    log_id: String,
    previous_id: Option<String>,
}

#[derive(Default)]
pub struct SessionBuilder {
    timeline: Timeline,
    pending: Option<PendingSwitch>,
    deferred_load_check: Option<DeferredLoadCheck>,
    seen: HashMap<String, String>,
    pub(crate) live_agreements: i64,
    pub(crate) live_disagreements: i64,
}

impl SessionBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn feed(&mut self, ev: &LogEvent, ids: &mut dyn IdLookup) {
        if matches!(ev, LogEvent::Switch { .. }) {
            // After another switch, OSCQuery may already describe the next avatar.
            self.deferred_load_check = None;
        }
        self.advance_time(event_ts(ev), ids);
        match ev {
            LogEvent::Switch { ts, name_raw } => {
                self.resolve_pending(*ts, ids);
                let name_norm = normalize_name(name_raw);
                let (avatar_id, id_source, candidates) = if let Some(id) = self.seen.get(&name_norm)
                {
                    (Some(id.clone()), IdSource::SameSession, Vec::new())
                } else {
                    match ids.by_name(name_raw) {
                        NameMatch::One(id) => (Some(id), IdSource::NameMatch, Vec::new()),
                        NameMatch::Many(ids) => (None, IdSource::Unmatched, ids),
                        NameMatch::None => (None, IdSource::Unmatched, Vec::new()),
                    }
                };
                self.pending = Some(PendingSwitch {
                    ts: *ts,
                    name_raw: name_raw.clone(),
                    name_norm,
                    avatar_id,
                    id_source,
                    candidates,
                    room_events: Vec::new(),
                });
            }
            LogEvent::LoadAvatarData { ts, avatar_id } => {
                if let Some(pending) = self.pending.as_mut().filter(|p| p.close_to(*ts)) {
                    pending.avatar_id = Some(avatar_id.clone());
                    pending.id_source = IdSource::LoadLine;
                    pending.candidates.clear();
                    self.resolve_pending(*ts, ids);
                }
            }
            LogEvent::Quit { ts } => {
                self.resolve_pending(*ts, ids);
                self.deferred_load_check = None;
                self.timeline.end(*ts, EndKind::Quit);
                self.timeline.room = None;
            }
            LogEvent::EnteringRoom { .. }
            | LogEvent::Joining { .. }
            | LogEvent::LeftRoom { .. } => {
                if let Some(pending) = &mut self.pending {
                    pending.room_events.push(ev.clone());
                } else {
                    self.timeline.room_event(ev);
                }
            }
            _ => (),
        }
    }

    pub fn sessions(&self) -> Vec<Session> {
        let mut timeline = self.timeline.clone();
        if let Some(pending) = &self.pending {
            for ev in &pending.room_events {
                timeline.room_event(ev);
            }
        }
        timeline.closed.extend(timeline.current);
        timeline.closed
    }

    pub fn finish(&mut self, last_line_ts: i64, ids: &mut dyn IdLookup) {
        self.advance_time(last_line_ts, ids);
        self.resolve_pending(last_line_ts, ids);
        self.deferred_load_check = None;
        self.timeline.end(last_line_ts, EndKind::EndOfLog);
    }

    pub(crate) fn advance_time(&mut self, ts: i64, ids: &mut dyn IdLookup) -> bool {
        if let Some(check) = self
            .deferred_load_check
            .take_if(|check| ts.saturating_sub(check.switch_ts) >= LIVE_SETTLE_MS)
        {
            if let Some(live_id) = ids
                .live_id(check.switch_ts)
                .filter(|id| Some(id.as_str()) != check.previous_id.as_deref())
            {
                self.cross_check(&live_id, &check.log_id, IdSource::LoadLine);
            }
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| ts.saturating_sub(pending.ts) > LOAD_WINDOW_MS)
        {
            self.resolve_pending(ts, ids);
            return true;
        }
        false
    }

    fn resolve_pending(&mut self, ts: i64, ids: &mut dyn IdLookup) {
        if let Some(mut pending) = self.pending.take() {
            // OSCQuery can keep returning the previous avatar while a different one loads.
            let previous_id = self
                .timeline
                .current
                .as_ref()
                .filter(|session| normalize_name(&session.name_raw) != pending.name_norm)
                .and_then(|session| session.avatar_id.as_deref());
            let log_id = pending.avatar_id.as_deref().filter(|_| {
                matches!(
                    pending.id_source,
                    IdSource::LoadLine | IdSource::SameSession
                )
            });
            if ts.saturating_sub(pending.ts) >= LIVE_SETTLE_MS {
                if let Some(live_id) = ids
                    .live_id(pending.ts)
                    .filter(|id| Some(id.as_str()) != previous_id)
                {
                    if let Some(log_id) = log_id {
                        self.cross_check(&live_id, log_id, pending.id_source);
                    } else {
                        pending.avatar_id = Some(live_id);
                        pending.id_source = IdSource::Live;
                        pending.candidates.clear();
                    }
                }
            } else if let (IdSource::LoadLine, Some(log_id)) = (pending.id_source, log_id) {
                self.deferred_load_check = Some(DeferredLoadCheck {
                    switch_ts: pending.ts,
                    log_id: log_id.to_owned(),
                    previous_id: previous_id.map(str::to_owned),
                });
            }
            if let Some(id) = &pending.avatar_id {
                self.seen.insert(pending.name_norm.clone(), id.clone());
            }
            self.timeline.start(&pending);
            for ev in &pending.room_events {
                self.timeline.room_event(ev);
            }
        }
    }

    fn cross_check(&mut self, live_id: &str, log_id: &str, source: IdSource) {
        if live_id == log_id {
            self.live_agreements += 1;
        } else {
            tracing::warn!(%live_id, %log_id, ?source, "Live avatar ID disagrees with the log");
            self.live_disagreements += 1;
        }
    }
}
