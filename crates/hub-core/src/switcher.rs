use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, ErrorKind};
use std::thread;
use std::time::{Duration, Instant};

use crate::db::Db;
use crate::logparse::{LogEvent, LogParser};
use crate::looks::look_for_avatar;
use crate::osc::{send_avatar_change, send_param, value_for, OscTarget, ParamValue};
use crate::oscquery::{current_avatar_id, input_target, live_parameters};
use crate::paths::{output_logs, VrchatPaths};
use crate::snapshots::params_for;
use crate::vrcapi::{ApiClient, ApiError};
use crate::{Error, Result};

const POLL_MS: i64 = 250;
const CONFIRM_MS: i64 = 10_000;
const SETTLE_MS: u64 = 2_000;
const OPTIONS_PER_CHECK: usize = 16;
const CHECK_ATTEMPTS: usize = 4;
pub const AVATAR_CHANGED: &str = "You changed avatar, so the look wasn't applied.";
pub const SWITCH_FAILED: &str =
    "VRChat didn't switch. Wear this avatar in VRChat first, then click the look.";
pub const NOT_CONFIRMED: &str =
    "Couldn't confirm your avatar. Wear it in VRChat with OSC on, then click the look again.";

/// The signed-in switch path for a plain avatar click when the game is closed.
pub struct ApiSwitch<'a> {
    api: &'a mut ApiClient,
}

impl<'a> ApiSwitch<'a> {
    pub fn new(api: &'a mut ApiClient) -> Self {
        Self { api }
    }

    pub fn select_avatar(&mut self, avatar_id: &str) -> std::result::Result<(), ApiError> {
        self.api.select_avatar(avatar_id)
    }
}

pub trait SwitchIo {
    fn send_change(&mut self, avatar_id: &str) -> Result<()>;
    fn send_param(&mut self, name: &str, v: &ParamValue) -> Result<()>;
    fn current_avatar(&mut self) -> Option<String>;
    fn known_params(&mut self) -> Option<Vec<(String, String)>>;
    fn sleep(&mut self, ms: u64);
    fn now_ms(&mut self) -> i64;
}

#[derive(Debug, PartialEq, Eq)]
pub enum SwitchOutcome {
    Switched {
        sent_params: usize,
        missing: Vec<String>,
    },
    AlreadyWearing {
        sent_params: usize,
        missing: Vec<String>,
    },
    NotConfirmed,
    AvatarChanged,
    GameNotRunning,
}

pub fn switch_and_apply(
    io: &mut dyn SwitchIo,
    db: &Db,
    avatar_id: &str,
    look: Option<i64>,
) -> Result<SwitchOutcome> {
    switch_and_apply_reporting(io, db, avatar_id, look, |_| {})
}

pub fn switch_and_apply_reporting(
    io: &mut dyn SwitchIo,
    db: &Db,
    avatar_id: &str,
    look: Option<i64>,
    setting_options: impl FnOnce(usize),
) -> Result<SwitchOutcome> {
    let look = look
        .map(|id| look_for_avatar(db, avatar_id, id))
        .transpose()?;
    if look.as_ref().is_some_and(|look| look.params.is_empty()) {
        return Err(Error::Other(
            "This look has no options. Save a new look in VRChat with OSC on.".into(),
        ));
    }
    let already_wearing = io.current_avatar().as_deref() == Some(avatar_id);
    if !already_wearing {
        io.send_change(avatar_id)
            .map_err(|_| Error::Other(SWITCH_FAILED.into()))?;
        if !wait_for_avatar(io, avatar_id) {
            return Ok(SwitchOutcome::NotConfirmed);
        }
    }

    io.sleep(SETTLE_MS);
    let mut missing = Vec::new();
    let mut sent_params: usize = 0;
    if let Some(look) = look {
        let known = io.known_params();
        let has_live_list = known.is_some();
        let types: HashMap<_, _> = match known {
            Some(params) => params.into_iter().collect(),
            None => params_for(db, avatar_id)?.into_iter().collect(),
        };
        let count = look
            .params
            .iter()
            .filter(|(name, _)| !has_live_list || types.contains_key(name))
            .count();
        setting_options(count);
        // The avatar can change during the wait or while OSCQuery lists the options.
        if let Some(failure) = check_avatar(io, avatar_id) {
            return Ok(failure);
        }
        if count == 0 {
            return Err(Error::Other(
                "None of this look's options are available. Save a new look.".into(),
            ));
        }
        for (name, raw) in look.params {
            let ty = types.get(&name).map(String::as_str);
            if has_live_list && ty.is_none() {
                missing.push(name);
                continue;
            }
            if sent_params > 0 && sent_params.is_multiple_of(OPTIONS_PER_CHECK) {
                if let Some(failure) = check_avatar(io, avatar_id) {
                    return Ok(failure);
                }
            }
            io.send_param(&name, &value_for(ty.unwrap_or("Float"), raw))?;
            sent_params += 1;
        }
        // Never report success for a look that was overtaken by a change of avatar. A missed
        // answer here is fine: the options went out right after a successful check.
        if sent_params > 0 && io.current_avatar().is_some_and(|id| id != avatar_id) {
            return Ok(SwitchOutcome::AvatarChanged);
        }
    } else if io.current_avatar().as_deref() != Some(avatar_id) {
        return Ok(SwitchOutcome::NotConfirmed);
    }
    Ok(if already_wearing {
        SwitchOutcome::AlreadyWearing {
            sent_params,
            missing,
        }
    } else {
        SwitchOutcome::Switched {
            sent_params,
            missing,
        }
    })
}

