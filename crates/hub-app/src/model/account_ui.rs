use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::Utc;
use hub_core::apisync::{self, SyncUpdate};
use hub_core::db::Db;
use hub_core::names::normalize_name;
use hub_core::secret::TokenStore;
use hub_core::vrcapi::{ApiError, LoginStep, Session, TwoFactorKind, API_BASE};
use hub_core::{Error, Result};
use rusqlite::OptionalExtension;
use slint::{ComponentHandle, Model, SharedString, Timer};

use super::folder_ui::model;
use super::{local_time, quantity, report_error, Catalog};
use crate::worker::{Job, Worker};
use crate::{Account, AccountWork, AppWindow, ToastKind};

pub(super) struct AccountState {
    worker: Worker,
    session: Mutex<Option<Session>>,
    methods: Mutex<Vec<TwoFactorKind>>,
    cancelled: AtomicBool,
    store: TokenStore,
    revoked: Mutex<Arc<AtomicBool>>,
    sign_out_until: Mutex<Option<Instant>>,
}

impl AccountState {
    pub(super) fn new(db_path: PathBuf, dir: PathBuf) -> Self {
        Self {
            store: TokenStore::new(&dir),
            revoked: Mutex::default(),
            worker: Worker::spawn(db_path, dir),
            session: Mutex::default(),
            methods: Mutex::default(),
            cancelled: AtomicBool::default(),
            sign_out_until: Mutex::default(),
        }
    }

    pub(super) fn revocation(&self) -> Arc<AtomicBool> {
        self.revoked.lock().unwrap().clone()
    }

    fn persist(&self, session: &Session) -> Result<()> {
        // Serialize the active check and token write with Forget.
        let _guard = self.revoked.lock().unwrap();
        session.persist()
    }

    fn forget(&self) -> Result<()> {
        let mut revoked = self.revoked.lock().unwrap();
        revoked.store(true, Ordering::Release);
        self.store.clear()?;
        *revoked = Arc::default();
        Ok(())
    }
}

const LINK_LIBRARY: &str = "INSERT OR IGNORE INTO meta(key, value) SELECT 'api_library_user', ?1";

fn library_warning(db: &Db, user_id: &str) -> Result<&'static str> {
    // An existing collection without an owner needs confirmation before linking.
    db.conn.execute(
        &format!("{LINK_LIBRARY} WHERE NOT EXISTS (SELECT 1 FROM avatar WHERE owned = 1)"),
        [user_id],
    )?;
    let owner: Option<String> = db
        .conn
        .query_row(
            "SELECT value FROM meta WHERE key = 'api_library_user'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    Ok(match owner.as_deref() {
        Some(id) if id == user_id => "",
        Some(_) => "This library belongs to a different VRChat account. Sign out and use the original account, or combine both accounts’ avatars here.",
        None => "This library already has avatars. Check that you signed in with the right account before adding more.",
    })
}

struct Login {
    name: String,
    user_id: String,
    warning: &'static str,
}

#[derive(Clone, Copy, PartialEq)]
enum Refresh {
    Daily,
    Manual,
    SignIn,
}

#[derive(Default)]
pub(super) struct PublicAvatars(Vec<String>);

impl PublicAvatars {
    pub(super) fn read(db: &Db) -> Result<Self> {
        let mut names = db
            .conn
            .prepare_cached("SELECT name FROM avatar WHERE id = ?1 AND owned = 1")?;
        let mut public = Vec::new();
        for id in apisync::public_ids(db)? {
            let name: Option<String> = names.query_row([&id], |row| row.get(0)).optional()?;
            if let Some(name) = name {
                let name = normalize_name(&name);
                public.push(if name.is_empty() { id } else { name });
            }
        }
        public.sort_unstable_by_key(|name| name.to_lowercase());
        Ok(Self(public))
    }

    pub(super) fn show(self, ui: &Account) {
        let message = match self.0.len() {
            0 => String::new(),
            1 => "1 avatar is PUBLIC on VRChat. avatar-hub never changes this.".into(),
            count => {
                format!("{count} avatars are PUBLIC on VRChat. avatar-hub never changes this.")
            }
        };
        if message.is_empty() {
            ui.set_public_open(false);
        }
        ui.set_public_message(message.into());
        ui.set_public_names(model(self.0.into_iter().map(SharedString::from)));
    }
}

struct ServerStatus {
    refreshed: Option<i64>,
    public: PublicAvatars,
}

