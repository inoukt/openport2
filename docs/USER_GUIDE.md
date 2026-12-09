# `openport2` User Guide

A practical guide to installing, setting up drivers safely on **Windows 10, Windows 11, Linux, and macOS**, and using `openport2` for OBD-II diagnostics, CAN sniffing, data logging, ROM reading, and guarded ECU flashing.

---

## 1. Installation & Driver Setup

### Windows 10 & Windows 11 (Works with Original `openport.sys` AND Microsoft Inbox Drivers)

`openport2` automatically supports **all three** Windows drivers:
- **Original Tactrix `openport.sys`** (Windows 10 / setups where EcuFlash's driver still loads cleanly) — works directly with **no driver changes**!
- **Microsoft inbox `usbser.sys`** (COM port — recommended on Windows 11 where `openport.sys` is blocked with **Code 39**, keeping Secure Boot & Core Isolation ON).
- **Microsoft inbox `winusb.sys`** (pure-Rust `nusb` — works alongside Zadig, `nc-flash-j2534`, or `prj/openport-winusb`).

`openport2` **never** installs custom `.sys` drivers and **never** asks you to disable Secure Boot, Core Isolation / HVCI, or enable Test Signing. If Windows 11 blocks `openport.sys` with Code 39, the automated installer switches cleanly to inbox `usbser.sys`; if `openport.sys` is healthy on Windows 10, it leaves it untouched.

#### Option A: One-Line Zero-Clone Install (Recommended)
Open **PowerShell** and run:
```powershell
irm https://raw.githubusercontent.com/inoukt/openport2/main/scripts/install.ps1 | iex
```
This automatically:
1. Detects **Windows 10** vs **Windows 11** (and build number).
2. Downloads the portable static-CRT `openport2.exe` (no Visual Studio or VC++ runtime needed) into `%LOCALAPPDATA%\openport2\bin` and adds it to your user `PATH`.
3. Runs `openport2 doctor` — if blocked/legacy `openport.sys` (Code 39/52) is detected, it prompts for Administrator approval (UAC), removes the blocked Tactrix package, resets the stuck USB node (without touching your microSD card!), and binds Microsoft inbox `usbser.sys`.
4. Runs `openport2 selftest` (tests everything offline, plus tests your live cable if plugged in).

#### Option B: From a Cloned Repo
```powershell
git clone https://github.com/inoukt/openport2.git
cd openport2
.\scripts\setup-and-test.ps1
```

#### Custom 64-Bit / Third-Party Drivers & Reversible Backup/Restore
- If you already run a **custom 64-bit** or third-party OpenPort 2.0 driver:
  - `openport2 doctor` detects it (provider, service, INF, version) and **never auto-deletes it**.
  - If your custom 64-bit driver exposes Tactrix's standard interface GUID (`{6D1781B7-C987-4F6C-8D4F-1EFC098BEA67}`), `openport2` talks directly through it with **zero driver changes**.
  - If you still want to switch to Microsoft inbox `usbser.sys` while **keeping a full restorable copy** of your custom driver:
    ```powershell
    openport2 setup --mode usbser --apply --allow-custom-driver
    ```
    This exports the entire driver package via `pnputil /export-driver` into `%ProgramData%\openport2\driver-backup\<timestamp>\` before switching.
  - **Restore your previous driver anytime in one command**:
    ```powershell
    openport2 setup --mode restore --apply
    ```

#### microSD Card Support (`0403:CC4D` vs `0403:CC4C`)
- **No microSD card inserted**: cable enumerates as `VID 0403 / PID CC4D`.
- **microSD card inserted**: cable enumerates as composite `VID 0403 / PID CC4C` (Interfaces 0+1 = CDC/J2534, Interface 2 = USB Mass Storage). `openport2` only ever touches the CDC/J2534 interface so your microSD card remains mounted as a normal drive.

---

### Linux (Ubuntu, Debian, Fedora, Arch, etc.)
```bash
curl -fsSL https://raw.githubusercontent.com/inoukt/openport2/main/scripts/install.sh | bash
# Install non-root udev rules for both CC4D and CC4C:
openport2 setup --apply
```
Unplug and replug your OpenPort 2.0 once after installing udev rules. Your cable will appear as `/dev/ttyACM0` (and direct `usbfs`).

---

### macOS (Apple Silicon / Intel)
```bash
curl -fsSL https://raw.githubusercontent.com/inoukt/openport2/main/scripts/install.sh | bash
```
macOS binds OpenPort 2.0 natively via inbox `AppleUSBCDC` (`/dev/cu.usbmodem*`) — no drivers or `sudo` needed.

---

## 2. Verifying Your Cable & Setup

```bash
# 1. Check OS driver health
openport2 doctor

# 2. List detected OpenPort 2.0 endpoints
openport2 probe

# 3. Verify cable firmware, VBatt, and CAN channel lifecycle (read-only)
openport2 selftest --hardware
```

Expected healthy output when plugged into USB (not yet connected to a car):
```text
OpenPort 2.0 Selftest (Hardware) — 4/4 passed
  [PASS] os_driver_doctor          windows/x86_64 status=ok
  [PASS] cable_open_and_identify   transport=COM4 (serial), fw=1.17.4877
  [PASS] cable_read_vbatt          VBatt = 0.15 V (152 mV)
  [PASS] cable_channel_lifecycle   CAN 500kbps channel open -> pass-all filter -> close OK
```
Once plugged into your car's OBD-II port with Key ON, `openport2 vbatt` will read ~`12.4 V` (engine off) or ~`14.0 V` (engine running).

---

## 3. Everyday Diagnostic & Logging Commands

### Standard OBD-II (Any 2008+ CAN Vehicle)
```bash
openport2 obd vin                                # Read VIN & Calibration ID (Mode 09)
openport2 obd dtc                                # Read stored DTCs (Mode 03)
openport2 obd dtc --clear                        # Clear stored DTCs (Mode 04)
openport2 obd pid --pid 0c                       # Live RPM (Mode 01 PID 0x0C)
openport2 obd pid --pid 05                       # Live Coolant Temp (PID 0x05)
```

### Live Data Logging (CSV or JSONL)
```bash
# Log Coolant (05), RPM (0c), Speed (0d), Throttle (11), Voltage (42) to CSV
openport2 log --pids 05,0c,0d,11,42 --samples 50 --interval-ms 100 --format csv --out pull.csv

# Stream live JSONL to terminal or pipe to another tool
openport2 --ndjson log --pids 05,0c,11 --samples 20 --format jsonl
```

### Raw CAN Bus Sniffing & ISO-TP / UDS
```bash
# Passively sniff 500 kbps CAN bus for 5 seconds
openport2 can sniff --baud 500000 --max-frames 100 --duration-ms 5000

# Send an ISO-TP / UDS ReadDataByIdentifier (0x22 F1 90 = VIN)
openport2 uds read-did --did 0xF190 --tx-id 0x7E0 --rx-id 0x7E8

# Read UDS DTCs (0x19 0x02)
openport2 uds dtcs --tx-id 0x7E0 --rx-id 0x7E8
```

---

## 4. Subaru & Ford Starter Add-Ons

List all installed add-ons, TOML profiles, and external plugins anytime:
```bash
openport2 addon list
```

### Subaru (`subaru`)
```bash
# Pre-CAN / K-Line SSM2 (4800 baud):
openport2 addon run subaru ssm-init
openport2 addon run subaru ssm-live
openport2 addon run subaru ssm-read-block --args '{"address":0,"length":32}'

# CAN Subaru (2008+ WRX / STI / FA / EJ):
openport2 addon run subaru can-identify
openport2 addon run subaru can-read-rom --args '{"address":0,"length":512}'

# Generate standalone microSD logcfg.txt (drop on FAT32 microSD root):
openport2 addon run subaru sd-logcfg --args '{"mode":"can"}'
openport2 addon run subaru sd-logcfg --args '{"mode":"kline"}'
```
> **Note (2001–2005 WRX):** Pre-CAN Subaru WRX models require the Tactrix 2.5 mm AUX reflash connector for reflashing.

### Ford (`ford`)
```bash
# Scan all standard Ford HS-CAN modules (PCM, TCM, ABS, BCM, IPC, APIM):
openport2 addon run ford scan

# Identify a specific module (VIN, Strategy ID 0xF188, HW Part 0xF113, CVN 0xF124):
openport2 addon run ford identify --args '{"module":"PCM"}'
openport2 addon run ford identify --args '{"module":"TCM"}'

# Read module DTCs:
openport2 addon run ford dtcs --args '{"module":"PCM"}'

# Generate standalone microSD logcfg.txt for Ford CAN:
openport2 addon run ford sd-logcfg

# Legacy Ford EEC-V Pin 13 FEPS (18V programming voltage — guarded!):
openport2 --allow-vprog addon run ford feps --args '{"state":"on"}'
openport2 addon run ford feps --args '{"state":"off"}'
```

---

## 5. Safe ROM Reading & Guarded Flashing

> **WARNING:** Flashing an ECU carries brick risk if power drops or the wrong calibration file is written. Always connect a **stable 13.5 V battery maintainer** and keep a verified backup ROM first.

```bash
# 1. Read & verify a backup ROM (saves binary + prints SHA-256)
openport2 read --address 0x0 --length 4096 --out backup.bin

# 2. Dry-run flash preflight (DEFAULT — checks VBatt >= 12.2V and prints SHA-256, writes NOTHING)
openport2 flash --file tuned.bin --address 0x0

# 3. Real flash requires explicit --execute AND the exact SHA-256 hash:
openport2 flash --file tuned.bin --address 0x0 --execute --confirm-sha256 <SHA256_FROM_STEP_2>
```

---

## 6. Troubleshooting

| Symptom | Fix |
| :--- | :--- |
| **Windows 11 shows Code 39 / `openport.sys` blocked** | Run `openport2 setup --mode usbser --apply` (backs up old driver to `%ProgramData%\openport2\driver-backup\`, auto-elevates via UAC, switches to inbox `usbser.sys`). Keep Secure Boot & Core Isolation ON. |
| **Custom 64-bit driver detected / want to revert** | `openport2` stops automatically to protect custom drivers. Pass `--allow-custom-driver` to switch with full backup, and revert anytime via `openport2 setup --mode restore --apply`. |
| **Cable not detected after driver switch** | Unplug USB cable, wait 2 seconds, replug, and run `openport2 probe`. |
| **`VBatt` reads `0.15 V`** | Normal when powered only by USB. Plug into the car's OBD-II port to read vehicle battery voltage. |
| **Linux permission denied on `/dev/ttyACM0` or USB** | Run `openport2 setup --apply` (installs `/etc/udev/rules.d/70-openport2.rules`) and replug cable. |
| **Need raw wire debug log** | Add `--trace debug.trace.jsonl` to any command (including `selftest --hardware`) to capture every TX/RX byte with timestamps. |
