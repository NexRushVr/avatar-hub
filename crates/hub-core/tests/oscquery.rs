use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use hub_core::names::AvatarNameIndex;
use hub_core::osc::ParamValue;
use hub_core::oscquery::{current_avatar_id, parameter_value};
use hub_core::sessions::{IdLookup, LiveIds};

fn serve_once(path: &'static str, body: impl Into<String>) -> (u16, JoinHandle<()>) {
    let body = body.into();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let thread = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut request = BufReader::new(&mut stream);
        let mut line = String::new();
        request.read_line(&mut line).unwrap();
        assert_eq!(line, format!("GET {path} HTTP/1.1\r\n"));
        loop {
            line.clear();
            let bytes = request.read_line(&mut line).unwrap();
            assert_ne!(bytes, 0);
            if line == "\r\n" {
                break;
            }
        }
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    });
    (port, thread)
}

#[test]
fn oversized_oscquery_body_is_ignored() {
    let mut body = String::from(r#"{"VALUE":["avtr_test"]}"#);
    body.push_str(&" ".repeat(16 * 1024 * 1024 + 1 - body.len()));
    let (port, server) = serve_once("/avatar/change", body);
    assert_eq!(current_avatar_id(port, Duration::from_secs(5)), None);
    server.join().unwrap();
}

#[test]
fn oscquery_reads_value() {
    let (port, server) = serve_once(
        "/avatar/change",
        r#"{"FULL_PATH":"/avatar/change","TYPE":"s","VALUE":["avtr_00000000-0000-0000-0000-000000000001"]}"#,
    );
    assert_eq!(
        current_avatar_id(port, Duration::from_secs(1)),
        Some("avtr_00000000-0000-0000-0000-000000000001".into())
    );
    server.join().unwrap();
}

#[test]
fn stale_window_allows_live_fallback_after_load_window() {
    let (port, server) = serve_once("/avatar/change", r#"{"VALUE":["avtr_current"]}"#);
    let switch_ts = 1_000;
    let index = AvatarNameIndex::new();
    let mut ids = LiveIds {
        port: Some(port),
        now_ms: Box::new(|| switch_ts + 35_001),
        index: &index,
    };

    // The stale lookup must leave the server's only response available for the fresh lookup.
    assert_eq!(ids.live_id(switch_ts), None);
    ids.now_ms = Box::new(|| switch_ts + 31_000);
    assert_eq!(ids.live_id(switch_ts).as_deref(), Some("avtr_current"));
    server.join().unwrap();
}

#[test]
fn oscquery_rejects_bad() {
    let (port, server) = serve_once(
        "/avatar/change",
        r#"{"FULL_PATH":"/avatar/change","TYPE":"s","VALUE":["nope"]}"#,
    );
    let timeout = Duration::from_secs(1);
    assert_eq!(current_avatar_id(port, timeout), None);
    server.join().unwrap();

    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let closed_port = listener.local_addr().unwrap().port();
    drop(listener);
    let start = Instant::now();
    assert_eq!(current_avatar_id(closed_port, timeout), None);
    assert!(start.elapsed() < Duration::from_secs(3));
}

#[test]
fn parameter_value_reads_int_and_missing_is_none() {
    let path = "/avatar/parameters/AvatarHub/Fav";
    let timeout = Duration::from_secs(1);
    for (body, expected) in [
        (r#"{"TYPE":"i","VALUE":[3,0]}"#, Some(ParamValue::Int(3))),
        (r#"{"TYPE":"i"}"#, None),
    ] {
        let (port, server) = serve_once(path, body);
        assert_eq!(parameter_value(port, "AvatarHub/Fav", timeout), expected);
        server.join().unwrap();
    }
}
