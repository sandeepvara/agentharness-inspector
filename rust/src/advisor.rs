//! Evidence-backed agent-rule suggestions (`agentharness advise`).

use crate::context_analysis::{
    AttributedToolCall, ContextAnalysis, LOW_CACHE_HIT_RATE, MIN_LLM_CALLS_FOR_REPLAY,
    SPIKE_SHARE_OF_GROWTH, THRASH_MIN_EDITS,
};
use crate::format::{fmt_commas, fmt_commas_f64_0, fmt_pct_0, fmt_pct_1};
use crate::inspect::{RepeatDetail, inspect_trace};
use crate::pricing::PricingTable;
use crate::trace::{Step, Trace, canonical_args};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

pub const ADVISE_REPLAY_RATIO: f64 = 0.80;
pub const ADVISE_PEAK_OVER_BASELINE: f64 = 3.0;
pub const SPIKE_MIN_JUMP_OVER_BASELINE: f64 = 1.0;
pub const RETRY_STREAK_MIN_FAILURES: usize = 2;

const READ_HINTS: &[&str] = &["read", "cat", "open", "view"];
const LOG_HINTS: &[&str] = &["log"];
const TEST_HINTS: &[&str] = &["test", "pytest", "jest", "spec"];

pub const CLEAN_MESSAGE: &str = "No rule changes are recommended based on this trace.";

