#[path = "support/fake_api.rs"]
mod fake_api;

use std::fs;
use std::time::Duration;

use fake_api::{FakeApi, Reply};
use hub_core::apisync::{
    auto_sync_enabled, last_sync, public_ids, set_auto_sync, set_thumbnails, sync_own_avatars,
    thumbnails_enabled,
};
use hub_core::db::Db;
use hub_core::queries::{avatar_detail, avatars, AvatarView};
use hub_core::switcher::ApiSwitch;
use hub_core::vrcapi::{ApiClient, ApiError};
use rusqlite::{params, types::Value as SqlValue};
use serde_json::{json, Value};
use tempfile::tempdir_in;

const DAY: i64 = 86_400_000;
const COOKIES: &str = "auth=fake-avatar-session";
const PNG: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 4, 0,
    0, 0, 181, 28, 12, 2, 0, 0, 0, 11, 73, 68, 65, 84, 120, 218, 99, 252, 255, 31, 0, 3, 3, 2, 0,
    239, 151, 218, 42, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];
const WEBP: &[u8] = &[
    82, 73, 70, 70, 32, 0, 0, 0, 87, 69, 66, 80, 86, 80, 56, 76, 20, 0, 0, 0, 47, 1, 0, 0, 0, 7,
    80, 129, 84, 8, 32, 0, 10, 154, 254, 199, 136, 136, 254, 7,
];

fn avatar(index: usize, status: &str) -> Value {
    json!({
        "id": format!("avtr_{index}"),
        "name": format!("Avatar {index}"),
        "releaseStatus": status,
        "version": 7,
        "updated_at": "2026-12-04T00:00:00Z",
        "performance": "Good",
    })
}

fn list_request(offset: usize) -> String {
    list_request_in_order(offset, "descending")
}

fn list_request_in_order(offset: usize, order: &str) -> String {
    format!("GET /api/1/avatars?user=me&releaseStatus=all&n=50&offset={offset}&sort=updated&order={order} HTTP/1.1")
}

fn avatar_with_thumbnail(index: usize, origin: &str) -> Value {
    let mut avatar = avatar(index, "private");
    avatar["thumbnailImageUrl"] = json!(format!("http://{origin}/api/1/image/file_{index}/1/256"));
    avatar
}

#[test]
fn oversized_thumbnail_is_not_cached() {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeApi::new(|i, request| {
        if i == 0 {
            return Reply::new(
                200,
                json!([avatar_with_thumbnail(0, request.header("Host").unwrap())]).to_string(),
            );
        }
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(16385, 1)
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        Reply::new(200, bytes.into_inner())
    });
    let mut api = ApiClient::new(&fake.base, Some(COOKIES.into()));
    let report = sync_own_avatars(
        &Db::open_in_memory().unwrap(),
        dir.path(),
        &mut api,
        1,
        true,
    )
    .unwrap()
    .unwrap();
    assert_eq!(report.thumb_errors, 1);
    assert!(!dir.path().join("thumbs/avtr_0.png").exists());
}

#[test]
fn clean_paging_does_not_retry() {
    std::thread::scope(|scope| {
        for (total, pages) in [(120, 3), (520, 11)] {
            scope.spawn(move || {
                let server = FakeApi::new(move |page, request| {
                    let offset = 50 * page;
                    assert_eq!(request.line, list_request(offset));
                    assert_eq!(request.header("Cookie"), Some(COOKIES));
                    let avatars: Vec<_> = (offset..(offset + 50).min(total))
                        .map(|i| avatar(i, "private"))
                        .collect();
                    Reply::new(200, json!(avatars).to_string())
                });
                let mut api = ApiClient::new(&server.base, Some(COOKIES.into()));
                let list = api.own_avatars().unwrap();
                assert!(!list.incomplete);
                let avatars = list.avatars;
                assert_eq!(avatars.len(), total);
                assert_eq!(avatars.first().unwrap().id, "avtr_0");
                assert_eq!(avatars.last().unwrap().id, format!("avtr_{}", total - 1));
                let requests = server.requests();
                assert_eq!(requests.len(), pages);
                assert!(requests
                    .windows(2)
                    .all(|p| p[1].at - p[0].at >= Duration::from_secs(1)));
            });
        }
    });
}

