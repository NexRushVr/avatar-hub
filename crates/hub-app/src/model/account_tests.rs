use std::sync::Arc;

use hub_core::apisync::sync_own_avatars;
use hub_core::db::Db;
use hub_core::vrcapi::{LoginStep, Session, TwoFactorKind};
use slint::{ComponentHandle, Model};

use super::{take_password, Catalog, PublicAvatars};
use crate::{Account, AccountWork, AppWindow};

#[allow(dead_code)]
#[path = "../../../hub-core/tests/support/fake_api.rs"]
mod fake_api;

use fake_api::{FakeApi, Reply};

#[test]
fn new_sign_in_fetches_once_and_opens_all_but_resume_keeps_the_daily_rule() {
    super::super::favourites_tests::with_snapshot_app(|app, db, _, events| {
        for method in [None, Some("totp"), Some("emailOtp"), Some("otp")] {
            let path = std::path::Path::new(db.conn.path().unwrap());
            let dir = path.parent().unwrap();
            let catalog = Arc::new(Catalog::new(path.into(), dir.into()));
            catalog.bind_account(app);
            db.conn.execute(super::LINK_LIBRARY, ["usr_test"]).unwrap();
            let fake = FakeApi::new(move |i, request| {
                if request.line.starts_with("GET /api/1/avatars?user=me&") {
                    return Reply::new(
                        200,
                        r#"[{"id":"avtr_new","name":"New","releaseStatus":"private"}]"#,
                    );
                }
                if let Some(method) = method {
                    if i == 0 {
                        return Reply::new(
                            200,
                            format!(r#"{{"requiresTwoFactorAuth":["{method}"]}}"#),
                        )
                        .header("Set-Cookie", "auth=fake; Path=/");
                    }
                    if i == 1 {
                        return Reply::new(200, r#"{"verified":true}"#);
                    }
                }
                Reply::new(200, r#"{"id":"usr_test","displayName":"Test"}"#)
                    .header("Set-Cookie", "auth=fake; Path=/")
            });
            let ui = app.global::<Account>();
            ui.set_signed_in(false);
            ui.set_open(true);
            ui.set_work(AccountWork::Password);
            let mut session = Session::new(dir, &fake.base);
            let step = session.client.login("test", &mut "test".into());
            catalog.finish_sign_in(app.clone_strong(), Ok((session, step)));
            if method.is_some() {
                ui.set_code("123456".into());
                ui.invoke_verify(0);
                events.wait_for(|| ui.get_work() != AccountWork::Code);
            }
            events.wait_for(|| ui.get_work() == AccountWork::Idle && !app.get_folder_busy());
            assert!(ui.get_signed_in());
            assert!(!ui.get_open());
            assert_eq!(app.get_folder_name(), "All");
            assert!(app.get_avatars().iter().any(|a| a.id == "avtr_new"));
            let session = catalog.account.session.lock().unwrap().take().unwrap();
            let login = super::Login {
                name: "Test".into(),
                user_id: "usr_test".into(),
                warning: "",
            };
            catalog.finish_resume(
                app.clone_strong(),
                Ok(Some((
                    session,
                    login,
                    super::ServerStatus::read(db).unwrap(),
                ))),
            );
            events.wait_for(|| ui.get_work() == AccountWork::Idle);
            assert_eq!(
                fake.requests()
                    .iter()
                    .filter(|req| req.line.starts_with("GET /api/1/avatars?"))
                    .count(),
                1
            );
        }
    });
}

#[test]
fn another_account_cannot_refresh_without_confirmation() {
    let db = Db::open_in_memory().unwrap();
    assert_eq!(super::library_warning(&db, "usr_test").unwrap(), "");
    let warning = super::library_warning(&db, "usr_other").unwrap();
    assert!(warning.contains("different VRChat account"));
    let dir = tempfile::tempdir().unwrap();
    let _window = crate::snapshot::install().unwrap();
    let app = AppWindow::new().unwrap();
    let catalog = Arc::new(Catalog::new(dir.path().join("hub.db"), dir.path().into()));
    catalog.bind_account(&app);
    let ui = app.global::<Account>();
    ui.set_signed_in(true);
    ui.set_sync_warning(warning.into());
    catalog.refresh_account(&app, super::Refresh::Daily);
    assert!(ui.get_open());
    ui.invoke_refresh();
    assert_eq!(ui.get_work(), AccountWork::Idle);
    assert_eq!(super::library_warning(&db, "usr_test").unwrap(), "");
    let older = Db::open_in_memory().unwrap();
    older
        .conn
        .execute(
            "INSERT INTO avatar(id, name, owned) VALUES ('avtr_test', 'Test', 1)",
            [],
        )
        .unwrap();
    assert!(!super::library_warning(&older, "usr_test")
        .unwrap()
        .is_empty());
}

#[test]
fn sign_out_during_picture_sync_forgets_the_session() {
    let dir = tempfile::tempdir().unwrap();
    let _window = crate::snapshot::install().unwrap();
    let app = AppWindow::new().unwrap();
    let catalog = Arc::new(Catalog::new(dir.path().join("hub.db"), dir.path().into()));
    catalog.bind_account(&app);
    let ui = app.global::<Account>();
    ui.set_signed_in(true);
    ui.set_work(AccountWork::Refreshing);
    let fake = FakeApi::new(|_, request| {
        let origin = request.header("Host").unwrap();
        Reply::new(
            200,
            format!(
                r#"[{{"id":"avtr_test","name":"Test","releaseStatus":"private","thumbnailImageUrl":"http://{origin}/test.png"}}]"#
            ),
        )
    });
    let mut session = Session::new(dir.path(), &fake.base);
    session.client = hub_core::vrcapi::ApiClient::new(&fake.base, Some("auth=fake".into()));
    let revoked = catalog.account.revocation();
    session
        .client
        .cancel_when(move || revoked.load(std::sync::atomic::Ordering::Acquire));
    catalog.account.persist(&session).unwrap();
    let result = hub_core::apisync::sync_own_avatars_reporting(
        &Db::open_in_memory().unwrap(),
        dir.path(),
        &mut session.client,
        1,
        true,
        |_| {
            ui.invoke_sign_out();
            assert!(ui.get_confirming_sign_out());
            ui.invoke_sign_out();
        },
    );
    assert!(result.is_err());
    assert_eq!(fake.requests().len(), 1);
    assert!(catalog.account.persist(&session).is_err());
    assert!(!dir.path().join("token.bin").exists());
    assert!(!ui.get_signed_in());
    assert_eq!(ui.get_work(), AccountWork::Idle);
}

#[test]
fn saved_login_failure_offers_retry_and_forget() {
    let dir = tempfile::tempdir().unwrap();
    let _window = crate::snapshot::install().unwrap();
    let app = AppWindow::new().unwrap();
    let catalog = Arc::new(Catalog::new(dir.path().join("hub.db"), dir.path().into()));
    catalog.bind_account(&app);
    let ui = app.global::<Account>();
    catalog.finish_resume(
        app.clone_strong(),
        Err(hub_core::Error::Other("offline".into())),
    );
    assert!(ui.get_unchecked());
    assert_eq!(ui.get_work(), AccountWork::Idle);
    ui.invoke_dismiss();
    assert!(ui.get_unchecked());
    ui.invoke_sign_out();
    ui.invoke_sign_out();
    assert!(!ui.get_unchecked());
}

#[test]
fn web_switch_requires_a_successful_check_and_a_current_session() {
    use super::super::look_ui::web_switch;
    use hub_core::vrcapi::ApiClient;
    let refused = FakeApi::new(|i, _| {
        if i == 0 {
            Reply::new(200, r#"{"id":"usr_test","displayName":"Test"}"#)
        } else {
            Reply::new(403, "")
        }
    });
    let mut client = ApiClient::new(&refused.base, Some("auth=fake".into()));
    assert_eq!(
        web_switch(&mut client, "avtr_test")
            .err()
            .unwrap()
            .to_string(),
        hub_core::switcher::SWITCH_FAILED
    );
    for status in [503, 200] {
        let fake = FakeApi::new(move |i, request| {
            if i == 0 {
                assert_eq!(request.line, "GET /api/1/auth/user HTTP/1.1");
                Reply::new(status, r#"{"id":"usr_test","displayName":"Tester"}"#)
            } else {
                assert_eq!(request.line, "PUT /api/1/avatars/avtr_test/select HTTP/1.1");
                Reply::new(200, "")
            }
        });
        let mut client = ApiClient::new(&fake.base, Some("auth=fake".into()));
        let result = web_switch(&mut client, "avtr_test");
        if status == 503 {
            assert!(result
                .err()
                .unwrap()
                .to_string()
                .contains("Couldn't check your saved sign-in"));
            assert_eq!(fake.requests().len(), 1);
        } else {
            assert!(result.is_ok());
            assert_eq!(fake.requests().len(), 2);
        }
    }
    let revoked = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = revoked.clone();
    let fake = FakeApi::new(move |_, _| {
        flag.store(true, std::sync::atomic::Ordering::Release);
        Reply::new(200, r#"{"id":"usr_test","displayName":"Tester"}"#)
    });
    let mut client = ApiClient::new(&fake.base, Some("auth=fake".into()));
    client.cancel_when(move || revoked.load(std::sync::atomic::Ordering::Acquire));
    assert!(web_switch(&mut client, "avtr_test").is_err());
    assert_eq!(fake.requests().len(), 1);
}

#[test]
fn cancel_after_password_leaves_no_token() {
    let dir = tempfile::tempdir_in(std::env::temp_dir()).unwrap();
    let fake = FakeApi::new(|_, request| {
        assert_eq!(request.line, "GET /api/1/auth/user HTTP/1.1");
        assert!(request
            .header("Authorization")
            .unwrap()
            .starts_with("Basic "));
        Reply::new(200, r#"{"requiresTwoFactorAuth":["totp"]}"#)
            .header("Set-Cookie", "auth=fake-pending; Path=/")
    });
    let _window = crate::snapshot::install().unwrap();
    let app = AppWindow::new().unwrap();
    let catalog = Arc::new(Catalog::new(dir.path().join("hub.db"), dir.path().into()));
    catalog.bind_account(&app);
    let ui = app.global::<Account>();
    ui.set_open(true);
    ui.set_work(AccountWork::Password);
    ui.set_password("fake-password".into());

    let mut password = take_password(&ui);
    let mut session = Session::new(dir.path(), &fake.base);
    let step = session.client.login("fake-user", &mut password);
    assert_eq!(
        step.as_ref().unwrap(),
        &LoginStep::NeedsTwoFactor(vec![TwoFactorKind::Totp])
    );
    assert!(password.is_empty());
    assert_eq!(ui.get_password(), "");
    assert!(session.client.cookies().is_some());
    assert!(!dir.path().join("token.bin").exists());

    catalog.finish_sign_in(app.clone_strong(), Ok((session, step)));
    assert_eq!(
        ui.get_methods().row_data(0).unwrap(),
        "Authenticator app code"
    );
    ui.set_code("unsent edit".into());
    ui.invoke_dismiss();
    assert!(!ui.get_open());
    assert!(catalog.account.session.lock().unwrap().is_none());
    assert_eq!(ui.get_password(), "");
    assert_eq!(ui.get_code(), "");
    assert!(!dir.path().join("token.bin").exists());
    assert_eq!(fake.requests().len(), 1);
}

#[test]
fn public_badge() {
    let dir = tempfile::tempdir_in(std::env::temp_dir()).unwrap();
    let db = Db::open_in_memory().unwrap();
    db.conn.execute(
        "INSERT INTO avatar (id, name, owned, release_status) VALUES ('avtr_unowned', 'Other', 0, 'public')",
        [],
    ).unwrap();
    let fake = FakeApi::new(|index, request| {
        assert!(request.line.starts_with("GET /api/1/avatars?user=me&"));
        let response = match index {
            0 => {
                r#"[{"id":"avtr_public","name":"Demo Public","releaseStatus":"public"},{"id":"avtr_private","name":"Demo Private","releaseStatus":"private"}]"#
            }
            1 => {
                r#"[{"id":"avtr_new","name":"Demo New","releaseStatus":"private"},{"id":"avtr_private","name":"Demo Private","releaseStatus":"private"}]"#
            }
            2 => r#"[{"id":"avtr_public","name":"Demo Public","releaseStatus":"private"}]"#,
            _ => panic!("unexpected list request"),
        };
        Reply::new(200, response)
    });
    let mut client = hub_core::vrcapi::ApiClient::new(&fake.base, Some("auth=fake".into()));
    let _window = crate::snapshot::install().unwrap();
    let app = AppWindow::new().unwrap();
    let ui = app.global::<Account>();
    PublicAvatars::read(&db).unwrap().show(&ui);
    assert_eq!(ui.get_public_message(), "");

    let report = sync_own_avatars(&db, dir.path(), &mut client, 1, true)
        .unwrap()
        .unwrap();
    assert_eq!(report.public_ids, ["avtr_public"]);
    PublicAvatars::read(&db).unwrap().show(&ui);
    assert_eq!(
        ui.get_public_message(),
        "1 avatar is PUBLIC on VRChat. avatar-hub never changes this."
    );
    let names = ui.get_public_names();
    assert_eq!(names.row_count(), 1);
    assert_eq!(names.row_data(0).unwrap(), "Demo Public");

    sync_own_avatars(&db, dir.path(), &mut client, 2, true).unwrap();
    PublicAvatars::read(&db).unwrap().show(&ui);
    assert_eq!(ui.get_public_names().row_count(), 1);

    sync_own_avatars(&db, dir.path(), &mut client, 3, true).unwrap();
    PublicAvatars::read(&db).unwrap().show(&ui);
    assert_eq!(ui.get_public_message(), "");
    assert_eq!(ui.get_public_names().row_count(), 0);
}
