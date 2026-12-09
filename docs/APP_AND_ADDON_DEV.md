# Building Apps & Protocol Add-Ons on `openport2`

`openport2` is architected as a **reusable hardware gateway**: the core binary and crates own USB/serial transport, Windows 10/11 zero-block driver access, wire framing, safety guardrails, and session management, while vehicle protocols and applications plug in cleanly on top.

There are **four ways** to build flashing, reading, logging, or diagnostic apps on top of `openport2`:

---

## 1. Drive the Local Session Daemon from Any Language (Python, Node.js, Go, C#, Tauri)

Start the stateful gateway once:
```bash
openport2 session start --name app
```

The daemon listens on an OS-native local IPC stream (**zero firewall prompts**, zero network exposure):
- **Windows 10 / 11**: `\\.\pipe\openport2-app`
- **Linux / macOS**: `/tmp/openport2-app.sock`

Every request/response is a single newline-terminated **JSON-RPC 2.0** line.

### Python Example (Zero Dependencies!)
```python
import json, os, socket

def op2_rpc(method: str, params: dict | None = None, session: str = "app") -> dict:
    payload = (json.dumps({
        "jsonrpc": "2.0",
        "id": 1,
        "method": method,
        "params": params or {},
    }) + "\n").encode()

    if os.name == "nt":
        with open(rf"\\.\pipe\openport2-{session}", "r+b", buffering=0) as pipe:
            pipe.write(payload)
            line = pipe.readline()
    else:
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
            s.connect(f"/tmp/openport2-{session}.sock")
            s.sendall(payload)
            line = s.makefile("rb").readline()

    resp = json.loads(line)
    if "error" in resp and resp["error"]:
        raise RuntimeError(f"RPC error {resp['error']['code']}: {resp['error']['message']}")
    return resp["result"]

print("VBatt:", op2_rpc("device.vbatt"))
print("Ford PCM:", op2_rpc("addon.run", {"addon": "ford", "action": "identify", "args": {"module": "PCM"}}))
```

### Supported JSON-RPC 2.0 Methods

| Method | Params | Returns |
| :--- | :--- | :--- |
| `session.status` | `{}` | `{ session, endpoint, keepalive, device }` |
| `session.keepalive` | `{ channel_id, tx_id, extended_29bit, interval_ms }` or `{ enabled: false }` | `{ keepalive }` — sends `0x3E 0x80` TesterPresent automatically |
| `session.shutdown` | `{}` | Cleanly releases Vprog, closes channels, exits daemon |
| `device.status` | `{}` | `{ transport_name, transport_kind, firmware_version, vbatt_mv, active_channels, active_vprog_pins }` |
| `device.vbatt` | `{}` | `{ vbatt_mv, vbatt_v }` |
| `device.vprog` | `{ pin, mode: "off"\|"gnd"\|"mv", millivolts? }` | `{ pin, voltage }` *(requires daemon started with `--allow-vprog`)* |
| `channel.open` | `{ protocol: 3\|4\|5\|6, flags, baud }` | `{ channel_id, protocol, baud }` |
| `channel.close` | `{ channel_id }` | `{ closed }` |
| `channel.add_filter` | `{ channel_id, filter_type: "pass"\|"block"\|"flow_control", mask_hex, pattern_hex, flow_control_hex? }` | `{ filter_id }` |
| `channel.send` | `{ channel_id, tx_flags, timeout_ms, data_hex }` | `{ sent_bytes }` |
| `channel.recv` | `{ channel_id, timeout_ms }` | `RxFrame \| null` |
| `uds.request` | `{ baud?, tx_id, rx_id, extended_29bit?, channel_id?, pdu_hex }` | `{ response_hex, ascii }` |
| `addon.list` | `{}` | Array of `AddonMetadata` |
| `addon.run` | `{ addon, action, args }` | Add-on action JSON result |

---

## 2. Embed the Rust Crates Directly

Add workspace/git dependencies in your app's `Cargo.toml`:

```toml
[dependencies]
openport2-core  = { git = "https://github.com/inoukt/openport2" }
openport2-usb   = { git = "https://github.com/inoukt/openport2" }
openport2-addon = { git = "https://github.com/inoukt/openport2" }
```