#[test]
fn overlapping_pages_recover_in_ascending_order() {
    let server = FakeApi::new(|request_index, request| {
        assert_eq!(request.header("Cookie"), Some(COOKIES));
        let page: Vec<_> = if request_index < 3 {
            assert_eq!(request.line, list_request(50 * request_index));
            [0..50, 45..95, 100..105][request_index]
                .clone()
                .map(|index| avatar(index, "private"))
                .collect()
        } else {
            let page = request_index - 3;
            assert_eq!(request.line, list_request_in_order(50 * page, "ascending"));
            [55..105, 5..55, 0..5][page]
                .clone()
                .rev()
                .map(|index| avatar(index, "public"))
                .collect()
        };
        Reply::new(200, json!(page).to_string())
    });
    let mut api = ApiClient::new(&server.base, Some(COOKIES.into()));

    let list = api.own_avatars().unwrap();

    assert_eq!(list.avatars.len(), 105);
    assert!(!list.incomplete);
    for index in 0..105 {
        let id = format!("avtr_{index}");
        let avatar = list.avatars.iter().find(|avatar| avatar.id == id).unwrap();
        let status = if (95..100).contains(&index) {
            "public"
        } else {
            "private"
        };
        assert_eq!(avatar.release_status, status, "{id}");
    }
    let requests = server.requests();
    assert_eq!(requests.len(), 6);
    assert!(requests
        .windows(2)
        .all(|p| p[1].at - p[0].at >= Duration::from_secs(1)));
}

#[test]
fn paging_recovers_from_one_repeated_page() {
    let dir = tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let db = Db::open_in_memory().unwrap();
    let server = FakeApi::new(|page, request| {
        let avatars: Vec<_> = if page < 5 {
            assert_eq!(request.line, list_request(50 * page));
            let start = [0, 50, 50, 100, 150][page];
            (start..(start + 50).min(165))
                .map(|index| avatar(index, "private"))
                .collect()
        } else {
            let offset = 50 * (page - 5);
            assert_eq!(request.line, list_request_in_order(offset, "ascending"));
            let end = 165 - offset;
            (end.saturating_sub(50)..end)
                .rev()
                .map(|index| avatar(index, "private"))
                .collect()
        };
        Reply::new(200, json!(avatars).to_string())
    });
    let mut api = ApiClient::new(&server.base, Some(COOKIES.into()));

    let report = sync_own_avatars(&db, dir.path(), &mut api, 100, true)
        .unwrap()
        .unwrap();

    assert_eq!(report.avatars, 165);
    assert!(!report.list_incomplete);
    let mut expected: Vec<_> = (0..165).map(|index| format!("avtr_{index}")).collect();
    expected.sort_unstable();
    assert_eq!(
        strings(&db, "SELECT id FROM avatar WHERE owned = 1 ORDER BY id"),
        expected
    );
    assert_eq!(server.requests().len(), 9);
}

#[test]
fn consecutive_repeated_pages_save_partial_list_and_thumbnail() {
    let dir = tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let db = Db::open_in_memory().unwrap();
    let server = FakeApi::new(|index, request| {
        if index == 0 {
            assert_eq!(request.line, list_request(0));
            return Reply::new(
                200,
                json!([avatar(0, "public"), avatar(50, "public")]).to_string(),
            );
        }
        if request.line == "GET /api/1/image/file_0/1/256 HTTP/1.1" {
            return Reply::new(200, PNG);
        }
        let expected = match index {
            1..=3 => list_request(50 * (index - 1)),
            4..=6 => list_request_in_order(50 * (index - 4), "ascending"),
            _ => panic!("each pass should stop after two repeated pages"),
        };
        assert_eq!(request.line, expected);
        let origin = request.header("Host").unwrap();
        let mut page = vec![avatar_with_thumbnail(0, origin)];
        page.extend((1..50).map(|index| avatar(index, "private")));
        Reply::new(200, json!(page).to_string())
    });
    let mut api = ApiClient::new(&server.base, Some(COOKIES.into()));
    sync_own_avatars(&db, dir.path(), &mut api, 100, false)
        .unwrap()
        .unwrap();

    let report = sync_own_avatars(&db, dir.path(), &mut api, 100 + DAY, false)
        .unwrap()
        .unwrap();

    assert_eq!((report.avatars, report.new, report.thumbs), (50, 49, 1));
    assert!(report.list_incomplete);
    assert_eq!(report.thumb_errors, 0);
    assert_eq!(last_sync(&db).unwrap(), Some(100 + DAY));
    assert_eq!(public_ids(&db).unwrap(), ["avtr_50"]);
    let cards = avatars(&db, AvatarView::All, dir.path()).unwrap();
    assert_eq!(cards.len(), 51);
    assert!(cards.iter().all(|card| card.owned));
    assert_eq!(fs::read(dir.path().join("thumbs/avtr_0.png")).unwrap(), PNG);
    assert_eq!(server.requests().len(), 8);
}

