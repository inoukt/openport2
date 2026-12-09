//! Local stateful JSON-RPC 2.0 session daemon for `openport2`.
//!
//! Uses **Windows Named Pipes** (`\\.\pipe\openport2-<session>`) on Windows 11 (zero Windows
//! Defender Firewall prompts!) and **Unix Domain Sockets** (`/tmp/openport2-<session>.sock`)
//! on Linux/macOS. Holds the OpenPort 2.0 connection open across short-lived CLI commands,
//! AI agent tool calls, and external apps (Python, Node, Go, Tauri, C), with optional
//! background `TesterPresent (0x3E 80)` keep-alive.

use interprocess::local_socket::{
    prelude::*, GenericFilePath, GenericNamespaced, ListenerNonblockingMode, ListenerOptions,
    Name, NameType, Stream, ToFsName, ToNsName,
};
use openport2_addon::uds::UdsClient;
use openport2_addon::AddonRegistry;
use openport2_core::{
    FilterType, ObdPin, OpenPort2, OpenPortError, ProtocolId, Result, TxFlags, VoltageSpec,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tracing::{info, warn};

/// JSON-RPC 2.0 request envelope (newline-delimited on the IPC stream).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpcRequest {
    pub jsonrpc: String,
    pub id: Value,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

/// JSON-RPC 2.0 response envelope.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpcResponse {
    pub jsonrpc: String,
    pub id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i32,
    pub message: String,
}

/// Optional background TesterPresent (`0x3E 80`) keep-alive configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeepAliveConfig {
    pub channel_id: u32,
    pub tx_id: u32,
    pub extended_29bit: bool,
    pub interval_ms: u64,
}

/// Resolve the OS-native IPC endpoint label for human display / env export (`OPENPORT2_SESSION_ADDR`).
pub fn session_endpoint_display(session: &str) -> String {
    let clean = sanitize_session_name(session);
    if cfg!(windows) {
        format!(r"\\.\pipe\openport2-{clean}")
    } else {
        format!("/tmp/openport2-{clean}.sock")
    }
}

fn sanitize_session_name(name: &str) -> String {
    let s: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    if s.is_empty() {
        "default".to_string()
    } else {
        s
    }
}

fn make_socket_name(session: &str) -> Result<Name<'static>> {
    let clean = sanitize_session_name(session);
    if GenericNamespaced::is_supported() && cfg!(windows) {
        let pipe = format!("openport2-{clean}");
        pipe.clone()
            .to_ns_name::<GenericNamespaced>()
            .map_err(|e| OpenPortError::Io(format!("invalid named pipe `{pipe}`: {e}")))
    } else {
        let path = format!("/tmp/openport2-{clean}.sock");
        path.clone()
            .to_fs_name::<GenericFilePath>()
            .map_err(|e| OpenPortError::Io(format!("invalid socket path `{path}`: {e}")))
    }
}

