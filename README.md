# openport2 — Direct Tactrix OpenPort 2.0 Gateway, SDK & CLI

A **pure-Rust**, cross-platform direct Tactrix OpenPort 2.0 hardware gateway (`openport2`) built for **humans**, **AI agents**, and **reusable automotive apps** (flashing, reading, logging, diagnostics) — with **zero blocked kernel drivers on Windows 11**.

---

## Windows 11 Zero-Block Architecture (No Code 39, Secure Boot & HVCI Safe)

Modern Windows 11 blocks Tactrix's legacy cross-signed `openport.sys` kernel driver with **Device Manager Code 39**. `openport2` **never installs a custom `.sys` driver** and **never asks you to disable Secure Boot, Core Isolation / HVCI, or enable Test Signing**.

Instead, it talks directly to the OpenPort 2.0 wire protocol through **Microsoft's inbox, Microsoft-signed drivers**:

1. **CDC-ACM Serial (`usbser.sys`, default)** — Once blocked `openport.sys` is removed, Windows 10/11 automatically binds `usbser.sys` as a standard COM port with zero driver installs. On Linux (`/dev/ttyACM*`) and macOS (`/dev/cu.usbmodem*`) it also works natively with no sudo.
2. **Direct USB Bulk (`winusb.sys` via pure-Rust `nusb`)** — Zero C dependencies (`libusb-1.0.dll` not needed). Supports both `0403:CC4D` (no SD card) and `0403:CC4C` (with microSD card — claims CDC data Interface 1 only, leaving Interface 2 USB Mass Storage untouched!).

Check your Windows 11 / Linux / macOS driver state anytime:

```bash
openport2 doctor
# Optional helpers for Windows 11 Code 39 remediation:
openport2 driver switch-usbser --out fix-openport2-win11.ps1
openport2 driver winusb-inf --out openport2_winusb.inf
```

---

## Architecture: The App is the Gate, Protocols are Independent Add-Ons

```text
crates/
├── openport2-core/          # Pure wire encoder, streaming ASCII+binary demuxer, safety guards, Mock ECU
├── openport2-usb/           # Auto-discovery, CDC-ACM serial, pure-Rust nusb USB bulk, Win11 doctor
├── openport2-addon/         # ProtocolAddon trait, ISO 14229 UDS, OBD-II, ROM Reader/Flasher/Logger, TOML & external plugins
├── openport2-addon-subaru/  # Independent Subaru add-on (SSM2 K-Line 4800, CAN ISO-TP/UDS, microSD logcfg)
├── openport2-addon-ford/    # Independent Ford add-on (HS-CAN UDS scan/DIDs/DTCs, guarded Pin 13 FEPS, ROM read, SD logcfg)
├── openport2-daemon/        # Local stateful JSON-RPC 2.0 session server (Win11 Named Pipe / Unix Socket + TesterPresent)
└── openport2-cli/           # `openport2` single binary (TTY + --json/--ndjson + session daemon + MCP stdio server)
```

---

## Quick Start (Try Right Now — Even Without Hardware!)

```bash
# Build
cargo build --release -p openport2-cli

# Inspect drivers & discover connected cables
openport2 doctor
openport2 probe

# Test offline immediately using built-in virtual ECUs:
openport2 --transport mock info
openport2 --transport mock --json obd vin
openport2 --transport mock --json obd dtc
openport2 --transport mock log --pids 05,0c,11,42 --samples 3 --format csv

# Subaru independent add-on (SSM2 K-Line + CAN + microSD logcfg)
openport2 --transport mock-subaru addon run subaru ssm-init
openport2 --transport mock-subaru addon run subaru ssm-live
openport2 --transport mock-subaru addon run subaru can-identify
openport2 --transport mock-subaru addon run subaru sd-logcfg --args '{"mode":"can"}'

# Ford independent add-on (HS-CAN UDS scan, identify, DTCs, guarded Pin 13 FEPS)
openport2 --transport mock-ford addon run ford scan
openport2 --transport mock-ford addon run ford identify --args '{"module":"PCM"}'
openport2 --transport mock-ford addon run ford dtcs --args '{"module":"PCM"}'

# Chunked ROM Read & Safe Guarded Flash (dry-run by default!)
openport2 --transport mock read --address 0x0 --length 1024 --out /tmp/ecu_backup.bin
openport2 --transport mock flash --file /tmp/ecu_backup.bin --address 0x0
```

---

## Using `openport2` from AI Agents & External Apps

### 1. Strict JSON / NDJSON CLI Output
Every command supports `--json` (envelope `{ "ok": true, "data": ... }`) and `--ndjson` for streaming progress/frames, with deterministic exit codes:
- `0` — success
- `2` — invalid arguments
- `3` — device not found / I/O error
- `4` — ECU timeout / negative response / protocol error
- `5` — safety guardrail tripped (low VBatt, missing flash confirmation, missing `--allow-vprog`, blocked `atx`)

### 2. Local Stateful Session Daemon (No Firewall Prompts!)
ECU sessions (UDS Programming/Extended sessions, `0x27` security unlock, `0x3E` TesterPresent) drop if the USB handle closes between commands. Start a local session daemon (Windows Named Pipe `\\.\pipe\openport2-default` on Win11; Unix socket `/tmp/openport2-default.sock` on Linux/macOS):

```bash
openport2 session start --name bench
# From another terminal, AI agent, or Python/Node/Tauri app:
openport2 --session bench --json info
openport2 --session bench --json addon run ford scan
openport2 session rpc session.keepalive --name bench --params '{"channel_id":1,"tx_id":2016,"extended_29bit":false,"interval_ms":2000}'
openport2 session stop --name bench
```

### 3. Native MCP Server for AI Agents
Run `openport2` directly as a Model Context Protocol (MCP) stdio tool server (read-only by default; pass `--allow-active` to opt into write/raw diagnostic calls):

```bash
openport2 mcp
# Or against the virtual ECU for safe agent testing:
openport2 --transport mock-ford mcp
```

### 4. Extending with Independent Protocol Add-Ons
Add new vehicles/protocols without touching the core hardware gateway in three ways:
1. **Rust crate**: Implement `openport2_addon::ProtocolAddon` (see `crates/openport2-addon-subaru` and `crates/openport2-addon-ford`).
2. **Declarative TOML profile**: Drop a `.toml` file into `./addons/` or `~/.config/openport2/addons/`.
3. **External executable plugin (any language)**: Place an executable named `openport2-<name>` (e.g., `openport2-bmw` in Python/Go/Rust) on `PATH` or `~/.config/openport2/plugins/` and invoke `openport2 addon run bmw <action>`.

---

## Safety Guardrails
- **`atx` permanently blocked**: OpenPort 2.0's internal bootloader flash/erase command (`atx`) is unconditionally rejected at the wire encoder level.
- **Programming voltage (`Vprog` / FEPS) opt-in & auto-release**: Requires `--allow-vprog`; all active Vprog/grounded pins are automatically released on `Drop`, `Ctrl-C`, or session shutdown.
- **Flash protection**: `openport2 flash` defaults to `--dry-run`, enforces a minimum vehicle battery voltage (`--min-vbatt-mv 12200`), and requires `--execute --confirm-sha256 <hash>` before writing a single byte.
