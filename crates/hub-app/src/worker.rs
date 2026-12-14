use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::Arc;
use std::thread;

use hub_core::db::Db;
use hub_core::Result;

pub use hub_core::switcher::switch_and_apply_reporting as run_local_switch;

pub type Job<T = ()> = Box<dyn FnOnce(&Db, &Path) -> JobResult<T> + Send>;
pub type JobResult<T = ()> = Result<T>;
type Request = Box<dyn FnOnce(&mut Option<Db>, &Path, &Path) + Send>;

pub struct Worker {
    requests: Sender<Request>,
    switching: Arc<AtomicBool>,
}

impl Worker {
    pub fn spawn(db_path: PathBuf, data_dir: PathBuf) -> Worker {
        let (send, receive) = mpsc::channel::<Request>();
        thread::spawn(move || {
            let mut db = None;
            for request in receive {
                request(&mut db, &db_path, &data_dir);
            }
        });
        Worker {
            requests: send,
            switching: Arc::default(),
        }
    }

    /// Completion runs on the worker. Window callbacks post it to Slint's event loop.
    pub fn run<T: 'static>(&self, job: Job<T>, done: impl FnOnce(JobResult<T>) + Send + 'static) {
        let request: Request = Box::new(move |db, db_path, data_dir| {
            let result = (|| {
                if db.is_none() {
                    *db = Some(Db::open(db_path)?);
                }
                job(db.as_ref().expect("worker database is open"), data_dir)
            })();
            done(result);
        });
        if self.requests.send(request).is_err() {
            eprintln!("avatar-hub: database worker stopped");
        }
    }

    pub fn try_switch<T: 'static>(
        &self,
        job: Job<T>,
        done: impl FnOnce(JobResult<T>) + Send + 'static,
    ) -> bool {
        if self.switching.swap(true, Ordering::AcqRel) {
            return false;
        }
        let guard = SwitchGuard(self.switching.clone());
        self.run(job, move |result| {
            drop(guard);
            done(result);
        });
        true
    }
}

struct SwitchGuard(Arc<AtomicBool>);

impl Drop for SwitchGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use hub_core::osc::ParamValue;
    use hub_core::switcher::{SwitchIo, SwitchOutcome};

    use super::{run_local_switch, Worker};
    use hub_core::Result;

    struct FakeSwitchIo {
        started: mpsc::Sender<()>,
        release: mpsc::Receiver<()>,
        current: Option<String>,
    }

    impl SwitchIo for FakeSwitchIo {
        fn send_change(&mut self, avatar_id: &str) -> Result<()> {
            self.started.send(()).unwrap();
            self.release.recv_timeout(Duration::from_secs(10)).unwrap();
            self.current = Some(avatar_id.into());
            Ok(())
        }

        fn send_param(&mut self, _: &str, _: &ParamValue) -> Result<()> {
            panic!("a plain switch sends no parameters")
        }

        fn current_avatar(&mut self) -> Option<String> {
            self.current.clone()
        }

        fn known_params(&mut self) -> Option<Vec<(String, String)>> {
            None
        }

        fn sleep(&mut self, _: u64) {}

        fn now_ms(&mut self) -> i64 {
            0
        }
    }

    #[test]
    fn second_switch_ignored() {
        let dir = tempfile::tempdir_in(std::env::temp_dir()).unwrap();
        let worker = Worker::spawn(dir.path().join("hub.db"), dir.path().to_owned());
        let (started, waiting) = mpsc::channel();
        let (release, blocked) = mpsc::channel();
        let (done, outcome) = mpsc::channel();
        assert!(worker.try_switch(
            Box::new(move |db, _| {
                let mut io = FakeSwitchIo {
                    started,
                    release: blocked,
                    current: None,
                };
                run_local_switch(&mut io, db, "avtr_first", None, |_| {})
            }),
            move |result| done.send(result).unwrap(),
        ));
        waiting.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(!worker.try_switch(
            Box::new(|_, _| -> Result<()> { panic!("second switch ran") }),
            |_| panic!("ignored switch must not complete"),
        ));
        release.send(()).unwrap();
        assert_eq!(
            outcome
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap(),
            SwitchOutcome::Switched {
                sent_params: 0,
                missing: vec![]
            }
        );
        assert!(worker.try_switch(Box::new(|_, _| Ok(())), |_| {}));
    }
}