#[test]
fn short_list_reports_known_count_and_preserves_omitted_avatars() {
    let dir = tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let db = Db::open_in_memory().unwrap();
    db.conn
        .execute_batch(
            "INSERT INTO avatar (id, name, owned, sources, release_status, server_version) VALUES
            ('avtr_0', 'Listed', 1, 'api', 'private', 6),
            ('avtr_1', 'Omitted', 1, 'vrcx,api', 'public', 9),
            ('avtr_local', 'Local', 1, 'vrcx', 'private', NULL),
            ('avtr_other', 'Unowned', 0, 'api', 'private', NULL);",
        )
        .unwrap();
    let columns = [
        "id",
        "name",
        "owned",
        "release_status",
        "server_version",
        "sources",
    ]
    .map(str::to_owned);
    let listed_id = SqlValue::Text("avtr_0".into());
    let omitted_rows = || {
        snapshot(&db, "avatar", &columns)
            .into_iter()
            .filter(|row| row[0] != listed_id)
            .collect::<Vec<_>>()
    };
    let before = omitted_rows();
    let server = FakeApi::new(|_, request| {
        assert_eq!(request.line, list_request(0));
        Reply::new(200, json!([avatar(0, "private")]).to_string())
    });
    let mut api = ApiClient::new(&server.base, Some(COOKIES.into()));

    for force in [true, false] {
        let at = if force { 100 } else { 100 + DAY };
        let report = sync_own_avatars(&db, dir.path(), &mut api, at, force)
            .unwrap()
            .unwrap();
        assert_eq!(report.avatars, 1);
        assert_eq!(report.known_avatars, 2);
        assert!(report.list_incomplete);
        assert_eq!(
            report.list_warning().as_deref(),
            Some("VRChat listed 1 of your 2 known avatars. Some may be missing or deleted. Try again later.")
        );
        assert_eq!(report.public_ids, ["avtr_1"]);
        assert_eq!(omitted_rows(), before);
    }
    assert_eq!(server.requests().len(), 2);
}

#[test]
fn failed_recovery_keeps_first_pass_avatars() {
    let server = recovery_error_server(500);
    let mut api = ApiClient::new(&server.base, Some(COOKIES.into()));

    let list = api.own_avatars().unwrap();

    assert!(list.incomplete);
    let expected: Vec<_> = (0..50).map(|index| format!("avtr_{index}")).collect();
    let ids: Vec<_> = list.avatars.into_iter().map(|avatar| avatar.id).collect();
    assert_eq!(ids, expected);
    assert_eq!(server.requests().len(), 3);
}

#[test]
fn signed_out_during_recovery_remains_an_error() {
    let server = recovery_error_server(401);
    let mut api = ApiClient::new(&server.base, Some(COOKIES.into()));

    assert!(matches!(api.own_avatars(), Err(ApiError::SignedOut)));
    assert!(api.cookies().is_none());
    assert_eq!(server.requests().len(), 3);
}

