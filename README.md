# openport2 — Direct Tactrix OpenPort 2.0 Gateway, SDK & CLI

A **pure-Rust**, cross-platform direct Tactrix OpenPort 2.0 hardware gateway (`openport2`) built for **humans**, **AI agents**, and **reusable automotive apps** (flashing, reading, logging, diagnostics) — verified live on **Windows 11 (`usbser.sys`, firmware `1.17.4877`, Secure Boot & Core Isolation ON)**.

| Audience | Start Here |
| :--- | :--- |
| **Vehicle / Tuning Users** (Win 10/11, Linux, macOS) | [User Guide (`docs/USER_GUIDE.md`)](docs/USER_GUIDE.md) |
| **AI Agents** (CLI `--json`, MCP, safety tiers, exit codes) | [Agent Operating Manual (`AGENTS.md`)](AGENTS.md) |
| **App & Protocol Add-On Developers** (Rust, Python/IPC, TOML, plugins) | [App & Add-On Dev Guide (`docs/APP_AND_ADDON_DEV.md`)](docs/APP_AND_ADDON_DEV.md) |

---

## Windows 11 Zero-Block Architecture (No Code 39, Secure Boot & HVCI Safe)

Modern Windows 11 blocks Tactrix's legacy cross-signed `openport.sys` kernel driver with **Device Manager Code 39**. `openport2` **never installs a custom `.sys` driver** and **never asks you to disable Secure Boot, Core Isolation / HVCI, or enable Test Signing**.

Instead, it talks directly to the OpenPort 2.0 wire protocol through **Microsoft's inbox, Microsoft-signed drivers**:

1. **CDC-ACM Serial (`usbser.sys`, default on Win 10/11)** — Once blocked `openport.sys` is removed on Windows 11, Windows binds `usbser.sys` automatically as a standard COM port with zero driver installs. On Linux (`/dev/ttyACM*`) and macOS (`/dev/cu.usbmodem*`) it also works natively with no sudo.
2. **Direct USB Bulk (`winusb.sys` via pure-Rust `nusb`)** — Zero C dependencies (`libusb-1.0.dll` not needed). Supports both `0403:CC4D` (no SD card) and `0403:CC4C` (with microSD card — claims CDC data Interface 1 only, leaving Interface 2 USB Mass Storage untouched!).
3. **Original & Custom 64-Bit Tactrix Driver (`openport.sys`, Windows 10/11)** — If original Tactrix `openport.sys` or a custom 64-bit signed driver exposing `{6D1781B7-C987-4F6C-8D4F-1EFC098BEA67}` is loading cleanly, `openport2` talks directly through it over Win32 overlapped I/O with **zero driver changes needed**! Custom/third-party drivers are **never auto-deleted** (setup stops by default unless `--allow-custom-driver` is passed), and every driver switch exports a full restorable backup to `%ProgramData%\openport2\driver-backup\` (`openport2 setup --mode restore --apply`).

## One-Command Automated Setup & Testing (Windows 10, Windows 11, Linux, macOS)

### Zero-Clone One-Liners (Downloads Prebuilt Binary, Fixes Drivers Automatically & Self-Tests)

**Windows 10 & Windows 11 (PowerShell):**
```powershell
irm https://raw.githubusercontent.com/inoukt/openport2/main/scripts/install.ps1 | iex
```
*Automatically detects Windows 10 vs Windows 11, installs portable static-CRT `openport2.exe` to `%LOCALAPPDATA%\openport2\bin` (on `PATH`), leaves healthy original or custom 64-bit drivers untouched, backs up & switches blocked legacy `openport.sys` (Code 39 / Code 52) onto Microsoft inbox `usbser.sys` via UAC (Secure Boot & Core Isolation stay ON), and runs `openport2 selftest` (offline + live cable if plugged in).*

**Linux & macOS:**
```bash
curl -fsSL https://raw.githubusercontent.com/inoukt/openport2/main/scripts/install.sh | bash
```

### From a Cloned Repo (Auto-Builds if Toolchain Present, Else Uses Prebuilt Release)

**Windows 10 & Windows 11:**
```powershell
.\scripts\setup-and-test.ps1                 # Auto-detects Win10/11, auto-fixes driver if Code 39, auto-tests cable if plugged in
.\scripts\setup-and-test.ps1 -Hardware       # Require live physical cable verification
.\scripts\setup-and-test.ps1 -InstallBuildTools  # Optional: install VS C++ Build Tools & compile locally
```

**Linux & macOS:**
```bash
./scripts/setup-and-test.sh                  # Auto-builds or downloads, installs, runs doctor & selftest
./scripts/setup-and-test.sh --setup-driver --hardware
```

### Built-In CLI Automation (`setup` & `selftest`)
```bash
openport2 setup                       # Safe dry-run preview of OS driver/udev changes
openport2 setup --apply               # Auto-elevates on Win10/11 (backs up & switches blocked openport.sys -> usbser.sys) or installs Linux udev rules
openport2 setup --mode restore --apply  # Restore previously backed-up original or custom 64-bit Windows driver
openport2 selftest                    # Runs offline suite + automatically runs hardware suite if cable is plugged in
openport2 selftest --hardware --trace hw.trace.jsonl  # Live cable check + raw wire JSONL trace
openport2 selftest --hardware --ecu ford   # Require live cable + read-only ECU probe (generic|subaru|ford)
```

---

## Quick Start (Try Right Now — Even Without Hardware!)

```bash
# Inspect drivers & discover connected cables
openport2 doctor
openport2 probe

# Test offline immediately using built-in virtual ECUs:
openport2 --transport mock info
openport2 --transport mock --json obd vin
openport2 --transport mock --json obd dtc
openport2 --transport mock --json obd pid --pid 0c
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
Every command supports `--json` (envelope `{ "ok": true, "data": ... }`) and `--ndjson` for streaming progress/frames, with deterministic exit codes (preserved across the session daemon RPC boundary):
- `0` — success
- `2` — invalid arguments
- `3` — device not found / I/O error
- `4` — ECU timeout / negative response / protocol error
- `5` — safety guardrail tripped (low VBatt, missing flash confirmation, missing `--allow-vprog`, blocked `atx`)
- `6` — channel state error (exceeded max 3 concurrent channels, invalid/closed channel ID)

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
