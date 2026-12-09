mod mcp;
mod selftest;

use clap::{Parser, Subcommand, ValueEnum};
use openport2_addon::obd2;
use openport2_addon::profile::{
    default_addon_dirs, discover_external_plugins, load_declarative_profiles,
};
use openport2_addon::uds::{MockXorSeedKey, SeedKeyProvider, UdsClient};
use openport2_addon::workflow::{flash_rom_uds, read_rom_uds};
use openport2_addon::AddonRegistry;
use openport2_addon_ford::FordAddon;
use openport2_addon_subaru::SubaruAddon;
use openport2_core::{
    ConnectFlags, MockEcuProfile, ObdPin, OpenPort2, OpenPortError, ProtocolId, Result,
    SafetyPolicy, TxFlags, VoltageSpec, WireTracer, DEFAULT_MIN_FLASH_VBATT_MV,
};
use openport2_daemon::{serve_session, session_endpoint_display, DaemonClient};
use openport2_usb::{
    discover_all, open_transport, run_doctor, run_setup, windows_switch_to_usbser_ps1,
    windows_winusb_inf_template, SetupMode, TransportMode,
};
use selftest::{run_selftest, SelftestMode};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, ValueEnum)]
enum TransportArg {
    Auto,
    Serial,
    Usb,
    Tactrix,
    Mock,
    MockSubaru,
    MockFord,
}

impl From<TransportArg> for TransportMode {
    fn from(v: TransportArg) -> Self {
        match v {
            TransportArg::Auto => TransportMode::Auto,
            TransportArg::Serial => TransportMode::Serial,
            TransportArg::Usb => TransportMode::UsbBulk,
            TransportArg::Tactrix => TransportMode::TactrixDriver,
            TransportArg::Mock => TransportMode::Mock(MockEcuProfile::GenericUds),
            TransportArg::MockSubaru => TransportMode::Mock(MockEcuProfile::Subaru),
            TransportArg::MockFord => TransportMode::Mock(MockEcuProfile::Ford),
        }
    }
}

/// Direct Tactrix OpenPort 2.0 CLI — unified human, AI agent, and app gateway.
///
/// Works on Windows 11 (Secure Boot & Core Isolation ON) via Microsoft inbox
/// `usbser.sys` / `winusb.sys` with zero custom kernel drivers, plus Linux & macOS.
#[derive(Parser, Debug)]
#[command(name = "openport2", version, about, propagate_version = true)]
struct Cli {
    /// Explicit device identifier (e.g. COM4, /dev/ttyACM0, usb:0403:cc4d)
    #[arg(long, global = true, env = "OPENPORT2_DEVICE")]
    device: Option<String>,

    /// Hardware transport backend (auto prefers inbox CDC serial, then pure-Rust nusb USB bulk)
    #[arg(long, global = true, value_enum, default_value_t = TransportArg::Auto, env = "OPENPORT2_TRANSPORT")]
    transport: TransportArg,

    /// Route command through a running local stateful session daemon (`openport2 session start`)
    #[arg(long, global = true, env = "OPENPORT2_SESSION")]
    session: Option<String>,

    /// Emit strict machine-readable JSON envelope `{ ok, data, error }`
    #[arg(long, global = true)]
    json: bool,

    /// Emit newline-delimited JSON events for streaming commands (sniff, log, read, flash)
    #[arg(long, global = true)]
    ndjson: bool,

    /// Record raw wire TX/RX bytes to a JSONL trace file
    #[arg(long, global = true, env = "OPENPORT2_TRACE")]
    trace: Option<PathBuf>,

    /// Explicitly permit applying programming voltage (5-25V) or GND to OBD/AUX pins
    #[arg(long, global = true)]
    allow_vprog: bool,

