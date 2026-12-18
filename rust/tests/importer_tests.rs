//! Integration tests for native Claude Code and OpenAI Codex log importers.

use agentharness::importers::{ImportSource, import_file};
use agentharness::trace::parse_trace;
use serde_json::Value;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("rust/ parent is repo root")
        .to_path_buf()
}

fn bin_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_agentharness"))
}

fn import_fixture(name: &str) -> PathBuf {
    repo_root().join("examples").join("imports").join(name)
}

#[test]
fn claude_code_deduplicates_streaming_usage_and_maps_cache_tokens() {
    let out = import_file(
        &import_fixture("claude_code_session.jsonl"),
        ImportSource::Auto,
    )
    .expect("claude code import should succeed");
    assert_eq!(out.source, "claude-code");
    assert_eq!(out.skipped_lines, 0);

    let trace =
        parse_trace(out.trace_json.clone(), "imported-claude").expect("valid normalized trace");
    assert_eq!(trace.run_id, "claude-sess-demo-001");
    assert_eq!(trace.model, "claude-sonnet-4-5");
    assert_eq!(trace.provider, "anthropic");

    // 5 unique LLM turns (msg_01A chunks deduplicated into 1!)
    let llm_steps: Vec<_> = trace
        .steps
        .iter()
        .filter(|s| s.step_type == "llm_call")
        .collect();
    assert_eq!(
        llm_steps.len(),
        5,
        "msg_01A streaming chunks must not double-count"
    );

    // msg_01A: raw_input=1200 + cache_read=4000 + cache_creation=300 = 5500; output=max(15,80)=80
    assert_eq!(llm_steps[0].input_tokens, Some(5500));
    assert_eq!(llm_steps[0].cached_input_tokens, Some(4000));
    assert_eq!(llm_steps[0].output_tokens, Some(80));

    // Privacy-first guarantee: raw prompts, assistant prose, file body, diffs, and raw secrets must NOT appear
    let serialized = serde_json::to_string(&out.trace_json).unwrap();
    for forbidden in [
        "RAW_USER_PROMPT_SECRET_DO_NOT_LEAK",
        "RAW_ASSISTANT_PROSE_DO_NOT_LEAK",
        "RAW_FILE_BODY_DO_NOT_LEAK",
        "SECRET_DIFF_1",
        "sk-proj-TestFakeKey1234567890abcdef",
        "/Users/alice/",
        "secret_val",
    ] {
        assert!(
            !serialized.contains(forbidden),
            "normalized trace leaked sensitive string: {forbidden}"
        );
    }

    // Secret warning was captured in redacted form
    assert!(
        !out.secret_findings.is_empty(),
        "synthetic API key in raw tool_result must produce a redacted warning"
    );
    assert!(
        out.warnings
            .iter()
            .any(|w| w.contains("openai_or_anthropic_api_key")
                && !w.contains("TestFakeKey1234567890")),
        "warning must be redacted"
    );

    // Home directory stripped from file paths, relative path preserved
    assert!(serialized.contains("~/repo/src/auth.py"));
}

