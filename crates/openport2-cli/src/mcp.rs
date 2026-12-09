//! Built-in Model Context Protocol (MCP 2024-11-05) stdio JSON-RPC server.
//!
//! Exposes `openport2` as a safe, structured agent gateway:
//! - Read-only tools are enabled by default (`probe`, `doctor`, `info`, `vbatt`,
//!   `obd_vehicle_info`, `obd_dtcs`, `uds_read_did`, `addon_list`, `addon_run` for read-only actions).
//! - Active/mutating tools (`uds_raw`, active add-on actions) require explicit `--allow-active`.

use openport2_addon::obd2;
use openport2_addon::uds::UdsClient;
use openport2_addon::AddonRegistry;
use openport2_core::{OpenPort2, Result, SafetyPolicy};
use openport2_usb::{discover_all, open_transport, run_doctor, TransportMode};
use serde_json::{json, Value};
use std::io::{self, BufRead, Write};

pub struct McpConfig {
    pub transport: TransportMode,
    pub device_hint: Option<String>,
    pub allow_active: bool,
    pub allow_vprog: bool,
}

pub fn serve_mcp_stdio(cfg: McpConfig, registry: &AddonRegistry) -> Result<()> {
    let stdin = io::stdin();
    let mut stdout = io::stdout();

    for line_res in stdin.lock().lines() {
        let Ok(line) = line_res else { break };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                let err = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("parse error: {e}") }
                });
                let _ = writeln!(stdout, "{err}");
                let _ = stdout.flush();
                continue;
            }
        };

        let id = req.get("id").cloned().unwrap_or(Value::Null);
        let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");
        let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

        // Notifications have no id and expect no reply.
        if req.get("id").is_none() {
            continue;
        }

        let response = match method {
            "initialize" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": { "tools": {} },
                    "serverInfo": {
                        "name": "openport2",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }
            }),
            "ping" => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
            "tools/list" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": { "tools": tool_definitions(cfg.allow_active) }
            }),
            "tools/call" => {
                let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
                match execute_tool(&cfg, registry, name, &args) {
                    Ok(val) => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [{
                                "type": "text",
                                "text": serde_json::to_string_pretty(&val).unwrap_or_default()
                            }],
                            "isError": false
                        }
                    }),
                    Err(err) => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [{
                                "type": "text",
                                "text": err
                            }],
                            "isError": true
                        }
                    }),
                }
            }
            other => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32601, "message": format!("method not found: {other}") }
            }),
        };

        let _ = writeln!(stdout, "{response}");
        let _ = stdout.flush();
    }
    Ok(())
}

fn tool_definitions(allow_active: bool) -> Value {
    let mut tools = vec![
        json!({
            "name": "openport2_probe",
            "description": "Discover connected Tactrix OpenPort 2.0 interfaces across CDC-ACM serial (Win11 usbser.sys) and direct USB (WinUSB/usbfs).",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "openport2_doctor",
            "description": "Inspect OS driver health (including Windows 11 Code 39 detection and Linux udev checks).",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "openport2_info",
            "description": "Connect to OpenPort 2.0 and read firmware version, transport, and OBD Pin 16 battery voltage (VBatt).",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "openport2_obd_read",
            "description": "Read standard OBD-II vehicle info (VIN/CALID), stored DTCs, or a live Mode 01 PID.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "kind": { "type": "string", "enum": ["vin", "dtcs", "pid"] },
                    "pid": { "type": "integer", "description": "Mode 01 PID number (e.g., 12 for RPM, 5 for coolant)" },
                    "baud": { "type": "integer", "default": 500000 }
                },
                "required": ["kind"]
            }
        }),
        json!({
            "name": "openport2_uds_read_did",
            "description": "Read a UDS Data Identifier (0x22) over ISO 15765 CAN.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "did": { "type": "integer", "description": "16-bit DID (e.g., 61840 for 0xF190 VIN)" },
                    "tx_id": { "type": "integer", "default": 2016 },
                    "rx_id": { "type": "integer", "default": 2024 },
                    "baud": { "type": "integer", "default": 500000 }
                },
                "required": ["did"]
            }
        }),
        json!({
            "name": "openport2_addon_list",
            "description": "List all installed protocol/vehicle add-ons (e.g., subaru, ford) and their actions.",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "openport2_addon_run",
            "description": "Execute an action on an installed protocol add-on (e.g., addon='subaru' action='ssm-init', or addon='ford' action='scan').",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "addon": { "type": "string" },
                    "action": { "type": "string" },
                    "args": { "type": "object", "default": {} }
                },
                "required": ["addon", "action"]
            }
        }),
    ];

    if allow_active {
        tools.push(json!({
            "name": "openport2_uds_raw",
            "description": "Send an arbitrary UDS request PDU (hex) over ISO 15765. Enabled only when MCP server started with --allow-active.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "pdu_hex": { "type": "string" },
                    "tx_id": { "type": "integer", "default": 2016 },
                    "rx_id": { "type": "integer", "default": 2024 },
                    "baud": { "type": "integer", "default": 500000 }
                },
                "required": ["pdu_hex"]
            }
        }));
    }

    Value::Array(tools)
}