fn recovery_error_server(status: u16) -> FakeApi {
    FakeApi::new(move |index, request| match index {
        0 => {
            assert_eq!(request.line, list_request(0));
            let avatars: Vec<_> = (0..50).map(|index| avatar(index, "private")).collect();
            Reply::new(200, json!(avatars).to_string())
        }
        1 => {
            assert_eq!(request.line, list_request(50));
            Reply::new(200, json!([avatar(49, "private")]).to_string())
        }
        2 => {
            assert_eq!(request.line, list_request_in_order(0, "ascending"));
            Reply::new(status, "retry failed")
        }
        _ => panic!("only one recovery pass is allowed"),
    })
}

#[test]
fn invalid_own_avatar_pages_are_hard_errors() {
    let mut bad_id = avatar(0, "private");
    bad_id["id"] = json!("avtr_bad/id");
    let oversized: Vec<_> = (0..51).map(|index| avatar(index, "private")).collect();
    for page in [vec![bad_id], oversized] {
        let server = FakeApi::new(move |_, request| {
            assert_eq!(request.line, list_request(0));
            Reply::new(200, json!(page).to_string())
        });
        let mut api = ApiClient::new(&server.base, Some(COOKIES.into()));
        assert!(matches!(
            api.own_avatars(),
            Err(ApiError::Http(200, message)) if message == "invalid own-avatar page"
        ));
        assert_eq!(server.requests().len(), 1);
    }
}

