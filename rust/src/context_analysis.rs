//! Context-replay and memory-efficiency diagnostics for agent traces.

use crate::format::{fmt_commas, fmt_commas_f64_0, fmt_pct_0, ratio_4, round_half_even};
use crate::trace::Trace;
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;

pub const HIGH_REPLAY_RATIO: f64 = 0.5;
pub const MIN_LLM_CALLS_FOR_REPLAY: usize = 4;
pub const LOW_CACHE_HIT_RATE: f64 = 0.5;
pub const HIGH_CACHE_HIT_RATE: f64 = 0.7;
pub const SPIKE_SHARE_OF_GROWTH: f64 = 0.25;
pub const THRASH_MIN_EDITS: usize = 3;
pub const TOP_SPIKES: usize = 3;

pub const EDIT_TOOL_HINTS: &[&str] = &["edit", "patch", "write", "replace", "apply"];
pub const PATH_KEYS: &[&str] = &[
    "path",
    "file_path",
    "filepath",
    "file",
    "filename",
    "target_file",
];

pub fn tool_path(args: &Value) -> Option<String> {
    let map = args.as_object()?;
    for &k in PATH_KEYS {
        if let Some(s) = map.get(k).and_then(Value::as_str)
            && !s.is_empty()
        {
            return Some(s.to_string());
        }
    }
    None
}

pub fn is_edit_tool(name: Option<&str>) -> bool {
    let n = name.unwrap_or("").to_lowercase();
    EDIT_TOOL_HINTS.iter().any(|h| n.contains(h))
}