fn open_dev(cfg: &McpConfig) -> std::result::Result<OpenPort2, String> {
    let transport = open_transport(cfg.transport, cfg.device_hint.as_deref())
        .map_err(|e| e.to_string())?;
    let policy = SafetyPolicy {
        allow_vprog: cfg.allow_vprog,
        ..SafetyPolicy::default()
    };
    OpenPort2::open(transport, policy).map_err(|e| e.to_string())
}

fn execute_tool(
    cfg: &McpConfig,
    registry: &AddonRegistry,
    name: &str,
    args: &Value,
) -> std::result::Result<Value, String> {
    match name {
        "openport2_probe" => Ok(serde_json::to_value(discover_all()).unwrap()),
        "openport2_doctor" => Ok(serde_json::to_value(run_doctor()).unwrap()),
        "openport2_info" => {
            let mut dev = open_dev(cfg)?;
            let status = dev.status().map_err(|e| e.to_string())?;
            Ok(serde_json::to_value(status).unwrap())
        }
        "openport2_obd_read" => {
            let mut dev = open_dev(cfg)?;
            let baud = args.get("baud").and_then(|v| v.as_u64()).unwrap_or(500_000) as u32;
            match args.get("kind").and_then(|v| v.as_str()).unwrap_or("vin") {
                "vin" => {
                    let info = obd2::read_vehicle_info(&mut dev, baud).map_err(|e| e.to_string())?;
                    Ok(serde_json::to_value(info).unwrap())
                }
                "dtcs" => {
                    let dtcs = obd2::read_stored_dtcs(&mut dev, baud).map_err(|e| e.to_string())?;
                    Ok(json!({ "dtcs": dtcs }))
                }
                "pid" => {
                    let pid = args.get("pid").and_then(|v| v.as_u64()).unwrap_or(0x0C) as u8;
                    let sample = obd2::read_pid(&mut dev, baud, pid).map_err(|e| e.to_string())?;
                    Ok(serde_json::to_value(sample).unwrap())
                }
                other => Err(format!("unknown kind `{other}`")),
            }
        }
        "openport2_uds_read_did" => {
            let mut dev = open_dev(cfg)?;
            let baud = args.get("baud").and_then(|v| v.as_u64()).unwrap_or(500_000) as u32;
            let tx = args.get("tx_id").and_then(|v| v.as_u64()).unwrap_or(0x7E0) as u32;
            let rx = args.get("rx_id").and_then(|v| v.as_u64()).unwrap_or(0x7E8) as u32;
            let did = args
                .get("did")
                .and_then(|v| v.as_u64())
                .ok_or_else(|| "missing `did`".to_string())? as u16;
            let mut uds = UdsClient::connect(&mut dev, baud, tx, rx, false)
                .map_err(|e| e.to_string())?;
            let bytes = uds.read_did(did).map_err(|e| e.to_string())?;
            Ok(json!({
                "did": format!("0x{did:04X}"),
                "hex": hex::encode(&bytes),
                "ascii": String::from_utf8_lossy(&bytes).trim_matches('\0').to_string(),
            }))
        }
        "openport2_addon_list" => Ok(serde_json::to_value(registry.list_builtin()).unwrap()),
        "openport2_addon_run" => {
            let addon_id = args
                .get("addon")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "missing `addon`".to_string())?;
            let action = args
                .get("action")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "missing `action`".to_string())?;
            let action_args = args.get("args").cloned().unwrap_or_else(|| json!({}));

            // Enforce MCP safety tier on add-on actions
            if let Some(addon) = registry.get(addon_id) {
                if let Some(spec) = addon.metadata().actions.iter().find(|a| a.name == action) {
                    if spec.safety_tier != "read_only" && !cfg.allow_active {
                        return Err(format!(
                            "safety guardrail: action `{addon_id}.{action}` has tier `{}` and requires starting MCP server with `--allow-active`",
                            spec.safety_tier
                        ));
                    }
                }
            }

            let mut dev = open_dev(cfg)?;
            registry
                .execute(&mut dev, addon_id, action, &action_args)
                .map_err(|e| e.to_string())
        }
        "openport2_uds_raw" => {
            if !cfg.allow_active {
                return Err("openport2_uds_raw requires --allow-active".into());
            }
            let mut dev = open_dev(cfg)?;
            let baud = args.get("baud").and_then(|v| v.as_u64()).unwrap_or(500_000) as u32;
            let tx = args.get("tx_id").and_then(|v| v.as_u64()).unwrap_or(0x7E0) as u32;
            let rx = args.get("rx_id").and_then(|v| v.as_u64()).unwrap_or(0x7E8) as u32;
            let pdu_hex = args
                .get("pdu_hex")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "missing `pdu_hex`".to_string())?;
            let pdu = hex::decode(pdu_hex).map_err(|e| format!("invalid hex: {e}"))?;
            let mut uds = UdsClient::connect(&mut dev, baud, tx, rx, false)
                .map_err(|e| e.to_string())?;
            let resp = uds.request(&pdu).map_err(|e| e.to_string())?;
            Ok(json!({
                "response_hex": hex::encode(&resp),
                "ascii": String::from_utf8_lossy(&resp).trim_matches('\0').to_string(),
            }))
        }
        other => Err(format!("unknown MCP tool `{other}`")),
    }
}