#[test]
fn daily_limit() {
    let dir = tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let db = Db::open_in_memory().unwrap();
    let server = FakeApi::new(|_, _| Reply::new(200, "[]"));
    let mut api = ApiClient::new(&server.base, Some(COOKIES.into()));
    assert!(sync_own_avatars(&db, dir.path(), &mut api, 100, false)
        .unwrap()
        .is_some());
    assert!(
        sync_own_avatars(&db, dir.path(), &mut api, 100 + DAY - 1, false)
            .unwrap()
            .is_none()
    );
    assert_eq!(server.requests().len(), 1);
    assert!(
        sync_own_avatars(&db, dir.path(), &mut api, 100 + DAY, false)
            .unwrap()
            .is_some()
    );
    let last_ms: i64 = db
        .conn
        .query_row(
            "SELECT CAST(value AS INTEGER) FROM meta WHERE key = 'api_last_sync_ms'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(last_ms, 100 + DAY);
    assert_eq!(server.requests().len(), 2);
}

#[test]
fn auto_sync_off_skips_daily_pull_but_button_still_pulls() {
    let dir = tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let db = Db::open_in_memory().unwrap();
    assert!(auto_sync_enabled(&db).unwrap(), "on by default");
    set_auto_sync(&db, false).unwrap();
    assert!(!auto_sync_enabled(&db).unwrap());
    let server = FakeApi::new(|_, _| Reply::new(200, "[]"));
    let mut api = ApiClient::new(&server.base, Some(COOKIES.into()));
    assert!(sync_own_avatars(&db, dir.path(), &mut api, 100, false)
        .unwrap()
        .is_none());
    assert!(
        server.requests().is_empty(),
        "no request when the daily pull is off"
    );
    assert!(sync_own_avatars(&db, dir.path(), &mut api, 100, true)
        .unwrap()
        .is_some());
    assert_eq!(server.requests().len(), 1);
    set_auto_sync(&db, true).unwrap();
    assert!(auto_sync_enabled(&db).unwrap());
}

#[test]
fn thumbnails_off_downloads_no_images() {
    let dir = tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let db = Db::open_in_memory().unwrap();
    assert!(thumbnails_enabled(&db).unwrap(), "on by default");
    set_thumbnails(&db, false).unwrap();
    let server = FakeApi::new(|_, request| {
        assert_eq!(request.line, list_request(0), "only the list is fetched");
        let origin = request.header("Host").unwrap();
        let mut avatar = avatar(0, "private");
        avatar["thumbnailImageUrl"] = json!(format!("http://{origin}/thumbs/v1.png"));
        Reply::new(200, json!([avatar]).to_string())
    });
    let mut api = ApiClient::new(&server.base, Some(COOKIES.into()));
    let report = sync_own_avatars(&db, dir.path(), &mut api, 100, true)
        .unwrap()
        .unwrap();
    assert_eq!((report.avatars, report.thumbs), (1, 0));
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn thumbs_once_per_url() {
    let dir = tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let db = Db::open_in_memory().unwrap();
    let mut lists = 0;
    let server = FakeApi::new(move |_, request| {
        if request.line == list_request(0) {
            lists += 1;
            let origin = request.header("Host").unwrap();
            let version = if lists < 3 { 1 } else { 2 };
            let mut avatar = avatar(0, "private");
            avatar["thumbnailImageUrl"] = json!(format!("http://{origin}/thumbs/v{version}.png"));
            avatar["imageUrl"] = json!(format!("http://{origin}/thumbs/full.png"));
            return Reply::new(200, json!([avatar]).to_string());
        }
        assert_eq!(request.header("Cookie"), Some(COOKIES));
        assert!(matches!(
            request.line.as_str(),
            "GET /thumbs/v1.png HTTP/1.1" | "GET /thumbs/v2.png HTTP/1.1"
        ));
        Reply::new(200, PNG).header("Content-Type", "image/png")
    });
    let mut api = ApiClient::new(&server.base, Some(COOKIES.into()));
    // Even a valid image URL on the fake origin must be advertised by the own-avatar list.
    let origin = server.base.strip_suffix("/api/1").unwrap();
    assert!(matches!(
        api.image("auth/user"),
        Err(ApiError::NotAllowed(_))
    ));
    assert!(matches!(
        api.image(&format!("{origin}/thumbs/v1.png")),
        Err(ApiError::NotAllowed(_))
    ));
    assert!(server.requests().is_empty());
    let sync = |api: &mut ApiClient, at| {
        sync_own_avatars(&db, dir.path(), api, at, true)
            .unwrap()
            .unwrap()
    };
    assert_eq!(sync(&mut api, 100).thumbs, 1);
    let path = avatar_detail(&db, "avtr_0", dir.path())
        .unwrap()
        .unwrap()
        .card
        .thumb_path
        .unwrap();
    assert_eq!(fs::read(&path).unwrap(), PNG);
    assert_eq!(sync(&mut api, 101).thumbs, 0);
    assert_eq!(sync(&mut api, 102).thumbs, 1);
    assert_eq!(sync(&mut api, 103).thumbs, 0);
    fs::remove_file(path).unwrap();
    assert_eq!(sync(&mut api, 104).thumbs, 1);
    let paths: Vec<_> = server
        .requests()
        .into_iter()
        .map(|request| request.line)
        .filter(|line| line.starts_with("GET /thumbs/"))
        .collect();
    assert_eq!(
        paths,
        [
            "GET /thumbs/v1.png HTTP/1.1",
            "GET /thumbs/v2.png HTTP/1.1",
            "GET /thumbs/v2.png HTTP/1.1",
        ]
    );
}

#[test]
fn thumbnail_errors_keep_saving_other_images() {
    let dir = tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let db = Db::open_in_memory().unwrap();
    let server = FakeApi::new(|_, request| match request.line.as_str() {
        "GET /api/1/image/file_0/1/256 HTTP/1.1" | "GET /api/1/image/file_3/1/256 HTTP/1.1" => {
            Reply::new(200, PNG)
        }
        "GET /api/1/image/file_1/1/256 HTTP/1.1" => Reply::new(404, "missing"),
        "GET /api/1/image/file_2/1/256 HTTP/1.1" => Reply::new(500, "failed"),
        line => {
            assert_eq!(line, list_request(0));
            let origin = request.header("Host").unwrap();
            let avatars: Vec<_> = (0..4)
                .map(|index| avatar_with_thumbnail(index, origin))
                .collect();
            Reply::new(200, json!(avatars).to_string())
        }
    });
    let mut api = ApiClient::new(&server.base, Some(COOKIES.into()));
    let report = sync_own_avatars(&db, dir.path(), &mut api, 100, true)
        .unwrap()
        .unwrap();

    assert_eq!(
        (report.avatars, report.thumbs, report.thumb_errors),
        (4, 2, 2)
    );
    assert_eq!(
        report.first_thumb_error.as_deref(),
        Some("VRChat HTTP 404: request rejected")
    );
    let thumbs = dir.path().join("thumbs");
    for id in ["avtr_0", "avtr_3"] {
        assert_eq!(fs::read(thumbs.join(format!("{id}.png"))).unwrap(), PNG);
    }
    assert_eq!(fs::read_dir(thumbs).unwrap().count(), 2);
    assert_eq!(
        strings(
            &db,
            "SELECT key FROM meta WHERE key LIKE 'api_thumb_url:%' ORDER BY key"
        ),
        ["api_thumb_url:avtr_0", "api_thumb_url:avtr_3"]
    );
    assert_eq!(server.requests().len(), 5);
}

#[test]
fn missing_thumbnails_are_backfilled_only_for_owned_avatars() {
    let dir = tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let db = Db::open_in_memory().unwrap();
    let other = FakeApi::new(|_, _| Reply::new(200, PNG));
    let server = FakeApi::new(|index, request| {
        assert_eq!(
            request.line,
            [
                list_request(0).as_str(),
                "GET /api/1/image/file_0/1/256 HTTP/1.1",
                "GET /api/1/image/file_2/1/256 HTTP/1.1",
                "GET /api/1/image/file_3/1/256 HTTP/1.1",
            ][index]
        );
        match index {
            0 => {
                let origin = request.header("Host").unwrap();
                Reply::new(200, json!([avatar_with_thumbnail(0, origin)]).to_string())
            }
            2 => Reply::new(404, "missing"),
            _ => Reply::new(200, PNG),
        }
    });
    for (index, owned, base) in [
        (1, true, &other.base),
        (2, true, &server.base),
        (3, true, &server.base),
        (4, false, &server.base),
        (5, true, &server.base),
    ] {
        db.conn
            .execute(
                "INSERT INTO avatar (id, owned, thumbnail_url, sources) VALUES (?1, ?2, ?3, 'api')",
                params![
                    format!("avtr_{index}"),
                    owned,
                    format!("{base}/image/file_{index}/1/256")
                ],
            )
            .unwrap();
    }
    let thumbs = dir.path().join("thumbs");
    fs::create_dir(&thumbs).unwrap();
    fs::write(thumbs.join("avtr_5.png"), PNG).unwrap();
    let mut api = ApiClient::new(&server.base, Some(COOKIES.into()));

    let report = sync_own_avatars(&db, dir.path(), &mut api, 100, true)
        .unwrap()
        .unwrap();

    assert_eq!((report.thumbs, report.thumb_errors), (2, 2));
    for index in [0, 3, 5] {
        assert_eq!(
            fs::read(thumbs.join(format!("avtr_{index}.png"))).unwrap(),
            PNG
        );
    }
    assert_eq!(fs::read_dir(thumbs).unwrap().count(), 3);
    assert!(other.requests().is_empty());
    assert_eq!(server.requests().len(), 4);
}

#[test]
fn thumbnail_follows_allowed_redirects() {
    let dir = tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let db = Db::open_in_memory().unwrap();
    let server = FakeApi::new(|_, request| {
        let origin = request.header("Host").unwrap();
        assert_eq!(request.header("Cookie"), Some(COOKIES));
        assert_eq!(request.header("User-Agent"), Some(hub_core::USER_AGENT));
        match request.line.as_str() {
            "GET /api/1/image/file_0/1/256 HTTP/1.1" => {
                Reply::new(302, "").header("Location", "/images/preview")
            }
            "GET /images/preview HTTP/1.1" => Reply::new(307, "").header(
                "Location",
                format!("http://{origin}/images/thumbnail.png?key=fake"),
            ),
            "GET /images/thumbnail.png?key=fake HTTP/1.1" => Reply::new(200, PNG),
            line => {
                assert_eq!(line, list_request(0));
                Reply::new(200, json!([avatar_with_thumbnail(0, origin)]).to_string())
            }
        }
    });
    let mut api = ApiClient::new(&server.base, Some(COOKIES.into()));
    let report = sync_own_avatars(&db, dir.path(), &mut api, 100, true)
        .unwrap()
        .unwrap();

    assert_eq!((report.thumbs, report.thumb_errors), (1, 0));
    assert!(report.first_thumb_error.is_none());
    assert_eq!(fs::read(dir.path().join("thumbs/avtr_0.png")).unwrap(), PNG);
    let url = format!("{}/image/file_0/1/256", server.base);
    assert_eq!(
        strings(
            &db,
            "SELECT value FROM meta WHERE key = 'api_thumb_url:avtr_0'"
        ),
        [url]
    );
    assert_eq!(server.requests().len(), 4);
}

#[test]
fn thumbnail_rejects_off_origin_redirect() {
    let other = FakeApi::new(|_, _| Reply::new(200, PNG));
    let target = format!("{}/thumbnail.png", other.base);
    let server = FakeApi::new(move |_, request| {
        if request.line == list_request(0) {
            let origin = request.header("Host").unwrap();
            return Reply::new(200, json!([avatar_with_thumbnail(0, origin)]).to_string());
        }
        assert_eq!(request.line, "GET /api/1/image/file_0/1/256 HTTP/1.1");
        Reply::new(302, "").header("Location", &target)
    });
    let mut api = ApiClient::new(&server.base, Some(COOKIES.into()));
    let avatars = api.own_avatars().unwrap().avatars;
    let error = api.image(avatars[0].thumbnail_url.as_deref().unwrap());

    assert!(matches!(error, Err(ApiError::NotAllowed(_))), "{error:?}");
    assert_eq!(server.requests().len(), 2);
    assert!(other.requests().is_empty());
}

#[test]
fn webp_thumbnail_is_saved_as_png() {
    let dir = tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let db = Db::open_in_memory().unwrap();
    let server = FakeApi::new(|_, request| {
        if request.line == list_request(0) {
            let origin = request.header("Host").unwrap();
            return Reply::new(200, json!([avatar_with_thumbnail(0, origin)]).to_string());
        }
        assert_eq!(request.line, "GET /api/1/image/file_0/1/256 HTTP/1.1");
        Reply::new(200, WEBP).header("Content-Type", "image/webp")
    });
    let mut api = ApiClient::new(&server.base, Some(COOKIES.into()));
    let report = sync_own_avatars(&db, dir.path(), &mut api, 100, true)
        .unwrap()
        .unwrap();

    assert_eq!(report.thumbs, 1);
    let bytes = fs::read(dir.path().join("thumbs/avtr_0.png")).unwrap();
    let image = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)
        .unwrap()
        .into_rgb8();
    assert_eq!(image.dimensions(), (2, 1));
    assert_eq!(image.as_raw(), &[1, 2, 3, 1, 2, 3]);
}

#[test]
fn public_flagged_not_changed() {
    let dir = tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let db = Db::open_in_memory().unwrap();
    db.conn
        .execute(
            "INSERT INTO avatar (id, name, sources) VALUES ('avtr_0', 'Old name', 'vrcx,upload')",
            [],
        )
        .unwrap();
    db.conn
        .execute(
            "INSERT INTO avatar_name (avatar_id, name_raw, name_norm, first_seen_ms, last_seen_ms)
         VALUES ('avtr_0', 'Old name', 'Old name', 1, 2)",
            [],
        )
        .unwrap();
    let server = FakeApi::new(|_, request| {
        assert_eq!(request.line, list_request(0));
        Reply::new(
            200,
            json!([avatar(0, "private"), avatar(1, "public")]).to_string(),
        )
    });
    let mut api = ApiClient::new(&server.base, Some(COOKIES.into()));
    let report = sync_own_avatars(&db, dir.path(), &mut api, 100, false)
        .unwrap()
        .unwrap();
    assert_eq!(report.avatars, 2);
    assert_eq!(report.new, 1);
    assert_eq!(report.public_ids, ["avtr_1"]);
    let row: (bool, String, String, i64, String, String) = db.conn.query_row(
        "SELECT owned, name, sources, server_version, performance, api_updated_at FROM avatar WHERE id = 'avtr_0'",
        [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)),
    ).unwrap();
    assert_eq!(
        row,
        (
            true,
            "Avatar 0".into(),
            "vrcx,upload,api".into(),
            7,
            "Good".into(),
            "2026-12-04T00:00:00Z".into()
        )
    );
    let public: String = db
        .conn
        .query_row(
            "SELECT release_status FROM avatar WHERE id = 'avtr_1'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(public, "public");
    let cards = avatars(&db, AvatarView::All, dir.path()).unwrap();
    assert_eq!(cards.len(), 2);
    assert_eq!(cards[0].name, "Avatar 0");
    assert!(cards
        .iter()
        .all(|card| card.owned && card.last_worn_ms.is_none()));
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert!(requests.iter().all(|r| !r.line.starts_with("PUT")));
}

#[test]
fn select_is_put_select() {
    let server = FakeApi::new(|_, _| Reply::new(204, ""));
    let mut api = ApiClient::new(&server.base, Some(COOKIES.into()));
    let mut switcher = ApiSwitch::new(&mut api);
    switcher.select_avatar("avtr_0").unwrap();
    assert!(matches!(
        switcher.select_avatar("avtr_0/select"),
        Err(ApiError::NotAllowed(_))
    ));
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].line,
        "PUT /api/1/avatars/avtr_0/select HTTP/1.1"
    );
    assert_eq!(requests[0].header("Cookie"), Some(COOKIES));
    assert!(requests[0].body.is_empty());
}