#[derive(Debug, Clone, Serialize)]
pub struct RepeatedFileEdit {
    pub path: String,
    pub edits: usize,
    pub step_indices: Vec<i64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct EditThrash {
    pub files_edited: usize,
    pub repeatedly_edited_files: Vec<RepeatedFileEdit>,
    pub thrash_candidates: Vec<RepeatedFileEdit>,
    pub note: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct AttributedToolCall {
    pub step_index: i64,
    pub tool_name: Option<String>,
    pub status: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ReplaySummary {
    pub replayed_input_tokens: u64,
    pub replay_ratio: f64,
    pub transitions: usize,
    pub monotonic_steps: usize,
    pub longest_monotonic_run_llm_calls: usize,
    pub fully_monotonic: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct CompactionEvent {
    pub from_step_index: i64,
    pub to_step_index: i64,
    pub prev_input_tokens: u64,
    pub curr_input_tokens: u64,
    pub dropped_tokens: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct CompactionSummary {
    pub compaction_events: usize,
    pub tokens_dropped: u64,
    pub events: Vec<CompactionEvent>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Spike {
    pub from_step_index: i64,
    pub to_step_index: i64,
    pub jump_tokens: u64,
    pub share_of_total_growth: f64,
    pub attributed_tool_calls: Vec<AttributedToolCall>,
    pub llm_calls_after: usize,
    pub downstream_replay_cost: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct SpikesSummary {
    pub total_positive_growth: u64,
    pub top: Vec<Spike>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CacheSummary {
    pub reported: bool,
    pub llm_calls_reporting_cache: usize,
    pub llm_calls: usize,
    pub cached_input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_tokens_on_reporting_calls: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uncached_input_tokens_on_reporting_calls: Option<u64>,
    pub cache_hit_rate: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CompactionSavingsEstimate {
    pub assumption: String,
    pub baseline_input_tokens: u64,
    pub median_per_turn_growth: f64,
    pub cap_input_tokens: f64,
    pub estimated_savings_tokens: u64,
    pub estimated_savings_share_of_input: f64,
    pub history_above_baseline_tokens: u64,
    pub estimated_uncached_savings_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uncached_note: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct LlmInputPoint {
    pub step_index: i64,
    pub input_tokens: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ContextAnalysis {
    pub llm_calls: usize,
    pub total_llm_input_tokens: u64,
    pub baseline_input_tokens: u64,
    pub peak_input_tokens: u64,
    pub peak_step_index: Option<i64>,
    pub history_above_baseline_tokens: u64,
    pub replay: ReplaySummary,
    pub compaction: CompactionSummary,
    pub spikes: SpikesSummary,
    pub cache: CacheSummary,
    pub compaction_savings_estimate: CompactionSavingsEstimate,
    pub edit_thrash: EditThrash,
    pub input_tokens_by_llm_call: Vec<LlmInputPoint>,
    pub formulas: BTreeMap<&'static str, &'static str>,
    pub thresholds: BTreeMap<&'static str, Value>,
}

pub fn analyze_edit_thrash(trace: &Trace) -> EditThrash {
    let mut by_file: BTreeMap<String, Vec<i64>> = BTreeMap::new();
    for s in &trace.steps {
        if s.step_type != "tool_call" || !is_edit_tool(s.tool_name.as_deref()) {
            continue;
        }
        if let Some(path) = tool_path(&s.tool_args) {
            by_file.entry(path).or_default().push(s.index);
        }
    }

    let mut repeated: Vec<RepeatedFileEdit> = by_file
        .iter()
        .filter(|(_, ix)| ix.len() >= 2)
        .map(|(p, ix)| RepeatedFileEdit {
            path: p.clone(),
            edits: ix.len(),
            step_indices: ix.clone(),
        })
        .collect();
    repeated.sort_by(|a, b| b.edits.cmp(&a.edits).then_with(|| a.path.cmp(&b.path)));

    let thrash_candidates: Vec<RepeatedFileEdit> = repeated
        .iter()
        .filter(|r| r.edits >= THRASH_MIN_EDITS)
        .cloned()
        .collect();

    EditThrash {
        files_edited: by_file.len(),
        repeatedly_edited_files: repeated,
        thrash_candidates,
        note: format!(
            "Edit-like tool calls (tool name contains {}) grouped by file path argument. Repeated edits to one file can be normal iteration or back-and-forth oscillation; check the edits before treating them as waste.",
            EDIT_TOOL_HINTS.join("/")
        ),
    }
}

struct Transition {
    from_step_index: i64,
    to_step_index: i64,
    prev_input_tokens: u64,
    curr_input_tokens: u64,
    change: i64,
    replayed_tokens: u64,
    is_compaction: bool,
    tool_calls_between: Vec<AttributedToolCall>,
    llm_calls_after: usize,
}

fn median_u64(vals: &[u64]) -> f64 {
    if vals.is_empty() {
        return 0.0;
    }
    let mut sorted = vals.to_vec();
    sorted.sort_unstable();
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        sorted[mid] as f64
    } else {
        (sorted[mid - 1] as f64 + sorted[mid] as f64) / 2.0
    }
}

fn formulas_map() -> BTreeMap<&'static str, &'static str> {
    let mut m = BTreeMap::new();
    m.insert(
        "replayed_input_tokens",
        "sum over consecutive LLM calls of min(prev_input_tokens, curr_input_tokens)",
    );
    m.insert(
        "replay_ratio",
        "replayed_input_tokens / total LLM input_tokens",
    );
    m.insert("monotonic_step", "curr_input_tokens >= prev_input_tokens");
    m.insert(
        "compaction_event",
        "curr_input_tokens < prev_input_tokens (context shrank)",
    );
    m.insert(
        "input_growth",
        "curr_input_tokens - prev_input_tokens; attributed to tool calls between the two LLM calls",
    );
    m.insert("downstream_replay_cost", "jump_tokens * number of LLM calls after the jump (assumes the added tokens stay in context)");
    m.insert("cache_hit_rate", "sum(cached_input_tokens) / sum(input_tokens) over LLM calls that report cached_input_tokens");
    m.insert(
        "baseline_input_tokens",
        "input_tokens of the first LLM call (treated as fixed system prompt + task)",
    );
    m.insert(
        "compaction_cap",
        "baseline_input_tokens + median of per-turn growth max(0, curr - prev)",
    );
    m.insert("estimated_compaction_savings", "sum over LLM calls of max(0, input_tokens - compaction_cap); upper bound = sum of max(0, input_tokens - baseline)");
    m.insert("estimated_uncached_savings", "estimated_compaction_savings * (1 - cache_hit_rate), only when cached_input_tokens is reported");
    m
}

fn thresholds_map() -> BTreeMap<&'static str, Value> {
    let mut m = BTreeMap::new();
    m.insert("high_replay_ratio", Value::from(HIGH_REPLAY_RATIO));
    m.insert(
        "min_llm_calls_for_replay",
        Value::from(MIN_LLM_CALLS_FOR_REPLAY),
    );
    m.insert("low_cache_hit_rate", Value::from(LOW_CACHE_HIT_RATE));
    m.insert("high_cache_hit_rate", Value::from(HIGH_CACHE_HIT_RATE));
    m.insert("spike_share_of_growth", Value::from(SPIKE_SHARE_OF_GROWTH));
    m.insert("thrash_min_edits_same_file", Value::from(THRASH_MIN_EDITS));
    m
}

pub fn analyze_context(trace: &Trace) -> ContextAnalysis {
    let steps = &trace.steps;
    let llm_pos: Vec<usize> = steps
        .iter()
        .enumerate()
        .filter_map(|(i, s)| (s.step_type == "llm_call").then_some(i))
        .collect();
    let ins: Vec<u64> = llm_pos
        .iter()
        .map(|&i| steps[i].input_tokens.unwrap_or(0))
        .collect();
    let idxs: Vec<i64> = llm_pos.iter().map(|&i| steps[i].index).collect();
    let n = ins.len();
    let total_in: u64 = ins.iter().sum();

    let mut transitions = Vec::with_capacity(n.saturating_sub(1));
    for k in 1..n {
        let prev = ins[k - 1];
        let curr = ins[k];
        let between = ((llm_pos[k - 1] + 1)..llm_pos[k])
            .filter(|&p| steps[p].step_type == "tool_call")
            .map(|p| AttributedToolCall {
                step_index: steps[p].index,
                tool_name: steps[p].tool_name.clone(),
                status: steps[p].status.clone(),
            })
            .collect();
        transitions.push(Transition {
            from_step_index: idxs[k - 1],
            to_step_index: idxs[k],
            prev_input_tokens: prev,
            curr_input_tokens: curr,
            change: curr as i64 - prev as i64,
            replayed_tokens: prev.min(curr),
            is_compaction: curr < prev,
            tool_calls_between: between,
            llm_calls_after: n - 1 - k,
        });
    }

    let replayed: u64 = transitions.iter().map(|t| t.replayed_tokens).sum();
    let mono = transitions.iter().filter(|t| !t.is_compaction).count();
    let compactions: Vec<&Transition> = transitions.iter().filter(|t| t.is_compaction).collect();

    let mut longest = usize::from(n > 0);
    let mut cur = longest;
    for t in &transitions {
        if !t.is_compaction {
            cur += 1;
        } else {
            cur = 1;
        }
        if cur > longest {
            longest = cur;
        }
    }
    let dropped: u64 = compactions.iter().map(|t| (-t.change) as u64).sum();

    let baseline = ins.first().copied().unwrap_or(0);
    let peak = ins.iter().copied().max().unwrap_or(0);
    let peak_step_index = if n > 0 {
        ins.iter().position(|&x| x == peak).map(|pos| idxs[pos])
    } else {
        None
    };
    let history_above_baseline: u64 = ins.iter().map(|&x| x.saturating_sub(baseline)).sum();

    let total_growth: u64 = transitions
        .iter()
        .filter(|t| t.change > 0)
        .map(|t| t.change as u64)
        .sum();

    let mut pos_transitions: Vec<&Transition> =
        transitions.iter().filter(|t| t.change > 0).collect();
    pos_transitions.sort_by(|a, b| {
        b.change
            .cmp(&a.change)
            .then_with(|| a.to_step_index.cmp(&b.to_step_index))
    });
    let spikes: Vec<Spike> = pos_transitions
        .into_iter()
        .take(TOP_SPIKES)
        .map(|t| {
            let jump = t.change as u64;
            Spike {
                from_step_index: t.from_step_index,
                to_step_index: t.to_step_index,
                jump_tokens: jump,
                share_of_total_growth: ratio_4(jump as f64, total_growth as f64),
                attributed_tool_calls: t.tool_calls_between.clone(),
                llm_calls_after: t.llm_calls_after,
                downstream_replay_cost: jump * (t.llm_calls_after as u64),
            }
        })
        .collect();

    let cached_steps: Vec<usize> = llm_pos
        .iter()
        .copied()
        .filter(|&i| steps[i].cached_input_tokens.is_some())
        .collect();
    let cache = if !cached_steps.is_empty() {
        let cached: u64 = cached_steps
            .iter()
            .map(|&i| steps[i].cached_input_tokens.unwrap_or(0))
            .sum();
        let cached_base: u64 = cached_steps
            .iter()
            .map(|&i| steps[i].input_tokens.unwrap_or(0))
            .sum();
        CacheSummary {
            reported: true,
            llm_calls_reporting_cache: cached_steps.len(),
            llm_calls: n,
            cached_input_tokens: Some(cached),
            input_tokens_on_reporting_calls: Some(cached_base),
            uncached_input_tokens_on_reporting_calls: Some(cached_base.saturating_sub(cached)),
            cache_hit_rate: Some(ratio_4(cached as f64, cached_base as f64)),
        }
    } else {
        CacheSummary {
            reported: false,
            llm_calls_reporting_cache: 0,
            llm_calls: n,
            cached_input_tokens: None,
            input_tokens_on_reporting_calls: None,
            uncached_input_tokens_on_reporting_calls: None,
            cache_hit_rate: None,
        }
    };

    let per_turn_growth: Vec<u64> = transitions
        .iter()
        .map(|t| if t.change > 0 { t.change as u64 } else { 0 })
        .collect();
    let median_growth = median_u64(&per_turn_growth);
    let cap = baseline as f64 + median_growth;
    let raw_savings: f64 = ins.iter().map(|&x| (x as f64 - cap).max(0.0)).sum();
    let savings = (raw_savings.min(history_above_baseline as f64)) as u64;

    let (estimated_uncached_savings_tokens, uncached_note) = match (cache.reported, cache.cache_hit_rate) {
        (true, Some(rate)) => (
            Some(round_half_even(savings as f64 * (1.0 - rate)) as u64),
            Some(
                "Assumes cached tokens are spread evenly; cached tokens are usually billed at a discount, so the money saved by compaction is smaller than the raw token savings suggest."
                    .to_string(),
            ),
        ),
        _ => (None, None),
    };

    let comp_est = CompactionSavingsEstimate {
        assumption: format!(
            "Working context capped at {} input tokens per LLM call = baseline {} (first LLM call, treated as fixed system prompt + task) + median per-turn growth {}. Tokens above the cap on each call count as savings. The baseline itself is never counted as savable.",
            fmt_commas_f64_0(cap),
            fmt_commas(baseline),
            fmt_commas_f64_0(median_growth),
        ),
        baseline_input_tokens: baseline,
        median_per_turn_growth: median_growth,
        cap_input_tokens: cap,
        estimated_savings_tokens: savings,
        estimated_savings_share_of_input: ratio_4(savings as f64, total_in as f64),
        history_above_baseline_tokens: history_above_baseline,
        estimated_uncached_savings_tokens,
        uncached_note,
    };

    let compaction_events = compactions
        .iter()
        .map(|t| CompactionEvent {
            from_step_index: t.from_step_index,
            to_step_index: t.to_step_index,
            prev_input_tokens: t.prev_input_tokens,
            curr_input_tokens: t.curr_input_tokens,
            dropped_tokens: (-t.change) as u64,
        })
        .collect();

    let input_tokens_by_llm_call = idxs
        .iter()
        .zip(ins.iter())
        .map(|(&step_index, &input_tokens)| LlmInputPoint {
            step_index,
            input_tokens,
        })
        .collect();

    ContextAnalysis {
        llm_calls: n,
        total_llm_input_tokens: total_in,
        baseline_input_tokens: baseline,
        peak_input_tokens: peak,
        peak_step_index,
        history_above_baseline_tokens: history_above_baseline,
        replay: ReplaySummary {
            replayed_input_tokens: replayed,
            replay_ratio: ratio_4(replayed as f64, total_in as f64),
            transitions: transitions.len(),
            monotonic_steps: mono,
            longest_monotonic_run_llm_calls: longest,
            fully_monotonic: n >= 2 && compactions.is_empty(),
        },
        compaction: CompactionSummary {
            compaction_events: compactions.len(),
            tokens_dropped: dropped,
            events: compaction_events,
        },
        spikes: SpikesSummary {
            total_positive_growth: total_growth,
            top: spikes,
        },
        cache,
        compaction_savings_estimate: comp_est,
        edit_thrash: analyze_edit_thrash(trace),
        input_tokens_by_llm_call,
        formulas: formulas_map(),
        thresholds: thresholds_map(),
    }
}

fn tool_label(tools: &[AttributedToolCall]) -> String {
    if tools.is_empty() {
        return "no tool call between these LLM calls (model output or user message)".to_string();
    }
    tools
        .iter()
        .map(|t| {
            let name = t.tool_name.as_deref().unwrap_or("");
            let fail = if t.status == "error" { ", failed" } else { "" };
            format!("{name} (step {}{fail})", t.step_index)
        })
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn context_recommendations(ca: &ContextAnalysis) -> Vec<String> {
    let mut recs = Vec::new();
    let n = ca.llm_calls;
    let rp = &ca.replay;
    let comp = &ca.compaction;
    let cache = &ca.cache;
    let sav = &ca.compaction_savings_estimate;

    if n >= 2 {
        let high_replay = n >= MIN_LLM_CALLS_FOR_REPLAY
            && rp.replay_ratio >= HIGH_REPLAY_RATIO
            && rp.replayed_input_tokens > 0;
        if high_replay {
            let mut txt = format!(
                "Context replay: an estimated {} input tokens ({} of {} LLM input tokens) were re-sent context (sum of min(previous, current) input over {} consecutive LLM-call pairs). ",
                fmt_commas(rp.replayed_input_tokens),
                fmt_pct_0(rp.replay_ratio),
                fmt_commas(ca.total_llm_input_tokens),
                rp.transitions
            );
            if rp.fully_monotonic {
                txt.push_str(&format!(
                    "Input tokens never dropped across all {n} LLM calls (longest monotonic run: {} calls), so history was never compacted. ",
                    rp.longest_monotonic_run_llm_calls
                ));
            } else {
                txt.push_str(&format!(
                    "{} compaction event(s) dropped {} tokens; the longest run without a drop was {} LLM calls. ",
                    comp.compaction_events,
                    fmt_commas(comp.tokens_dropped),
                    rp.longest_monotonic_run_llm_calls
                ));
            }
            txt.push_str("Compaction, summarizing old turns, or retrieving only the needed parts of past output would reduce this replay.");
            recs.push(txt);
        } else if comp.compaction_events > 0 {
            recs.push(format!(
                "Context was compacted or truncated {} time(s) ({} input tokens dropped in total); replay ratio is {}. This looks like healthy context management.",
                comp.compaction_events,
                fmt_commas(comp.tokens_dropped),
                fmt_pct_0(rp.replay_ratio)
            ));
        }

        if let Some(s) = ca.spikes.top.first()
            && n >= 3
            && s.share_of_total_growth >= SPIKE_SHARE_OF_GROWTH
            && s.llm_calls_after >= 1
        {
            recs.push(format!(
                "Largest context jump: +{} input tokens between steps {} and {} ({} of all positive growth), after {}. If those tokens stayed in context, they were re-sent on the {} later LLM call(s): up to {} replayed tokens. Truncate, filter or summarize that output before it enters the context.",
                fmt_commas(s.jump_tokens),
                s.from_step_index,
                s.to_step_index,
                fmt_pct_0(s.share_of_total_growth),
                tool_label(&s.attributed_tool_calls),
                s.llm_calls_after,
                fmt_commas(s.downstream_replay_cost)
            ));
        }

        if sav.estimated_savings_tokens > 0 && n >= MIN_LLM_CALLS_FOR_REPLAY {
            let mut txt = format!(
                "Estimated compaction savings: about {} input tokens ({} of LLM input) if each call's context were capped at {} tokens (baseline {} + median per-turn growth {}). History above the baseline totals {} tokens, the upper bound.",
                fmt_commas(sav.estimated_savings_tokens),
                fmt_pct_0(sav.estimated_savings_share_of_input),
                fmt_commas_f64_0(sav.cap_input_tokens),
                fmt_commas(sav.baseline_input_tokens),
                fmt_commas_f64_0(sav.median_per_turn_growth),
                fmt_commas(sav.history_above_baseline_tokens)
            );
            if let (Some(unc), Some(rate)) =
                (sav.estimated_uncached_savings_tokens, cache.cache_hit_rate)
            {
                if rate >= HIGH_CACHE_HIT_RATE {
                    txt.push_str(&format!(
                        " Cache hit rate is {}, so much of the replayed context is already served from cache; only about {} of the saved tokens would be uncached. Compaction still helps latency and context-window limits, but the cost saving is smaller.",
                        fmt_pct_0(rate),
                        fmt_commas(unc)
                    ));
                } else {
                    txt.push_str(&format!(
                        " About {} of those saved tokens would be uncached (cache hit rate {}).",
                        fmt_commas(unc),
                        fmt_pct_0(rate)
                    ));
                }
            }
            recs.push(txt);
        }

        if cache.reported {
            if let Some(rate) = cache.cache_hit_rate {
                if rate < LOW_CACHE_HIT_RATE
                    && rp.replay_ratio >= HIGH_REPLAY_RATIO
                    && n >= MIN_LLM_CALLS_FOR_REPLAY
                {
                    recs.push(format!(
                        "Low prompt-cache hit rate: {} of {} input tokens were cached ({}) on a run where {} of input was replayed context. Keeping the prompt prefix stable (no changing timestamps or reordered tool definitions) lets providers cache the replayed part.",
                        fmt_commas(cache.cached_input_tokens.unwrap_or(0)),
                        fmt_commas(cache.input_tokens_on_reporting_calls.unwrap_or(0)),
                        fmt_pct_0(rate),
                        fmt_pct_0(rp.replay_ratio)
                    ));
                } else if rate >= HIGH_CACHE_HIT_RATE {
                    recs.push(format!(
                        "Prompt cache is working well: {} of input tokens on the {} LLM call(s) reporting cache were cached.",
                        fmt_pct_0(rate),
                        cache.llm_calls_reporting_cache
                    ));
                }
            }
        } else if n >= MIN_LLM_CALLS_FOR_REPLAY && rp.replay_ratio >= HIGH_REPLAY_RATIO {
            recs.push(
                "No 'cached_input_tokens' was reported, so cache efficiency could not be measured. Record it on llm_call steps to see how much replayed context is billed at the cached rate."
                    .to_string(),
            );
        }
    }

    for f in &ca.edit_thrash.thrash_candidates {
        let steps_txt = f
            .step_indices
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        recs.push(format!(
            "File '{}' was edited {} times (steps {steps_txt}). Repeated edits to one file can be normal iteration or back-and-forth changes; review them for oscillation.",
            f.path, f.edits
        ));
    }

    recs
}
