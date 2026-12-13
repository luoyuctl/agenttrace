use std::path::PathBuf;
use std::process::Command;

fn generated_fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata/generated")
        .join(name)
}

#[test]
fn cli_entrypoint_reads_generated_fixture() {
    let output = Command::new(env!("CARGO_BIN_EXE_agenttrace"))
        .args([
            "--sessions",
            "--limit",
            "1",
            generated_fixture("detailed-tool-steps.jsonl")
                .to_str()
                .expect("fixture path is valid UTF-8"),
        ])
        .output()
        .expect("run agenttrace CLI");

    assert!(output.status.success(), "CLI failed: {:?}", output);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("SESSION\tHEALTH\tDATA"));
}

#[test]
fn lang_flag_localizes_reports_and_rejects_unknown_values() {
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_agenttrace"))
            .args(args)
            .output()
            .expect("run agenttrace CLI")
    };

    let zh = run(&["--demo", "--overview", "--lang", "zh"]);
    assert!(zh.status.success(), "CLI failed: {zh:?}");
    let stdout = String::from_utf8_lossy(&zh.stdout);
    assert!(stdout.contains("全局概览"), "{stdout}");
    assert!(stdout.contains("事件时间线"), "{stdout}");
    assert!(!stdout.contains("Incident timeline"), "{stdout}");

    let en = run(&["--demo", "--overview"]);
    assert!(String::from_utf8_lossy(&en.stdout).contains("Incident timeline"));

    let invalid = run(&["--demo", "--overview", "--lang", "fr"]);
    assert!(!invalid.status.success());
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("unsupported --lang value: fr"));

    let error = run(&["--demo", "--sessions", "--order", "up", "--lang", "zh"]);
    assert!(!error.status.success());
    assert!(String::from_utf8_lossy(&error.stderr).contains("--order 必须是 asc 或 desc"));

    let json = run(&["--demo", "--recommend", "-f", "json", "--lang", "zh"]);
    let value: serde_json::Value =
        serde_json::from_slice(&json.stdout).expect("recommendations JSON");
    assert_eq!(value[0]["id"], "tool-failures", "codes stay English");
    assert_eq!(value[0]["title"], "减少失败的工具调用");
}

#[test]
fn usage_reports_split_by_timezone_and_emit_blocks() {
    let fixture =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/claude-code-preamble.jsonl");
    let fixture = fixture.to_str().expect("fixture path is valid UTF-8");
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_agenttrace"))
            .args(args)
            .arg(fixture)
            .output()
            .expect("run agenttrace CLI")
    };

    // Fixture usage is stamped 2026-05-03T10:00Z: still May 3 in UTC, already
    // May 4 at +14:00.
    let utc = run(&["--daily", "--tz", "utc", "-f", "json"]);
    assert!(utc.status.success(), "CLI failed: {utc:?}");
    let doc: serde_json::Value = serde_json::from_slice(&utc.stdout).expect("daily json");
    assert_eq!(doc["timezone"], "+00:00");
    assert_eq!(doc["buckets"][0]["period"], "2026-05-03");
    assert!(doc["buckets"][0]["tokens"].as_i64().unwrap_or(0) > 0);

    let east = run(&["--daily", "--tz", "+14:00", "-f", "json"]);
    let doc: serde_json::Value = serde_json::from_slice(&east.stdout).expect("daily json");
    assert_eq!(doc["buckets"][0]["period"], "2026-05-04");

    let west = run(&["--daily", "--tz", "-05:00", "-f", "json"]);
    assert!(west.status.success(), "CLI failed: {west:?}");
    let doc: serde_json::Value = serde_json::from_slice(&west.stdout).expect("daily json");
    assert_eq!(doc["timezone"], "-05:00");

    let blocks = run(&["--blocks", "--tz", "utc", "-f", "json"]);
    assert!(blocks.status.success(), "CLI failed: {blocks:?}");
    let doc: serde_json::Value = serde_json::from_slice(&blocks.stdout).expect("blocks json");
    assert_eq!(doc["estimated"], true);
    assert_eq!(doc["blocks"][0]["start"], "2026-05-03T10:00:00+00:00");
    assert_eq!(doc["blocks"][0]["active"], false);

    let bad = run(&["--weekly", "--tz", "Mars/Olympus"]);
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("--tz"));

    let both = run(&["--daily", "--blocks"]);
    assert!(!both.status.success(), "multiple actions must be rejected");
}

