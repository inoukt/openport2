use openport2_addon::uds::MockXorSeedKey;
use openport2_addon::workflow::{flash_rom_uds, read_rom_uds, sha256_hex};
use openport2_core::{MockEcuProfile, MockTransport, OpenPort2, SafetyPolicy};
use serde_json::Value;
use std::io::Write;
use std::process::{Command, Stdio};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_openport2")
}

#[test]
fn cli_json_envelope_and_addons_work_end_to_end() {
    // 1. Info + VBatt
    let out = Command::new(bin())
        .args(["--transport", "mock", "--json", "info"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["ok"], true);
    assert_eq!(v["data"]["vbatt_mv"], 12650);

    // 2. Subaru add-on SSM2 K-Line init & CAN identify
    let out = Command::new(bin())
        .args(["--transport", "mock-subaru", "--json", "addon", "run", "subaru", "ssm-init"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["ok"], true);
    assert_eq!(v["data"]["ssm_id"], "2F1278");

    // 3. Ford add-on module scan
    let out = Command::new(bin())
        .args(["--transport", "mock-ford", "--json", "addon", "run", "ford", "scan"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["ok"], true);
    assert_eq!(v["data"]["modules_found"], 3);

    // 4. Vprog without --allow-vprog must fail with deterministic safety exit code 5
    let out = Command::new(bin())
        .args(["--transport", "mock", "--json", "vprog", "--pin", "13", "--mv", "18000"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(5));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["ok"], false);
    assert_eq!(v["error"]["code"], 5);
}

#[test]
fn cli_read_and_guarded_flash_dry_run_and_execute_workflow() {
    let dir = std::env::temp_dir().join(format!("openport2-e2e-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let rom_path = dir.join("rom.bin");

    // Read 512 bytes from virtual ECU
    let out = Command::new(bin())
        .args([
            "--transport",
            "mock",
            "--json",
            "read",
            "--address",
            "0x0",
            "--length",
            "512",
            "--out",
            rom_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    let expected_sha = v["data"]["sha256"].as_str().unwrap().to_string();
    assert_eq!(std::fs::read(&rom_path).unwrap().len(), 512);

    // Dry-run flash succeeds without writing
    let out = Command::new(bin())
        .args([
            "--transport",
            "mock",
            "--json",
            "flash",
            "--file",
            rom_path.to_str().unwrap(),
            "--address",
            "0x0",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["data"]["dry_run"], true);
    assert_eq!(v["data"]["executed"], false);

    // Execute without --confirm-sha256 must trip safety guardrail (exit 5)
    let out = Command::new(bin())
        .args([
            "--transport",
            "mock",
            "--json",
            "flash",
            "--file",
            rom_path.to_str().unwrap(),
            "--address",
            "0x0",
            "--execute",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(5));

    // Execute with matching --confirm-sha256 + mock-xor seed-key succeeds and verifies readback
    let out = Command::new(bin())
        .args([
            "--transport",
            "mock",
            "--json",
            "flash",
            "--file",
            rom_path.to_str().unwrap(),
            "--address",
            "0x0",
            "--execute",
            "--confirm-sha256",
            &expected_sha,
            "--seed-key",
            "mock-xor",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["data"]["executed"], true);
    assert_eq!(v["data"]["verified"], true);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn low_battery_voltage_aborts_flash_before_touching_ecu() {
    let low_v = MockTransport::new(MockEcuProfile::GenericUds).with_vbatt_mv(11_400);
    let mut dev = OpenPort2::open(Box::new(low_v), SafetyPolicy::default()).unwrap();
    let img = vec![0xAAu8; 256];
    let hash = sha256_hex(&img);
    let err = flash_rom_uds(
        &mut dev,
        500_000,
        0x7E0,
        0x7E8,
        false,
        0,
        &img,
        false,
        Some(&hash),
        1,
        Some(&MockXorSeedKey),
        true,
        |_| {},
    )
    .unwrap_err();
    assert_eq!(err.exit_code(), 5);

    // Also verify read_rom_uds roundtrip against healthy mock
    let ok_v = MockTransport::new(MockEcuProfile::GenericUds);
    let mut dev2 = OpenPort2::open(Box::new(ok_v), SafetyPolicy::default()).unwrap();
    let mut uds = openport2_addon::uds::UdsClient::connect(&mut dev2, 500_000, 0x7E0, 0x7E8, false).unwrap();
    let dump = read_rom_uds(&mut uds, 0, 256, 64, |_| {}).unwrap();
    assert_eq!(dump.length, 256);
}

#[test]
fn mcp_stdio_server_lists_tools_calls_addon_and_blocks_high_risk_by_default() {
    let mut child = Command::new(bin())
        .args(["--transport", "mock-ford", "mcp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();

    {
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{}}}}"#
        )
        .unwrap();
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{{}}}}"#
        )
        .unwrap();
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"openport2_addon_run","arguments":{{"addon":"ford","action":"identify","args":{{"module":"PCM"}}}}}}}}"#
        )
        .unwrap();
        // High-risk FEPS action must be rejected when --allow-active is not set
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"openport2_addon_run","arguments":{{"addon":"ford","action":"feps","args":{{"state":"on"}}}}}}}}"#
        )
        .unwrap();
    }

    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<Value> = stdout
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 4);
    assert_eq!(lines[0]["result"]["serverInfo"]["name"], "openport2");
    assert!(lines[1]["result"]["tools"].as_array().unwrap().len() >= 7);
    assert_eq!(lines[2]["result"]["isError"], false);
    assert!(lines[2]["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("ML3A-14C204-BDA"));
    assert_eq!(lines[3]["result"]["isError"], true);
    assert!(lines[3]["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("safety guardrail"));
}

#[test]
fn cli_setup_dry_run_and_selftest_offline_pass() {
    let setup = Command::new(bin())
        .args(["--json", "setup"])
        .output()
        .unwrap();
    assert!(setup.status.success(), "{}", String::from_utf8_lossy(&setup.stderr));
    let sv: Value = serde_json::from_slice(&setup.stdout).unwrap();
    assert_eq!(sv["ok"], true);
    assert_eq!(sv["data"]["dry_run"], true);

    let restore = Command::new(bin())
        .args(["--json", "setup", "--mode", "restore"])
        .output()
        .unwrap();
    assert!(restore.status.success(), "{}", String::from_utf8_lossy(&restore.stderr));
    let rv: Value = serde_json::from_slice(&restore.stdout).unwrap();
    assert_eq!(rv["ok"], true);
    assert_eq!(rv["data"]["dry_run"], true);
    assert_eq!(rv["data"]["mode"], "restore");

    let trace_path = std::env::temp_dir().join(format!("openport2-selftest-{}.jsonl", std::process::id()));
    let _ = std::fs::remove_file(&trace_path);

    let st = Command::new(bin())
        .args([
            "--json",
            "selftest",
            "--offline",
            "--trace",
            trace_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(st.status.success(), "{}", String::from_utf8_lossy(&st.stderr));
    let tv: Value = serde_json::from_slice(&st.stdout).unwrap();
    assert_eq!(tv["ok"], true);
    assert_eq!(tv["data"]["all_passed"], true);
    assert!(tv["data"]["passed"].as_u64().unwrap() >= 7);
    let trace_contents = std::fs::read_to_string(&trace_path).expect("selftest --trace file should exist");
    assert!(trace_contents.contains("\"dir\":\"tx\""), "trace should contain TX records");
    let _ = std::fs::remove_file(&trace_path);
}

#[test]
fn cli_obd_pid_accepts_bare_hex_and_prefixed_hex_and_version_matches() {
    for pid_arg in ["0c", "0x0c"] {
        let out = Command::new(bin())
            .args(["--transport", "mock", "--json", "obd", "pid", "--pid", pid_arg])
            .output()
            .unwrap();
        assert!(out.status.success(), "pid={pid_arg}: {}", String::from_utf8_lossy(&out.stdout));
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(v["ok"], true);
        assert_eq!(v["data"]["name"], "engine_rpm");
    }

    let ver = Command::new(bin()).arg("--version").output().unwrap();
    assert!(ver.status.success());
    let ver_str = String::from_utf8_lossy(&ver.stdout);
    assert!(
        ver_str.contains(env!("CARGO_PKG_VERSION")),
        "unexpected --version output: {ver_str}"
    );
}
