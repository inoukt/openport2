# AGENTS.md — AI Agent Operating Manual for `openport2`

This repository provides `openport2`, a direct Tactrix OpenPort 2.0 hardware gateway and protocol add-on CLI designed to be operated safely by both humans and AI agents.

---

## 1. Golden Rules for AI Agents

1. **Always pass `--json` (or `--ndjson` for streams)** when invoking `openport2` from a shell tool so output is deterministic and machine-parseable.
2. **Start with discovery & health checks** before opening vehicle channels:
   ```bash
   openport2 --json doctor
   openport2 --json probe
   openport2 --json info
   ```
3. **Use the local session daemon for multi-step ECU workflows.** Short-lived CLI invocations close the USB handle on exit, which resets OpenPort 2.0 channels (`ata`) and drops UDS extended/programming sessions or `0x27` security unlocks. Start a session daemon (`openport2 session start --name <id>`) and pass `--session <id>` on every follow-up command.
4. **Test offline first** using `--transport mock`, `--transport mock-subaru`, or `--transport mock-ford` before touching a real vehicle.
5. **Respect safety tiers strictly:**
   - **Never** run `--execute` on `flash` or pass `--allow-vprog` unless the human user has explicitly confirmed the target vehicle, image SHA-256, and battery power supply.
   - Always check `openport2 --json vbatt` before any write/flash workflow (default safety floor is `12200` mV = 12.20 V).
   - The OpenPort 2.0 internal bootloader command `atx` is **permanently blocked** at the wire encoder level.

---

## 2. Output Contract & Deterministic Exit Codes

### Success Envelope (`--json`)
```json
{
  "ok": true,
  "data": { "...": "..." }
}
```

### Error Envelope (`--json`)
```json
{
  "ok": false,
  "error": {
    "code": 5,
    "message": "safety guardrail blocked operation: ..."
  }
}
```

### Exit Code Reference

| Exit Code | Category | Meaning / Agent Action |
| :---: | :--- | :--- |
| `0` | Success | Command completed cleanly. |
| `2` | Invalid Argument | Bad CLI flag, hex string, pin number, or unknown add-on/action. Fix arguments and retry. |
| `3` | Device / Transport I/O | Cable not found, port busy, or Windows 10/11 `openport.sys` blocked (Code 39/52). Run `openport2 --json doctor`. |
| `4` | ECU / Protocol Error | ECU timeout, UDS Negative Response Code (NRC), or framing error. Check ignition key ON, baud rate, and TX/RX CAN IDs. |
| `5` | Safety Guardrail | Blocked by policy: missing `--allow-vprog`, low `VBatt`, missing `--confirm-sha256`, or blocked `atx`. **Ask the user before overriding.** |
| `6` | Channel State | Exceeded OpenPort 2.0 limit (max 3 distinct concurrent protocols) or closed channel ID. |

---

## 3. Safety Tiers

| Tier | Operations | Default State | How to Enable |
| :--- | :--- | :--- | :--- |
| **Tier 0 (Read-Only)** | `probe`, `doctor`, `info`, `vbatt`, `can sniff`, `obd vin/dtc/pid`, `uds read-did/dtcs`, `log`, `read`, `addon list`, read-only add-on actions, `selftest` | **Enabled** | Always allowed |
| **Tier 1 (Active Diagnostics)** | `can send`, `uds session/raw`, `obd dtc --clear`, MCP `openport2_uds_raw` | CLI enabled; **MCP disabled** | Pass `--allow-active` to `openport2 mcp` |
| **Tier 2 (High-Risk Hardware / Flash)** | `vprog` (5–25 V / GND on OBD/AUX), Ford `feps` (Pin 13 18V), `flash --execute` | **Blocked** | `--allow-vprog` for voltage; `--execute --confirm-sha256 <hash>` + `VBatt >= 12.2V` for flashing |

---

## 4. Using `openport2` via MCP (Model Context Protocol)

`openport2 mcp` serves MCP (`2024-11-05`) over stdio. Add it to your MCP client config (Claude Desktop, Cursor, Antigravity, etc.):

```json
{
  "mcpServers": {
    "openport2": {
      "command": "openport2",
      "args": ["mcp"]
    }
  }
}
```

For offline agent development / dry-runs without a cable:
```json
{
  "mcpServers": {
    "openport2-mock-ford": {
      "command": "openport2",
      "args": ["--transport", "mock-ford", "mcp"]
    }
  }
}
```

