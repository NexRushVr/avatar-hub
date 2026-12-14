use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, TcpListener, UdpSocket};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use hub_core::osc::{send_avatar_change, send_param, value_for, OscTarget, PacketSink, ParamValue};
use hub_core::oscquery::{input_target, live_parameters};

fn udp_receiver() -> (UdpSocket, OscTarget) {
    let receiver = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    receiver
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let target = receiver.local_addr().unwrap();
    assert_ne!(target.port(), 9000);
    (receiver, OscTarget(target))
}

fn receive(receiver: &UdpSocket) -> Vec<u8> {
    let mut buffer = [0; 1024];
    let len = receiver.recv(&mut buffer).unwrap();
    buffer[..len].to_vec()
}

#[derive(Default)]
struct Capture(std::cell::RefCell<Vec<Vec<u8>>>);

impl PacketSink for Capture {
    fn deliver(&self, packet: &[u8]) -> hub_core::Result<()> {
        self.0.borrow_mut().push(packet.to_vec());
        Ok(())
    }
}

impl Capture {
    fn only_packet(&self) -> Vec<u8> {
        let mut packets = self.0.borrow_mut();
        assert_eq!(packets.len(), 1);
        packets.pop().unwrap()
    }
}

fn serve_once(path: &'static str, body: &'static str) -> (u16, JoinHandle<()>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = thread::spawn(move || {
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
            assert_ne!(request.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" {
                break;
            }
        }
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ).unwrap();
    });
    (port, server)
}

#[test]
fn encodes_change() {
    let target = Capture::default();
    let avatar_id = "avtr_00000000-0000-0000-0000-000000000001";
    send_avatar_change(&target, avatar_id).unwrap();
    let bytes = target.only_packet();
    let (remaining, packet) = rosc::decoder::decode_udp(&bytes).unwrap();
    assert!(remaining.is_empty());
    assert_eq!(
        packet,
        rosc::OscPacket::Message(rosc::OscMessage {
            addr: "/avatar/change".into(),
            args: vec![rosc::OscType::String(avatar_id.into())],
        })
    );
}

#[test]
fn encodes_types() {
    let target = Capture::default();
    for (value, tag, arg) in [
        (ParamValue::Bool(true), b'T', rosc::OscType::Bool(true)),
        (ParamValue::Bool(false), b'F', rosc::OscType::Bool(false)),
        (ParamValue::Int(-3), b'i', rosc::OscType::Int(-3)),
        (ParamValue::Float(0.25), b'f', rosc::OscType::Float(0.25)),
    ] {
        send_param(&target, "Hair/Color", &value).unwrap();
        let bytes = target.only_packet();
        let address_len = "/avatar/parameters/Hair/Color".len();
        let tag_offset = (address_len + 4) & !3;
        assert_eq!(&bytes[tag_offset..tag_offset + 4], &[b',', tag, 0, 0]);
        let (remaining, packet) = rosc::decoder::decode_udp(&bytes).unwrap();
        assert!(remaining.is_empty());
        assert_eq!(
            packet,
            rosc::OscPacket::Message(rosc::OscMessage {
                addr: "/avatar/parameters/Hair/Color".into(),
                args: vec![arg],
            })
        );
    }
}

#[test]
fn host_info_parsed() {
    let (port, server) = serve_once(
        "/?HOST_INFO",
        r#"{"NAME":"VRChat-Client-test","OSC_IP":"127.0.0.1","OSC_PORT":19001,"OSC_TRANSPORT":"UDP"}"#,
    );
    assert_eq!(
        input_target(port).unwrap().0,
        "127.0.0.1:19001".parse().unwrap()
    );
    server.join().unwrap();
}

#[test]
fn parameters_tree_walked() {
    let (port, server) = serve_once(
        "/avatar/parameters",
        r#"{"FULL_PATH":"/avatar/parameters","CONTENTS":{
          "Speed":{"TYPE":"f","ACCESS":1,"VALUE":[0.0]},
          "Glasses":{"FULL_PATH":"/avatar/parameters/Glasses","TYPE":"T","ACCESS":3,"VALUE":[true]},
          "Bangs":{"FULL_PATH":"/avatar/parameters/Bangs","TYPE":"F","VALUE":[false]},
          "Hair":{"FULL_PATH":"/avatar/parameters/Hair","CONTENTS":{
            "Color":{"FULL_PATH":"/avatar/parameters/Hair/Color","TYPE":"i","VALUE":[3]},
            "Blend":{"FULL_PATH":"/avatar/parameters/Hair/Blend","TYPE":"f","VALUE":[0.25]},
            "Unknown":{"FULL_PATH":"/avatar/parameters/Hair/Unknown","TYPE":"i"},
            "Label":{"FULL_PATH":"/avatar/parameters/Hair/Label","TYPE":"s","VALUE":["blue"]}
          }}
        }}"#,
    );
    let mut params = live_parameters(port).unwrap();
    params.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        params,
        vec![
            ("Bangs".into(), "Bool".into(), Some(ParamValue::Bool(false))),
            (
                "Glasses".into(),
                "Bool".into(),
                Some(ParamValue::Bool(true))
            ),
            (
                "Hair/Blend".into(),
                "Float".into(),
                Some(ParamValue::Float(0.25))
            ),
            ("Hair/Color".into(), "Int".into(), Some(ParamValue::Int(3))),
            ("Hair/Unknown".into(), "Int".into(), None),
        ]
    );
    server.join().unwrap();
}

#[test]
fn value_for_rounding() {
    assert_eq!(value_for("Int", 2.49), ParamValue::Int(2));
    assert_eq!(value_for("Int", 2.5), ParamValue::Int(3));
    assert_eq!(value_for("Int", -2.5), ParamValue::Int(-3));
    assert_eq!(value_for("Bool", -0.2), ParamValue::Bool(true));
    assert_eq!(value_for("Bool", 0.0), ParamValue::Bool(false));
    assert_eq!(value_for("Float", 0.25), ParamValue::Float(0.25));
}

#[test]
fn udp_sink_delivers_exact_bytes_to_selected_socket() {
    let (receiver, target) = udp_receiver();
    let payload = b"transport test\0\xff";
    target.deliver(payload).unwrap();
    assert_eq!(receive(&receiver), payload);
}