#[test]
fn waste_json_and_extended_ci_gates_work() {
    let waste = Command::new(env!("CARGO_BIN_EXE_agenttrace"))
        .args(["--demo", "--waste", "-f", "json"])
        .output()
        .expect("run waste json");
    assert!(waste.status.success(), "waste json failed: {waste:?}");
    let doc: serde_json::Value = serde_json::from_slice(&waste.stdout).expect("parse waste json");
    assert!(doc["waste_score"].as_i64().is_some());
    assert!(doc["cache"]["hit_rate"].as_f64().is_some());
    assert!(
        doc.get("session").is_none(),
        "waste JSON must omit prompt-derived session name"
    );

    // --clear-cache combined with JSON action must keep stdout valid JSON.
    let cache_dir =
        std::env::temp_dir().join(format!("agenttrace-clear-cache-{}", std::process::id()));
    let clear_json = Command::new(env!("CARGO_BIN_EXE_agenttrace"))
        .env("AGENTTRACE_SESSION_CACHE_DIR", &cache_dir)
        .args(["--clear-cache", "--demo", "--waste", "-f", "json"])
        .output()
        .expect("run clear-cache with waste json");
    let _ = std::fs::remove_dir_all(&cache_dir);
    assert!(
        clear_json.status.success(),
        "clear-cache waste json failed: {clear_json:?}"
    );
    let parsed: serde_json::Value =
        serde_json::from_slice(&clear_json.stdout).expect("stdout must remain valid JSON");
    assert!(parsed["waste_score"].as_i64().is_some());

    // Gate flags without --overview must be rejected rather than silently ignored.
    let bad_gate = Command::new(env!("CARGO_BIN_EXE_agenttrace"))
        .args(["--demo", "--waste", "--fail-on-secrets"])
        .output()
        .expect("run gate without overview");
    assert!(!bad_gate.status.success());
    assert!(String::from_utf8_lossy(&bad_gate.stderr).contains("--overview"));

    // Cost budget gate triggers exit code 2 when exceeded (including spaced arg before -d / flags).
    let gate = Command::new(env!("CARGO_BIN_EXE_agenttrace"))
        .args(["--max-cost-usd", "0.0001", "--demo", "--overview"])
        .output()
        .expect("run cost gate");
    assert_eq!(gate.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&gate.stderr).contains("total estimated cost"));

    // Secret exposure gate triggers exit code 2 without leaking the secret value,
    // both via `-d <dir>` and via positional `<file>` with `--overview`.
    let tmp = std::env::temp_dir().join(format!("agenttrace-secret-gate-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).expect("create temp dir");
    let fake_token = format!("{}{}", "ghp_", "9a8b7c6d5e4f3a2b1c0d9e8f7a6b5c4d3e2f");
    let leak_file = tmp.join("leak.jsonl");
    std::fs::write(
        &leak_file,
        format!(
            "{{\"role\":\"user\",\"content\":\"check\",\"timestamp\":\"2026-06-01T10:00:00Z\"}}\n{{\"role\":\"tool\",\"tool_call_id\":\"c1\",\"content\":\"leaked={fake_token}\",\"timestamp\":\"2026-06-01T10:00:01Z\"}}\n"
        ),
    )
    .expect("write secret fixture");
    let secret_gate = Command::new(env!("CARGO_BIN_EXE_agenttrace"))
        .args([
            "-d",
            tmp.to_str().unwrap(),
            "--overview",
            "--fail-on-secrets",
        ])
        .output()
        .expect("run secret gate");
    assert_eq!(secret_gate.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&secret_gate.stderr);
    let stdout = String::from_utf8_lossy(&secret_gate.stdout);
    assert!(stderr.contains("secret exposure"), "{stderr}");
    assert!(!stderr.contains(&fake_token));
    assert!(!stdout.contains(&fake_token));

    let positional_gate = Command::new(env!("CARGO_BIN_EXE_agenttrace"))
        .args([
            "--overview",
            "--fail-on-secrets",
            leak_file.to_str().unwrap(),
        ])
        .output()
        .expect("run positional overview secret gate");
    assert_eq!(positional_gate.status.code(), Some(2));
    let _ = std::fs::remove_dir_all(tmp);
}