#[derive(Debug, Clone, Serialize)]
pub struct FailureStreak {
    pub tool_name: String,
    pub failures: usize,
    pub step_indices: Vec<i64>,
    pub identical_arguments: bool,
    pub error_messages: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Recommendation {
    pub id: String,
    pub title: String,
    pub observed_problem: String,
    pub evidence: Vec<String>,
    pub suggested_change: String,
    pub expected_benefit: String,
    pub data: Value,
}

#[derive(Debug, Clone, Serialize)]
pub struct AdviceResult {
    pub trace: String,
    pub run_id: String,
    pub model: String,
    pub synthetic: bool,
    pub recommendations: Vec<Recommendation>,
    pub recommendation_count: usize,
    pub clean: bool,
    pub signals_checked: Vec<&'static str>,
    pub warnings: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
}

fn steps_join(ix: &[i64]) -> String {
    ix.iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

fn tools_label(tools: &[AttributedToolCall]) -> String {
    if tools.is_empty() {
        return "no tool call (model output or a user message)".to_string();
    }
    tools
        .iter()
        .map(|t| {
            let name = t.tool_name.as_deref().unwrap_or("");
            let fail = if t.status == "error" { " (failed)" } else { "" };
            format!("`{name}` at step {}{fail}", t.step_index)
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn spike_change(tools: &[AttributedToolCall], trace: &Trace) -> String {
    let names = tools
        .iter()
        .map(|t| t.tool_name.as_deref().unwrap_or("").to_lowercase())
        .collect::<Vec<_>>()
        .join(" ");

    let by_idx: HashMap<i64, &Step> = trace.steps.iter().map(|s| (s.index, s)).collect();
    let mut paths = Vec::new();
    for t in tools {
        if let Some(s) = by_idx.get(&t.step_index)
            && let Some(map) = s.tool_args.as_object()
        {
            for v in map.values() {
                if let Some(str_val) = v.as_str() {
                    paths.push(str_val.to_lowercase());
                }
            }
        }
    }

    if TEST_HINTS.iter().any(|h| names.contains(h)) {
        return "When running tests, run only the relevant test file or a quiet mode first, and keep only the failing test names and the key error lines from long test output instead of the full log.".to_string();
    }
    if READ_HINTS.iter().any(|h| names.contains(h))
        || names.contains("shell")
        || names.contains("bash")
    {
        if paths
            .iter()
            .any(|p| LOG_HINTS.iter().any(|h| p.contains(h)))
        {
            return "Do not read whole log files into context. Search them first (e.g. grep for the error), then read only the matching lines with a small surrounding range, or the last N lines.".to_string();
        }
        return "Read large files in targeted line ranges (offset/limit) around the code you need instead of loading the whole file, and avoid re-reading the same file in full.".to_string();
    }
    "Before a large tool output enters the context, filter, truncate or summarize it to the parts needed for the task.".to_string()
}

pub fn failure_streaks(trace: &Trace) -> Vec<FailureStreak> {
    let mut per_tool: BTreeMap<String, Vec<&Step>> = BTreeMap::new();
    for s in &trace.steps {
        if s.step_type == "tool_call" {
            per_tool
                .entry(s.tool_name.clone().unwrap_or_default())
                .or_default()
                .push(s);
        }
    }

    let mut streaks = Vec::new();
    for (name, calls) in per_tool {
        let mut cur: Vec<&Step> = Vec::new();
        let mut groups: Vec<Vec<&Step>> = Vec::new();
        for s in calls {
            if s.status == "error" {
                cur.push(s);
            } else if !cur.is_empty() {
                groups.push(std::mem::take(&mut cur));
            }
        }
        if !cur.is_empty() {
            groups.push(cur);
        }
        for g in groups {
            if g.len() >= RETRY_STREAK_MIN_FAILURES {
                let arg_set: HashSet<String> =
                    g.iter().map(|s| canonical_args(&s.tool_args)).collect();
                let step_indices = g.iter().map(|s| s.index).collect();
                let error_messages = g
                    .iter()
                    .filter_map(|s| s.error_message.clone().filter(|m| !m.is_empty()))
                    .collect();
                streaks.push(FailureStreak {
                    tool_name: name.clone(),
                    failures: g.len(),
                    step_indices,
                    identical_arguments: arg_set.len() == 1,
                    error_messages,
                });
            }
        }
    }
    streaks.sort_by_key(|x| x.step_indices[0]);
    streaks
}

fn tok_at(ca: &ContextAnalysis, step_index: i64) -> String {
    ca.input_tokens_by_llm_call
        .iter()
        .find(|x| x.step_index == step_index)
        .map_or_else(|| "?".to_string(), |x| fmt_commas(x.input_tokens))
}

pub fn build_advice(trace: &Trace, pricing: &PricingTable) -> AdviceResult {
    let r = inspect_trace(trace, pricing);
    let ca = &r.context_analysis;
    let n = ca.llm_calls;
    let baseline = ca.baseline_input_tokens;
    let mut recs = Vec::new();

    // 1. Large context jumps attributed to tool output
    for s in &ca.spikes.top {
        if s.share_of_total_growth >= SPIKE_SHARE_OF_GROWTH
            && s.llm_calls_after >= 1
            && baseline > 0
            && (s.jump_tokens as f64) >= SPIKE_MIN_JUMP_OVER_BASELINE * (baseline as f64)
        {
            recs.push(Recommendation {
                id: "large_tool_output".to_string(),
                title: "Keep large tool outputs out of the context".to_string(),
                observed_problem: format!(
                    "A single step added +{} input tokens ({} of all context growth) and that output stayed in context.",
                    fmt_commas(s.jump_tokens),
                    fmt_pct_0(s.share_of_total_growth)
                ),
                evidence: vec![
                    format!(
                        "Input tokens grew from {} at step {} to {} at step {} (+{}).",
                        tok_at(ca, s.from_step_index),
                        s.from_step_index,
                        tok_at(ca, s.to_step_index),
                        s.to_step_index,
                        fmt_commas(s.jump_tokens)
                    ),
                    format!(
                        "Tool call(s) between those LLM calls: {}.",
                        tools_label(&s.attributed_tool_calls)
                    ),
                    format!(
                        "The first prompt (baseline) was {} tokens, so this jump added at least one full baseline.",
                        fmt_commas(baseline)
                    ),
                    format!(
                        "Re-sent on the {} later LLM call(s): up to {} downstream replayed tokens.",
                        s.llm_calls_after,
                        fmt_commas(s.downstream_replay_cost)
                    ),
                ],
                suggested_change: spike_change(&s.attributed_tool_calls, trace),
                expected_benefit: format!(
                    "Removing most of that +{}-token output would avoid up to {} replayed input tokens on later turns of runs like this one.",
                    fmt_commas(s.jump_tokens),
                    fmt_commas(s.downstream_replay_cost)
                ),
                data: serde_json::to_value(s).unwrap_or(Value::Null),
            });
        }
    }

    // 2. High replay / uncompacted growth
    let rp = &ca.replay;
    let comp = &ca.compaction;
    if n >= MIN_LLM_CALLS_FOR_REPLAY
        && rp.replay_ratio > ADVISE_REPLAY_RATIO
        && baseline > 0
        && (ca.peak_input_tokens as f64) >= ADVISE_PEAK_OVER_BASELINE * (baseline as f64)
    {
        let sav = &ca.compaction_savings_estimate;
        let growth = if rp.fully_monotonic {
            format!(
                "Input tokens never dropped across all {n} LLM calls, so the history was never compacted."
            )
        } else {
            format!(
                "{} compaction event(s) dropped {} tokens, but the longest run without a drop was {} LLM calls.",
                comp.compaction_events,
                fmt_commas(comp.tokens_dropped),
                rp.longest_monotonic_run_llm_calls
            )
        };
        let mut benefit = format!(
            "About {} input tokens ({} of LLM input) could be saved if each call's context were capped at {} tokens",
            fmt_commas(sav.estimated_savings_tokens),
            fmt_pct_0(sav.estimated_savings_share_of_input),
            fmt_commas_f64_0(sav.cap_input_tokens)
        );
        if let Some(unc) = sav.estimated_uncached_savings_tokens {
            benefit.push_str(&format!("; about {} of them are uncached", fmt_commas(unc)));
        }
        benefit.push('.');
        recs.push(Recommendation {
            id: "context_replay".to_string(),
            title: "Compact or reset context before it keeps growing".to_string(),
            observed_problem: format!(
                "An estimated {} of all LLM input tokens were re-sent history.",
                fmt_pct_0(rp.replay_ratio)
            ),
            evidence: vec![
                format!(
                    "{} of {} LLM input tokens replayed (replay ratio {:.4}) over {n} LLM calls.",
                    fmt_commas(rp.replayed_input_tokens),
                    fmt_commas(ca.total_llm_input_tokens),
                    rp.replay_ratio
                ),
                growth,
                format!(
                    "Context grew from {} tokens on the first LLM call to a peak of {} at step {} ({:.1}x the baseline).",
                    fmt_commas(baseline),
                    fmt_commas(ca.peak_input_tokens),
                    ca.peak_step_index.unwrap_or(0),
                    ca.peak_input_tokens as f64 / baseline as f64
                ),
            ],
            suggested_change: format!(
                "When a subtask is finished (bug located, fix verified) or the context has grown past roughly {:.0}x the starting prompt, summarize what was learned (files, findings, decisions) and continue from that summary, or hand the subtask to a fresh context, instead of carrying every earlier tool output forward.",
                ADVISE_PEAK_OVER_BASELINE
            ),
            expected_benefit: benefit,
            data: json!({
                "replay": rp,
                "compaction_events": comp.compaction_events,
                "savings": sav,
            }),
        });
    }

    // 3. Repeated edits to the same file
    for f in &ca.edit_thrash.thrash_candidates {
        if f.edits >= THRASH_MIN_EDITS {
            recs.push(Recommendation {
                id: "repeated_file_edits".to_string(),
                title: format!("Plan before editing `{}` again", f.path),
                observed_problem: format!("`{}` was edited {} times in one run.", f.path, f.edits),
                evidence: vec![format!(
                    "Edit-like tool calls on `{}` at steps {}.",
                    f.path,
                    steps_join(&f.step_indices)
                )],
                suggested_change: format!(
                    "After `{}` has been edited twice without the check passing, stop editing, re-read the current file and the latest error output, and write down the root cause and planned change before making another edit. Do not undo and redo earlier edits without new evidence.",
                    f.path
                ),
                expected_benefit: "Fewer edit/test cycles on the same file, which means fewer turns and less replayed context. (Repeated edits can be normal iteration; review the edits to confirm oscillation.)".to_string(),
                data: serde_json::to_value(f).unwrap_or(Value::Null),
            });
        }
    }

    // 4. Exact duplicate tool calls
    let dups: Vec<&RepeatDetail> = r
        .repeated_tool_calls
        .details
        .iter()
        .filter(|d| d.category == "exact_duplicate")
        .collect();
    if !dups.is_empty() {
        let mut tool_names: BTreeSet<&str> = BTreeSet::new();
        for d in &dups {
            tool_names.insert(&d.tool_name);
        }
        let tools_total = r.steps.tool_calls;
        let tools_fmt = tool_names
            .iter()
            .map(|t| format!("`{t}`"))
            .collect::<Vec<_>>()
            .join(", ");
        recs.push(Recommendation {
            id: "duplicate_tool_calls".to_string(),
            title: "Reuse earlier tool results instead of repeating identical calls".to_string(),
            observed_problem: format!(
                "{} of {tools_total} tool calls repeated an identical earlier call that had succeeded, with no other tool call in between.",
                dups.len()
            ),
            evidence: dups
                .iter()
                .map(|d| {
                    format!(
                        "Step {}: `{}` repeated the identical call from step {}.",
                        d.step_index, d.tool_name, d.previous_step_index
                    )
                })
                .collect(),
            suggested_change: format!(
                "Before calling {tools_fmt}, check whether the same call with the same arguments already ran and nothing changed since; if so, reuse that earlier result."
            ),
            expected_benefit: format!(
                "Avoids {} redundant tool call(s) and the LLM turns and output tokens spent on them.",
                dups.len()
            ),
            data: serde_json::to_value(&dups).unwrap_or(Value::Null),
        });
    }

    // 5. Consecutive failures of the same tool
    for st in failure_streaks(trace) {
        let same = if st.identical_arguments {
            " with identical arguments"
        } else {
            ""
        };
        let mut msgs: Vec<String> = st
            .error_messages
            .iter()
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        msgs.truncate(3);
        let mut ev = vec![format!(
            "`{}` failed on {} consecutive calls of that tool{same}, at steps {}.",
            st.tool_name,
            st.failures,
            steps_join(&st.step_indices)
        )];
        if !msgs.is_empty() {
            let truncated = msgs
                .iter()
                .map(|m| m.chars().take(160).collect::<String>())
                .collect::<Vec<_>>()
                .join("; ");
            ev.push(format!("Error message(s): {truncated}."));
        }
        recs.push(Recommendation {
            id: "retry_loop".to_string(),
            title: format!("Stop and rethink after repeated `{}` failures", st.tool_name),
            observed_problem: format!(
                "`{}` failed {} times in a row before the approach changed or it succeeded.",
                st.tool_name, st.failures
            ),
            evidence: ev,
            suggested_change: format!(
                "If `{}` fails twice in a row, do not run it again unchanged: read the error, check the assumption behind the call (path, arguments, root cause), and change the approach or ask for clarification.",
                st.tool_name
            ),
            expected_benefit: "Avoids retry loops that spend turns and tokens without new information. A single retry after a transient error is still fine.".to_string(),
            data: serde_json::to_value(&st).unwrap_or(Value::Null),
        });
    }

    // 6. Low prompt-cache hit rate
    let cache = &ca.cache;
    if cache.reported
        && let Some(rate) = cache.cache_hit_rate
        && rate < LOW_CACHE_HIT_RATE
        && n >= MIN_LLM_CALLS_FOR_REPLAY
        && rp.replay_ratio >= 0.5
    {
        recs.push(Recommendation {
            id: "low_cache_hit_rate".to_string(),
            title: "Keep the prompt prefix stable so it can be cached".to_string(),
            observed_problem: format!(
                "Only {} of input tokens were served from the prompt cache, while most input was replayed context.",
                fmt_pct_0(rate)
            ),
            evidence: vec![
                format!(
                    "{} of {} input tokens cached ({}) across {} LLM calls reporting cache.",
                    fmt_commas(cache.cached_input_tokens.unwrap_or(0)),
                    fmt_commas(cache.input_tokens_on_reporting_calls.unwrap_or(0)),
                    fmt_pct_1(Some(rate)),
                    cache.llm_calls_reporting_cache
                ),
                format!(
                    "Replay ratio {:.4}: {} replayed input tokens.",
                    rp.replay_ratio,
                    fmt_commas(rp.replayed_input_tokens)
                ),
            ],
            suggested_change: "Keep the system prompt, tool definitions and instruction files unchanged and in the same order across turns (no timestamps, counters or reordered tools near the start), and append new information at the end.".to_string(),
            expected_benefit: "More of the replayed context can be billed at the cheaper cached-token rate and served faster.".to_string(),
            data: serde_json::to_value(cache).unwrap_or(Value::Null),
        });
    }

    let count = recs.len();
    AdviceResult {
        trace: trace.path.clone(),
        run_id: trace.run_id.clone(),
        model: trace.model.clone(),
        synthetic: trace.synthetic,
        recommendations: recs,
        recommendation_count: count,
        clean: count == 0,
        signals_checked: vec![
            "large_tool_output",
            "context_replay",
            "repeated_file_edits",
            "duplicate_tool_calls",
            "retry_loop",
            "low_cache_hit_rate",
        ],
        warnings: trace.warnings.clone(),
        target: None,
    }
}

fn header_note(a: &AdviceResult) -> String {
    let mut note = format!(
        "Generated by AgentHarness Inspector from `{}` (run `{}`, model `{}`).",
        a.trace, a.run_id, a.model
    );
    if a.synthetic {
        note.push_str(" NOTE: synthetic sample trace, not a real agent run.");
    }
    note
}

pub fn render(a: &AdviceResult, target: &str) -> Result<String, String> {
    let fname = match target {
        "agents-md" => "AGENTS.md",
        "claude-md" => "CLAUDE.md",
        "cursorrules" => ".cursorrules",
        "json" => "JSON",
        other => {
            return Err(format!(
                "unknown target '{other}'; choose from agents-md, claude-md, cursorrules, json"
            ));
        }
    };

    let recs = &a.recommendations;
    if target == "cursorrules" {
        let mut lines = vec![
            format!("# Suggested additions for {fname}"),
            format!("# {}", header_note(a)),
            "# Review before adding. Every suggestion below is backed by evidence from this trace."
                .to_string(),
        ];
        if recs.is_empty() {
            lines.push(String::new());
            lines.push(format!("# {CLEAN_MESSAGE}"));
            return Ok(lines.join("\n"));
        }
        for (i, rc) in recs.iter().enumerate() {
            lines.push(String::new());
            lines.push(format!("# {}. {}", i + 1, rc.title));
            lines.push(format!("- {}", rc.suggested_change));
            lines.push(format!("  # Observed problem: {}", rc.observed_problem));
            for (j, e) in rc.evidence.iter().enumerate() {
                let prefix = if j == 0 { "Evidence: " } else { "          " };
                lines.push(format!("  # {prefix}{e}"));
            }
            lines.push(format!("  # Expected benefit: {}", rc.expected_benefit));
        }
        return Ok(lines.join("\n"));
    }

    let mut lines = vec![
        format!("## Suggested rules for {fname} (AgentHarness Inspector)"),
        String::new(),
        header_note(a),
        "Review these suggestions before adding them. Each one is backed by evidence from this trace."
            .to_string(),
    ];
    if recs.is_empty() {
        lines.push(String::new());
        lines.push(CLEAN_MESSAGE.to_string());
        return Ok(lines.join("\n"));
    }
    for (i, rc) in recs.iter().enumerate() {
        lines.push(String::new());
        lines.push(format!("### {}. {}", i + 1, rc.title));
        lines.push(String::new());
        lines.push(format!("- **Observed problem:** {}", rc.observed_problem));
        lines.push("- **Supporting evidence:**".to_string());
        for e in &rc.evidence {
            lines.push(format!("  - {e}"));
        }
        lines.push(format!(
            "- **Suggested behavioral change:** {}",
            rc.suggested_change
        ));
        lines.push(format!("- **Expected benefit:** {}", rc.expected_benefit));
    }
    Ok(lines.join("\n"))
}
