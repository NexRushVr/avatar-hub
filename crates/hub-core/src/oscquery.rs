use std::net::SocketAddr;
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use serde_json::Value;

use crate::osc::{OscTarget, ParamValue};

static AVATAR_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^avtr_[A-Za-z0-9_-]+$").unwrap());

const QUERY_TIMEOUT: Duration = Duration::from_secs(1);
const PARAMETERS_PATH: &str = "/avatar/parameters";

pub fn current_avatar_id(port: u16, timeout: Duration) -> Option<String> {
    let body = get_json(port, "/avatar/change", timeout)?;
    let id = body.get("VALUE")?.as_array()?.first()?.as_str()?;
    AVATAR_ID.is_match(id).then(|| id.to_owned())
}

pub fn parameter_value(port: u16, name: &str, timeout: Duration) -> Option<ParamValue> {
    let body = get_json(port, &format!("{PARAMETERS_PATH}/{name}"), timeout)?;
    read_parameter(&body)?.1
}

pub fn input_target(oscquery_port: u16) -> Option<OscTarget> {
    let body = get_json(oscquery_port, "/?HOST_INFO", QUERY_TIMEOUT)?;
    let ip = body.get("OSC_IP")?.as_str()?.parse().ok()?;
    let port = u16::try_from(body.get("OSC_PORT")?.as_u64()?).ok()?;
    (port != 0).then(|| OscTarget(SocketAddr::new(ip, port)))
}

/// Parameter name (relative to /avatar/parameters), type, and value when advertised.
pub type LiveParameter = (String, String, Option<ParamValue>);

pub fn live_parameters(oscquery_port: u16) -> Option<Vec<LiveParameter>> {
    let body = get_json(oscquery_port, PARAMETERS_PATH, QUERY_TIMEOUT)?;
    if !body.get("CONTENTS").is_some_and(Value::is_object)
        && body.get("FULL_PATH").and_then(Value::as_str) != Some(PARAMETERS_PATH)
    {
        return None;
    }
    let mut parameters = Vec::new();
    walk_parameters(&body, PARAMETERS_PATH, &mut parameters);
    Some(parameters)
}

fn walk_parameters(node: &Value, path: &str, parameters: &mut Vec<LiveParameter>) {
    let path = node
        .get("FULL_PATH")
        .and_then(Value::as_str)
        .unwrap_or(path);
    let name = path
        .strip_prefix("/avatar/parameters/")
        .filter(|name| !name.is_empty());
    // OSCQuery's write bit excludes read-only values such as movement speed.
    let writable = node
        .get("ACCESS")
        .and_then(Value::as_u64)
        .is_none_or(|access| access & 2 != 0);
    if let (Some(name), Some((ty, value))) = (name.filter(|_| writable), read_parameter(node)) {
        parameters.push((name.into(), ty.into(), value));
    }
    if let Some(children) = node.get("CONTENTS").and_then(Value::as_object) {
        for (key, child) in children {
            walk_parameters(child, &format!("{path}/{key}"), parameters);
        }
    }
}

fn read_parameter(node: &Value) -> Option<(&'static str, Option<ParamValue>)> {
    let raw = node.get("VALUE").and_then(|values| values.get(0));
    match node.get("TYPE")?.as_str()? {
        "T" | "F" => Some((
            "Bool",
            raw.and_then(|raw| {
                raw.as_bool()
                    .or_else(|| raw.as_f64().map(|number| number != 0.0))
            })
            .map(ParamValue::Bool),
        )),
        "i" => Some((
            "Int",
            raw.and_then(Value::as_i64)
                .and_then(|number| i32::try_from(number).ok())
                .map(ParamValue::Int),
        )),
        "f" => Some((
            "Float",
            raw.and_then(Value::as_f64)
                .map(|number| ParamValue::Float(number as f32)),
        )),
        _ => None,
    }
}

fn get_json(port: u16, path: &str, timeout: Duration) -> Option<Value> {
    let agent = ureq::AgentBuilder::new()
        .timeout(timeout)
        .timeout_connect(timeout)
        .try_proxy_from_env(false)
        .redirects(0)
        .user_agent(crate::USER_AGENT)
        .build();
    let response = agent
        .get(&format!("http://127.0.0.1:{port}{path}"))
        .call()
        .ok()?;
    if !(200..300).contains(&response.status()) {
        return None;
    }
    let bytes = crate::read_json_bytes(response.into_reader()).ok()?;
    serde_json::from_slice(&bytes).ok()
}