impl ServerStatus {
    fn read(db: &Db) -> Result<Self> {
        Ok(Self {
            refreshed: apisync::last_sync(db)?,
            public: PublicAvatars::read(db)?,
        })
    }

    fn show(self, ui: &Account) {
        let date = self.refreshed.and_then(local_time).map_or_else(
            || "Never".into(),
            |time| time.format("%b %-d, %Y at %H:%M").to_string(),
        );
        ui.set_last_refreshed(format!("Last refreshed: {date}").into());
        self.public.show(ui);
    }
}

fn take_password(ui: &Account) -> String {
    let password = ui.get_password().to_string();
    ui.set_password("".into());
    password
}

fn clear_form(ui: &Account) {
    ui.set_username("".into());
    ui.set_password("".into());
    ui.set_code("".into());
    ui.set_methods(model([]));
    ui.set_message("".into());
}

fn label(method: TwoFactorKind) -> SharedString {
    match method {
        TwoFactorKind::Totp => "Authenticator app code",
        TwoFactorKind::EmailOtp => "Email code",
        TwoFactorKind::Otp => "Recovery code",
    }
    .into()
}

fn api_error(error: ApiError) -> Error {
    Error::Other(error.to_string())
}

fn signed_out(ui: &Account) {
    clear_form(ui);
    ui.set_sync_warning("".into());
    ui.set_sync_user("".into());
    ui.set_unchecked(false);
    ui.set_signed_in(false);
    ui.set_display_name("".into());
    ui.set_last_refreshed("Last refreshed: Never".into());
    PublicAvatars::default().show(ui);
}

impl Catalog {
    pub(super) fn bind_account(self: &Arc<Self>, app: &AppWindow) {
        let ui = app.global::<Account>();
        let (weak, data) = (app.as_weak(), self.clone());
        ui.on_dismiss(move || {
            if let Some(app) = weak.upgrade() {
                let ui = app.global::<Account>();
                if matches!(ui.get_work(), AccountWork::Saving | AccountWork::SigningOut) {
                    return;
                }
                ui.set_confirming_sign_out(false);
                *data.account.sign_out_until.lock().unwrap() = None;
                ui.set_open(false);
                if !ui.get_signed_in()
                    && !ui.get_unchecked()
                    && ui.get_work() != AccountWork::Checking
                {
                    data.account.cancelled.store(true, Ordering::Release);
                    data.account.methods.lock().unwrap().clear();
                    *data.account.session.lock().unwrap() = None;
                    clear_form(&ui);
                }
            }
        });

        let (weak, data) = (app.as_weak(), self.clone());
        ui.on_sign_in(move || {
            if let Some(app) = weak.upgrade() {
                data.start_sign_in(&app);
            }
        });
        let (weak, data) = (app.as_weak(), self.clone());
        ui.on_verify(move |index| {
            if let Some(app) = weak.upgrade() {
                data.verify_sign_in(&app, index);
            }
        });
        let (weak, data) = (app.as_weak(), self.clone());
        ui.on_refresh(move || {
            if let Some(app) = weak.upgrade() {
                let ui = app.global::<Account>();
                if ui.get_unchecked() && ui.get_work() == AccountWork::Idle {
                    data.resume_account(&app);
                } else {
                    data.refresh_account(&app, Refresh::Manual);
                }
            }
        });
        let (weak, data) = (app.as_weak(), self.clone());
        ui.on_confirm_sync(move || {
            if let Some(app) = weak.upgrade() {
                let ui = app.global::<Account>();
                if ui.get_open() && !ui.get_sync_warning().is_empty() {
                    ui.set_sync_warning("".into());
                    data.refresh_account(&app, Refresh::SignIn);
                }
            }
        });
        let (weak, data) = (app.as_weak(), self.clone());
        ui.on_sign_out(move || {
            if let Some(app) = weak.upgrade() {
                data.sign_out(&app);
            }
        });
    }