    /// Minimum vehicle battery voltage (mV) enforced before flashing
    #[arg(long, global = true, default_value_t = DEFAULT_MIN_FLASH_VBATT_MV)]
    min_vbatt_mv: u32,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Discover connected Tactrix OpenPort 2.0 interfaces across serial & USB
    Probe,
    /// Diagnose Windows 11 Code 39 / HVCI / inbox drivers, Linux udev, and macOS CDC status
    Doctor,
    /// Automated OS-aware driver/udev setup (dry-run by default; backs up Windows drivers before switching)
    Setup {
        /// Setup mode: auto, usbser (Win10/11 inbox COM), winusb, restore (reinstall backed-up driver), or undo
        #[arg(long, default_value = "auto")]
        mode: String,
        /// Apply system driver/udev changes (omitting performs safe dry-run preview)
        #[arg(long)]
        apply: bool,
        /// Explicitly allow switching away from a detected custom/third-party 64-bit driver (exports full backup first)
        #[arg(long)]
        allow_custom_driver: bool,
    },
    /// Automated end-to-end self-test suite (offline virtual ECUs + optional live hardware check)
    Selftest {
        /// Run offline virtual-ECU + IPC daemon + safety guardrail suite only
        #[arg(long)]
        offline: bool,
        /// Require and run live read-only hardware cable suite (doctor -> open -> ati -> vbatt -> CAN)
        #[arg(long)]
        hardware: bool,
        /// Optional live ECU read-only probe when running hardware suite (`generic`, `subaru`, or `ford`)
        #[arg(long)]
        ecu: Option<String>,
    },
    /// Windows 11 zero-block driver helpers (inbox usbser.sys & winusb.sys templates)
    Driver {
        #[command(subcommand)]
        action: DriverCmd,
    },
    /// Show connected cable firmware version, transport, VBatt, and active channels
    Info,
    /// Read OBD Pin 16 vehicle battery voltage (VBatt)
    Vbatt {
        /// Poll repeatedly N times (default 1)
        #[arg(long, default_value_t = 1)]
        count: u32,
        /// Interval between polls in milliseconds
        #[arg(long, default_value_t = 500)]
        interval_ms: u64,
    },
    /// Apply or release programming voltage / GND on OBD pins 1,3,9,11,12,13 or AUX (17)
    Vprog {
        /// Pin number (1, 3, 9, 11, 12, 13, or 17 for AUX)
        #[arg(long)]
        pin: u8,
        /// Apply voltage in millivolts (5000..=25000)
        #[arg(long)]
        mv: Option<u32>,
        /// Short pin to ground
        #[arg(long)]
        gnd: bool,
        /// Turn voltage OFF / float pin
        #[arg(long)]
        off: bool,
    },
    /// Raw CAN 2.0 bus sniffing & frame transmit
    Can {
        #[command(subcommand)]
        action: CanCmd,
    },
    /// Raw ISO 15765-2 (ISO-TP) request/response
    Isotp {
        #[command(subcommand)]
        action: IsotpCmd,
    },
    /// K-Line (ISO 9141 / ISO 14230) fast-init and raw transfers
    Kline {
        #[command(subcommand)]
        action: KlineCmd,
    },
    /// Standard SAE J1979 OBD-II diagnostics (VIN, DTCs, live PIDs)
    Obd {
        #[command(subcommand)]
        action: ObdCmd,
    },
    /// ISO 14229 UDS diagnostic services
    Uds {
        #[command(subcommand)]
        action: UdsCmd,
    },
    /// Live multi-PID OBD/CAN data logger (CSV or JSONL)
    Log {
        /// Comma-separated Mode 01 PID hex bytes (default: 05,0c,0d,11,42)
        #[arg(long, default_value = "05,0c,0d,11,42")]
        pids: String,
        /// CAN baud rate
        #[arg(long, default_value_t = 500_000)]
        baud: u32,
        /// Number of sample rows to record
        #[arg(long, default_value_t = 5)]
        samples: u32,
        /// Interval between rows in milliseconds
        #[arg(long, default_value_t = 200)]
        interval_ms: u64,
        /// Output format (`csv` or `jsonl`)
        #[arg(long, default_value = "csv")]
        format: String,
        /// Optional file to write log output to (stdout if omitted)
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Chunked UDS ECU ROM reader with SHA-256 verification
    Read {
        /// Start address (hex e.g. 0x00000000 or decimal)
        #[arg(long, default_value = "0x0")]
        address: String,
        /// Number of bytes to read
        #[arg(long, default_value_t = 1024)]
        length: usize,
        /// Chunk size per UDS 0x23 request
        #[arg(long, default_value_t = 128)]
        chunk_size: u16,
        /// CAN baud rate
        #[arg(long, default_value_t = 500_000)]
        baud: u32,
        /// TX CAN ID (hex or dec)
        #[arg(long, default_value = "0x7E0")]
        tx_id: String,
        /// RX CAN ID (hex or dec)
        #[arg(long, default_value = "0x7E8")]
        rx_id: String,
        /// Optional file path to save the dumped binary ROM
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Guarded ECU ROM flasher (DRY-RUN by default; enforces VBatt floor & SHA-256 confirmation)
    Flash {
        /// Path to binary image file to flash
        #[arg(long)]
        file: PathBuf,
        /// Target start address (hex e.g. 0x0 or decimal)
        #[arg(long, default_value = "0x0")]
        address: String,
        /// CAN baud rate
        #[arg(long, default_value_t = 500_000)]
        baud: u32,
        /// TX CAN ID
        #[arg(long, default_value = "0x7E0")]
        tx_id: String,
        /// RX CAN ID
        #[arg(long, default_value = "0x7E8")]
        rx_id: String,
        /// Actually write to ECU (omitting performs safe dry-run preflight only)
        #[arg(long)]
        execute: bool,
        /// Required when --execute is set: must match the exact SHA-256 of --file
        #[arg(long)]
        confirm_sha256: Option<String>,
        /// SecurityAccess (0x27) level
        #[arg(long, default_value_t = 1)]
        security_level: u8,
        /// Optional built-in seed-key provider (`mock-xor`)
        #[arg(long)]
        seed_key: Option<String>,
        /// Read back and verify SHA-256 after flashing
        #[arg(long, default_value_t = true)]
        verify: bool,
    },
    /// Independent protocol & vehicle add-ons (built-in subaru/ford, TOML profiles, external plugins)
    Addon {
        #[command(subcommand)]
        action: AddonCmd,
    },
    /// Manage the local stateful session gateway (Named Pipe on Win11 / Unix socket on Unix)
    Session {
        #[command(subcommand)]
        action: SessionCmd,
    },
    /// Run Model Context Protocol (MCP) stdio server for AI agents
    Mcp {
        /// Enable active/write diagnostic tools in MCP (read-only by default)
        #[arg(long)]
        allow_active: bool,
    },
}

#[derive(Subcommand, Debug)]
enum DriverCmd {
    /// Emit Windows 11-safe WinUSB INF (uses Microsoft inbox winusb.sys; preserves CC4C microSD)
    WinusbInf {
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Emit Windows 11 PowerShell script to remove blocked openport.sys and use inbox usbser.sys
    SwitchUsbser {
        #[arg(long)]
        out: Option<PathBuf>,
    },
}

#[derive(Subcommand, Debug)]
enum CanCmd {
    /// Passively sniff CAN frames on the bus
    Sniff {
        #[arg(long, default_value_t = 500_000)]
        baud: u32,
        #[arg(long)]
        extended: bool,
        /// Maximum frames to capture (0 = until duration elapses)
        #[arg(long, default_value_t = 20)]
        max_frames: usize,
        /// Maximum capture duration in milliseconds
        #[arg(long, default_value_t = 2000)]
        duration_ms: u64,
    },
    /// Transmit a raw CAN frame
    Send {
        #[arg(long, default_value_t = 500_000)]
        baud: u32,
        #[arg(long)]
        id: String,
        #[arg(long)]
        data: String,
        #[arg(long)]
        extended: bool,
    },
}

#[derive(Subcommand, Debug)]
enum IsotpCmd {
    /// Send a single ISO-TP PDU and wait for the ECU reply
    Request {
        #[arg(long, default_value_t = 500_000)]
        baud: u32,
        #[arg(long, default_value = "0x7E0")]
        tx_id: String,
        #[arg(long, default_value = "0x7E8")]
        rx_id: String,
        #[arg(long)]
        data: String,
        #[arg(long)]
        extended: bool,
    },
}

#[derive(Subcommand, Debug)]
enum KlineCmd {
    /// Perform K-Line fast initialization (default ISO 14230 25ms/25ms; Honda PGM-FI uses 70/130)
    Init {
        #[arg(long, default_value_t = 10_400)]
        baud: u32,
        #[arg(long, default_value_t = 25)]
        t_low_ms: u32,
        #[arg(long, default_value_t = 25)]
        t_high_ms: u32,
        #[arg(long, default_value = "8111f18104")]
        wakeup_hex: String,
    },
    /// Send raw hex bytes over K-Line and wait for reply
    Xfer {
        #[arg(long, default_value_t = 10_400)]
        baud: u32,
        #[arg(long)]
        data: String,
        #[arg(long, default_value_t = 1000)]
        timeout_ms: u64,
    },
}

#[derive(Subcommand, Debug)]
enum ObdCmd {
    /// Read Mode 09 VIN and Calibration ID
    Vin {
        #[arg(long, default_value_t = 500_000)]
        baud: u32,
    },
    /// Read (or clear with --clear) stored OBD-II DTCs
    Dtc {
        #[arg(long, default_value_t = 500_000)]
        baud: u32,
        #[arg(long)]
        clear: bool,
    },
    /// Read a Mode 01 live PID (hex e.g. 0c for RPM, 05 for coolant)
    Pid {
        #[arg(long)]
        pid: String,
        #[arg(long, default_value_t = 500_000)]
        baud: u32,
    },
}

#[derive(Subcommand, Debug)]
enum UdsCmd {
    /// UDS 0x10 DiagnosticSessionControl (0x01 default, 0x02 programming, 0x03 extended)
    Session {
        #[arg(long, default_value = "0x03")]
        level: String,
        #[arg(long, default_value_t = 500_000)]
        baud: u32,
        #[arg(long, default_value = "0x7E0")]
        tx_id: String,
        #[arg(long, default_value = "0x7E8")]
        rx_id: String,
    },
    /// UDS 0x22 ReadDataByIdentifier
    ReadDid {
        #[arg(long)]
        did: String,
        #[arg(long, default_value_t = 500_000)]
        baud: u32,
        #[arg(long, default_value = "0x7E0")]
        tx_id: String,
        #[arg(long, default_value = "0x7E8")]
        rx_id: String,
    },
    /// UDS 0x19 0x02 ReadDTCInformation
    Dtcs {
        #[arg(long, default_value = "0xFF")]
        mask: String,
        #[arg(long, default_value_t = 500_000)]
        baud: u32,
        #[arg(long, default_value = "0x7E0")]
        tx_id: String,
        #[arg(long, default_value = "0x7E8")]
        rx_id: String,
    },
    /// Send raw UDS request hex bytes and decode response/NRC
    Raw {
        #[arg(long)]
        pdu: String,
        #[arg(long, default_value_t = 500_000)]
        baud: u32,
        #[arg(long, default_value = "0x7E0")]
        tx_id: String,
        #[arg(long, default_value = "0x7E8")]
        rx_id: String,
    },
}

#[derive(Subcommand, Debug)]
enum AddonCmd {
    /// List all compiled add-ons, declarative TOML profiles, and external `openport2-*` plugins
    List,
    /// Run an action on an add-on (e.g. `openport2 addon run subaru ssm-init` or `ford scan`)
    Run {
        addon: String,
        action: String,
        /// Optional JSON object of action parameters
        #[arg(long, default_value = "{}")]
        args: String,
    },
}

#[derive(Subcommand, Debug)]
enum SessionCmd {
    /// Start local stateful session daemon holding OpenPort 2.0 open across CLI/agent/app calls
    Start {
        #[arg(long, default_value = "default")]
        name: String,
    },
    /// Query status of a running session daemon
    Status {
        #[arg(long, default_value = "default")]
        name: String,
    },
    /// Stop a running session daemon cleanly (releases Vprog & closes channels)
    Stop {
        #[arg(long, default_value = "default")]
        name: String,
    },
    /// Send a raw JSON-RPC 2.0 method call to a running session daemon
    Rpc {
        method: String,
        #[arg(long, default_value = "default")]
        name: String,
        #[arg(long, default_value = "{}")]
        params: String,
    },
}

fn build_registry() -> AddonRegistry {
    let mut reg = AddonRegistry::new();
    reg.register(Box::new(SubaruAddon));
    reg.register(Box::new(FordAddon));
    reg
}

fn parse_u32_auto(s: &str) -> Result<u32> {
    let trimmed = s.trim();
    if let Some(hex_s) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        u32::from_str_radix(hex_s, 16)
            .map_err(|e| OpenPortError::InvalidArgument(format!("invalid hex `{s}`: {e}")))
    } else {
        trimmed
            .parse::<u32>()
            .map_err(|e| OpenPortError::InvalidArgument(format!("invalid number `{s}`: {e}")))
    }
}

fn parse_u16_auto(s: &str) -> Result<u16> {
    let v = parse_u32_auto(s)?;
    u16::try_from(v).map_err(|_| OpenPortError::InvalidArgument(format!("u16 overflow: `{s}`")))
}

fn parse_u8_auto(s: &str) -> Result<u8> {
    let v = parse_u32_auto(s)?;
    u8::try_from(v).map_err(|_| OpenPortError::InvalidArgument(format!("u8 overflow: `{s}`")))
}

/// Parse an OBD-II Mode 01 PID in hex (accepts both bare `0c` and prefixed `0x0c`, matching `log --pids`).
fn parse_pid_hex(s: &str) -> Result<u8> {
    let trimmed = s.trim();
    let hex_s = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    u8::from_str_radix(hex_s, 16)
        .map_err(|e| OpenPortError::InvalidArgument(format!("invalid hex PID `{s}`: {e}")))
}

fn open_device(cli: &Cli) -> Result<OpenPort2> {
    let transport = open_transport(cli.transport.into(), cli.device.as_deref())?;
    let policy = SafetyPolicy {
        allow_vprog: cli.allow_vprog,
        allow_blacklisted_config: false,
        min_flash_vbatt_mv: cli.min_vbatt_mv,
    };
    let tracer = match cli.trace {
        Some(ref path) => Some(WireTracer::open(path)?),
        None => None,
    };
    OpenPort2::open_with_tracer(transport, policy, tracer)
}

fn emit_ok(cli: &Cli, data: Value, human: impl FnOnce(&Value)) {
    if cli.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "ok": true,
                "data": data,
            }))
            .unwrap()
        );
    } else if cli.ndjson {
        println!("{}", serde_json::to_string(&data).unwrap());
    } else {
        human(&data);
    }
}

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_writer(std::io::stderr)
        .init();

    let cli = Cli::parse();
    let registry = build_registry();

    match run(&cli, &registry) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            let code = err.exit_code();
            if cli.json || cli.ndjson {
                println!(
                    "{}",
                    serde_json::to_string(&json!({
                        "ok": false,
                        "error": {
                            "code": code,
                            "message": err.to_string(),
                        }
                    }))
                    .unwrap()
                );
            } else {
                eprintln!("error: {err}");
            }
            ExitCode::from(code as u8)
        }
    }
}

