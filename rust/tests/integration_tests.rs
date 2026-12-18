//! Comprehensive Rust unit & integration tests for AgentHarness Inspector v0.4.0.

use agentharness::advisor::{CLEAN_MESSAGE, build_advice, render as render_advice};
use agentharness::checker::{CliThresholds, resolve_thresholds, run_check};
use agentharness::context_analysis::analyze_context;
use agentharness::inspect::{inspect_trace, render_markdown, render_text};
use agentharness::pricing::{default_pricing, estimate_cost, load_pricing, lookup_price};
use agentharness::secrets_scan::{redact, scan_trace};
use agentharness::trace::{canonical_args, load_trace, parse_trace};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("rust crate sits under repo root")
        .to_path_buf()
}

fn example_trace(name: &str) -> PathBuf {
    repo_root().join("examples").join("traces").join(name)
}

fn bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_agentharness")
}

fn temp_file(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("agentharness_rust_tests_{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

// ------------------------------------------------------------ trace & JSONL

#[test]
fn test_load_all_example_traces() {
    for name in [
        "sample_coding_run.json",
        "sample_context_bloat.json",
        "sample_efficient_run.json",
        "sample_failing_tools.json",
    ] {
        let trace = load_trace(&example_trace(name)).expect(name);
        assert!(!trace.steps.is_empty());
        assert!(!trace.run_id.is_empty());
    }
}

#[test]
fn test_trace_validation_errors() {
    assert!(parse_trace(json!("not an object"), "x").is_err());
    assert!(parse_trace(json!({"run_id": "1", "model": "gpt-4o"}), "x").is_err());
    assert!(
        parse_trace(
            json!({"run_id": "1", "model": "gpt-4o", "steps": "bad"}),
            "x"
        )
        .is_err()
    );
    assert!(
        parse_trace(
            json!({"run_id": "1", "model": "gpt-4o", "steps": [{"type": "bogus"}]}),
            "x"
        )
        .is_err()
    );
    assert!(
        parse_trace(
            json!({"run_id": "1", "model": "gpt-4o", "steps": [{"type": "tool_call"}]}),
            "x"
        )
        .is_err()
    );
    assert!(
        parse_trace(
            json!({
                "run_id": "1",
                "model": "gpt-4o",
                "steps": [{"type": "llm_call", "input_tokens": 100, "cached_input_tokens": 200}]
            }),
            "x"
        )
        .is_err()
    );
    assert!(
        parse_trace(
            json!({
                "run_id": "1",
                "model": "gpt-4o",
                "started_at": "not-a-timestamp",
                "steps": []
            }),
            "x"
        )
        .is_err()
    );
}

#[test]
fn test_trace_warnings_and_timestamps() {
    let t = parse_trace(
        json!({
            "run_id": "r1",
            "model": "gpt-4o",
            "started_at": "2026-12-18T10:00:00Z",
            "ended_at": "2026-12-18T10:00:05.500Z",
            "steps": [
                {"index": 0, "type": "llm_call"},
                {"index": 1, "type": "tool_call", "tool_name": "read_file", "cached_input_tokens": 10}
            ]
        }),
        "mem",
    )
    .unwrap();
    assert_eq!(t.ended_at_ms.unwrap() - t.started_at_ms.unwrap(), 5500);
    assert!(t.warnings.iter().any(|w| w.contains("schema_version")));
    assert!(t.warnings.iter().any(|w| w.contains("no token counts")));
    assert!(t.warnings.iter().any(|w| w.contains("cached_input_tokens")));
    assert_eq!(t.steps[1].cached_input_tokens, None);
}

#[test]
fn test_streaming_jsonl_loading() {
    let p = temp_file("stream_test.jsonl");
    let lines = [
        json!({"schema_version": "1.0", "run_id": "jsonl-1", "model": "claude-sonnet-4-5", "provider": "anthropic"}).to_string(),
        json!({"index": 0, "type": "llm_call", "input_tokens": 1000, "output_tokens": 100, "latency_ms": 200}).to_string(),
        json!({"index": 1, "type": "tool_call", "tool_name": "read_file", "tool_args": {"path": "a.py"}, "latency_ms": 15}).to_string(),
        json!({"index": 2, "type": "llm_call", "input_tokens": 2500, "output_tokens": 120, "latency_ms": 300}).to_string(),
    ];
    fs::write(&p, lines.join("\n") + "\n").unwrap();

    let trace = load_trace(&p).unwrap();
    assert_eq!(trace.run_id, "jsonl-1");
    assert_eq!(trace.steps.len(), 3);
    assert_eq!(trace.steps[2].input_tokens, Some(2500));

    let res = inspect_trace(&trace, &default_pricing());
    assert_eq!(res.tokens.input, 3500);
    assert_eq!(res.tokens.output, 220);
    fs::remove_file(&p).ok();
}

#[test]
fn test_streaming_jsonl_malformed_line_errors() {
    let p = temp_file("bad_stream.jsonl");
    fs::write(
        &p,
        "{\"run_id\": \"j1\", \"model\": \"gpt-4o\"}\n{not valid json\n",
    )
    .unwrap();
    let err = load_trace(&p).unwrap_err().to_string();
    assert!(err.contains("line 2"), "unexpected error: {err}");
    fs::remove_file(&p).ok();
}

#[test]
fn test_canonical_args_ignores_key_order() {
    let a = json!({"b": 1, "a": {"y": 2, "x": 3}});
    let b = json!({"a": {"x": 3, "y": 2}, "b": 1});
    assert_eq!(canonical_args(&a), canonical_args(&b));
}

// ------------------------------------------------------------ pricing

#[test]
fn test_pricing_lookup_and_unknown_never_zero() {
    let table = default_pricing();
    let (p, key) = lookup_price("claude-sonnet-4-5-20250929", Some("anthropic"), &table);
    assert!(p.is_some());
    assert_eq!(key.as_deref(), Some("claude-sonnet-4-5"));

    let (local_p, local_key) = lookup_price("llama3.2", Some("ollama"), &table);
    assert_eq!(local_p.unwrap().input, 0.0);
    assert_eq!(local_key.as_deref(), Some("ollama/*"));

    let (unk_p, unk_key) = lookup_price("brand-new-model-99", Some("acme"), &table);
    assert!(unk_p.is_none());
    assert!(unk_key.is_none());
    assert!(estimate_cost(10_000, 1_000, "brand-new-model-99", Some("acme"), &table).is_none());
}

#[test]
fn test_custom_pricing_override() {
    let p = temp_file("custom_pricing.json");
    fs::write(
        &p,
        r#"{"brand-new-model-99": {"input": 2.0, "output": 8.0}}"#,
    )
    .unwrap();
    let table = load_pricing(Some(&p)).unwrap();
    let cost = estimate_cost(500_000, 250_000, "brand-new-model-99", Some("acme"), &table).unwrap();
    assert!((cost - 3.0).abs() < 1e-9);
    fs::remove_file(&p).ok();
}

// ------------------------------------------------------------ secrets scan

#[test]
fn test_secrets_scan_detects_and_redacts_without_leaking() {
    let fake_openai = "sk-proj-ABCDEF1234567890abcdef123456";
    let fake_gh = "ghp_1234567890abcdefghijklmnop";
    let fake_aws = "AKIAIOSFODNN7EXAMPLE";
    let trace = parse_trace(
        json!({
            "schema_version": "1.0",
            "run_id": "sec-1",
            "model": "gpt-4o",
            "notes": format!("key={fake_openai}"),
            "steps": [
                {"index": 0, "type": "tool_call", "tool_name": "shell", "tool_args": {"cmd": format!("echo {fake_gh} {fake_aws}")}}
            ]
        }),
        "mem",
    )
    .unwrap();

    let findings = scan_trace(&trace);
    assert_eq!(findings.len(), 3);
    for f in &findings {
        assert!(!f.redacted.contains(fake_openai));
        assert!(!f.redacted.contains(fake_gh));
        assert!(!f.redacted.contains(fake_aws));
        assert!(f.redacted.contains("[redacted,"));
    }
    assert!(redact(fake_openai).starts_with("sk-p***[redacted,"));
}

// ------------------------------------------------------------ context & inspect

#[test]
fn test_context_analysis_and_compaction() {
    let trace = parse_trace(
        json!({
            "schema_version": "1.0",
            "run_id": "comp-1",
            "model": "claude-sonnet-4-5",
            "steps": [
                {"index": 0, "type": "llm_call", "input_tokens": 1000, "output_tokens": 50, "cached_input_tokens": 500},
                {"index": 1, "type": "tool_call", "tool_name": "read_file", "tool_args": {"path": "big.log"}},
                {"index": 2, "type": "llm_call", "input_tokens": 5000, "output_tokens": 50, "cached_input_tokens": 1000},
                {"index": 3, "type": "llm_call", "input_tokens": 2000, "output_tokens": 50, "cached_input_tokens": 1500}
            ]
        }),
        "mem",
    )
    .unwrap();

    let ca = analyze_context(&trace);
    assert_eq!(ca.compaction.compaction_events, 1);
    assert_eq!(ca.compaction.tokens_dropped, 3000);
    assert!(!ca.replay.fully_monotonic);
    assert!(ca.cache.reported);
    assert_eq!(ca.cache.cached_input_tokens, Some(3000));
}

#[test]
fn test_inspect_renders_text_and_markdown() {
    let trace = load_trace(&example_trace("sample_context_bloat.json")).unwrap();
    let res = inspect_trace(&trace, &default_pricing());
    let txt = render_text(&res);
    let md = render_markdown(&res);
    assert!(txt.contains("AgentHarness Inspector - trace report"));
    assert!(txt.contains("Context replay and memory efficiency"));
    assert!(md.contains("# AgentHarness Inspector:"));
    assert!(md.contains("## Context replay and memory efficiency"));
}

// ------------------------------------------------------------ check

#[test]
fn test_check_unknown_pricing_fails_max_cost() {
    let trace = parse_trace(
        json!({
            "schema_version": "1.0",
            "run_id": "unk-1",
            "model": "mystery-model-xyz",
            "provider": "mystery",
            "steps": [
                {"index": 0, "type": "llm_call", "input_tokens": 500, "output_tokens": 100}
            ]
        }),
        "mem",
    )
    .unwrap();
    let cli = CliThresholds {
        max_cost: Some(5.0),
        ..Default::default()
    };
    let (thresholds, policy) = resolve_thresholds(&cli, None).unwrap();
    let res = run_check(&trace, &thresholds, &policy, &default_pricing()).unwrap();
    assert!(!res.passed);
    assert_eq!(res.exit_code, 1);
    assert_eq!(res.pricing_status, "unknown");
    assert_eq!(res.checks[0].status, "cost_unknown");
}

#[test]
fn test_check_missing_cache_fails_min_cache_hit_rate() {
    let trace = load_trace(&example_trace("sample_efficient_run.json")).unwrap();
    let cli = CliThresholds {
        min_cache_hit_rate: Some(0.5),
        ..Default::default()
    };
    let (thresholds, policy) = resolve_thresholds(&cli, None).unwrap();
    let res = run_check(&trace, &thresholds, &policy, &default_pricing()).unwrap();
    assert!(!res.passed);
    assert_eq!(res.exit_code, 1);
    assert_eq!(res.checks[0].status, "cache_not_reported");
}

#[test]
fn test_check_config_wrapper_and_cli_override() {
    let cfg = temp_file("check_cfg.json");
    fs::write(
        &cfg,
        r#"{"thresholds": {"max_cost": 0.01, "max_duplicate_calls": 0}}"#,
    )
    .unwrap();
    let cli = CliThresholds {
        max_cost: Some(10.0),
        ..Default::default()
    };
    let (thresholds, policy) = resolve_thresholds(&cli, Some(&cfg)).unwrap();
    assert_eq!(policy, "configured");
    assert_eq!(thresholds.len(), 2);
    assert_eq!(thresholds[0], ("max_cost".to_string(), 10.0));
    assert_eq!(thresholds[1], ("max_duplicate_calls".to_string(), 0.0));
    fs::remove_file(&cfg).ok();
}

// ------------------------------------------------------------ advise

#[test]
fn test_advise_clean_trace_has_no_filler() {
    let trace = load_trace(&example_trace("sample_efficient_run.json")).unwrap();
    let adv = build_advice(&trace, &default_pricing());
    assert!(adv.clean);
    assert_eq!(adv.recommendation_count, 0);
    for target in ["agents-md", "claude-md", "cursorrules"] {
        let rendered = render_advice(&adv, target).unwrap();
        assert!(rendered.contains(CLEAN_MESSAGE), "target={target}");
    }
}

#[test]
fn test_advise_bloated_trace_triggers_evidence_backed_rules() {
    let trace = load_trace(&example_trace("sample_context_bloat.json")).unwrap();
    let adv = build_advice(&trace, &default_pricing());
    assert!(!adv.clean);
    let ids: Vec<&str> = adv.recommendations.iter().map(|r| r.id.as_str()).collect();
    assert!(ids.contains(&"large_tool_output"));
    assert!(ids.contains(&"context_replay"));
    assert!(ids.contains(&"repeated_file_edits"));
    assert!(ids.contains(&"low_cache_hit_rate"));
    for rc in &adv.recommendations {
        assert!(!rc.observed_problem.is_empty());
        assert!(!rc.evidence.is_empty());
        assert!(!rc.suggested_change.is_empty());
        assert!(!rc.expected_benefit.is_empty());
    }
}

// ------------------------------------------------------------ CLI e2e

#[test]
fn test_cli_check_exit_codes() {
    let pass = Command::new(bin_path())
        .args([
            "check",
            example_trace("sample_efficient_run.json").to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(pass.status.code(), Some(0));

    let fail = Command::new(bin_path())
        .args([
            "check",
            example_trace("sample_context_bloat.json").to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(fail.status.code(), Some(1));
    let parsed: Value = serde_json::from_slice(&fail.stdout).unwrap();
    assert_eq!(parsed["passed"], json!(false));

    let bad = Command::new(bin_path())
        .args([
            "check",
            example_trace("sample_efficient_run.json").to_str().unwrap(),
            "--max-replay-ratio",
            "1.5",
        ])
        .output()
        .unwrap();
    assert_eq!(bad.status.code(), Some(2));
}

#[test]
fn test_cli_advise_refuses_overwrite() {
    let existing = temp_file("do_not_overwrite.md");
    fs::write(&existing, "ORIGINAL CONTENT").unwrap();

    let out = Command::new(bin_path())
        .args([
            "advise",
            example_trace("sample_context_bloat.json").to_str().unwrap(),
            "--output",
            existing.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(fs::read_to_string(&existing).unwrap(), "ORIGINAL CONTENT");
    fs::remove_file(&existing).ok();

    let fresh = temp_file("fresh_advice_out.md");
    let _ = fs::remove_file(&fresh);
    let ok = Command::new(bin_path())
        .args([
            "advise",
            example_trace("sample_context_bloat.json").to_str().unwrap(),
            "--target",
            "claude-md",
            "--output",
            fresh.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(ok.status.code(), Some(0));
    let body = fs::read_to_string(&fresh).unwrap();
    assert!(body.contains("CLAUDE.md"));
    fs::remove_file(&fresh).ok();
}

#[test]
fn test_cli_malformed_trace_exits_2() {
    let bad = temp_file("malformed.json");
    fs::write(&bad, "{not valid json").unwrap();
    for sub in ["inspect", "check", "advise"] {
        let out = Command::new(bin_path())
            .args([sub, bad.to_str().unwrap()])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "subcommand={sub}");
    }
    fs::remove_file(&bad).ok();
}