#[test]
fn codex_rollout_prevents_cumulative_double_counting_and_preserves_privacy() {
    let out = import_file(
        &import_fixture("codex_rollout_session.jsonl"),
        ImportSource::Auto,
    )
    .expect("codex rollout import should succeed");
    assert_eq!(out.source, "codex");

    let trace =
        parse_trace(out.trace_json.clone(), "imported-codex").expect("valid normalized trace");
    assert_eq!(trace.run_id, "codex-rollout-demo-001");
    assert_eq!(trace.model, "gpt-5");
    assert_eq!(trace.provider, "openai");

    // Only 2 LLM turns (duplicate snapshot skipped; turn 2 computed via delta from cumulative total)
    let llm_steps: Vec<_> = trace
        .steps
        .iter()
        .filter(|s| s.step_type == "llm_call")
        .collect();
    assert_eq!(
        llm_steps.len(),
        2,
        "duplicate token_count snapshot must be skipped"
    );
    assert_eq!(llm_steps[0].input_tokens, Some(3000));
    assert_eq!(llm_steps[0].cached_input_tokens, Some(1000));
    assert_eq!(llm_steps[0].output_tokens, Some(120));

    // Turn 2 delta: 7500 - 3000 = 4500 input, 3500 - 1000 = 2500 cached, 300 - 120 = 180 output
    assert_eq!(llm_steps[1].input_tokens, Some(4500));
    assert_eq!(llm_steps[1].cached_input_tokens, Some(2500));
    assert_eq!(llm_steps[1].output_tokens, Some(180));

    // Tool status: first shell_command failed (exit_code 1), retry succeeded (exit_code 0)
    let tool_steps: Vec<_> = trace
        .steps
        .iter()
        .filter(|s| s.step_type == "tool_call")
        .collect();
    assert_eq!(tool_steps.len(), 3);
    assert_eq!(tool_steps[0].status, "error");
    assert_eq!(tool_steps[1].tool_name.as_deref(), Some("apply_patch"));
    assert_eq!(tool_steps[1].status, "ok");
    assert_eq!(tool_steps[2].status, "ok");

    // Privacy-first guarantee
    let serialized = serde_json::to_string(&out.trace_json).unwrap();
    for forbidden in [
        "CODEX_RAW_PROMPT_DO_NOT_LEAK",
        "CODEX_RAW_OUTPUT_DO_NOT_LEAK",
        "PRIVATE_PATCH_LINE",
        "sk-proj-FakeCodexKey9876543210xyz",
    ] {
        assert!(
            !serialized.contains(forbidden),
            "normalized codex trace leaked sensitive string: {forbidden}"
        );
    }
    assert!(!out.secret_findings.is_empty());
}

#[test]
fn codex_exec_json_imports_and_never_fabricates_missing_usage() {
    let out = import_file(
        &import_fixture("codex_exec_session.jsonl"),
        ImportSource::Auto,
    )
    .expect("codex exec import should succeed");
    assert_eq!(out.source, "codex");

    let trace =
        parse_trace(out.trace_json.clone(), "imported-exec").expect("valid normalized trace");
    assert_eq!(trace.run_id, "codex-exec-demo-001");
    assert_eq!(trace.model, "gpt-5-mini");

    let llm_steps: Vec<_> = trace
        .steps
        .iter()
        .filter(|s| s.step_type == "llm_call")
        .collect();
    assert_eq!(llm_steps.len(), 2);
    assert_eq!(llm_steps[0].input_tokens, Some(4200));
    assert_eq!(llm_steps[0].cached_input_tokens, Some(1200));
    assert_eq!(llm_steps[0].output_tokens, Some(210));
    // Turn 2 had no usage field -> must remain None (not fabricated as Some(0))
    assert_eq!(llm_steps[1].input_tokens, None);
    assert_eq!(llm_steps[1].output_tokens, None);

    let serialized = serde_json::to_string(&out.trace_json).unwrap();
    assert!(!serialized.contains("EXEC_RAW_OUTPUT_DO_NOT_LEAK"));
    assert!(!serialized.contains("EXEC_RAW_PROSE_DO_NOT_LEAK"));
    assert!(!serialized.contains("/Users/dev/"));
}

#[test]
fn malformed_jsonl_recovers_gracefully_with_warnings() {
    let out = import_file(
        &import_fixture("malformed_claude_session.jsonl"),
        ImportSource::ClaudeCode,
    )
    .expect("malformed jsonl should recover valid lines");

    assert_eq!(out.skipped_lines, 2);
    assert!(out.warnings.iter().any(|w| w.contains("line 2")));
    assert!(out.warnings.iter().any(|w| w.contains("line 3")));

    let trace = parse_trace(out.trace_json, "malformed").expect("valid normalized trace");
    let llm_steps: Vec<_> = trace
        .steps
        .iter()
        .filter(|s| s.step_type == "llm_call")
        .collect();
    assert_eq!(llm_steps.len(), 2);
    // First assistant turn had no usage -> never fabricated
    assert_eq!(llm_steps[0].input_tokens, None);
    assert_eq!(llm_steps[0].output_tokens, None);
    // Second assistant turn had usage
    assert_eq!(llm_steps[1].input_tokens, Some(500));
    assert_eq!(llm_steps[1].output_tokens, Some(40));
}