    fn account_job<T: Send + 'static>(
        self: &Arc<Self>,
        app: &AppWindow,
        job: Job<T>,
        done: impl FnOnce(&Arc<Self>, AppWindow, Result<T>) + Send + 'static,
    ) {
        let (weak, data) = (app.as_weak(), self.clone());
        let revoked = self.account.revocation();
        self.account.worker.run(job, move |result| {
            let _ = weak.upgrade_in_event_loop(move |app| {
                if !revoked.load(Ordering::Acquire) {
                    done(&data, app, result);
                }
            });
        });
    }

    fn start_sign_in(self: &Arc<Self>, app: &AppWindow) {
        let ui = app.global::<Account>();
        let username = ui.get_username().trim().to_owned();
        if !ui.get_open()
            || ui.get_signed_in()
            || ui.get_unchecked()
            || ui.get_work() != AccountWork::Idle
            || ui.get_methods().row_count() != 0
            || username.is_empty()
            || ui.get_password().is_empty()
        {
            return;
        }
        let mut password = take_password(&ui);
        self.account.cancelled.store(false, Ordering::Release);
        ui.set_message("".into());
        ui.set_work(AccountWork::Password);
        let revoked = self.account.revocation();
        self.account_job(
            app,
            Box::new(move |_, dir| {
                let mut session = Session::new(dir, API_BASE);
                session
                    .client
                    .cancel_when(move || revoked.load(Ordering::Acquire));
                let step = session.client.login(&username, &mut password);
                Ok((session, step))
            }),
            Self::finish_sign_in,
        );
    }

    fn verify_sign_in(self: &Arc<Self>, app: &AppWindow, index: i32) {
        let ui = app.global::<Account>();
        if !ui.get_open() || ui.get_work() != AccountWork::Idle {
            return;
        }
        let code = ui.get_code().trim().to_owned();
        if code.is_empty() {
            return;
        }
        let Some(method) = self
            .account
            .methods
            .lock()
            .unwrap()
            .get(index as usize)
            .copied()
        else {
            return;
        };
        let Some(mut session) = self.account.session.lock().unwrap().take() else {
            return;
        };
        ui.set_code("".into());
        ui.set_message("".into());
        ui.set_work(AccountWork::Code);
        self.account_job(
            app,
            Box::new(move |_, _| {
                let step = session.client.verify_two_factor(method, &code);
                Ok((session, step))
            }),
            Self::finish_sign_in,
        );
    }

    fn finish_sign_in(
        self: &Arc<Self>,
        app: AppWindow,
        result: Result<(Session, std::result::Result<LoginStep, ApiError>)>,
    ) {
        let ui = app.global::<Account>();
        let verifying = ui.get_work() == AccountWork::Code;
        ui.set_work(AccountWork::Idle);
        // No worker persists a session until this completion is accepted by the open form.
        if self.account.cancelled.load(Ordering::Acquire) {
            return;
        }
        let (session, step) = match result {
            Ok(result) => result,
            Err(error) => {
                ui.set_message(error.to_string().into());
                return;
            }
        };
        match step {
            Ok(LoginStep::NeedsTwoFactor(methods)) => {
                *self.account.session.lock().unwrap() = Some(session);
                ui.set_methods(model(methods.iter().copied().map(label)));
                *self.account.methods.lock().unwrap() = methods;
            }
            Ok(LoginStep::SignedIn {
                display_name,
                user_id,
            }) => {
                ui.set_work(AccountWork::Saving);
                let data = self.clone();
                self.account_job(
                    &app,
                    Box::new(move |db, _| {
                        if session.client.cookies().is_none() {
                            return Err(api_error(ApiError::SignedOut));
                        }
                        let warning = library_warning(db, &user_id)?;
                        data.account.persist(&session)?;
                        Ok((
                            session,
                            Login {
                                name: display_name,
                                user_id,
                                warning,
                            },
                        ))
                    }),
                    |data, app, result| {
                        let ui = app.global::<Account>();
                        clear_form(&ui);
                        ui.set_work(AccountWork::Idle);
                        match result {
                            Ok((session, name)) => {
                                data.show_account(&ui, session, name);
                                data.refresh_account(&app, Refresh::SignIn);
                            }
                            Err(error) => ui.set_message(error.to_string().into()),
                        }
                    },
                );
            }
            Err(error) => {
                if verifying && session.client.cookies().is_some() {
                    *self.account.session.lock().unwrap() = Some(session);
                } else {
                    ui.set_methods(model([]));
                    self.account.methods.lock().unwrap().clear();
                }
                let message = if !verifying && matches!(error, ApiError::SignedOut) {
                    "VRChat rejected the username/email or password.".into()
                } else {
                    error.to_string()
                };
                ui.set_message(message.into());
            }
        }
    }

    fn show_account(&self, ui: &Account, session: Session, login: Login) {
        *self.account.session.lock().unwrap() = Some(session);
        self.account.methods.lock().unwrap().clear();
        ui.set_display_name(login.name.into());
        ui.set_sync_warning(login.warning.into());
        ui.set_sync_user(login.user_id.into());
        ui.set_unchecked(false);
        ui.set_signed_in(true);
    }

    pub(super) fn resume_account(self: &Arc<Self>, app: &AppWindow) {
        // A previous attempt to remove the token may have failed. Retry
        // validation with a fresh flag without reviving any old job.
        if self.account.revocation().load(Ordering::Acquire) {
            *self.account.revoked.lock().unwrap() = Arc::default();
        }
        app.global::<Account>().set_message("".into());
        app.global::<Account>().set_work(AccountWork::Checking);
        let revoked = self.account.revocation();
        let data = self.clone();
        self.account_job(
            app,
            Box::new(move |db, dir| {
                let Some(mut session) = Session::resume(dir, API_BASE)? else {
                    return Ok(None);
                };
                session
                    .client
                    .cancel_when(move || revoked.load(Ordering::Acquire));
                let (name, user_id) = match session.client.current_user() {
                    Ok(LoginStep::SignedIn {
                        display_name,
                        user_id,
                    }) => (display_name, user_id),
                    Err(ApiError::SignedOut) => return Ok(None),
                    Ok(_) => return Err(api_error(ApiError::SignedOut)),
                    Err(error) => return Err(api_error(error)),
                };
                let warning = library_warning(db, &user_id)?;
                data.account.persist(&session)?;
                Ok(Some((
                    session,
                    Login {
                        name,
                        user_id,
                        warning,
                    },
                    ServerStatus::read(db)?,
                )))
            }),
            Self::finish_resume,
        );
    }

    fn finish_resume(
        self: &Arc<Self>,
        app: AppWindow,
        result: Result<Option<(Session, Login, ServerStatus)>>,
    ) {
        let ui = app.global::<Account>();
        ui.set_work(AccountWork::Idle);
        match result {
            Ok(Some((session, login, status))) => {
                self.show_account(&ui, session, login);
                if ui.get_sync_warning().is_empty() {
                    status.show(&ui);
                }
                self.refresh_account(&app, Refresh::Daily);
            }
            Ok(None) => signed_out(&ui),
            Err(_) => {
                ui.set_unchecked(true);
                app.invoke_show_toast("Couldn't check your saved sign-in".into(), ToastKind::Warn);
            }
        }
    }

    fn refresh_account(self: &Arc<Self>, app: &AppWindow, refresh: Refresh) {
        let force = refresh != Refresh::Daily;
        let ui = app.global::<Account>();
        if !ui.get_signed_in() || ui.get_work() != AccountWork::Idle {
            return;
        }
        if !ui.get_sync_warning().is_empty() {
            ui.set_open(true);
            return;
        }
        let user_id = ui.get_sync_user().to_string();
        let Some(mut session) = self.account.session.lock().unwrap().take() else {
            return;
        };
        ui.set_confirming_sign_out(false);
        ui.set_message("".into());
        ui.set_work(AccountWork::Refreshing);
        let revoked = self.account.revocation();
        let (weak, data) = (app.as_weak(), self.clone());
        self.account_job(
            app,
            Box::new(move |db, dir| {
                // Confirmation links an older library but never replaces its original owner.
                db.conn.execute(LINK_LIBRARY, [user_id])?;
                let result = apisync::sync_own_avatars_reporting(
                    db,
                    dir,
                    &mut session.client,
                    Utc::now().timestamp_millis(),
                    force,
                    |update| match update {
                        SyncUpdate::ListSaved => match ServerStatus::read(db) {
                            Ok(status) => {
                                let data = data.clone();
                                let revoked = revoked.clone();
                                let _ = weak.upgrade_in_event_loop(move |app| {
                                    if revoked.load(Ordering::Acquire) {
                                        return;
                                    }
                                    status.show(&app.global::<Account>());
                                    if refresh == Refresh::SignIn {
                                        app.global::<Account>().set_open(false);
                                        app.invoke_clear_avatar_search();
                                        app.set_catalog_pane(crate::CatalogPane::Avatars);
                                        data.open_all(&app);
                                    } else {
                                        data.reload_view(&app);
                                    }
                                    data.refresh_unplaced(&app);
                                });
                            }
                            Err(error) => report_error(&error),
                        },
                        SyncUpdate::ThumbnailSaved { id, path } => {
                            let data = data.clone();
                            let revoked = revoked.clone();
                            let _ = weak.upgrade_in_event_loop(move |app| {
                                if revoked.load(Ordering::Acquire) {
                                    return;
                                }
                                data.show_thumbnail(&app, &id, path);
                            });
                        }
                    },
                );
                let session = session.client.cookies().is_some().then_some(session);
                let result = result.and_then(|report| {
                    if report.is_some() {
                        if let Some(session) = &session {
                            data.account.persist(session)?;
                        }
                    }
                    Ok(report)
                });
                Ok((session, result))
            }),
            move |data, app, result| {
                let ui = app.global::<Account>();
                ui.set_work(AccountWork::Idle);
                let result = result.and_then(|(session, result)| {
                    if session.is_none() {
                        signed_out(&ui);
                    }
                    *data.account.session.lock().unwrap() = session;
                    result
                });
                match result {
                    Ok(Some(report)) => {
                        data.reload_view(&app);
                        let selected = app.get_selected_avatar();
                        if !selected.is_empty() {
                            data.select_avatar(&app, selected.to_string());
                        }
                        let warn = report.list_incomplete || report.thumb_errors > 0;
                        if force || warn {
                            let thumbs = quantity("thumbnail", report.thumbs);
                            let mut summary = match report.list_warning() {
                                Some(warning) => format!("{warning} {} new, {thumbs}", report.new),
                                None => format!(
                                    "Got {} from VRChat ({} new), {thumbs}",
                                    quantity("avatar", report.avatars),
                                    report.new
                                ),
                            };
                            if let Some(error) = report.first_thumb_error {
                                summary.push_str(&format!(
                                    ", {} failed: {error}",
                                    report.thumb_errors
                                ));
                            }
                            if warn {
                                let message: SharedString = summary.into();
                                ui.set_message(message.clone());
                                app.invoke_show_toast(message, ToastKind::Warn);
                            } else {
                                app.invoke_show_toast(summary.into(), ToastKind::Ok);
                            }
                        }
                    }
                    Ok(None) => (),
                    Err(error) => {
                        ui.set_message(error.to_string().into());
                        app.invoke_show_toast(error.to_string().into(), ToastKind::Error);
                    }
                }
            },
        );
    }

    fn show_thumbnail(&self, app: &AppWindow, id: &str, path: PathBuf) {
        let thumb: SharedString = path.to_string_lossy().as_ref().into();
        let mut cards = self.cards.lock().unwrap();
        if let Some((card, _)) = cards.iter_mut().find(|(card, _)| card.id == id) {
            card.thumb_path = Some(path);
        }
        drop(cards);

        let grid = app.get_avatars();
        if let Some((index, mut tile)) = grid.iter().enumerate().find(|(_, tile)| tile.id == id) {
            tile.thumbnail_path = thumb.clone();
            tile.thumbnail_revision = tile.thumbnail_revision.wrapping_add(1);
            grid.set_row_data(index, tile);
        }
        let mut info = app.get_avatar_info();
        if info.card.id == id {
            info.card.thumbnail_path = thumb;
            info.card.thumbnail_revision = info.card.thumbnail_revision.wrapping_add(1);
            app.set_avatar_info(info);
        }
    }

    fn sign_out(self: &Arc<Self>, app: &AppWindow) {
        let ui = app.global::<Account>();
        if !ui.get_signed_in()
            && !ui.get_unchecked()
            && !matches!(ui.get_work(), AccountWork::Checking | AccountWork::Saving)
        {
            return;
        }
        let mut confirmation = self.account.sign_out_until.lock().unwrap();
        if !ui.get_confirming_sign_out()
            || confirmation
                .take()
                .is_none_or(|until| Instant::now() >= until)
        {
            let delay = Duration::from_secs(3);
            let until = Instant::now() + delay;
            *confirmation = Some(until);
            ui.set_confirming_sign_out(true);
            let (weak, data) = (app.as_weak(), self.clone());
            Timer::single_shot(delay, move || {
                if let Some(app) = weak.upgrade() {
                    let mut confirmation = data.account.sign_out_until.lock().unwrap();
                    if *confirmation == Some(until) {
                        *confirmation = None;
                        app.global::<Account>().set_confirming_sign_out(false);
                    }
                }
            });
            return;
        }
        ui.set_confirming_sign_out(false);
        ui.set_work(AccountWork::SigningOut);
        let result = self.account.forget();
        *self.account.session.lock().unwrap() = None;
        self.account.methods.lock().unwrap().clear();
        signed_out(&ui);
        ui.set_work(AccountWork::Idle);
        if result.is_err() {
            ui.set_unchecked(true);
            ui.set_message("Couldn't remove the saved sign-in. Try forgetting it again.".into());
        }
    }
}

#[cfg(test)]
#[path = "account_tests.rs"]
mod tests;
