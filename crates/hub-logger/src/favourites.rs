use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use hub_core::db::Db;
use hub_core::favourites::{self, Watcher, PARAM};
use hub_core::osc::ParamValue;
use hub_core::oscquery;
use hub_core::switcher::{LiveSwitchIo, SwitchIo};
use hub_core::{Error, Result};
use tracing::{info, warn};

const IDLE: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(500);

trait Probe {
    fn current_avatar_id(&mut self, port: u16) -> Option<String>;
    fn parameter_value(&mut self, port: u16) -> Option<ParamValue>;
    fn switch_io(&mut self, port: u16) -> Option<Box<dyn SwitchIo + '_>>;
}

struct State {
    port: Arc<AtomicU16>,
    active_port: u16,
    worn: Option<String>,
    refresh_at: Option<Instant>,
    watcher: Watcher,
}

impl State {
    fn new(port: Arc<AtomicU16>) -> Self {
        Self {
            port,
            active_port: 0,
            worn: None,
            refresh_at: None,
            watcher: Watcher::default(),
        }
    }
}

fn tick(state: &mut State, db: &Db, probe: &mut dyn Probe) -> Duration {
    let port = state.port.load(Ordering::Relaxed);
    if port != state.active_port {
        state.active_port = port;
        state.worn = None;
        state.refresh_at = None;
        state.watcher = Watcher::default();
    }
    if port == 0 {
        return IDLE;
    }
    if state.refresh_at.is_none_or(|at| Instant::now() >= at) {
        state.worn = probe.current_avatar_id(port);
        state.refresh_at = Some(Instant::now() + IDLE);
    }
    let Some(worn) = state.worn.as_deref() else {
        return IDLE;
    };
    match favourites::has_any(db, worn) {
        Ok(true) => (),
        Ok(false) => return IDLE,
        Err(error) => {
            warn!(%error, "Cannot read favourite slots");
            return IDLE;
        }
    }
    let Some(ParamValue::Int(value)) = probe.parameter_value(port) else {
        return POLL;
    };
    let Some(slot) = state.watcher.observe(value) else {
        return POLL;
    };
    // A manual avatar switch can land between cache refreshes. Read the new
    // avatar's trigger on the next tick before using any of its mappings.
    let current = probe.current_avatar_id(port);
    if current.as_deref() != Some(worn) {
        state.worn = current;
        state.refresh_at = Some(Instant::now() + IDLE);
        state.watcher = Watcher::default();
        return POLL;
    }
    state.refresh_at = None;
    let Some(mut io) = probe.switch_io(port) else {
        warn!(slot, "Cannot reach the OSC input for favourite");
        return POLL;
    };
    match favourites::apply(&mut *io, db, worn, slot) {
        Ok(Some(applied)) => info!(slot, label = %applied.label, "Applied favourite"),
        Ok(None) => (),
        Err(error) => warn!(slot, %error, "Cannot apply favourite"),
    }
    POLL
}

pub fn spawn(data_dir: PathBuf, port: Arc<AtomicU16>, stop: Arc<AtomicBool>) -> JoinHandle<()> {
    thread::spawn(move || {
        let db = match Db::open(&data_dir.join("hub.db")) {
            Ok(db) => db,
            Err(error) => {
                warn!(%error, "Cannot open favourites database");
                return;
            }
        };
        let mut state = State::new(port.clone());
        let mut probe = LiveProbe {
            port: &port,
            stop: &stop,
        };
        while !stop.load(Ordering::Relaxed) {
            let delay = tick(&mut state, &db, &mut probe);
            park_while(delay, || !stop.load(Ordering::Relaxed));
        }
    })
}

fn park_while(delay: Duration, active: impl Fn() -> bool) {
    let deadline = Instant::now() + delay;
    while active() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        thread::park_timeout(remaining);
    }
}

struct LiveProbe<'a> {
    port: &'a AtomicU16,
    stop: &'a AtomicBool,
}

impl LiveProbe<'_> {
    fn active(&self, port: u16) -> bool {
        !self.stop.load(Ordering::Relaxed) && self.port.load(Ordering::Relaxed) == port
    }
}

impl Probe for LiveProbe<'_> {
    fn current_avatar_id(&mut self, port: u16) -> Option<String> {
        self.active(port)
            .then(|| oscquery::current_avatar_id(port, Duration::from_secs(1)))?
    }

    fn parameter_value(&mut self, port: u16) -> Option<ParamValue> {
        self.active(port)
            .then(|| oscquery::parameter_value(port, PARAM, Duration::from_millis(300)))?
    }

    fn switch_io(&mut self, port: u16) -> Option<Box<dyn SwitchIo + '_>> {
        if !self.active(port) {
            return None;
        }
        let io = LiveSwitchIo::for_port(port)?;
        Some(Box::new(ActiveSwitch {
            probe: self,
            port,
            io,
        }))
    }
}

// The switcher can wait up to ten seconds for confirmation. Let Quit wake it
// during that wait, and stop sending if the log has moved on to a different port.
struct ActiveSwitch<'a> {
    probe: &'a LiveProbe<'a>,
    port: u16,
    io: LiveSwitchIo,
}

impl ActiveSwitch<'_> {
    fn check_active(&self) -> Result<()> {
        if self.probe.active(self.port) {
            Ok(())
        } else {
            Err(Error::Other("VRChat OSC input is no longer active".into()))
        }
    }
}