#[test]
fn json_array_input_and_unknown_format_error_handling() {
    let tmp = std::env::temp_dir().join(format!(
        "agentharness_import_json_{}.json",
        std::process::id()
    ));
    let arr_json = serde_json::json!([
        {
            "type": "assistant",
            "sessionId": "json-arr-01",
            "timestamp": "2026-12-18T14:00:00Z",
            "message": {
                "id": "m1",
                "role": "assistant",
                "model": "claude-haiku-4-5",
                "usage": { "input_tokens": 100, "output_tokens": 20 },
                "content": [{ "type": "text", "text": "PRIVATE_JSON_PROSE" }]
            }
        }
    ]);
    fs::write(&tmp, serde_json::to_string_pretty(&arr_json).unwrap()).unwrap();
    let out = import_file(&tmp, ImportSource::Auto).expect("json array import should succeed");
    assert_eq!(out.source, "claude-code");
    assert!(
        !serde_json::to_string(&out.trace_json)
            .unwrap()
            .contains("PRIVATE_JSON_PROSE")
    );
    let _ = fs::remove_file(&tmp);

    // Unknown format returns clear error
    let unknown_tmp = std::env::temp_dir().join(format!(
        "agentharness_import_unknown_{}.json",
        std::process::id()
    ));
    fs::write(&unknown_tmp, r#"{"hello": "world", "count": 42}"#).unwrap();
    let err = import_file(&unknown_tmp, ImportSource::Auto).unwrap_err();
    assert!(err.to_string().contains("auto-detect"));
    let _ = fs::remove_file(&unknown_tmp);
}

#[test]
fn cli_end_to_end_import_into_inspect_check_advise_and_overwrite_protection() {
    let tmp_out = std::env::temp_dir().join(format!(
        "agentharness_e2e_imported_{}.json",
        std::process::id()
    ));
    let _ = fs::remove_file(&tmp_out);

    // 1. Import Claude Code fixture to --output file
    let imp = Command::new(bin_path())
        .args([
            "import",
            "--source",
            "auto",
            import_fixture("claude_code_session.jsonl")
                .to_str()
                .unwrap(),
            "--output",
            tmp_out.to_str().unwrap(),
        ])
        .output()
        .expect("run import");
    assert_eq!(
        imp.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&imp.stderr)
    );
    assert!(tmp_out.exists());

    // 2. Overwrite protection: running again with same --output must fail with exit 2
    let imp_overwrite = Command::new(bin_path())
        .args([
            "import",
            "--source",
            "claude-code",
            import_fixture("claude_code_session.jsonl")
                .to_str()
                .unwrap(),
            "--output",
            tmp_out.to_str().unwrap(),
        ])
        .output()
        .expect("run import overwrite");
    assert_eq!(imp_overwrite.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&imp_overwrite.stderr).contains("refusing to overwrite"));

    // 3. Stdout mode emits valid JSON on stdout while warnings go to stderr
    let imp_stdout = Command::new(bin_path())
        .args([
            "import",
            import_fixture("codex_rollout_session.jsonl")
                .to_str()
                .unwrap(),
        ])
        .output()
        .expect("run import stdout");
    assert_eq!(imp_stdout.status.code(), Some(0));
    let parsed_stdout: Value =
        serde_json::from_slice(&imp_stdout.stdout).expect("stdout must be valid JSON");
    assert_eq!(parsed_stdout["run_id"], "codex-rollout-demo-001");
    assert!(String::from_utf8_lossy(&imp_stdout.stderr).contains("warning:"));

    // 4. Feed imported Claude Code trace into inspect --format json
    let insp = Command::new(bin_path())
        .args(["inspect", tmp_out.to_str().unwrap(), "--format", "json"])
        .output()
        .expect("run inspect");
    assert_eq!(insp.status.code(), Some(0));
    let insp_json: Value = serde_json::from_slice(&insp.stdout).expect("valid inspect json");
    assert_eq!(insp_json["run_id"], "claude-sess-demo-001");
    assert_eq!(
        insp_json["repeated_tool_calls"]["by_category"]["exact_duplicate"],
        1
    );
    assert_eq!(
        insp_json["repeated_tool_calls"]["by_category"]["retry_after_error"],
        1
    );
    assert_eq!(
        insp_json["sensitive_findings"].as_array().unwrap().len(),
        0,
        "normalized trace must not retain raw secrets"
    );

    // 5. Feed imported trace into check (exit 1 when max-duplicate-calls 0, exit 0 when relaxed)
    let chk_fail = Command::new(bin_path())
        .args([
            "check",
            tmp_out.to_str().unwrap(),
            "--max-duplicate-calls",
            "0",
            "--json",
        ])
        .output()
        .expect("run check fail");
    assert_eq!(chk_fail.status.code(), Some(1));

    let chk_pass = Command::new(bin_path())
        .args([
            "check",
            tmp_out.to_str().unwrap(),
            "--max-cost",
            "1.00",
            "--max-duplicate-calls",
            "2",
            "--max-replay-ratio",
            "0.99",
            "--max-retries",
            "2",
            "--max-file-edits",
            "5",
        ])
        .output()
        .expect("run check pass");
    assert_eq!(chk_pass.status.code(), Some(0));

    // 6. Feed imported trace into advise
    let adv = Command::new(bin_path())
        .args(["advise", tmp_out.to_str().unwrap(), "--target", "agents-md"])
        .output()
        .expect("run advise");
    assert_eq!(adv.status.code(), Some(0));
    let adv_out = String::from_utf8_lossy(&adv.stdout);
    assert!(adv_out.contains("src/auth.py") || adv_out.contains("Read"));

    let _ = fs::remove_file(&tmp_out);
}

