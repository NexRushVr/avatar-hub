use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};

use rosc::{encoder, OscMessage, OscPacket, OscType};

use crate::{Error, Result};

#[derive(Clone, Debug, PartialEq)]
pub enum ParamValue {
    Bool(bool),
    Int(i32),
    Float(f32),
}

pub struct OscTarget(pub SocketAddr);

impl Default for OscTarget {
    fn default() -> Self {
        Self(SocketAddr::from((Ipv4Addr::LOCALHOST, 9000)))
    }
}

pub fn send_avatar_change(t: &impl PacketSink, avatar_id: &str) -> Result<()> {
    send(
        t,
        "/avatar/change".into(),
        OscType::String(avatar_id.into()),
    )
}

pub fn send_param(t: &impl PacketSink, name: &str, v: &ParamValue) -> Result<()> {
    let arg = match *v {
        ParamValue::Bool(value) => OscType::Bool(value),
        ParamValue::Int(value) => OscType::Int(value),
        ParamValue::Float(value) => OscType::Float(value),
    };
    send(t, format!("/avatar/parameters/{name}"), arg)
}

fn send(t: &impl PacketSink, addr: String, arg: OscType) -> Result<()> {
    let packet = OscPacket::Message(OscMessage {
        addr,
        args: vec![arg],
    });
    let bytes = encoder::encode(&packet)
        .map_err(|error| Error::Other(format!("encode OSC packet: {error}")))?;
    t.deliver(&bytes)
}

pub trait PacketSink {
    fn deliver(&self, bytes: &[u8]) -> Result<()>;
}

impl PacketSink for OscTarget {
    fn deliver(&self, bytes: &[u8]) -> Result<()> {
        let bind_address = if self.0.is_ipv4() {
            SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0))
        } else {
            SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0))
        };
        UdpSocket::bind(bind_address)?.send_to(bytes, self.0)?;
        Ok(())
    }
}
pub fn value_for(ty: &str, raw: f64) -> ParamValue {
    match ty {
        "Bool" => ParamValue::Bool(raw != 0.0),
        "Int" => ParamValue::Int(raw.round() as i32),
        _ => ParamValue::Float(raw as f32),
    }
}