/// Run the blocking local session daemon until `session.shutdown` or `shutdown_flag` is signaled.
pub fn serve_session(
    session: &str,
    device: OpenPort2,
    registry: AddonRegistry,
    shutdown_flag: Arc<AtomicBool>,
) -> Result<()> {
    let clean = sanitize_session_name(session);
    #[cfg(unix)]
    {
        let path = format!("/tmp/openport2-{clean}.sock");
        let _ = std::fs::remove_file(&path);
    }

    let name = make_socket_name(&clean)?;
    let listener = ListenerOptions::new()
        .name(name)
        .nonblocking(ListenerNonblockingMode::Accept)
        .create_sync()
        .map_err(|e| OpenPortError::Io(format!("bind session IPC `{clean}`: {e}")))?;

    info!(
        session = %clean,
        endpoint = %session_endpoint_display(&clean),
        "openport2 session daemon listening"
    );

    let dev_mutex = Arc::new(Mutex::new(device));
    let keepalive: Arc<Mutex<Option<KeepAliveConfig>>> = Arc::new(Mutex::new(None));
    let mut last_keepalive = Instant::now();

    while !shutdown_flag.load(Ordering::Relaxed) {
        // Periodic background TesterPresent (0x3E 80) keep-alive when configured.
        if let Ok(guard) = keepalive.lock() {
            if let Some(ref ka) = *guard {
                if last_keepalive.elapsed() >= Duration::from_millis(ka.interval_ms.max(250)) {
                    if let Ok(mut dev) = dev_mutex.lock() {
                        let mut pdu = Vec::with_capacity(6);
                        pdu.extend_from_slice(&ka.tx_id.to_be_bytes());
                        pdu.extend_from_slice(&[0x3E, 0x80]);
                        let mut flags = TxFlags::ISO15765_FRAME_PAD;
                        if ka.extended_29bit {
                            flags |= TxFlags::CAN_29BIT_ID;
                        }
                        if let Err(e) = dev.send(ka.channel_id, flags, 500, &pdu) {
                            warn!("keepalive TesterPresent failed: {e}");
                        }
                    }
                    last_keepalive = Instant::now();
                }
            }
        }

        match listener.accept() {
            Ok(stream) => {
                if let Err(e) = handle_client(
                    stream,
                    &dev_mutex,
                    &registry,
                    &keepalive,
                    &shutdown_flag,
                    &clean,
                ) {
                    warn!("session client error: {e}");
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => {
                warn!("session accept error: {e}");
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }

    #[cfg(unix)]
    {
        let path = format!("/tmp/openport2-{clean}.sock");
        let _ = std::fs::remove_file(&path);
    }

    Ok(())
}

fn handle_client(
    stream: Stream,
    dev_mutex: &Arc<Mutex<OpenPort2>>,
    registry: &AddonRegistry,
    keepalive: &Arc<Mutex<Option<KeepAliveConfig>>>,
    shutdown_flag: &Arc<AtomicBool>,
    session_name: &str,
) -> Result<()> {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let n = reader
        .read_line(&mut line)
        .map_err(|e| OpenPortError::Io(format!("read RPC line: {e}")))?;
    if n == 0 {
        return Ok(());
    }

    let req: RpcRequest = match serde_json::from_str(&line) {
        Ok(r) => r,
        Err(e) => {
            let resp = RpcResponse {
                jsonrpc: "2.0".into(),
                id: Value::Null,
                result: None,
                error: Some(RpcError {
                    code: -32700,
                    message: format!("invalid JSON-RPC request: {e}"),
                }),
            };
            let mut w = reader.into_inner();
            let _ = writeln!(w, "{}", serde_json::to_string(&resp).unwrap());
            let _ = w.flush();
            return Ok(());
        }
    };

    let mut dev = dev_mutex
        .lock()
        .map_err(|_| OpenPortError::Io("device mutex poisoned".into()))?;
    let outcome = dispatch_rpc(
        &mut dev,
        registry,
        keepalive,
        shutdown_flag,
        session_name,
        &req.method,
        &req.params,
    );
    drop(dev);

    let resp = match outcome {
        Ok(val) => RpcResponse {
            jsonrpc: "2.0".into(),
            id: req.id,
            result: Some(val),
            error: None,
        },
        Err(err) => RpcResponse {
            jsonrpc: "2.0".into(),
            id: req.id,
            result: None,
            error: Some(RpcError {
                code: err.exit_code(),
                message: err.to_string(),
            }),
        },
    };

    let mut w = reader.into_inner();
    writeln!(w, "{}", serde_json::to_string(&resp).unwrap())
        .map_err(|e| OpenPortError::Io(format!("write RPC response: {e}")))?;
    w.flush()
        .map_err(|e| OpenPortError::Io(format!("flush RPC response: {e}")))?;
    Ok(())
}

fn dispatch_rpc(
    dev: &mut OpenPort2,
    registry: &AddonRegistry,
    keepalive: &Arc<Mutex<Option<KeepAliveConfig>>>,
    shutdown_flag: &Arc<AtomicBool>,
    session_name: &str,
    method: &str,
    params: &Value,
) -> Result<Value> {
    match method {
        "session.status" => {
            let status = dev.status()?;
            let ka = keepalive.lock().ok().and_then(|g| g.clone());
            Ok(json!({
                "session": session_name,
                "endpoint": session_endpoint_display(session_name),
                "keepalive": ka,
                "device": status,
            }))
        }
        "session.keepalive" => {
            if params.get("enabled").and_then(|v| v.as_bool()) == Some(false) {
                if let Ok(mut g) = keepalive.lock() {
                    *g = None;
                }
                return Ok(json!({ "keepalive": null }));
            }
            let cfg: KeepAliveConfig = serde_json::from_value(params.clone()).map_err(|e| {
                OpenPortError::InvalidArgument(format!("invalid keepalive params: {e}"))
            })?;
            if let Ok(mut g) = keepalive.lock() {
                *g = Some(cfg.clone());
            }
            Ok(json!({ "keepalive": cfg }))
        }
        "session.shutdown" => {
            shutdown_flag.store(true, Ordering::Relaxed);
            Ok(json!({ "shutting_down": true, "session": session_name }))
        }
        "device.status" => Ok(serde_json::to_value(dev.status()?).unwrap()),
        "device.vbatt" => {
            let mv = dev.read_vbatt_mv()?;
            Ok(json!({ "vbatt_mv": mv, "vbatt_v": (mv as f64) / 1000.0 }))
        }
        "device.vprog" => {
            let pin_num = params.get("pin").and_then(|v| v.as_u64()).unwrap_or(0) as u8;
            let pin = ObdPin::from_pin_number(pin_num).ok_or_else(|| {
                OpenPortError::InvalidArgument(format!("invalid pin number {pin_num}"))
            })?;
            let spec = match params.get("mode").and_then(|v| v.as_str()).unwrap_or("off") {
                "off" => VoltageSpec::Off,
                "gnd" | "short_to_ground" => VoltageSpec::ShortToGround,
                "mv" => {
                    let mv = params
                        .get("millivolts")
                        .and_then(|v| v.as_u64())
                        .ok_or_else(|| {
                            OpenPortError::InvalidArgument("missing `millivolts`".into())
                        })? as u32;
                    VoltageSpec::Millivolts(mv)
                }
                other => {
                    return Err(OpenPortError::InvalidArgument(format!(
                        "invalid vprog mode `{other}`"
                    )))
                }
            };
            dev.set_programming_voltage(pin, spec)?;
            Ok(json!({ "pin": pin, "voltage": spec }))
        }
        "channel.open" => {
            let proto_id = params
                .get("protocol")
                .and_then(|v| v.as_u64())
                .and_then(|n| ProtocolId::from_u8(n as u8))
                .ok_or_else(|| OpenPortError::InvalidArgument("missing/invalid `protocol`".into()))?;
            let flags = params.get("flags").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
            let baud = params
                .get("baud")
                .and_then(|v| v.as_u64())
                .unwrap_or(500_000) as u32;
            let channel_id = dev.open_channel(proto_id, flags, baud)?;
            Ok(json!({ "channel_id": channel_id, "protocol": proto_id, "baud": baud }))
        }
        "channel.close" => {
            let channel_id = params
                .get("channel_id")
                .and_then(|v| v.as_u64())
                .ok_or_else(|| OpenPortError::InvalidArgument("missing `channel_id`".into()))?
                as u32;
            dev.close_channel(channel_id)?;
            Ok(json!({ "closed": channel_id }))
        }
        "channel.add_filter" => {
            let channel_id = params
                .get("channel_id")
                .and_then(|v| v.as_u64())
                .ok_or_else(|| OpenPortError::InvalidArgument("missing `channel_id`".into()))?
                as u32;
            let ftype = match params
                .get("filter_type")
                .and_then(|v| v.as_str())
                .unwrap_or("pass")
            {
                "pass" => FilterType::Pass,
                "block" => FilterType::Block,
                "flow_control" => FilterType::FlowControl,
                other => {
                    return Err(OpenPortError::InvalidArgument(format!(
                        "invalid filter_type `{other}`"
                    )))
                }
            };
            let mask = hex::decode(params.get("mask_hex").and_then(|v| v.as_str()).unwrap_or("00000000"))
                .map_err(|e| OpenPortError::InvalidArgument(format!("bad mask_hex: {e}")))?;
            let pat = hex::decode(params.get("pattern_hex").and_then(|v| v.as_str()).unwrap_or("00000000"))
                .map_err(|e| OpenPortError::InvalidArgument(format!("bad pattern_hex: {e}")))?;
            let fc = match params.get("flow_control_hex").and_then(|v| v.as_str()) {
                Some(h) => Some(
                    hex::decode(h)
                        .map_err(|e| OpenPortError::InvalidArgument(format!("bad flow_control_hex: {e}")))?,
                ),
                None => None,
            };
            let fid = dev.add_filter(channel_id, ftype, &mask, &pat, fc.as_deref())?;
            Ok(json!({ "filter_id": fid }))
        }
        "channel.send" => {
            let channel_id = params
                .get("channel_id")
                .and_then(|v| v.as_u64())
                .ok_or_else(|| OpenPortError::InvalidArgument("missing `channel_id`".into()))?
                as u32;
            let tx_flags = params.get("tx_flags").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
            let timeout_ms = params
                .get("timeout_ms")
                .and_then(|v| v.as_u64())
                .unwrap_or(1000) as u32;
            let data_hex = params
                .get("data_hex")
                .and_then(|v| v.as_str())
                .ok_or_else(|| OpenPortError::InvalidArgument("missing `data_hex`".into()))?;
            let payload = hex::decode(data_hex)
                .map_err(|e| OpenPortError::InvalidArgument(format!("bad data_hex: {e}")))?;
            dev.send(channel_id, tx_flags, timeout_ms, &payload)?;
            Ok(json!({ "sent_bytes": payload.len() }))
        }
        "channel.recv" => {
            let channel_id = params
                .get("channel_id")
                .and_then(|v| v.as_u64())
                .ok_or_else(|| OpenPortError::InvalidArgument("missing `channel_id`".into()))?
                as u32;
            let timeout_ms = params
                .get("timeout_ms")
                .and_then(|v| v.as_u64())
                .unwrap_or(500);
            let frame = dev.recv(channel_id, Duration::from_millis(timeout_ms), false)?;
            Ok(serde_json::to_value(frame).unwrap())
        }
        "uds.request" => {
            let baud = params
                .get("baud")
                .and_then(|v| v.as_u64())
                .unwrap_or(500_000) as u32;
            let tx_id = params.get("tx_id").and_then(|v| v.as_u64()).unwrap_or(0x7E0) as u32;
            let rx_id = params.get("rx_id").and_then(|v| v.as_u64()).unwrap_or(0x7E8) as u32;
            let ext = params
                .get("extended_29bit")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let pdu_hex = params
                .get("pdu_hex")
                .and_then(|v| v.as_str())
                .ok_or_else(|| OpenPortError::InvalidArgument("missing `pdu_hex`".into()))?;
            let pdu = hex::decode(pdu_hex)
                .map_err(|e| OpenPortError::InvalidArgument(format!("bad pdu_hex: {e}")))?;

            let resp = if let Some(ch) = params.get("channel_id").and_then(|v| v.as_u64()) {
                let mut uds = UdsClient::on_channel(dev, ch as u32, tx_id, rx_id, ext);
                uds.request(&pdu)?
            } else {
                let mut uds = UdsClient::connect(dev, baud, tx_id, rx_id, ext)?;
                uds.request(&pdu)?
            };
            Ok(json!({
                "response_hex": hex::encode(&resp),
                "ascii": String::from_utf8_lossy(&resp).trim_matches('\0').to_string(),
            }))
        }
        "addon.list" => Ok(serde_json::to_value(registry.list_builtin()).unwrap()),
        "addon.run" => {
            let addon = params
                .get("addon")
                .and_then(|v| v.as_str())
                .ok_or_else(|| OpenPortError::InvalidArgument("missing `addon`".into()))?;
            let action = params
                .get("action")
                .and_then(|v| v.as_str())
                .ok_or_else(|| OpenPortError::InvalidArgument("missing `action`".into()))?;
            let args = params.get("args").cloned().unwrap_or_else(|| json!({}));
            registry.execute(dev, addon, action, &args)
        }
        other => Err(OpenPortError::InvalidArgument(format!(
            "unknown JSON-RPC method `{other}`"
        ))),
    }
}

/// Client helper for CLI commands, AI agents, and external Rust apps talking to a running session daemon.
pub struct DaemonClient;

impl DaemonClient {
    pub fn call(session: &str, method: &str, params: Value) -> Result<Value> {
        let name = make_socket_name(session)?;
        let mut stream = Stream::connect(name).map_err(|e| {
            OpenPortError::DeviceNotFound(format!(
                "cannot connect to openport2 session `{session}` ({}): {e} — start one with `openport2 session start --name {session}`",
                session_endpoint_display(session)
            ))
        })?;

        let req = RpcRequest {
            jsonrpc: "2.0".into(),
            id: json!(1),
            method: method.into(),
            params,
        };
        writeln!(stream, "{}", serde_json::to_string(&req).unwrap())
            .map_err(|e| OpenPortError::Io(format!("send RPC request: {e}")))?;
        stream
            .flush()
            .map_err(|e| OpenPortError::Io(format!("flush RPC request: {e}")))?;

        let mut reader = BufReader::new(stream);
        let mut resp_line = String::new();
        reader
            .read_line(&mut resp_line)
            .map_err(|e| OpenPortError::Io(format!("read RPC response: {e}")))?;
        let resp: RpcResponse = serde_json::from_str(&resp_line)
            .map_err(|e| OpenPortError::Protocol(format!("decode RPC response: {e}")))?;

        if let Some(err) = resp.error {
            return Err(match err.code {
                2 => OpenPortError::InvalidArgument(err.message),
                3 => OpenPortError::Io(err.message),
                5 => OpenPortError::SafetyViolation(err.message),
                6 => OpenPortError::ChannelState(err.message),
                _ => OpenPortError::Protocol(format!(
                    "session RPC error ({}): {}",
                    err.code, err.message
                )),
            });
        }
        Ok(resp.result.unwrap_or(Value::Null))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openport2_core::{MockEcuProfile, MockTransport, SafetyPolicy};

    #[test]
    fn session_daemon_serves_status_vbatt_and_shutdown() {
        let session = format!("test-{}", std::process::id());
        let flag = Arc::new(AtomicBool::new(false));
        let flag_srv = Arc::clone(&flag);
        let sess_srv = session.clone();

        let handle = std::thread::spawn(move || {
            let mock = MockTransport::new(MockEcuProfile::Ford);
            let dev = OpenPort2::open(Box::new(mock), SafetyPolicy::default()).unwrap();
            let reg = AddonRegistry::new();
            serve_session(&sess_srv, dev, reg, flag_srv).unwrap();
        });

        // Wait briefly for listener bind
        std::thread::sleep(Duration::from_millis(80));

        let vbatt = DaemonClient::call(&session, "device.vbatt", json!({})).unwrap();
        assert_eq!(vbatt["vbatt_mv"], 12650);

        let status = DaemonClient::call(&session, "session.status", json!({})).unwrap();
        assert_eq!(status["session"], session);

        // Open 3 concurrent channels and verify 4th channel preserves exit code 6
        let c1 = DaemonClient::call(&session, "channel.open", json!({"protocol": 5, "baud": 500000})).unwrap();
        let c2 = DaemonClient::call(&session, "channel.open", json!({"protocol": 6, "baud": 500000})).unwrap();
        let c3 = DaemonClient::call(&session, "channel.open", json!({"protocol": 3, "baud": 4800})).unwrap();
        let err4 = DaemonClient::call(&session, "channel.open", json!({"protocol": 4, "baud": 10400})).unwrap_err();
        assert_eq!(err4.exit_code(), 6, "expected exit code 6, got {err4:?}");
        for ch in [c1["channel_id"].as_u64().unwrap(), c2["channel_id"].as_u64().unwrap(), c3["channel_id"].as_u64().unwrap()] {
            DaemonClient::call(&session, "channel.close", json!({"channel_id": ch})).unwrap();
        }

        let shut = DaemonClient::call(&session, "session.shutdown", json!({})).unwrap();
        assert_eq!(shut["shutting_down"], true);

        handle.join().unwrap();
    }
}