#[test]
fn cli_import_returns_exit_2_on_missing_empty_or_unknown_files() {
    let missing = Command::new(bin_path())
        .args(["import", "/nonexistent/path/to/log.jsonl"])
        .output()
        .expect("run import missing");
    assert_eq!(missing.status.code(), Some(2));

    let empty_tmp = std::env::temp_dir().join(format!(
        "agentharness_import_empty_{}.jsonl",
        std::process::id()
    ));
    fs::write(
        &empty_tmp, "   

",
    )
    .unwrap();
    let empty_res = Command::new(bin_path())
        .args(["import", empty_tmp.to_str().unwrap()])
        .output()
        .expect("run import empty");
    assert_eq!(empty_res.status.code(), Some(2));
    let _ = fs::remove_file(&empty_tmp);

    let unknown_tmp = std::env::temp_dir().join(format!(
        "agentharness_import_cli_unknown_{}.json",
        std::process::id()
    ));
    fs::write(&unknown_tmp, r#"{"foo":"bar"}"#).unwrap();
    let unk_res = Command::new(bin_path())
        .args(["import", "--source", "auto", unknown_tmp.to_str().unwrap()])
        .output()
        .expect("run import unknown");
    assert_eq!(unk_res.status.code(), Some(2));
    let _ = fs::remove_file(&unknown_tmp);
}

#[test]
fn privacy_sanitization_strips_home_dirs_and_shell_secrets() {
    use agentharness::importers::privacy::{extract_shell_executable, sanitize_path};

    assert_eq!(
        sanitize_path("/Users/alice/work/src/main.rs"),
        "~/work/src/main.rs"
    );
    assert_eq!(
        sanitize_path("/home/bob/project/app.py"),
        "~/project/app.py"
    );
    assert_eq!(
        sanitize_path(r"C:\Users\carol\repo\lib.rs"),
        "~/repo/lib.rs"
    );
    assert_eq!(sanitize_path("src/relative.rs"), "src/relative.rs");

    assert_eq!(
        extract_shell_executable("OPENAI_API_KEY=sk-1234567890abcdef123456 pytest -k auth"),
        Some("pytest".to_string())
    );
    assert_eq!(
        extract_shell_executable("/usr/local/bin/cargo test --release"),
        Some("cargo".to_string())
    );
}
