//! Metrics, recommendations, and rendering for `agentharness inspect`.

use crate::context_analysis::{
    AttributedToolCall, ContextAnalysis, analyze_context, context_recommendations,
};
use crate::format::{
    fmt_commas, fmt_cost, fmt_ms, fmt_pct_0, fmt_pct_1, fmt_py_float, ratio_4, round_n,
};
use crate::pricing::{ModelPrice, PRICING_NOTE, PricingTable, estimate_cost, lookup_price};
use crate::secrets_scan::{SecretFinding, scan_trace, warning_lines};
use crate::trace::{Trace, canonical_args};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};

pub const REPEAT_CATEGORIES: &[&str] = &[
    "exact_duplicate",
    "retry_after_error",
    "iterative_exploration",
];

fn category_meaning() -> BTreeMap<&'static str, &'static str> {
    let mut m = BTreeMap::new();
    m.insert("exact_duplicate", "same tool and identical arguments repeated after a successful identical call, with no other tool call in between (likely wasted)");
    m.insert("retry_after_error", "same tool called again after its previous call failed (usually a legitimate retry, but repeated failures point to a tool or argument problem)");
    m.insert("iterative_exploration", "same tool called again with different arguments, or repeated after other tool calls changed state (usually legitimate work)");
    m
}

#[derive(Debug, Clone, Serialize)]
pub struct RepeatDetail {
    pub step_index: i64,
    pub tool_name: String,
    pub category: String,
    pub previous_step_index: i64,
    pub intervening_tool_calls: usize,
    pub status: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct StepsSummary {
    pub total: usize,
    pub llm_calls: usize,
    pub tool_calls: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct TokensSummary {
    pub input: u64,
    pub output: u64,
    pub total: u64,
    pub avg_input_per_llm_call: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct TimeSummary {
    pub total_ms: f64,
    pub total_source: String,
    pub sum_step_latency_ms: f64,
    pub avg_step_latency_ms: f64,
    pub avg_llm_latency_ms: f64,
    pub avg_tool_latency_ms: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ToolCallStats {
    pub calls: usize,
    pub failures: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct ToolErrorDetail {
    pub step_index: i64,
    pub tool_name: Option<String>,
    pub error_message: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ToolFailuresSummary {
    pub count: usize,
    pub rate: f64,
    pub by_tool: BTreeMap<String, ToolCallStats>,
    pub errors: Vec<ToolErrorDetail>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RepeatedToolCallsSummary {
    pub count: usize,
    pub by_category: BTreeMap<String, usize>,
    pub exact_duplicates_by_tool: BTreeMap<String, usize>,
    pub details: Vec<RepeatDetail>,
    pub category_meaning: BTreeMap<&'static str, &'static str>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CostSummary {
    pub estimated_usd: Option<f64>,
    pub pricing_key: Option<String>,
    pub price_per_1m: Option<ModelPrice>,
    pub note: &'static str,
    pub status: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ContextGrowthSummary {
    pub first_llm_input_tokens: u64,
    pub largest_llm_input_tokens: u64,
    pub largest_llm_step_index: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct InspectResult {
    pub trace_file: String,
    pub schema_version: String,
    pub run_id: String,
    pub model: String,
    pub provider: String,
    pub task: Option<String>,
    pub synthetic: bool,
    pub steps: StepsSummary,
    pub tokens: TokensSummary,
    pub time: TimeSummary,
    pub tool_failures: ToolFailuresSummary,
    pub llm_errors: usize,
    pub repeated_tool_calls: RepeatedToolCallsSummary,
    pub cost: CostSummary,
    pub context_growth: ContextGrowthSummary,
    pub warnings: Vec<String>,
    pub sensitive_findings: Vec<SecretFinding>,
    pub context_analysis: ContextAnalysis,
    pub recommendations: Vec<String>,
}

pub fn analyze_repetitions(trace: &Trace) -> Vec<RepeatDetail> {
    let mut last_same_tool: HashMap<String, (usize, usize)> = HashMap::new();
    let mut last_identical: HashMap<(String, String), (usize, usize)> = HashMap::new();
    let mut repeats = Vec::new();
    let mut tool_seq: usize = 0;

    for (pos, step) in trace.steps.iter().enumerate() {
        if step.step_type != "tool_call" {
            continue;
        }
        let seq = tool_seq;
        tool_seq += 1;
        let name = step.tool_name.clone().unwrap_or_default();
        let key = (name.clone(), canonical_args(&step.tool_args));
        if let Some(&(prev_pos, prev_seq)) = last_same_tool.get(&name) {
            let prev_step = &trace.steps[prev_pos];
            let ident = last_identical.get(&key).copied();
            let category = if prev_step.status == "error" {
                "retry_after_error"
            } else if let Some((ip, iseq)) = ident
                && trace.steps[ip].status == "ok"
                && seq - iseq == 1
            {
                "exact_duplicate"
            } else {
                "iterative_exploration"
            };
            repeats.push(RepeatDetail {
                step_index: step.index,
                tool_name: name.clone(),
                category: category.to_string(),
                previous_step_index: prev_step.index,
                intervening_tool_calls: seq - prev_seq - 1,
                status: step.status.clone(),
            });
        }
        last_same_tool.insert(name, (pos, seq));
        last_identical.insert(key, (pos, seq));
    }
    repeats
}

pub fn inspect_trace(trace: &Trace, pricing: &PricingTable) -> InspectResult {
    let steps = &trace.steps;
    let llm: Vec<&_> = steps.iter().filter(|s| s.step_type == "llm_call").collect();
    let tools: Vec<&_> = steps
        .iter()
        .filter(|s| s.step_type == "tool_call")
        .collect();

    let input_tokens: u64 = steps.iter().map(|s| s.input_tokens.unwrap_or(0)).sum();
    let output_tokens: u64 = steps.iter().map(|s| s.output_tokens.unwrap_or(0)).sum();
    let total_tokens = input_tokens + output_tokens;

    let sum_latency: f64 = steps.iter().map(|s| s.latency_ms).sum();
    let (wall_ms, wall_source) = match (trace.started_at_ms, trace.ended_at_ms) {
        (Some(start), Some(end)) => ((end - start) as f64, "started_at/ended_at"),
        _ => (sum_latency, "sum of step latency_ms"),
    };
    let avg_latency = if !steps.is_empty() {
        sum_latency / steps.len() as f64
    } else {
        0.0
    };
    let avg_llm_latency = if !llm.is_empty() {
        llm.iter().map(|s| s.latency_ms).sum::<f64>() / llm.len() as f64
    } else {
        0.0
    };
    let avg_tool_latency = if !tools.is_empty() {
        tools.iter().map(|s| s.latency_ms).sum::<f64>() / tools.len() as f64
    } else {
        0.0
    };

    let failed: Vec<&_> = tools
        .iter()
        .copied()
        .filter(|s| s.status == "error")
        .collect();
    let mut by_tool: BTreeMap<String, ToolCallStats> = BTreeMap::new();
    for s in &tools {
        let entry = by_tool
            .entry(s.tool_name.clone().unwrap_or_default())
            .or_insert(ToolCallStats {
                calls: 0,
                failures: 0,
            });
        entry.calls += 1;
        if s.status == "error" {
            entry.failures += 1;
        }
    }
    let llm_errors = llm.iter().filter(|s| s.status == "error").count();

    let repeats = analyze_repetitions(trace);
    let mut by_category: BTreeMap<String, usize> = BTreeMap::new();
    for &c in REPEAT_CATEGORIES {
        by_category.insert(c.to_string(), 0);
    }
    let mut dup_by_tool: BTreeMap<String, usize> = BTreeMap::new();
    for r in &repeats {
        *by_category.entry(r.category.clone()).or_insert(0) += 1;
        if r.category == "exact_duplicate" {
            *dup_by_tool.entry(r.tool_name.clone()).or_insert(0) += 1;
        }
    }

    let (price, price_key) = lookup_price(&trace.model, Some(&trace.provider), pricing);
    let cost = estimate_cost(
        input_tokens,
        output_tokens,
        &trace.model,
        Some(&trace.provider),
        pricing,
    );
    let estimated_usd = cost.map(|c| round_n(c, 6));
    let cost_status = if estimated_usd.is_none() && total_tokens > 0 {
        "unknown"
    } else if estimated_usd.is_some() {
        "known"
    } else {
        "no_tokens"
    };

    // Match Python's max(llm, key=lambda s: s.input_tokens or 0) which returns the FIRST maximum
    let mut largest: Option<&crate::trace::Step> = None;
    for &s in &llm {
        let cur = s.input_tokens.unwrap_or(0);
        if largest.is_none_or(|prev| cur > prev.input_tokens.unwrap_or(0)) {
            largest = Some(s);
        }
    }
    let first_llm = llm.first().copied();

    let findings = scan_trace(trace);
    let mut warnings = trace.warnings.clone();
    warnings.extend(warning_lines(&findings));

    let context_analysis = analyze_context(trace);

    let mut result = InspectResult {
        trace_file: trace.path.clone(),
        schema_version: trace.schema_version.clone(),
        run_id: trace.run_id.clone(),
        model: trace.model.clone(),
        provider: trace.provider.clone(),
        task: trace.task.clone(),
        synthetic: trace.synthetic,
        steps: StepsSummary {
            total: steps.len(),
            llm_calls: llm.len(),
            tool_calls: tools.len(),
        },
        tokens: TokensSummary {
            input: input_tokens,
            output: output_tokens,
            total: total_tokens,
            avg_input_per_llm_call: if !llm.is_empty() {
                round_n(input_tokens as f64 / llm.len() as f64, 1)
            } else {
                0.0
            },
        },
        time: TimeSummary {
            total_ms: round_n(wall_ms, 1),
            total_source: wall_source.to_string(),
            sum_step_latency_ms: round_n(sum_latency, 1),
            avg_step_latency_ms: round_n(avg_latency, 1),
            avg_llm_latency_ms: round_n(avg_llm_latency, 1),
            avg_tool_latency_ms: round_n(avg_tool_latency, 1),
        },
        tool_failures: ToolFailuresSummary {
            count: failed.len(),
            rate: ratio_4(failed.len() as f64, tools.len() as f64),
            by_tool,
            errors: failed
                .iter()
                .map(|s| ToolErrorDetail {
                    step_index: s.index,
                    tool_name: s.tool_name.clone(),
                    error_message: s.error_message.clone(),
                })
                .collect(),
        },
        llm_errors,
        repeated_tool_calls: RepeatedToolCallsSummary {
            count: repeats.len(),
            by_category,
            exact_duplicates_by_tool: dup_by_tool,
            details: repeats,
            category_meaning: category_meaning(),
        },
        cost: CostSummary {
            estimated_usd,
            pricing_key: price_key,
            price_per_1m: price,
            note: PRICING_NOTE,
            status: cost_status.to_string(),
        },
        context_growth: ContextGrowthSummary {
            first_llm_input_tokens: first_llm.and_then(|s| s.input_tokens).unwrap_or(0),
            largest_llm_input_tokens: largest.and_then(|s| s.input_tokens).unwrap_or(0),
            largest_llm_step_index: largest.map(|s| s.index),
        },
        warnings,
        sensitive_findings: findings,
        context_analysis,
        recommendations: Vec::new(),
    };

    let mut recs = recommend(&result);
    recs.extend(context_recommendations(&result.context_analysis));
    result.recommendations = recs;
    result
}

pub fn recommend(r: &InspectResult) -> Vec<String> {
    let mut recs = Vec::new();
    let tools = r.steps.tool_calls;
    let tokens = &r.tokens;
    let dups = *r
        .repeated_tool_calls
        .by_category
        .get("exact_duplicate")
        .unwrap_or(&0);
    let retries = *r
        .repeated_tool_calls
        .by_category
        .get("retry_after_error")
        .unwrap_or(&0);
    let explore = *r
        .repeated_tool_calls
        .by_category
        .get("iterative_exploration")
        .unwrap_or(&0);

    if tools == 0 && r.steps.llm_calls == 0 {
        return vec!["The trace has no steps, so there is nothing to analyze.".to_string()];
    }

    if dups > 0 && tools > 0 {
        let names = r
            .repeated_tool_calls
            .exact_duplicates_by_tool
            .iter()
            .map(|(k, v)| format!("{k} x{v}"))
            .collect::<Vec<_>>()
            .join(", ");
        recs.push(format!(
            "{dups} of {tools} tool calls ({}) are exact duplicates ({names}). Cache or reuse the earlier result instead of calling the tool again.",
            fmt_pct_0(dups as f64 / tools as f64)
        ));
    }

    if r.tool_failures.count > 0 {
        let mut worst: Vec<(&String, &ToolCallStats)> = r
            .tool_failures
            .by_tool
            .iter()
            .filter(|(_, v)| v.failures > 0)
            .collect();
        worst.sort_by(|a, b| b.1.failures.cmp(&a.1.failures).then_with(|| a.0.cmp(b.0)));
        let worst_txt = worst
            .iter()
            .map(|(k, v)| format!("{k}: {}/{} failed", v.failures, v.calls))
            .collect::<Vec<_>>()
            .join("; ");
        recs.push(format!(
            "{} of {tools} tool calls failed ({}) [{worst_txt}]. {retries} call(s) were retries after an error. A failure can be expected (for example a test run that fails before the fix), but repeated failures of the same tool suggest wrong paths, arguments or permissions; clearer tool error feedback helps the agent avoid looping.",
            r.tool_failures.count,
            fmt_pct_0(r.tool_failures.rate)
        ));
    }

    if explore > 0 {
        recs.push(format!(
            "{explore} repeated tool call(s) look like iterative exploration (same tool with different arguments, or re-run after other tool calls). These are usually legitimate work, not waste."
        ));
    }

    let first = r.context_growth.first_llm_input_tokens;
    let largest = r.context_growth.largest_llm_input_tokens;
    if first > 0 && largest >= 2 * first && r.steps.llm_calls >= 3 {
        recs.push(format!(
            "Context grew from {} input tokens on the first LLM call to {} on step {} ({:.1}x). Summarizing or trimming old tool output would cut input tokens on later calls.",
            fmt_commas(first),
            fmt_commas(largest),
            r.context_growth.largest_llm_step_index.unwrap_or(0),
            largest as f64 / first as f64
        ));
    }

    if tokens.total > 0 {
        let out_share = tokens.output as f64 / tokens.total as f64;
        recs.push(format!(
            "Tokens: {} input + {} output = {} total; output is {} of the total across {} LLM call(s).",
            fmt_commas(tokens.input),
            fmt_commas(tokens.output),
            fmt_commas(tokens.total),
            fmt_pct_0(out_share),
            r.steps.llm_calls
        ));
        let in_share = tokens.input as f64 / tokens.total as f64;
        if r.cost.estimated_usd.is_some() && in_share >= 0.8 && r.steps.llm_calls >= 3 {
            recs.push(format!(
                "Input tokens are {} of all tokens, so cost is driven mostly by context size. Smaller tool outputs and prompt caching (where the provider supports it) help most.",
                fmt_pct_0(in_share)
            ));
        }
    }

    if r.cost.estimated_usd.is_none() && tokens.total > 0 {
        recs.push(format!(
            "No price found for model '{}'. Add it to a pricing JSON file and pass --pricing to estimate cost.",
            r.model
        ));
    }

    if r.llm_errors > 0 {
        recs.push(format!(
            "{} LLM call(s) ended with an error; check provider errors or rate limits.",
            r.llm_errors
        ));
    }

    if dups == 0 && r.tool_failures.count == 0 {
        recs.insert(
            0,
            "No exact duplicate tool calls or tool failures were found in this run.".to_string(),
        );
    }

    recs
}

fn tools_short(tools: &[AttributedToolCall]) -> String {
    if tools.is_empty() {
        return "no tool call in between".to_string();
    }
    tools
        .iter()
        .map(|t| {
            format!(
                "{} @ step {}",
                t.tool_name.as_deref().unwrap_or(""),
                t.step_index
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn render_text(r: &InspectResult) -> String {
    let mut lines = Vec::new();
    lines.push("AgentHarness Inspector - trace report".to_string());
    lines.push("=".repeat(40));
    if r.synthetic {
        lines.push("NOTE: this is a SYNTHETIC sample trace, not a real agent run.".to_string());
    }
    lines.push(format!("File:      {}", r.trace_file));
    lines.push(format!("Run ID:    {}", r.run_id));
    lines.push(format!("Model:     {} (provider: {})", r.model, r.provider));
    if let Some(task) = &r.task {
        lines.push(format!("Task:      {task}"));
    }
    lines.push(format!(
        "Steps:     {} ({} LLM calls, {} tool calls)",
        r.steps.total, r.steps.llm_calls, r.steps.tool_calls
    ));
    lines.push(String::new());
    lines.push("Tokens".to_string());
    lines.push(format!("  Input:   {}", fmt_commas(r.tokens.input)));
    lines.push(format!("  Output:  {}", fmt_commas(r.tokens.output)));
    lines.push(format!("  Total:   {}", fmt_commas(r.tokens.total)));
    lines.push("Time".to_string());
    lines.push(format!(
        "  Total execution time:   {} (from {})",
        fmt_ms(Some(r.time.total_ms)),
        r.time.total_source
    ));
    lines.push(format!(
        "  Sum of step latencies:  {}",
        fmt_ms(Some(r.time.sum_step_latency_ms))
    ));
    lines.push(format!(
        "  Avg latency per step:   {}",
        fmt_ms(Some(r.time.avg_step_latency_ms))
    ));
    lines.push(format!(
        "  Avg LLM call latency:   {}",
        fmt_ms(Some(r.time.avg_llm_latency_ms))
    ));
    lines.push(format!(
        "  Avg tool call latency:  {}",
        fmt_ms(Some(r.time.avg_tool_latency_ms))
    ));
    lines.push("Failed tool calls".to_string());
    lines.push(format!(
        "  {} of {} ({})",
        r.tool_failures.count,
        r.steps.tool_calls,
        fmt_pct_1(Some(r.tool_failures.rate))
    ));
    for (name, v) in &r.tool_failures.by_tool {
        lines.push(format!(
            "    {name}: {} failed / {} calls",
            v.failures, v.calls
        ));
    }
    for e in &r.tool_failures.errors {
        let msg = e
            .error_message
            .as_deref()
            .map(|m| format!(" - {m}"))
            .unwrap_or_default();
        lines.push(format!(
            "    step {}: {}{msg}",
            e.step_index,
            e.tool_name.as_deref().unwrap_or("")
        ));
    }
    lines.push("Repeated tool calls (categorized, not automatically counted as waste)".to_string());
    lines.push(format!(
        "  {} repeated call(s)",
        r.repeated_tool_calls.count
    ));
    for &cat in REPEAT_CATEGORIES {
        let n = *r.repeated_tool_calls.by_category.get(cat).unwrap_or(&0);
        lines.push(format!("    {cat}: {n}"));
    }
    for d in &r.repeated_tool_calls.details {
        lines.push(format!(
            "      step {}: {} -> {} (previous call of this tool: step {})",
            d.step_index, d.tool_name, d.category, d.previous_step_index
        ));
    }
    lines.push("Estimated cost".to_string());
    match (
        r.cost.estimated_usd,
        r.cost.price_per_1m,
        &r.cost.pricing_key,
    ) {
        (Some(est), Some(p), Some(key)) => {
            lines.push(format!(
                "  {} (price key '{key}': ${}/1M in, ${}/1M out)",
                fmt_cost(Some(est)),
                fmt_py_float(p.input),
                fmt_py_float(p.output)
            ));
        }
        _ => {
            lines.push("  unknown (no price for this model; use --pricing)".to_string());
        }
    }
    lines.push(format!("  {}", r.cost.note));

    render_context_text(&r.context_analysis, &mut lines);

    lines.push(String::new());
    lines.push("Recommendations".to_string());
    for (i, rec) in r.recommendations.iter().enumerate() {
        lines.push(format!("  {}. {rec}", i + 1));
    }
    for w in &r.warnings {
        lines.push(format!("Warning: {w}"));
    }
    lines.join("\n")
}

fn render_context_text(ca: &ContextAnalysis, lines: &mut Vec<String>) {
    lines.push(String::new());
    lines
        .push("Context replay and memory efficiency (estimates from LLM input_tokens)".to_string());
    if ca.llm_calls == 0 {
        lines.push("  No LLM calls in this trace.".to_string());
        return;
    }
    lines.push(format!(
        "  Baseline (first LLM call):  {} tokens; peak {} at step {}",
        fmt_commas(ca.baseline_input_tokens),
        fmt_commas(ca.peak_input_tokens),
        ca.peak_step_index.unwrap_or(0)
    ));
    lines.push(format!(
        "  History above baseline:     {} tokens (sum over LLM calls)",
        fmt_commas(ca.history_above_baseline_tokens)
    ));
    if ca.llm_calls < 2 {
        lines.push("  Only one LLM call; replay needs at least two.".to_string());
        return;
    }
    let rp = &ca.replay;
    let cp = &ca.compaction;
    let cache = &ca.cache;
    let sv = &ca.compaction_savings_estimate;

    lines.push(format!(
        "  Replayed input tokens:      {} (replay ratio {} of {} LLM input tokens)",
        fmt_commas(rp.replayed_input_tokens),
        fmt_pct_1(Some(rp.replay_ratio)),
        fmt_commas(ca.total_llm_input_tokens)
    ));
    lines.push(format!(
        "  Monotonic steps:            {} of {} transitions; longest run without a drop: {} LLM calls",
        rp.monotonic_steps, rp.transitions, rp.longest_monotonic_run_llm_calls
    ));
    lines.push(format!(
        "  Compaction events:          {} (tokens dropped: {})",
        cp.compaction_events,
        fmt_commas(cp.tokens_dropped)
    ));
    for e in &cp.events {
        lines.push(format!(
            "      steps {} -> {}: {} -> {} (-{})",
            e.from_step_index,
            e.to_step_index,
            fmt_commas(e.prev_input_tokens),
            fmt_commas(e.curr_input_tokens),
            fmt_commas(e.dropped_tokens)
        ));
    }
    if !ca.spikes.top.is_empty() {
        lines.push(
            "  Largest context jumps (downstream replay cost = jump x later LLM calls)".to_string(),
        );
        for sp in &ca.spikes.top {
            lines.push(format!(
                "      steps {} -> {}: +{} ({} of growth) after {}; {} later LLM call(s), downstream replay up to {}",
                sp.from_step_index,
                sp.to_step_index,
                fmt_commas(sp.jump_tokens),
                fmt_pct_1(Some(sp.share_of_total_growth)),
                tools_short(&sp.attributed_tool_calls),
                sp.llm_calls_after,
                fmt_commas(sp.downstream_replay_cost)
            ));
        }
    }
    if cache.reported {
        lines.push(format!(
            "  Prompt cache:               {} cached of {} input tokens ({} hit rate, {} of {} LLM calls report cache)",
            fmt_commas(cache.cached_input_tokens.unwrap_or(0)),
            fmt_commas(cache.input_tokens_on_reporting_calls.unwrap_or(0)),
            fmt_pct_1(cache.cache_hit_rate),
            cache.llm_calls_reporting_cache,
            cache.llm_calls
        ));
    } else {
        lines.push(
            "  Prompt cache:               not reported (no cached_input_tokens in trace)"
                .to_string(),
        );
    }
    lines.push(format!(
        "  Compaction savings (est.):  {} tokens ({} of LLM input)",
        fmt_commas(sv.estimated_savings_tokens),
        fmt_pct_1(Some(sv.estimated_savings_share_of_input))
    ));
    lines.push(format!("      assumption: {}", sv.assumption));
    if let Some(unc) = sv.estimated_uncached_savings_tokens {
        lines.push(format!(
            "      of which uncached (est.): {} tokens",
            fmt_commas(unc)
        ));
    }
    if !ca.edit_thrash.repeatedly_edited_files.is_empty() {
        let th = ca
            .edit_thrash
            .repeatedly_edited_files
            .iter()
            .map(|f| format!("{} x{}", f.path, f.edits))
            .collect::<Vec<_>>()
            .join("; ");
        lines.push(format!("  Repeatedly edited files:    {th}"));
    }
}

pub fn render_markdown(r: &InspectResult) -> String {
    let mut lines = vec![
        format!("# AgentHarness Inspector: `{}`", r.run_id),
        String::new(),
    ];
    if r.synthetic {
        lines.push("> **Synthetic sample trace** - not a real agent run.".to_string());
        lines.push(String::new());
    }
    lines.push(format!(
        "- Model: `{}` (provider: `{}`)",
        r.model, r.provider
    ));
    if let Some(task) = &r.task {
        lines.push(format!("- Task: {task}"));
    }
    lines.extend([
        String::new(),
        "| Metric | Value |".to_string(),
        "|---|---|".to_string(),
        format!(
            "| Steps | {} ({} LLM, {} tool) |",
            r.steps.total, r.steps.llm_calls, r.steps.tool_calls
        ),
        format!("| Input tokens | {} |", fmt_commas(r.tokens.input)),
        format!("| Output tokens | {} |", fmt_commas(r.tokens.output)),
        format!("| Total tokens | {} |", fmt_commas(r.tokens.total)),
        format!(
            "| Total execution time | {} |",
            fmt_ms(Some(r.time.total_ms))
        ),
        format!(
            "| Avg latency per step | {} |",
            fmt_ms(Some(r.time.avg_step_latency_ms))
        ),
        format!(
            "| Failed tool calls | {} of {} ({}) |",
            r.tool_failures.count,
            r.steps.tool_calls,
            fmt_pct_1(Some(r.tool_failures.rate))
        ),
        format!("| Repeated tool calls | {} |", r.repeated_tool_calls.count),
    ]);
    for &cat in REPEAT_CATEGORIES {
        let n = *r.repeated_tool_calls.by_category.get(cat).unwrap_or(&0);
        lines.push(format!("| &nbsp;&nbsp;{cat} | {n} |"));
    }
    lines.push(format!(
        "| Estimated cost | {} |",
        fmt_cost(r.cost.estimated_usd)
    ));
    if !r.tool_failures.by_tool.is_empty() {
        lines.extend([
            String::new(),
            "## Tool calls by tool".to_string(),
            String::new(),
            "| Tool | Calls | Failures |".to_string(),
            "|---|---|---|".to_string(),
        ]);
        for (name, v) in &r.tool_failures.by_tool {
            lines.push(format!("| {name} | {} | {} |", v.calls, v.failures));
        }
    }

    let ca = &r.context_analysis;
    let rp = &ca.replay;
    let cp = &ca.compaction;
    let cache = &ca.cache;
    let sv = &ca.compaction_savings_estimate;
    lines.extend([
        String::new(),
        "## Context replay and memory efficiency".to_string(),
        String::new(),
        "| Metric | Value |".to_string(),
        "|---|---|".to_string(),
        format!("| LLM calls | {} |", ca.llm_calls),
        format!(
            "| Baseline input tokens (first LLM call) | {} |",
            fmt_commas(ca.baseline_input_tokens)
        ),
        format!(
            "| Peak input tokens | {} (step {}) |",
            fmt_commas(ca.peak_input_tokens),
            ca.peak_step_index
                .map_or("None".to_string(), |i| i.to_string())
        ),
        format!(
            "| History above baseline | {} |",
            fmt_commas(ca.history_above_baseline_tokens)
        ),
        format!(
            "| Replayed input tokens (est.) | {} |",
            fmt_commas(rp.replayed_input_tokens)
        ),
        format!("| Replay ratio | {} |", fmt_pct_1(Some(rp.replay_ratio))),
        format!(
            "| Monotonic steps | {} of {} |",
            rp.monotonic_steps, rp.transitions
        ),
        format!(
            "| Longest run without a drop | {} LLM calls |",
            rp.longest_monotonic_run_llm_calls
        ),
        format!(
            "| Compaction events | {} ({} tokens dropped) |",
            cp.compaction_events,
            fmt_commas(cp.tokens_dropped)
        ),
    ]);
    if cache.reported {
        lines.push(format!(
            "| Prompt cache hit rate | {} ({} cached) |",
            fmt_pct_1(cache.cache_hit_rate),
            fmt_commas(cache.cached_input_tokens.unwrap_or(0))
        ));
    } else {
        lines.push("| Prompt cache hit rate | not reported |".to_string());
    }
    lines.push(format!(
        "| Compaction savings (est.) | {} tokens |",
        fmt_commas(sv.estimated_savings_tokens)
    ));
    if let Some(unc) = sv.estimated_uncached_savings_tokens {
        lines.push(format!(
            "| &nbsp;&nbsp;of which uncached (est.) | {} |",
            fmt_commas(unc)
        ));
    }
    if !ca.spikes.top.is_empty() {
        lines.extend([
            String::new(),
            "### Largest context jumps".to_string(),
            String::new(),
            "| Steps | Jump | Share of growth | After tool call(s) | Later LLM calls | Downstream replay cost |"
                .to_string(),
            "|---|---|---|---|---|---|".to_string(),
        ]);
        for sp in &ca.spikes.top {
            lines.push(format!(
                "| {} -> {} | +{} | {} | {} | {} | {} |",
                sp.from_step_index,
                sp.to_step_index,
                fmt_commas(sp.jump_tokens),
                fmt_pct_1(Some(sp.share_of_total_growth)),
                tools_short(&sp.attributed_tool_calls),
                sp.llm_calls_after,
                fmt_commas(sp.downstream_replay_cost)
            ));
        }
    }
    lines.push(String::new());
    lines.push(format!("_Savings assumption: {}_", sv.assumption));

    lines.extend([
        String::new(),
        "## Recommendations".to_string(),
        String::new(),
    ]);
    for (i, rec) in r.recommendations.iter().enumerate() {
        lines.push(format!("{}. {rec}", i + 1));
    }
    lines.push(String::new());
    lines.push(format!("_{}_", r.cost.note));
    lines.join("\n")
}