Minimal Rust example (works identically on real hardware or `MockTransport`):

```rust
use openport2_addon::uds::UdsClient;
use openport2_core::{OpenPort2, SafetyPolicy};
use openport2_usb::{open_transport, TransportMode};

fn main() -> openport2_core::Result<()> {
    let transport = open_transport(TransportMode::Auto, None)?;
    let mut dev = OpenPort2::open(transport, SafetyPolicy::default())?;
    println!("FW: {} | VBatt: {} mV", dev.firmware_version(), dev.read_vbatt_mv()?);

    let mut uds = UdsClient::connect(&mut dev, 500_000, 0x7E0, 0x7E8, false)?;
    let vin = uds.read_did(0xF190)?;
    println!("VIN: {}", String::from_utf8_lossy(&vin));
    Ok(())
}
```

---

## 3. Create Independent Protocol Add-Ons (3 Ways)

### A. Declarative TOML Vehicle Profile (No Code Needed)
Drop a `.toml` file into `./addons/` or `~/.config/openport2/addons/` (see [subaru-can.toml](../addons/subaru-can.toml) and [ford-hscan.toml](../addons/ford-hscan.toml)):

```toml
id = "mazda-nc-can"
name = "Mazda MX-5 NC (CAN UDS)"
make = "Mazda"
description = "NC Miata 500 kbps HS-CAN UDS profile"
protocol = "iso15765"
baud = 500000
tx_id = 2016   # 0x7E0
rx_id = 2024   # 0x7E8
min_flash_vbatt_mv = 12300

[dids]
vin = "0xF190"
calibration = "0xF188"
```

### B. External Executable Plugin (Any Language — Git-Style)
Place an executable named `openport2-<name>` (or `openport2-<name>.exe` on Windows) anywhere on `PATH` or in `~/.config/openport2/plugins/`:
- Invoked by `openport2 addon run <name> <action> --args '<json>'`.
- Automatically receives `OPENPORT2_SESSION` and `OPENPORT2_SESSION_ADDR` when `--session` is active so your Python/Go/JS/Rust plugin talks straight through the running gateway!
- Print a JSON object to stdout and exit `0`.

### C. Compiled Rust Add-On Crate (`ProtocolAddon` Trait)
Implement `openport2_addon::ProtocolAddon` (see [openport2-addon-subaru](../crates/openport2-addon-subaru/src/lib.rs) and [openport2-addon-ford](../crates/openport2-addon-ford/src/lib.rs)) and implement `openport2_addon::uds::SeedKeyProvider` for OEM-specific `0x27` security algorithms.

---

## 4. OpenPort 2.0 Direct Wire Protocol Quick Reference

Implemented in [openport2-core/src/wire.rs](../crates/openport2-core/src/wire.rs) and [parser.rs](../crates/openport2-core/src/parser.rs), verified live against firmware `1.17.4877`:

- **Framing**: Sequence-numbered (`1..=0xFFFF`) ASCII control commands over CDC-ACM / USB bulk (`OUT 0x02`, `IN 0x82`) interleaved with length-prefixed binary RX records:
  - Binary RX frame: `'a' 'r' <proto '1'..'6'> <len:u8> <rx_status:u8> <timestamp_us:u32 BE> <payload...>`
  - ASCII replies: `aro <seq>`, `are <j2534_err> <seq>`, `ari main code version : <ver>`, `arr <pin> <mv> <seq>`, `arg<proto> <param> <val> <seq>`, `arf<proto> <fid> <seq>`
- **Critical hardware rules enforced by `openport2-core`**:
  1. `ato<proto> <flags> <baud> <chan> <seq>` — `flags` **precedes** `baud`.
  2. `att<proto> <len> <tx_flags> <timeout_us> <seq>\r\n<payload>` — timeout is `timeout_ms * 1000` µs (nonzero).
  3. At least one `atf` filter is mandatory before firmware delivers any RX frame.
  4. Max **3 concurrent channels**, each a distinct protocol.
  5. `atx` (OpenPort 2.0 internal bootloader erase) is **permanently rejected** in `safety.rs`.