#[test]
#[ignore = "set AVATAR_HUB_V2_COPY to a standalone v2 copy of the real database"]
fn migration_3_additive() {
    let source =
        std::env::var_os("AVATAR_HUB_V2_COPY").expect("provide a prepared v2 database copy");
    let dir = tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let path = dir.path().join("hub.db");
    fs::copy(source, &path).unwrap();
    let before = Db::open_read_only(&path).unwrap();
    assert_eq!(before.schema_version().unwrap(), 2);
    let table_names = strings(
        &before,
        "SELECT name FROM sqlite_schema WHERE type = 'table' ORDER BY name",
    );
    let snapshots: Vec<_> = table_names
        .iter()
        .map(|name| {
            let columns = strings(
                &before,
                &format!("SELECT name FROM pragma_table_info('{name}') ORDER BY cid"),
            );
            let rows = snapshot(&before, name, &columns);
            (name, columns, rows)
        })
        .collect();
    drop(before);

    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch(include_str!("../migrations/0003_api.sql"))
        .unwrap();
    let after = Db::open_read_only(&path).unwrap();
    assert_eq!(after.schema_version().unwrap(), 3);
    assert_eq!(
        strings(
            &after,
            "SELECT name FROM sqlite_schema WHERE type = 'table' ORDER BY name"
        ),
        table_names
    );
    for (name, columns, rows) in snapshots {
        assert_eq!(
            snapshot(&after, name, &columns),
            rows,
            "existing rows changed in {name}"
        );
    }
    assert_eq!(strings(&after, "SELECT name || ':' || type FROM pragma_table_info('avatar') WHERE cid >= 8 ORDER BY cid"),
               ["server_version:INTEGER", "performance:TEXT", "api_updated_at:TEXT"]);
    assert_eq!(after.conn.query_row(
        "SELECT count(*) FROM avatar WHERE server_version IS NOT NULL OR performance IS NOT NULL OR api_updated_at IS NOT NULL",
        [], |row| row.get::<_, usize>(0)
    ).unwrap(), 0);
    assert_eq!(strings(&after, "PRAGMA integrity_check"), ["ok"]);
}

fn strings(db: &Db, sql: &str) -> Vec<String> {
    db.conn
        .prepare(sql)
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

fn snapshot(db: &Db, table: &str, columns: &[String]) -> Vec<Vec<SqlValue>> {
    let select = columns
        .iter()
        .map(|s| format!(r#""{}""#, s.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(", ");
    let mut query = db
        .conn
        .prepare(&format!(
            r#"SELECT {select} FROM "{}" ORDER BY {select}"#,
            table.replace('"', "\"\"")
        ))
        .unwrap();
    query
        .query_map([], |row| {
            (0..columns.len()).map(|index| row.get(index)).collect()
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}