fn check_avatar(io: &mut dyn SwitchIo, avatar_id: &str) -> Option<SwitchOutcome> {
    // VRChat can miss one short request while it is busy. Ask again before refusing the look.
    for attempt in 0..CHECK_ATTEMPTS {
        if attempt > 0 {
            io.sleep(POLL_MS as u64);
        }
        match io.current_avatar().as_deref() {
            Some(id) if id == avatar_id => return None,
            Some(_) => return Some(SwitchOutcome::AvatarChanged),
            None => {}
        }
    }
    Some(SwitchOutcome::NotConfirmed)
}

fn wait_for_avatar(io: &mut dyn SwitchIo, avatar_id: &str) -> bool {
    let start = io.now_ms();
    let deadline = start.saturating_add(CONFIRM_MS);
    for elapsed in (POLL_MS..=CONFIRM_MS).step_by(POLL_MS as usize) {
        let delay = start.saturating_add(elapsed).saturating_sub(io.now_ms());
        if delay > 0 {
            io.sleep(delay as u64);
        }
        if io.now_ms() > deadline {
            break;
        }
        if io.current_avatar().as_deref() == Some(avatar_id) && io.now_ms() <= deadline {
            return true;
        }
    }
    false
}

pub struct LiveSwitchIo {
    target: OscTarget,
    port: u16,
    started: Instant,
}

impl LiveSwitchIo {
    pub fn for_port(port: u16) -> Option<Self> {
        let target = match input_target(port).filter(|target| target.0.ip().is_loopback()) {
            Some(target) => target,
            None if current_avatar_id(port, Duration::from_millis(POLL_MS as u64)).is_some() => {
                OscTarget::default()
            }
            None => return None,
        };
        Some(Self {
            target,
            port,
            started: Instant::now(),
        })
    }

    /// Read values only for the requested avatar, including across an in-game change.
    pub fn current_values(&mut self, avatar_id: &str) -> Result<Option<Vec<(String, f64)>>> {
        let check_avatar = |current: Option<String>| {
            if current.as_deref() == Some(avatar_id) {
                Ok(())
            } else {
                Err(Error::Other(crate::looks::NO_OPTIONS.into()))
            }
        };
        check_avatar(self.current_avatar())?;
        let Some(parameters) = live_parameters(self.port) else {
            return Ok(None);
        };
        check_avatar(self.current_avatar())?;
        let values = parameters
            .into_iter()
            .filter_map(|(name, _, value)| {
                let raw = match value? {
                    ParamValue::Bool(value) => f64::from(u8::from(value)),
                    ParamValue::Int(value) => f64::from(value),
                    ParamValue::Float(value) => f64::from(value),
                };
                Some((name, raw))
            })
            .collect::<Vec<_>>();
        Ok((!values.is_empty()).then_some(values))
    }
}

impl SwitchIo for LiveSwitchIo {
    fn send_change(&mut self, avatar_id: &str) -> Result<()> {
        send_avatar_change(&self.target, avatar_id)
    }

    fn send_param(&mut self, name: &str, v: &ParamValue) -> Result<()> {
        send_param(&self.target, name, v)
    }

    fn current_avatar(&mut self) -> Option<String> {
        current_avatar_id(self.port, Duration::from_millis(POLL_MS as u64))
    }

    fn known_params(&mut self) -> Option<Vec<(String, String)>> {
        live_parameters(self.port)
            .map(|params| params.into_iter().map(|(name, ty, _)| (name, ty)).collect())
    }

    fn sleep(&mut self, ms: u64) {
        thread::sleep(Duration::from_millis(ms));
    }

    fn now_ms(&mut self) -> i64 {
        self.started.elapsed().as_millis() as i64
    }
}

/// Discover the OSC endpoint for the current game run. A missing endpoint maps to GameNotRunning
/// for the caller, which can decide whether to offer another way to switch.
pub fn live_io(_db: &Db, vrchat: &VrchatPaths) -> Result<Option<LiveSwitchIo>> {
    let logs = match output_logs(&vrchat.root) {
        Ok(logs) => logs,
        Err(Error::Io(error)) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let Some(path) = logs.last() else {
        return Ok(None);
    };
    let mut parser = LogParser::new_local();
    let mut port = None;
    for line in BufReader::new(File::open(path)?).split(b'\n') {
        match parser.parse(&String::from_utf8_lossy(&line?)) {
            Some(LogEvent::OscQueryPort { port: value, .. }) if value != 0 => port = Some(value),
            Some(LogEvent::Quit { .. }) => port = None,
            _ => (),
        }
    }
    Ok(port.and_then(LiveSwitchIo::for_port))
}