fn run(cli: &Cli, registry: &AddonRegistry) -> Result<()> {
    match &cli.command {
        Commands::Probe => {
            let found = discover_all();
            let val = serde_json::to_value(&found).unwrap();
            emit_ok(cli, val, |_| {
                if found.is_empty() {
                    println!("No Tactrix OpenPort 2.0 cables detected.");
                    println!("Tip: Run `openport2 doctor` to inspect Windows 11/Linux drivers, or test offline with `--transport mock`.");
                } else {
                    for d in &found {
                        println!(
                            "{}  [{}]  VID:PID={:04x}:{:04x}  SD={}  {}",
                            d.id,
                            d.transport,
                            d.vid,
                            d.pid,
                            d.has_sd_card,
                            d.notes.as_deref().unwrap_or("")
                        );
                    }
                }
            });
            Ok(())
        }
        Commands::Doctor => {
            let report = run_doctor();
            let val = serde_json::to_value(&report).unwrap();
            emit_ok(cli, val, |_| {
                println!(
                    "OpenPort 2.0 Doctor — {} ({}/{}) — status: {}",
                    report.os_detail,
                    report.os,
                    report.arch,
                    report.overall_status.to_uppercase()
                );
                for c in &report.checks {
                    println!("  [{:<5}] {}: {}", c.status.to_uppercase(), c.name, c.detail);
                }
                if !report.recommendations.is_empty() {
                    println!("\nRecommendations:");
                    for r in &report.recommendations {
                        println!("  - {r}");
                    }
                }
            });
            Ok(())
        }
        Commands::Setup {
            mode,
            apply,
            allow_custom_driver,
        } => {
            let setup_mode = match mode.to_ascii_lowercase().as_str() {
                "auto" => SetupMode::Auto,
                "usbser" => SetupMode::Usbser,
                "winusb" => SetupMode::WinUsb,
                "restore" => SetupMode::Restore,
                "undo" => SetupMode::Undo,
                other => {
                    return Err(OpenPortError::InvalidArgument(format!(
                        "unknown setup mode `{other}` (expected: auto, usbser, winusb, restore, undo)"
                    )))
                }
            };
            let report = run_setup(setup_mode, *apply, *allow_custom_driver);
            let val = serde_json::to_value(&report).unwrap();
            emit_ok(cli, val, |_| {
                println!(
                    "OpenPort 2.0 Setup ({}) — mode={:?} — {}",
                    report.os,
                    report.mode,
                    if report.dry_run { "DRY-RUN" } else { "APPLIED" }
                );
                for s in &report.steps {
                    println!("  [{:<7}] {}: {}", s.status.to_uppercase(), s.name, s.detail);
                }
                println!(
                    "Doctor status: {}",
                    report.doctor_after.overall_status.to_uppercase()
                );
            });
            if report.ok {
                Ok(())
            } else {
                Err(OpenPortError::Io("one or more setup steps failed".into()))
            }
        }
        Commands::Selftest {
            offline,
            hardware,
            ecu,
        } => {
            let mode = if *hardware && !*offline {
                SelftestMode::Hardware
            } else if *offline && !*hardware {
                SelftestMode::Offline
            } else {
                SelftestMode::Auto
            };
            let report = run_selftest(
                mode,
                cli.device.as_deref(),
                ecu.as_deref(),
                cli.trace.as_deref(),
                registry,
            );
            let val = serde_json::to_value(&report).unwrap();
            emit_ok(cli, val, |_| {
                println!(
                    "OpenPort 2.0 Selftest ({:?}) — {}/{} passed in {} ms",
                    report.mode,
                    report.passed,
                    report.passed + report.failed,
                    report.total_duration_ms
                );
                for c in &report.cases {
                    let badge = if c.passed { "PASS" } else { "FAIL" };
                    println!(
                        "  [{badge}] {:<32} ({:>4} ms)  {}",
                        c.name, c.duration_ms, c.detail
                    );
                }
            });
            if report.all_passed {
                Ok(())
            } else {
                Err(OpenPortError::Protocol(format!(
                    "{} selftest case(s) failed",
                    report.failed
                )))
            }
        }
        Commands::Driver { action } => match action {
            DriverCmd::WinusbInf { out } => {
                let text = windows_winusb_inf_template();
                if let Some(path) = out {
                    std::fs::write(path, text)
                        .map_err(|e| OpenPortError::Io(format!("write INF: {e}")))?;
                    emit_ok(cli, json!({ "written": path }), |_| {
                        println!("Wrote Windows 11 inbox WinUSB INF to {}", path.display());
                    });
                } else {
                    emit_ok(cli, json!({ "inf": text }), |_| println!("{text}"));
                }
                Ok(())
            }
            DriverCmd::SwitchUsbser { out } => {
                let text = windows_switch_to_usbser_ps1();
                if let Some(path) = out {
                    std::fs::write(path, text)
                        .map_err(|e| OpenPortError::Io(format!("write PowerShell script: {e}")))?;
                    emit_ok(cli, json!({ "written": path }), |_| {
                        println!(
                            "Wrote Windows 11 usbser.sys migration script to {}",
                            path.display()
                        );
                    });
                } else {
                    emit_ok(cli, json!({ "script": text }), |_| println!("{text}"));
                }
                Ok(())
            }
        },
        Commands::Info => {
            let val = if let Some(ref sess) = cli.session {
                DaemonClient::call(sess, "device.status", json!({}))?
            } else {
                let mut dev = open_device(cli)?;
                serde_json::to_value(dev.status()?).unwrap()
            };
            emit_ok(cli, val, |v| {
                println!("Transport : {} ({})", v["transport_name"], v["transport_kind"]);
                println!("Firmware  : {}", v["firmware_version"]);
                if let Some(mv) = v["vbatt_mv"].as_u64() {
                    println!("VBatt     : {:.2} V ({mv} mV)", mv as f64 / 1000.0);
                }
            });
            Ok(())
        }
        Commands::Vbatt { count, interval_ms } => {
            let mut readings = Vec::new();
            let mut direct_dev = if cli.session.is_none() {
                Some(open_device(cli)?)
            } else {
                None
            };
            for i in 0..*count {
                let mv = if let Some(ref sess) = cli.session {
                    DaemonClient::call(sess, "device.vbatt", json!({}))?["vbatt_mv"]
                        .as_u64()
                        .unwrap_or(0) as u32
                } else {
                    direct_dev.as_mut().unwrap().read_vbatt_mv()?
                };
                let entry = json!({
                    "sample": i + 1,
                    "vbatt_mv": mv,
                    "vbatt_v": (mv as f64) / 1000.0,
                });
                if cli.ndjson {
                    println!("{}", serde_json::to_string(&entry).unwrap());
                } else if !cli.json {
                    println!("VBatt: {:.2} V ({mv} mV)", mv as f64 / 1000.0);
                }
                readings.push(entry);
                if i + 1 < *count {
                    std::thread::sleep(Duration::from_millis(*interval_ms));
                }
            }
            if cli.json {
                let payload = if readings.len() == 1 {
                    readings.pop().unwrap()
                } else {
                    json!({ "readings": readings })
                };
                emit_ok(cli, payload, |_| {});
            }
            Ok(())
        }
        Commands::Vprog { pin, mv, gnd, off } => {
            let obd_pin = ObdPin::from_pin_number(*pin).ok_or_else(|| {
                OpenPortError::InvalidArgument(format!("unsupported pin {pin}"))
            })?;
            let spec = if *off {
                VoltageSpec::Off
            } else if *gnd {
                VoltageSpec::ShortToGround
            } else if let Some(m) = mv {
                VoltageSpec::Millivolts(*m)
            } else {
                return Err(OpenPortError::InvalidArgument(
                    "specify one of --mv <5000..25000>, --gnd, or --off".into(),
                ));
            };
            let mut dev = open_device(cli)?;
            dev.set_programming_voltage(obd_pin, spec)?;
            let data = json!({ "pin": obd_pin, "voltage": spec });
            emit_ok(cli, data, |_| {
                println!("Set programming voltage on {obd_pin:?} -> {spec:?}");
            });
            Ok(())
        }
        Commands::Can { action } => match action {
            CanCmd::Sniff {
                baud,
                extended,
                max_frames,
                duration_ms,
            } => {
                let mut dev = open_device(cli)?;
                let flags = if *extended {
                    ConnectFlags::CAN_29BIT_ID
                } else {
                    0
                };
                let ch = dev.open_channel(ProtocolId::Can, flags, *baud)?;
                dev.add_pass_all_filter(ch)?;
                let start = Instant::now();
                let limit = Duration::from_millis(*duration_ms);
                let mut captured = Vec::new();
                while start.elapsed() < limit && (*max_frames == 0 || captured.len() < *max_frames)
                {
                    let rem = limit.saturating_sub(start.elapsed());
                    if let Some(frame) = dev.recv(ch, rem.min(Duration::from_millis(100)), false)? {
                        let (id, payload) = frame.split_can_id().unwrap_or((0, &frame.data));
                        let row = json!({
                            "timestamp_us": frame.timestamp_us,
                            "id": format!("0x{id:03X}"),
                            "len": payload.len(),
                            "data_hex": hex::encode(payload),
                        });
                        if cli.ndjson {
                            println!("{}", serde_json::to_string(&row).unwrap());
                        } else if !cli.json {
                            println!(
                                "{:>10} us  ID=0x{:03X}  [{}]  {}",
                                frame.timestamp_us,
                                id,
                                payload.len(),
                                hex::encode(payload)
                            );
                        }
                        captured.push(row);
                    }
                }
                let _ = dev.close_channel(ch);
                if cli.json {
                    emit_ok(
                        cli,
                        json!({ "baud": baud, "count": captured.len(), "frames": captured }),
                        |_| {},
                    );
                }
                Ok(())
            }
            CanCmd::Send {
                baud,
                id,
                data,
                extended,
            } => {
                let can_id = parse_u32_auto(id)?;
                let payload = hex::decode(data.trim())
                    .map_err(|e| OpenPortError::InvalidArgument(format!("invalid hex data: {e}")))?;
                let mut dev = open_device(cli)?;
                let cflags = if *extended { ConnectFlags::CAN_29BIT_ID } else { 0 };
                let tflags = if *extended { TxFlags::CAN_29BIT_ID } else { 0 };
                let ch = dev.open_channel(ProtocolId::Can, cflags, *baud)?;
                let mut wire = Vec::with_capacity(4 + payload.len());
                wire.extend_from_slice(&can_id.to_be_bytes());
                wire.extend_from_slice(&payload);
                dev.send(ch, tflags, 1000, &wire)?;
                let _ = dev.close_channel(ch);
                emit_ok(
                    cli,
                    json!({ "sent": true, "id": format!("0x{can_id:03X}"), "data_hex": hex::encode(&payload) }),
                    |_| println!("Sent CAN 0x{can_id:03X} [{}] {}", payload.len(), hex::encode(&payload)),
                );
                Ok(())
            }
        },
        Commands::Isotp { action } => match action {
            IsotpCmd::Request {
                baud,
                tx_id,
                rx_id,
                data,
                extended,
            } => {
                let tx = parse_u32_auto(tx_id)?;
                let rx = parse_u32_auto(rx_id)?;
                let pdu = hex::decode(data.trim())
                    .map_err(|e| OpenPortError::InvalidArgument(format!("invalid hex: {e}")))?;
                let val = if let Some(ref sess) = cli.session {
                    DaemonClient::call(
                        sess,
                        "uds.request",
                        json!({
                            "baud": baud,
                            "tx_id": tx,
                            "rx_id": rx,
                            "extended_29bit": extended,
                            "pdu_hex": hex::encode(&pdu),
                        }),
                    )?
                } else {
                    let mut dev = open_device(cli)?;
                    let mut uds = UdsClient::connect(&mut dev, *baud, tx, rx, *extended)?;
                    let resp = uds.request(&pdu)?;
                    json!({
                        "tx_id": format!("0x{tx:03X}"),
                        "rx_id": format!("0x{rx:03X}"),
                        "response_hex": hex::encode(&resp),
                        "ascii": String::from_utf8_lossy(&resp).trim_matches('\0').to_string(),
                    })
                };
                emit_ok(cli, val, |v| {
                    println!("RX: {}  (\"{}\")", v["response_hex"], v["ascii"]);
                });
                Ok(())
            }
        },
        Commands::Kline { action } => match action {
            KlineCmd::Init {
                baud,
                t_low_ms,
                t_high_ms,
                wakeup_hex,
            } => {
                let msg = hex::decode(wakeup_hex.trim())
                    .map_err(|e| OpenPortError::InvalidArgument(format!("invalid wakeup_hex: {e}")))?;
                let mut dev = open_device(cli)?;
                let ch = dev.open_channel(ProtocolId::Iso14230, ConnectFlags::ISO9141_K_LINE_ONLY, *baud)?;
                let reply = dev.kline_fast_init(ch, *t_low_ms, *t_high_ms, &msg)?;
                let _ = dev.close_channel(ch);
                emit_ok(
                    cli,
                    json!({ "baud": baud, "t_low_ms": t_low_ms, "t_high_ms": t_high_ms, "reply_hex": hex::encode(&reply) }),
                    |_| println!("K-Line fast-init OK ({t_low_ms}ms/{t_high_ms}ms), reply: {}", hex::encode(&reply)),
                );
                Ok(())
            }
            KlineCmd::Xfer {
                baud,
                data,
                timeout_ms,
            } => {
                let bytes = hex::decode(data.trim())
                    .map_err(|e| OpenPortError::InvalidArgument(format!("invalid hex: {e}")))?;
                let mut dev = open_device(cli)?;
                let ch = dev.open_channel(
                    ProtocolId::Iso9141,
                    ConnectFlags::ISO9141_NO_CHECKSUM | ConnectFlags::ISO9141_K_LINE_ONLY,
                    *baud,
                )?;
                dev.add_pass_all_filter(ch)?;
                dev.send(ch, 0, *timeout_ms as u32, &bytes)?;
                let rx = dev.recv(ch, Duration::from_millis(*timeout_ms), false)?;
                let _ = dev.close_channel(ch);
                let hex_out = rx.as_ref().map(|f| f.hex_data());
                emit_ok(cli, json!({ "tx_hex": hex::encode(&bytes), "rx_hex": hex_out }), |_| {
                    println!("K-Line RX: {}", hex_out.as_deref().unwrap_or("<timeout>"));
                });
                Ok(())
            }
        },
        Commands::Obd { action } => match action {
            ObdCmd::Vin { baud } => {
                let mut dev = open_device(cli)?;
                let info = obd2::read_vehicle_info(&mut dev, *baud)?;
                let val = serde_json::to_value(&info).unwrap();
                emit_ok(cli, val, |_| {
                    println!("VIN    : {}", info.vin.as_deref().unwrap_or("<unavailable>"));
                    println!("CAL ID : {}", info.cal_id.as_deref().unwrap_or("<unavailable>"));
                });
                Ok(())
            }
            ObdCmd::Dtc { baud, clear } => {
                let mut dev = open_device(cli)?;
                if *clear {
                    obd2::clear_stored_dtcs(&mut dev, *baud)?;
                    emit_ok(cli, json!({ "cleared": true }), |_| {
                        println!("Cleared stored OBD-II DTCs (Mode 04).");
                    });
                } else {
                    let dtcs = obd2::read_stored_dtcs(&mut dev, *baud)?;
                    emit_ok(cli, json!({ "count": dtcs.len(), "dtcs": dtcs }), |_| {
                        if dtcs.is_empty() {
                            println!("No stored DTCs.");
                        } else {
                            println!("Stored DTCs ({}): {}", dtcs.len(), dtcs.join(", "));
                        }
                    });
                }
                Ok(())
            }
            ObdCmd::Pid { pid, baud } => {
                let pid_num = parse_pid_hex(pid)?;
                let mut dev = open_device(cli)?;
                let sample = obd2::read_pid(&mut dev, *baud, pid_num)?;
                let val = serde_json::to_value(&sample).unwrap();
                emit_ok(cli, val, |_| {
                    println!(
                        "PID 0x{:02X} ({}): {:.2} {} [raw {}]",
                        sample.pid, sample.name, sample.value, sample.unit, sample.raw_hex
                    );
                });
                Ok(())
            }
        },
        Commands::Uds { action } => match action {
            UdsCmd::Session {
                level,
                baud,
                tx_id,
                rx_id,
            } => {
                let lvl = parse_u8_auto(level)?;
                let tx = parse_u32_auto(tx_id)?;
                let rx = parse_u32_auto(rx_id)?;
                let mut dev = open_device(cli)?;
                let mut uds = UdsClient::connect(&mut dev, *baud, tx, rx, false)?;
                let resp = uds.diagnostic_session_control(lvl)?;
                emit_ok(
                    cli,
                    json!({ "session": format!("0x{lvl:02X}"), "response_hex": hex::encode(&resp) }),
                    |_| println!("UDS Session 0x{lvl:02X} active: {}", hex::encode(&resp)),
                );
                Ok(())
            }
            UdsCmd::ReadDid {
                did,
                baud,
                tx_id,
                rx_id,
            } => {
                let did_num = parse_u16_auto(did)?;
                let tx = parse_u32_auto(tx_id)?;
                let rx = parse_u32_auto(rx_id)?;
                let mut dev = open_device(cli)?;
                let mut uds = UdsClient::connect(&mut dev, *baud, tx, rx, false)?;
                let bytes = uds.read_did(did_num)?;
                let ascii = String::from_utf8_lossy(&bytes).trim_matches('\0').to_string();
                emit_ok(
                    cli,
                    json!({ "did": format!("0x{did_num:04X}"), "hex": hex::encode(&bytes), "ascii": ascii }),
                    |_| println!("DID 0x{did_num:04X}: {}  (\"{ascii}\")", hex::encode(&bytes)),
                );
                Ok(())
            }
            UdsCmd::Dtcs {
                mask,
                baud,
                tx_id,
                rx_id,
            } => {
                let m = parse_u8_auto(mask)?;
                let tx = parse_u32_auto(tx_id)?;
                let rx = parse_u32_auto(rx_id)?;
                let mut dev = open_device(cli)?;
                let mut uds = UdsClient::connect(&mut dev, *baud, tx, rx, false)?;
                let dtcs = uds.read_dtcs(m)?;
                emit_ok(cli, json!({ "count": dtcs.len(), "dtcs": dtcs }), |_| {
                    for d in &dtcs {
                        println!("{}  status=0x{:02X}  raw={}", d.code, d.status_mask, d.raw_hex);
                    }
                });
                Ok(())
            }
            UdsCmd::Raw {
                pdu,
                baud,
                tx_id,
                rx_id,
            } => {
                let bytes = hex::decode(pdu.trim())
                    .map_err(|e| OpenPortError::InvalidArgument(format!("invalid hex: {e}")))?;
                let tx = parse_u32_auto(tx_id)?;
                let rx = parse_u32_auto(rx_id)?;
                let mut dev = open_device(cli)?;
                let mut uds = UdsClient::connect(&mut dev, *baud, tx, rx, false)?;
                let resp = uds.request(&bytes)?;
                emit_ok(
                    cli,
                    json!({ "response_hex": hex::encode(&resp), "ascii": String::from_utf8_lossy(&resp).trim_matches('\0') }),
                    |_| println!("UDS RX: {}", hex::encode(&resp)),
                );
                Ok(())
            }
        },
        Commands::Log {
            pids,
            baud,
            samples,
            interval_ms,
            format,
            out,
        } => {
            let pid_list: Vec<u8> = pids
                .split(',')
                .filter(|s| !s.trim().is_empty())
                .map(|s| u8::from_str_radix(s.trim().trim_start_matches("0x"), 16))
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(|e| OpenPortError::InvalidArgument(format!("bad PID list: {e}")))?;

            let mut dev = open_device(cli)?;
            let mut uds = UdsClient::connect(&mut dev, *baud, 0x7E0, 0x7E8, false)?;
            let start = Instant::now();
            let mut lines = Vec::new();
            let mut rows_json = Vec::new();

            if format.eq_ignore_ascii_case("csv") {
                let mut hdr = vec!["elapsed_ms".to_string()];
                for &p in &pid_list {
                    hdr.push(format!("pid_{p:02x}"));
                }
                lines.push(hdr.join(","));
            }

            for i in 0..*samples {
                let elapsed = start.elapsed().as_millis() as u64;
                let mut map = serde_json::Map::new();
                map.insert("elapsed_ms".into(), json!(elapsed));
                let mut csv_cols = vec![elapsed.to_string()];

                for &p in &pid_list {
                    if let Ok(sample) = obd2::read_pid_on_client(&mut uds, p) {
                        map.insert(sample.name.clone(), json!(sample.value));
                        csv_cols.push(format!("{:.2}", sample.value));
                    } else {
                        csv_cols.push(String::new());
                    }
                }
                let row_val = Value::Object(map);
                if format.eq_ignore_ascii_case("csv") {
                    lines.push(csv_cols.join(","));
                } else {
                    lines.push(serde_json::to_string(&row_val).unwrap());
                }
                if cli.ndjson {
                    println!("{}", serde_json::to_string(&row_val).unwrap());
                }
                rows_json.push(row_val);
                if i + 1 < *samples {
                    std::thread::sleep(Duration::from_millis(*interval_ms));
                }
            }

            let joined = lines.join("\n") + "\n";
            if let Some(path) = out {
                std::fs::write(path, &joined)
                    .map_err(|e| OpenPortError::Io(format!("write log file: {e}")))?;
                emit_ok(
                    cli,
                    json!({ "written": path, "rows": rows_json.len(), "format": format }),
                    |_| println!("Wrote {} log rows to {}", rows_json.len(), path.display()),
                );
            } else if cli.json {
                emit_ok(cli, json!({ "rows": rows_json }), |_| {});
            } else if !cli.ndjson {
                print!("{joined}");
            }
            Ok(())
        }
        Commands::Read {
            address,
            length,
            chunk_size,
            baud,
            tx_id,
            rx_id,
            out,
        } => {
            let addr = parse_u32_auto(address)?;
            let tx = parse_u32_auto(tx_id)?;
            let rx = parse_u32_auto(rx_id)?;
            let mut dev = open_device(cli)?;
            let mut uds = UdsClient::connect(&mut dev, *baud, tx, rx, false)?;
            let dump = read_rom_uds(&mut uds, addr, *length, *chunk_size, |p| {
                if cli.ndjson {
                    println!("{}", serde_json::to_string(&p).unwrap());
                }
            })?;
            if let Some(path) = out {
                std::fs::write(path, &dump.bytes)
                    .map_err(|e| OpenPortError::Io(format!("write ROM file: {e}")))?;
            }
            let summary = json!({
                "address": format!("0x{:08X}", dump.address),
                "length": dump.length,
                "sha256": dump.sha256,
                "saved_to": out,
            });
            emit_ok(cli, summary, |_| {
                println!(
                    "Read {} bytes from 0x{:08X} — SHA-256: {}",
                    dump.length, dump.address, dump.sha256
                );
                if let Some(p) = out {
                    println!("Saved to {}", p.display());
                }
            });
            Ok(())
        }
        Commands::Flash {
            file,
            address,
            baud,
            tx_id,
            rx_id,
            execute,
            confirm_sha256,
            security_level,
            seed_key,
            verify,
        } => {
            let image = std::fs::read(file)
                .map_err(|e| OpenPortError::Io(format!("read image {}: {e}", file.display())))?;
            let addr = parse_u32_auto(address)?;
            let tx = parse_u32_auto(tx_id)?;
            let rx = parse_u32_auto(rx_id)?;
            let provider_box: Option<Box<dyn SeedKeyProvider>> = match seed_key.as_deref() {
                Some("mock-xor") => Some(Box::new(MockXorSeedKey)),
                Some(other) => {
                    return Err(OpenPortError::InvalidArgument(format!(
                        "unknown seed-key provider `{other}` (built-in: mock-xor)"
                    )))
                }
                None => None,
            };

            let mut dev = open_device(cli)?;
            let report = flash_rom_uds(
                &mut dev,
                *baud,
                tx,
                rx,
                false,
                addr,
                &image,
                !*execute,
                confirm_sha256.as_deref(),
                *security_level,
                provider_box.as_deref(),
                *verify,
                |p| {
                    if cli.ndjson {
                        println!("{}", serde_json::to_string(&p).unwrap());
                    }
                },
            )?;
            let val = serde_json::to_value(&report).unwrap();
            emit_ok(cli, val, |_| {
                println!(
                    "Flash {} — {} bytes @ 0x{:08X} — VBatt={:.2}V — SHA-256={}",
                    if report.dry_run { "DRY-RUN" } else { "EXECUTED" },
                    report.size_bytes,
                    report.address,
                    report.vbatt_mv as f64 / 1000.0,
                    report.image_sha256
                );
                if report.executed {
                    println!(
                        "Blocks transferred: {}  Verified readback: {}",
                        report.blocks_transferred, report.verified
                    );
                }
                for w in &report.warnings {
                    println!("  Note: {w}");
                }
            });
            Ok(())
        }
        Commands::Addon { action } => match action {
            AddonCmd::List => {
                let builtins = registry.list_builtin();
                let profiles = load_declarative_profiles(&default_addon_dirs());
                let externals = discover_external_plugins();
                let val = json!({
                    "builtin_addons": builtins,
                    "toml_profiles": profiles.iter().map(|(p, prof)| json!({ "path": p, "profile": prof })).collect::<Vec<_>>(),
                    "external_plugins": externals,
                });
                emit_ok(cli, val, |_| {
                    println!("Built-in Protocol Add-Ons:");
                    for a in &builtins {
                        let acts: Vec<&str> = a.actions.iter().map(|x| x.name.as_str()).collect();
                        println!("  - {:<10} {}  [actions: {}]", a.id, a.name, acts.join(", "));
                    }
                    if !profiles.is_empty() {
                        println!("\nDeclarative TOML Profiles:");
                        for (path, p) in &profiles {
                            println!("  - {:<20} {} ({})", p.id, p.name, path.display());
                        }
                    }
                    if !externals.is_empty() {
                        println!("\nExternal Executable Plugins (openport2-*):");
                        for e in &externals {
                            println!("  - {:<16} {}", e.id, e.executable.display());
                        }
                    }
                });
                Ok(())
            }
            AddonCmd::Run {
                addon,
                action,
                args,
            } => {
                let args_val: Value = serde_json::from_str(args)
                    .map_err(|e| OpenPortError::InvalidArgument(format!("invalid --args JSON: {e}")))?;

                if registry.get(addon).is_some() {
                    let result = if let Some(ref sess) = cli.session {
                        DaemonClient::call(
                            sess,
                            "addon.run",
                            json!({ "addon": addon, "action": action, "args": args_val }),
                        )?
                    } else {
                        let mut dev = open_device(cli)?;
                        registry.execute(&mut dev, addon, action, &args_val)?
                    };
                    emit_ok(cli, result, |v| {
                        println!("{}", serde_json::to_string_pretty(v).unwrap());
                    });
                    return Ok(());
                }

                // Fallback: Git-style external executable plugin `openport2-<addon>`
                if let Some(plugin) = discover_external_plugins().into_iter().find(|p| p.id == *addon)
                {
                    let mut cmd = std::process::Command::new(&plugin.executable);
                    cmd.arg(action).arg("--args").arg(args);
                    if let Some(ref sess) = cli.session {
                        cmd.env("OPENPORT2_SESSION", sess);
                        cmd.env("OPENPORT2_SESSION_ADDR", session_endpoint_display(sess));
                    }
                    let output = cmd
                        .output()
                        .map_err(|e| OpenPortError::Io(format!("run external plugin `{addon}`: {e}")))?;
                    if !output.status.success() {
                        return Err(OpenPortError::Protocol(format!(
                            "external plugin `{addon}` exited with {}: {}",
                            output.status,
                            String::from_utf8_lossy(&output.stderr)
                        )));
                    }
                    let stdout_str = String::from_utf8_lossy(&output.stdout).trim().to_string();
                    let val = serde_json::from_str(&stdout_str).unwrap_or_else(|_| json!({ "output": stdout_str }));
                    emit_ok(cli, val, |_| println!("{stdout_str}"));
                    return Ok(());
                }

                Err(OpenPortError::InvalidArgument(format!(
                    "unknown add-on `{addon}` — run `openport2 addon list`"
                )))
            }
        },
        Commands::Session { action } => match action {
            SessionCmd::Start { name } => {
                let dev = open_device(cli)?;
                let shutdown = Arc::new(AtomicBool::new(false));
                let s_flag = Arc::clone(&shutdown);
                let _ = ctrlc::set_handler(move || {
                    s_flag.store(true, Ordering::Relaxed);
                });
                if !cli.json && !cli.ndjson {
                    println!(
                        "Starting openport2 session daemon `{name}` at {} (Ctrl-C or `openport2 session stop --name {name}` to stop)",
                        session_endpoint_display(name)
                    );
                }
                serve_session(name, dev, build_registry(), shutdown)
            }
            SessionCmd::Status { name } => {
                let val = DaemonClient::call(name, "session.status", json!({}))?;
                emit_ok(cli, val, |v| {
                    println!("{}", serde_json::to_string_pretty(v).unwrap());
                });
                Ok(())
            }
            SessionCmd::Stop { name } => {
                let val = DaemonClient::call(name, "session.shutdown", json!({}))?;
                emit_ok(cli, val, |_| println!("Session `{name}` stopped."));
                Ok(())
            }
            SessionCmd::Rpc {
                method,
                name,
                params,
            } => {
                let p: Value = serde_json::from_str(params)
                    .map_err(|e| OpenPortError::InvalidArgument(format!("invalid --params JSON: {e}")))?;
                let val = DaemonClient::call(name, method, p)?;
                emit_ok(cli, val, |v| {
                    println!("{}", serde_json::to_string_pretty(v).unwrap());
                });
                Ok(())
            }
        },
        Commands::Mcp { allow_active } => mcp::serve_mcp_stdio(
            mcp::McpConfig {
                transport: cli.transport.into(),
                device_hint: cli.device.clone(),
                allow_active: *allow_active,
                allow_vprog: cli.allow_vprog,
            },
            registry,
        ),
    }
}