### Exposed MCP Tools
- `openport2_probe` — discover connected OpenPort 2.0 endpoints (`serial` / `usb_bulk` / `tactrix_driver`)
- `openport2_doctor` — OS & Windows 10/11 driver health report (including custom 64-bit driver detection)
- `openport2_info` — firmware version, transport, and live `VBatt`
- `openport2_obd_read` — `{ "kind": "vin" | "dtcs" | "pid", "pid": 12, "baud": 500000 }`
- `openport2_uds_read_did` — `{ "did": 61840, "tx_id": 2016, "rx_id": 2024, "baud": 500000 }`
- `openport2_addon_list` — list installed add-ons & self-describing action safety tiers
- `openport2_addon_run` — `{ "addon": "subaru" | "ford", "action": "...", "args": {} }` *(automatically blocks non-`read_only` actions unless `--allow-active` is set)*
- `openport2_uds_raw` *(only registered when started with `--allow-active`)* — `{ "pdu_hex": "1003", "tx_id": 2016, "rx_id": 2024 }`

---

## 5. Stateful Session Daemon Workflow (Multi-Step ECU Sessions)

When an agent needs to keep an ECU session alive across multiple commands (e.g., `0x10 0x03` Extended Session + `0x3E 0x80` TesterPresent + multiple reads):

```bash
# 1. Start daemon in background (Named Pipe on Windows 10/11, Unix socket on Linux/macOS)
openport2 session start --name ecu1 &

# 2. Open ISO 15765 channel and enable TesterPresent keep-alive every 2000 ms
openport2 session rpc channel.open --name ecu1 --params '{"protocol":6,"flags":0,"baud":500000}'
openport2 session rpc session.keepalive --name ecu1 --params '{"channel_id":1,"tx_id":2016,"extended_29bit":false,"interval_ms":2000}'

# 3. Run follow-up commands through the open session
openport2 --session ecu1 --json info
openport2 --session ecu1 --json isotp request --tx-id 0x7E0 --rx-id 0x7E8 --data 22f190
openport2 --session ecu1 --json addon run ford scan

# 4. Shut down cleanly (automatically releases Vprog & closes channels)
openport2 session stop --name ecu1
```

---

## 6. Available Built-In Add-Ons & Actions

Discover dynamically anytime with `openport2 --json addon list`.

- **`subaru`** (`openport2-addon-subaru`):
  - `ssm-init` (`read_only`): SSM2 K-Line 4800 baud ECU Init (`0xBF`) → `ssm_id`, `rom_id`
  - `ssm-live` (`read_only`): SSM2 live snapshot (RPM, coolant, MAP, throttle)
  - `ssm-read-block` (`read_only`): `{"address": 0, "length": 32}`
  - `can-identify` (`read_only`): CAN `0x7E0`/`0x7E8` VIN, Calibration ID, HW Part Number
  - `can-read-rom` (`read_only`): `{"address": 0, "length": 512}`
  - `sd-logcfg` (`read_only`): `{"mode": "can" | "kline"}` → Tactrix microSD `logcfg.txt`
- **`ford`** (`openport2-addon-ford`):
  - `identify` (`read_only`): `{"module": "PCM"|"TCM"|"ABS"|"BCM"|"IPC"|"APIM"}` → VIN, Strategy ID (`0xF188`), HW Part (`0xF113`), CVN (`0xF124`)
  - `scan` (`read_only`): Probes all standard Ford HS-CAN modules
  - `dtcs` (`read_only`): `{"module": "PCM", "status_mask": 255}`
  - `read-rom` (`read_only`): `{"module": "PCM", "address": 0, "length": 512}`
  - `feps` (`high_risk`): `{"state": "on"|"off"}` — 18V on OBD Pin 13 (requires `--allow-vprog`)
  - `sd-logcfg` (`read_only`): Tactrix microSD `logcfg.txt` for Ford CAN logging

---

## 7. Automated Verification & Debugging

- **Run full self-test**: `openport2 --json selftest --offline` (or `selftest --hardware` when cable is plugged in).
- **Capture exact wire bytes** for bug reports or protocol reverse-engineering: pass `--trace session.trace.jsonl` on any command.
- **Windows driver safety**: `openport2 setup` never disables Secure Boot/HVCI and **stops automatically** if a custom/third-party 64-bit OpenPort 2.0 driver is detected (`win_custom_driver` check). Never pass `--allow-custom-driver` unless the human user explicitly requests switching — and remember that every driver switch exports a full restorable backup to `%ProgramData%\openport2\driver-backup\` that can be reverted anytime via `openport2 setup --mode restore --apply`.