impl SwitchIo for ActiveSwitch<'_> {
    fn send_change(&mut self, avatar: &str) -> Result<()> {
        self.check_active()?;
        self.io.send_change(avatar)
    }

    fn send_param(&mut self, name: &str, value: &ParamValue) -> Result<()> {
        self.check_active()?;
        self.io.send_param(name, value)
    }

    fn current_avatar(&mut self) -> Option<String> {
        self.check_active().ok()?;
        self.io.current_avatar()
    }

    fn known_params(&mut self) -> Option<Vec<(String, String)>> {
        self.check_active().ok()?;
        self.io.known_params()
    }

    fn sleep(&mut self, ms: u64) {
        park_while(Duration::from_millis(ms), || self.probe.active(self.port));
    }

    fn now_ms(&mut self) -> i64 {
        if self.probe.active(self.port) {
            self.io.now_ms()
        } else {
            i64::MAX
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU16, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    use hub_core::db::Db;
    use hub_core::favourites::{last_applied, set_slot, FavTarget, PARAM};
    use hub_core::looks::save_look_from_values;
    use hub_core::osc::ParamValue;
    use hub_core::switcher::SwitchIo;
    use hub_core::Result;

    use super::{tick, Probe, State};

    const WORN: &str = "avtr_worn";
    const PORT: u16 = 12345;

    #[derive(Default)]
    struct FakeProbe {
        value: i32,
        avatar_reads: Vec<u16>,
        param_reads: Vec<u16>,
        writes: Vec<(String, ParamValue)>,
    }

    impl Probe for FakeProbe {
        fn current_avatar_id(&mut self, port: u16) -> Option<String> {
            self.avatar_reads.push(port);
            Some(WORN.into())
        }

        fn parameter_value(&mut self, port: u16) -> Option<ParamValue> {
            self.param_reads.push(port);
            Some(ParamValue::Int(self.value))
        }

        fn switch_io(&mut self, _: u16) -> Option<Box<dyn SwitchIo + '_>> {
            Some(Box::new(FakeIo(&mut self.writes)))
        }
    }

    struct FakeIo<'a>(&'a mut Vec<(String, ParamValue)>);

    impl SwitchIo for FakeIo<'_> {
        fn send_change(&mut self, avatar: &str) -> Result<()> {
            panic!("should already be wearing {avatar}");
        }

        fn send_param(&mut self, name: &str, value: &ParamValue) -> Result<()> {
            self.0.push((name.into(), value.clone()));
            Ok(())
        }

        fn current_avatar(&mut self) -> Option<String> {
            Some(WORN.into())
        }

        fn known_params(&mut self) -> Option<Vec<(String, String)>> {
            Some(vec![("Glasses".into(), "Bool".into())])
        }

        fn sleep(&mut self, _: u64) {}

        fn now_ms(&mut self) -> i64 {
            0
        }
    }

    fn mapped_db() -> Db {
        let db = Db::open_in_memory().unwrap();
        let look =
            save_look_from_values(&db, WORN, "Glasses", &[("Glasses".into(), 1.0)], 0).unwrap();
        set_slot(&db, WORN, 3, Some(&FavTarget::Look(look))).unwrap();
        db
    }

    #[test]
    fn no_port_sleeps_five_seconds() {
        let db = mapped_db();
        let mut state = State::new(Arc::new(AtomicU16::new(0)));
        let mut probe = FakeProbe::default();
        assert_eq!(tick(&mut state, &db, &mut probe), Duration::from_secs(5));
        assert!(probe.avatar_reads.is_empty());
        assert!(probe.param_reads.is_empty());
    }

    #[test]
    fn unmapped_avatar_never_reads_param() {
        let db = Db::open_in_memory().unwrap();
        let mut state = State::new(Arc::new(AtomicU16::new(PORT)));
        let mut probe = FakeProbe::default();
        assert_eq!(tick(&mut state, &db, &mut probe), Duration::from_secs(5));
        assert_eq!(probe.avatar_reads, [PORT]);
        assert!(probe.param_reads.is_empty());
    }

    #[test]
    fn press_applies_once_and_resets() {
        let db = mapped_db();
        let mut state = State::new(Arc::new(AtomicU16::new(PORT)));
        let mut probe = FakeProbe {
            value: 3,
            ..FakeProbe::default()
        };
        for _ in 0..3 {
            assert_eq!(
                tick(&mut state, &db, &mut probe),
                Duration::from_millis(500)
            );
        }
        assert_eq!(probe.param_reads, [PORT; 3]);
        assert_eq!(
            probe.writes,
            [
                ("Glasses".into(), ParamValue::Bool(true)),
                (PARAM.into(), ParamValue::Int(0)),
            ]
        );
        let applied = last_applied(&db).unwrap().unwrap();
        assert_eq!((applied.slot, applied.label.as_str()), (3, "Glasses"));
    }

    #[test]
    fn port_cleared_stops_polling() {
        let db = mapped_db();
        let port = Arc::new(AtomicU16::new(PORT));
        let mut state = State::new(port.clone());
        let mut probe = FakeProbe::default();
        assert_eq!(
            tick(&mut state, &db, &mut probe),
            Duration::from_millis(500)
        );
        port.store(0, Ordering::Relaxed);
        assert_eq!(tick(&mut state, &db, &mut probe), Duration::from_secs(5));
        assert_eq!(probe.avatar_reads, [PORT]);
        assert_eq!(probe.param_reads, [PORT]);
        port.store(PORT + 1, Ordering::Relaxed);
        assert_eq!(
            tick(&mut state, &db, &mut probe),
            Duration::from_millis(500)
        );
        assert_eq!(probe.avatar_reads, [PORT, PORT + 1]);
        assert_eq!(probe.param_reads, [PORT, PORT + 1]);
    }
}
