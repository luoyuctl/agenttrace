use crate::i18n::{tr, Language, Message};
use crate::{
    pricing, project_name, resolve_project, round4, session_capability, total_tokens, Session,
};
use chrono::{DateTime, Duration, Utc};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::process::Command;

#[derive(Debug, Clone, Serialize)]
pub struct CostAudit {
    pub pricing_source: String,
    pub total_estimated_cost: f64,
    pub stored_estimated_cost_usd: f64,
    pub current_estimated_cost_usd: Option<f64>,
    pub pricing_coverage: PricingCoverage,
    pub by_provider_model: Vec<ModelCostAudit>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct PricingCoverage {
    pub priced_sessions: usize,
    pub fallback_priced_sessions: usize,
    pub unpriced_or_unknown_sessions: usize,
    pub exact_pricing_pct: f64,
    pub confidence: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unpriced_models: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ModelCostAudit {
    pub provider: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model_provider: String,
    pub model: String,
    pub pricing_source: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub pricing_match_status: String,
    pub sessions: usize,
    pub tokens: TokenBreakdown,
    pub rates_per_million_usd: Option<PriceBreakdown>,
    pub component_cost_usd: Option<PriceBreakdown>,
    pub estimated_cost_usd: Option<f64>,
    pub stored_estimated_cost_usd: f64,
    pub pricing_status: String,
    pub pricing_note: String,
}

fn is_zero_i64(value: &i64) -> bool {
    *value == 0
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct TokenBreakdown {
    pub input: i64,
    pub output: i64,
    pub cache_write: i64,
    #[serde(skip_serializing_if = "is_zero_i64")]
    pub cache_write_1h: i64,
    pub cache_read: i64,
    pub total: i64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct PriceBreakdown {
    pub input: f64,
    pub output: f64,
    pub cache_write: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_write_1h: Option<f64>,
    pub cache_read: f64,
    pub total: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct SessionCostAudit {
    pub pricing_source: String,
    pub stored_pricing_source: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub pricing_match_status: String,
    pub capability: &'static str,
    pub provider: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model_provider: String,
    pub model: String,
    pub tokens: TokenBreakdown,
    pub rates_per_million_usd: Option<PriceBreakdown>,
    pub component_cost_usd: Option<PriceBreakdown>,
    pub estimated_cost_usd: Option<f64>,
    pub stored_estimated_cost_usd: f64,
    pub pricing_status: String,
    pub pricing_note: String,
}

fn current_cost_estimate(
    model: &str,
    tokens: &TokenBreakdown,
) -> Option<(String, PriceBreakdown, PriceBreakdown)> {
    if model == "multiple" {
        return None;
    }
    let rate = pricing::lookup_price(model);
    let rates = PriceBreakdown {
        input: rate.input,
        output: rate.output,
        cache_write: rate.cw,
        cache_write_1h: (tokens.cache_write_1h > 0).then(|| rate.effective_cw_1h()),
        cache_read: rate.cr,
        total: 0.0,
    };
    let mut components = PriceBreakdown {
        input: round4(tokens.input as f64 / 1e6 * rate.input),
        output: round4(tokens.output as f64 / 1e6 * rate.output),
        cache_write: round4(rate.cache_write_cost(tokens.cache_write, tokens.cache_write_1h)),
        cache_write_1h: None,
        cache_read: round4(tokens.cache_read as f64 / 1e6 * rate.cr),
        total: 0.0,
    };
    components.total = round4(
        components.input + components.output + components.cache_write + components.cache_read,
    );
    Some((pricing::pricing_source_for(model), rates, components))
}

#[derive(Debug, Clone, Serialize)]
pub struct Recommendation {
    pub id: String,
    pub priority: String,
    pub severity: String,
    pub category: String,
    pub title: String,
    pub rationale: String,
    pub evidence: Vec<String>,
    pub estimated_savings_usd: f64,
    pub estimated_savings_tokens: i64,
    pub confidence: String,
    pub action: String,
    pub validation_command: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct McpGovernance {
    pub items: Vec<McpGovernanceItem>,
    pub methodology: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct McpGovernanceItem {
    pub server: String,
    pub loaded_sessions: Option<usize>,
    pub invoked_sessions: usize,
    pub tool_calls: usize,
    pub failed_calls: usize,
    pub coverage_pct: Option<f64>,
    pub estimated_schema_tokens: Option<usize>,
    pub recommendation: String,
    pub confidence: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ContextTrend {
    pub methodology: String,
    pub totals: ContextTrendTotals,
    pub projects: Vec<ProjectContextTrend>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ContextTrendTotals {
    pub sessions: usize,
    pub context_warning_sessions: usize,
    pub context_critical_sessions: usize,
    pub repeated_file_reads: usize,
    pub cache_effectiveness_pct: f64,
    pub read_to_write_ratio: f64,
    pub output_cost_per_million_tokens: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProjectContextTrend {
    pub project: String,
    pub sessions: usize,
    pub avg_context_utilization_pct: f64,
    pub cache_effectiveness_pct: f64,
    pub repeated_file_reads: usize,
    pub read_to_write_ratio: f64,
    pub cost_per_output_token: f64,
}

#[derive(Default)]
struct ContextAggregate {
    sessions: usize,
    context: f64,
    warnings: usize,
    critical: usize,
    cache_read: i64,
    cache_write: i64,
    input: i64,
    output: i64,
    cost: f64,
    reads: usize,
    writes: usize,
    files: BTreeMap<String, usize>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DeliveryEvidence {
    pub methodology: String,
    pub summary: DeliverySummary,
    pub sessions: Vec<SessionDeliveryEvidence>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct DeliverySummary {
    pub strong: usize,
    pub medium: usize,
    pub weak: usize,
    pub none: usize,
    pub non_code: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct SessionDeliveryEvidence {
    pub session: String,
    pub project: String,
    pub level: String,
    pub evidence: Vec<String>,
    pub confidence: String,
}

pub fn cost_audit(sessions: &[Session]) -> CostAudit {
    cost_audit_with_language(sessions, Language::En)
}

pub fn cost_audit_with_language(sessions: &[Session], language: Language) -> CostAudit {
    #[derive(Default)]
    struct Aggregate {
        sessions: usize,
        tokens: TokenBreakdown,
        cost: f64,
        specific: usize,
        fallback: usize,
        unknown: usize,
    }
    let mut rows: BTreeMap<(String, String, String), Aggregate> = BTreeMap::new();
    let mut coverage = PricingCoverage::default();
    let mut unpriced_models = BTreeSet::new();
    for session in sessions {
        let provider = session.metrics.source_tool.clone();
        let session_model = normalized_model(&session.metrics.model_used);

        // For mixed-model sessions with consistent per-model attribution, split spend accurately
        // across models and account for any unattributed remainder so no tokens are dropped.
        if session.metrics.model_usage.len() > 1 {
            let mut attributed_in = 0i64;
            let mut attributed_out = 0i64;
            let mut attributed_cw = 0i64;
            let mut attributed_cw_1h = 0i64;
            let mut attributed_cr = 0i64;
            let mut attributed_cost = 0.0f64;
            for usage in session.metrics.model_usage.values() {
                attributed_in += usage.input;
                attributed_out += usage.output;
                attributed_cw += usage.cache_write;
                attributed_cw_1h += usage.cache_write_1h;
                attributed_cr += usage.cache_read;
                attributed_cost += usage.cost_estimated;
            }
            let rem_in = session.metrics.tokens_input - attributed_in;
            let rem_out = session.metrics.tokens_output - attributed_out;
            let rem_cw = session.metrics.tokens_cache_w - attributed_cw;
            let rem_cw_1h = session.metrics.tokens_cache_w_1h - attributed_cw_1h;
            let rem_cr = session.metrics.tokens_cache_r - attributed_cr;
            let breakdown_consistent =
                rem_in >= 0 && rem_out >= 0 && rem_cw >= 0 && rem_cw_1h >= 0 && rem_cr >= 0;

            if breakdown_consistent {
                let mut has_unknown = false;
                let mut has_fallback = false;
                for (raw_model, usage) in &session.metrics.model_usage {
                    let model = normalized_model(raw_model);
                    // Only attach an explicit provider from the model name in mixed-model sessions
                    // to avoid misattributing secondary models to the primary session provider.
                    let model_provider =
                        pricing::extract_explicit_provider(&model).unwrap_or_default();
                    let row = rows
                        .entry((provider.clone(), model_provider, model.clone()))
                        .or_default();
                    row.sessions += 1;
                    row.tokens.input += usage.input;
                    row.tokens.output += usage.output;
                    row.tokens.cache_write += usage.cache_write;
                    row.tokens.cache_write_1h += usage.cache_write_1h;
                    row.tokens.cache_read += usage.cache_read;
                    row.tokens.total +=
                        usage.input + usage.output + usage.cache_write + usage.cache_read;
                    row.cost += usage.cost_estimated;
                    if matches!(model.as_str(), "default" | "unknown" | "multiple") {
                        row.unknown += 1;
                        has_unknown = true;
                        if model != "multiple" {
                            unpriced_models.insert(model);
                        }
                    } else if pricing::has_specific_price(&model) {
                        row.specific += 1;
                    } else {
                        row.fallback += 1;
                        has_fallback = true;
                        unpriced_models.insert(model);
                    }
                }
                let rem_total = rem_in + rem_out + rem_cw + rem_cr;
                if rem_total > 0 {
                    let rem_cost = (session.metrics.cost_estimated - attributed_cost).max(0.0);
                    let row = rows
                        .entry((provider, String::new(), "unknown".to_string()))
                        .or_default();
                    row.sessions += 1;
                    row.tokens.input += rem_in;
                    row.tokens.output += rem_out;
                    row.tokens.cache_write += rem_cw;
                    row.tokens.cache_write_1h += rem_cw_1h;
                    row.tokens.cache_read += rem_cr;
                    row.tokens.total += rem_total;
                    row.cost += rem_cost;
                    row.unknown += 1;
                    has_unknown = true;
                    unpriced_models.insert("unknown".to_string());
                }
                if has_unknown {
                    coverage.unpriced_or_unknown_sessions += 1;
                } else if has_fallback {
                    coverage.fallback_priced_sessions += 1;
                } else {
                    coverage.priced_sessions += 1;
                }
                continue;
            }
        }

        let model = if session.metrics.model_usage.len() > 1 {
            "multiple".to_string()
        } else {
            session_model
        };
        let model_provider = if model == "multiple" {
            String::new()
        } else if !session.metrics.provider.is_empty() {
            session.metrics.provider.clone()
        } else {
            pricing::extract_explicit_provider(&model).unwrap_or_default()
        };
        if matches!(model.as_str(), "default" | "unknown" | "multiple") {
            coverage.unpriced_or_unknown_sessions += 1;
            if model != "multiple" {
                unpriced_models.insert(model.clone());
            }
        } else if pricing::has_specific_price(&model) {
            coverage.priced_sessions += 1;
        } else {
            coverage.fallback_priced_sessions += 1;
            unpriced_models.insert(model.clone());
        }

        let row = rows
            .entry((provider, model_provider, model.clone()))
            .or_default();
        row.sessions += 1;
        row.tokens.input += session.metrics.tokens_input;
        row.tokens.output += session.metrics.tokens_output;
        row.tokens.cache_write += session.metrics.tokens_cache_w;
        row.tokens.cache_write_1h += session.metrics.tokens_cache_w_1h;
        row.tokens.cache_read += session.metrics.tokens_cache_r;
        row.tokens.total += total_tokens(session);
        row.cost += session.metrics.cost_estimated;
        if matches!(model.as_str(), "default" | "unknown" | "multiple") {
            row.unknown += 1;
        } else if pricing::has_specific_price(&model) {
            row.specific += 1;
        } else {
            row.fallback += 1;
        }
    }
    coverage.unpriced_models = unpriced_models.into_iter().collect();
    coverage.confidence = if coverage.unpriced_or_unknown_sessions > 0 {
        "low"
    } else if coverage.fallback_priced_sessions > 0 {
        "medium"
    } else {
        "high"
    }
    .to_string();
    coverage.exact_pricing_pct = pct(
        coverage.priced_sessions as i64,
        (coverage.priced_sessions
            + coverage.fallback_priced_sessions
            + coverage.unpriced_or_unknown_sessions) as i64,
    );
    let mut by_provider_model = rows
        .into_iter()
        .map(|((provider, model_provider, model), row)| {
            let current = current_cost_estimate(&model, &row.tokens);
            let pricing_source = current
                .as_ref()
                .map(|(source, _, _)| source.clone())
                .unwrap_or_else(|| tr(language, "gov.pricing.multiple_models").to_string());
            let pricing_match_status = pricing::pricing_match_status(&model).to_string();
            let (pricing_status, pricing_note) = if model == "multiple" {
                ("aggregate_estimate", tr(language, "gov.pricing.aggregate"))
            } else if row.unknown > 0 {
                (
                    "unpriced_or_unknown",
                    tr(language, "gov.pricing.unknown_model"),
                )
            } else if row.fallback > 0 {
                ("fallback_estimate", tr(language, "gov.pricing.fallback"))
            } else {
                ("catalog_estimate", tr(language, "gov.pricing.catalog"))
            };
            let pricing_note = if current
                .as_ref()
                .is_some_and(|(_, _, components)| (components.total - row.cost).abs() > 0.0001)
            {
                Message::new("gov.pricing.recalculated")
                    .arg("note", pricing_note)
                    .render_or(language, "")
            } else {
                pricing_note.to_string()
            };
            let (rates_per_million_usd, component_cost_usd, estimated_cost_usd) = current
                .map(|(_, rates, components)| {
                    let total = components.total;
                    (Some(rates), Some(components), Some(total))
                })
                .unwrap_or((None, None, None));
            ModelCostAudit {
                provider,
                model_provider,
                model,
                pricing_source,
                pricing_match_status,
                sessions: row.sessions,
                tokens: row.tokens,
                rates_per_million_usd,
                component_cost_usd,
                estimated_cost_usd,
                stored_estimated_cost_usd: round4(row.cost),
                pricing_status: pricing_status.to_string(),
                pricing_note,
            }
        })
        .collect::<Vec<_>>();
    let stored_estimated_cost_usd = round4(
        sessions
            .iter()
            .map(|session| session.metrics.cost_estimated)
            .sum(),
    );
    let current_estimated_cost_usd = by_provider_model
        .iter()
        .try_fold(0.0, |total, row| {
            row.estimated_cost_usd.map(|cost| total + cost)
        })
        .map(round4);
    by_provider_model.sort_by(|left, right| {
        let left_cost = left
            .estimated_cost_usd
            .unwrap_or(left.stored_estimated_cost_usd);
        let right_cost = right
            .estimated_cost_usd
            .unwrap_or(right.stored_estimated_cost_usd);
        right_cost
            .total_cmp(&left_cost)
            .then_with(|| left.provider.cmp(&right.provider))
            .then_with(|| left.model_provider.cmp(&right.model_provider))
            .then_with(|| left.model.cmp(&right.model))
    });
    CostAudit {
        pricing_source: pricing::pricing_source(),
        total_estimated_cost: stored_estimated_cost_usd,
        stored_estimated_cost_usd,
        current_estimated_cost_usd,
        pricing_coverage: coverage,
        by_provider_model,
    }
}

pub fn session_cost_audit(session: &Session) -> SessionCostAudit {
    session_cost_audit_with_language(session, Language::En)
}

pub fn session_cost_audit_with_language(session: &Session, language: Language) -> SessionCostAudit {
    let model = normalized_model(&session.metrics.model_used);
    let tokens = TokenBreakdown {
        input: session.metrics.tokens_input,
        output: session.metrics.tokens_output,
        cache_write: session.metrics.tokens_cache_w,
        cache_write_1h: session.metrics.tokens_cache_w_1h,
        cache_read: session.metrics.tokens_cache_r,
        total: total_tokens(session),
    };
    let pricing_match_status = if !session.metrics.provenance.pricing_match_status.is_empty() {
        session.metrics.provenance.pricing_match_status.clone()
    } else {
        pricing::pricing_match_status(&model).to_string()
    };
    let model_provider = if !session.metrics.provider.is_empty() {
        session.metrics.provider.clone()
    } else {
        pricing::extract_explicit_provider(&model).unwrap_or_default()
    };

    // For mixed-model sessions, reprice each model at its own rate when `model_usage` accounts
    // for all session tokens; never reprice the entire session using only the dominant model's rate.
    let (
        pricing_source,
        rates_per_million_usd,
        component_cost_usd,
        estimated_cost_usd,
        pricing_status,
        base_note,
    ) = if session.metrics.model_usage.len() > 1 {
        let (attr_in, attr_out, attr_cw, attr_cw_1h, attr_cr) = session
            .metrics
            .model_usage
            .values()
            .fold((0i64, 0i64, 0i64, 0i64, 0i64), |acc, u| {
                (
                    acc.0 + u.input,
                    acc.1 + u.output,
                    acc.2 + u.cache_write,
                    acc.3 + u.cache_write_1h,
                    acc.4 + u.cache_read,
                )
            });
        let complete = attr_in == tokens.input
            && attr_out == tokens.output
            && attr_cw == tokens.cache_write
            && attr_cw_1h == tokens.cache_write_1h
            && attr_cr == tokens.cache_read
            && !session
                .metrics
                .model_usage
                .keys()
                .any(|m| normalized_model(m) == "multiple");
        if complete {
            let mut in_cost = 0.0;
            let mut out_cost = 0.0;
            let mut cw_cost = 0.0;
            let mut cr_cost = 0.0;
            let mut has_unknown = false;
            let mut has_fallback = false;
            for (raw_model, usage) in &session.metrics.model_usage {
                let m = normalized_model(raw_model);
                let rate = pricing::lookup_price(&m);
                in_cost += usage.input as f64 / 1e6 * rate.input;
                out_cost += usage.output as f64 / 1e6 * rate.output;
                cw_cost += rate.cache_write_cost(usage.cache_write, usage.cache_write_1h);
                cr_cost += usage.cache_read as f64 / 1e6 * rate.cr;
                if matches!(m.as_str(), "default" | "unknown") {
                    has_unknown = true;
                } else if !pricing::has_specific_price(&m) {
                    has_fallback = true;
                }
            }
            let total = round4(in_cost + out_cost + cw_cost + cr_cost);
            let components = PriceBreakdown {
                input: round4(in_cost),
                output: round4(out_cost),
                cache_write: round4(cw_cost),
                cache_write_1h: None,
                cache_read: round4(cr_cost),
                total,
            };
            let (status, note) = if has_unknown {
                (
                    "unpriced_or_unknown",
                    tr(language, "gov.pricing.unknown_model_session"),
                )
            } else if has_fallback {
                ("fallback_estimate", tr(language, "gov.pricing.fallback"))
            } else {
                ("catalog_estimate", tr(language, "gov.pricing.catalog"))
            };
            (
                pricing::pricing_source(),
                None,
                Some(components),
                Some(total),
                status,
                note,
            )
        } else {
            (
                tr(language, "gov.pricing.multiple_models").to_string(),
                None,
                None,
                None,
                "aggregate_estimate",
                tr(language, "gov.pricing.aggregate"),
            )
        }
    } else {
        let current = current_cost_estimate(&model, &tokens);
        let (status, note) = if model == "multiple" {
            ("aggregate_estimate", tr(language, "gov.pricing.aggregate"))
        } else if matches!(model.as_str(), "default" | "unknown") {
            (
                "unpriced_or_unknown",
                tr(language, "gov.pricing.unknown_model_session"),
            )
        } else if pricing::has_specific_price(&model) {
            ("catalog_estimate", tr(language, "gov.pricing.catalog"))
        } else {
            ("fallback_estimate", tr(language, "gov.pricing.fallback"))
        };
        let source = current
            .as_ref()
            .map(|(source, _, _)| source.clone())
            .unwrap_or_else(|| tr(language, "gov.pricing.multiple_models").to_string());
        let (rates, components, total) = current
            .map(|(_, rates, components)| {
                let total = components.total;
                (Some(rates), Some(components), Some(total))
            })
            .unwrap_or((None, None, None));
        (source, rates, components, total, status, note)
    };
    let pricing_note = if estimated_cost_usd
        .is_some_and(|total| (total - session.metrics.cost_estimated).abs() > 0.0001)
    {
        Message::new("gov.pricing.recalculated")
            .arg("note", base_note)
            .render_or(language, "")
    } else {
        base_note.to_string()
    };
    SessionCostAudit {
        pricing_source,
        stored_pricing_source: if session.metrics.provenance.pricing_source.is_empty() {
            tr(language, "gov.pricing.not_recorded").to_string()
        } else {
            session.metrics.provenance.pricing_source.clone()
        },
        pricing_match_status,
        capability: session_capability(session),
        provider: session.metrics.source_tool.clone(),
        model_provider,
        model,
        tokens,
        rates_per_million_usd,
        component_cost_usd,
        estimated_cost_usd,
        stored_estimated_cost_usd: round4(session.metrics.cost_estimated),
        pricing_status: pricing_status.to_string(),
        pricing_note,
    }
}

pub fn recommendations(sessions: &[Session]) -> Vec<Recommendation> {
    recommendations_with_language(sessions, Language::En)
}

pub fn recommendations_with_language(
    sessions: &[Session],
    language: Language,
) -> Vec<Recommendation> {
    let mut items = Vec::new();
    for session in sessions {
        let loop_cost = session.diagnostics.loop_cost.total_loop_cost;
        if loop_cost > 0.0 {
            items.push(recommendation(
                "retry-loop",
                severity_from_cost(loop_cost),
                "retry_loop",
                tr(language, "gov.rec.retry_loop.title"),
                Message::new("gov.rec.retry_loop.rationale")
                    .arg(
                        "count",
                        session.diagnostics.loop_cost.retry_events
                            + session.diagnostics.loop_cost.loop_groups,
                    )
                    .render_or(language, ""),
                vec![
                    format!("session={}", session.name),
                    format!("loop_cost=${loop_cost:.4}"),
                ],
                loop_cost,
                0,
                "medium",
                tr(language, "gov.rec.retry_loop.action"),
                "agenttrace --diagnostics --inspect 1 -f json",
            ));
        }
        if session.metrics.tool_calls_fail > 0 {
            items.push(recommendation(
                "tool-failures",
                if session.metrics.tool_calls_fail >= 3 {
                    "high"
                } else {
                    "medium"
                },
                "tool_failure",
                tr(language, "gov.rec.tool_failures.title"),
                tr(language, "gov.rec.tool_failures.rationale").to_string(),
                vec![
                    format!("session={}", session.name),
                    format!("failed_calls={}", session.metrics.tool_calls_fail),
                ],
                session.metrics.cost_estimated * session.metrics.tool_calls_fail as f64
                    / session.metrics.tool_calls_total.max(1) as f64,
                0,
                "high",
                tr(language, "gov.rec.tool_failures.action"),
                "agenttrace --sessions --sort failures --limit 20",
            ));
        }
        let context = &session.diagnostics.context_utilization;
        if matches!(context.risk_level.as_str(), "warning" | "critical") {
            items.push(recommendation(
                "context-pressure",
                &context.risk_level,
                "context",
                tr(language, "gov.rec.context_pressure.title"),
                tr(language, "gov.rec.context_pressure.rationale").to_string(),
                vec![
                    format!("session={}", session.name),
                    format!("utilization={:.1}%", context.utilization_pct),
                ],
                session.metrics.cost_estimated * 0.2,
                (context.conversation_history / 5) as i64,
                "medium",
                tr(language, "gov.rec.context_pressure.action"),
                "agenttrace --context-trends --project <project> -f json",
            ));
        }
        if let Some(slow) = session
            .diagnostics
            .tool_latencies
            .iter()
            .find(|item| item.is_slow || item.timeouts > 0)
        {
            items.push(recommendation(
                "slow-tool",
                if slow.timeouts > 0 { "high" } else { "medium" },
                "latency",
                tr(language, "gov.rec.slow_tool.title"),
                tr(language, "gov.rec.slow_tool.rationale").to_string(),
                vec![
                    format!("session={}", session.name),
                    format!(
                        "tool={} p95={:.1}s timeouts={}",
                        slow.tool_name, slow.p95_sec, slow.timeouts
                    ),
                ],
                session.metrics.cost_estimated * 0.1,
                0,
                "high",
                tr(language, "gov.rec.slow_tool.action"),
                "agenttrace --diagnostics --inspect 1 -f json",
            ));
        }
        if !session.diagnostics.secret_findings.is_empty() {
            let total: usize = session
                .diagnostics
                .secret_findings
                .iter()
                .map(|f| f.count)
                .sum();
            let kinds = session
                .diagnostics
                .secret_findings
                .iter()
                .map(|f| f.kind.as_str())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>()
                .join(",");
            // Omit prompt-derived `session.name` so opening-prompt secrets are never echoed.
            items.push(recommendation(
                "secret-exposure",
                "critical",
                "security",
                tr(language, "gov.rec.secret_exposure.title"),
                Message::new("gov.rec.secret_exposure.rationale")
                    .arg("count", total)
                    .render_or(language, ""),
                vec![format!("secret_hits={total}"), format!("kinds={kinds}")],
                0.0,
                0,
                "high",
                tr(language, "gov.rec.secret_exposure.action"),
                "agenttrace --waste -f json",
            ));
        }
        if session.metrics.cache_bust_events > 0 && session.metrics.cache_bust_cost >= 0.25 {
            let mut evidence = Vec::new();
            if session.diagnostics.secret_findings.is_empty() {
                evidence.push(format!("session={}", session.name));
            }
            evidence.push(format!("cache_busts={}", session.metrics.cache_bust_events));
            evidence.push(format!(
                "cache_bust_cost=${:.4}",
                session.metrics.cache_bust_cost
            ));
            items.push(recommendation(
                "cache-bust",
                severity_from_cost(session.metrics.cache_bust_cost),
                "cache",
                tr(language, "gov.rec.cache_bust.title"),
                Message::new("gov.rec.cache_bust.rationale")
                    .arg("count", session.metrics.cache_bust_events)
                    .render_or(language, ""),
                evidence,
                session.metrics.cache_bust_cost,
                0,
                "high",
                tr(language, "gov.rec.cache_bust.action"),
                "agenttrace --waste -f json",
            ));
        }
        if let Some(ineff) = session
            .diagnostics
            .file_inefficiencies
            .iter()
            .find(|item| item.severity == "high")
        {
            let mut evidence = Vec::new();
            if session.diagnostics.secret_findings.is_empty() {
                evidence.push(format!("session={}", session.name));
            }
            evidence.push(format!(
                "{}={} ({}x)",
                ineff.kind, ineff.target, ineff.count
            ));
            items.push(recommendation(
                "file-inefficiency",
                "medium",
                "file_efficiency",
                tr(language, "gov.rec.file_inefficiency.title"),
                tr(language, "gov.rec.file_inefficiency.rationale").to_string(),
                evidence,
                session.metrics.cost_estimated * 0.1,
                0,
                "medium",
                tr(language, "gov.rec.file_inefficiency.action"),
                "agenttrace --waste -f json",
            ));
        }
    }
    let mut deduped: BTreeMap<(String, String), Recommendation> = BTreeMap::new();
    for item in items {
        let key = (item.category.clone(), item.title.clone());
        match deduped.get(&key) {
            Some(existing) if recommendation_rank(existing) >= recommendation_rank(&item) => {}
            _ => {
                deduped.insert(key, item);
            }
        }
    }
    let mut items = deduped.into_values().collect::<Vec<_>>();
    items.sort_by(|left, right| {
        recommendation_rank(right)
            .cmp(&recommendation_rank(left))
            .then_with(|| left.id.cmp(&right.id))
    });
    items
}

pub fn mcp_governance(sessions: &[Session]) -> McpGovernance {
    mcp_governance_with_language(sessions, Language::En)
}

pub fn mcp_governance_with_language(sessions: &[Session], language: Language) -> McpGovernance {
    mcp_governance_inner(sessions, None, language)
}

/// Discovers locally configured MCP server names (read-only; inspects server keys only,
/// never reads env vars, headers, tokens, or command arguments).
pub fn discover_configured_mcp_servers() -> BTreeSet<String> {
    let Some(home) = std::env::var_os("HOME").map(std::path::PathBuf::from) else {
        return BTreeSet::new();
    };
    let claude_dir = std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| home.join(".claude"));
    let codex_dir = std::env::var_os("CODEX_HOME")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| home.join(".codex"));
    discover_configured_mcp_servers_from(&[
        home.join(".claude.json"),
        claude_dir.join("settings.json"),
        codex_dir.join("config.toml"),
    ])
}

fn discover_configured_mcp_servers_from(paths: &[std::path::PathBuf]) -> BTreeSet<String> {
    let mut servers = BTreeSet::new();
    for path in paths {
        let Ok(raw) = std::fs::read_to_string(path) else {
            continue;
        };
        if path.extension().and_then(|e| e.to_str()) == Some("toml") {
            // Match `[mcp_servers.<name>]` or `[mcp_servers."<name>"]` section headers only.
            for line in raw.lines() {
                if let Some(rest) = line.trim().strip_prefix("[mcp_servers.") {
                    if let Some(name) = parse_toml_mcp_server_key(rest) {
                        servers.insert(name);
                    }
                }
            }
        } else if let Ok(serde_json::Value::Object(doc)) =
            serde_json::from_str::<serde_json::Value>(&raw)
        {
            if let Some(mcp) = doc.get("mcpServers").and_then(serde_json::Value::as_object) {
                for name in mcp.keys() {
                    if !name.trim().is_empty() {
                        servers.insert(name.trim().to_string());
                    }
                }
            }
        }
    }
    servers
}

fn parse_toml_mcp_server_key(rest: &str) -> Option<String> {
    let rest = rest.trim_start();
    let (name, tail) = if let Some(after_open) = rest.strip_prefix('"') {
        let mut out = String::new();
        let mut escaped = false;
        let mut end = None;
        for (idx, ch) in after_open.char_indices() {
            if escaped {
                out.push(ch);
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                end = Some(idx);
                break;
            } else {
                out.push(ch);
            }
        }
        let end = end?;
        (out, &after_open[end + 1..])
    } else if let Some(after_open) = rest.strip_prefix('\'') {
        let end = after_open.find('\'')?;
        (after_open[..end].to_string(), &after_open[end + 1..])
    } else {
        let end = rest.find(['.', ']', ' ', '\t'])?;
        (rest[..end].to_string(), &rest[end..])
    };
    let tail = tail.trim_start();
    if !(tail.starts_with(']') || (tail.starts_with('.') && tail.contains(']'))) {
        return None;
    }
    let name = name.trim();
    (!name.is_empty()).then(|| name.to_string())
}

pub fn mcp_governance_with_configured(
    sessions: &[Session],
    configured: &BTreeSet<String>,
    language: Language,
) -> McpGovernance {
    mcp_governance_inner(sessions, Some(configured), language)
}

fn mcp_governance_inner(
    sessions: &[Session],
    configured: Option<&BTreeSet<String>>,
    language: Language,
) -> McpGovernance {
    #[derive(Default)]
    struct Aggregate {
        invoked: BTreeSet<String>,
        calls: usize,
        failed: usize,
    }
    let mut rows: BTreeMap<String, Aggregate> = BTreeMap::new();
    for session in sessions {
        let session_key = format!("{}:{}", session.path, session.metrics.session_start);
        for (tool, count) in &session.metrics.tool_usage {
            let Some(server) = mcp_server_name(tool) else {
                continue;
            };
            let row = rows.entry(server).or_default();
            row.invoked.insert(session_key.clone());
            row.calls += count;
        }
        for warning in &session.tool_warnings {
            if let Some(server) = mcp_server_name(&warning.tool_name) {
                rows.entry(server).or_default().failed += warning.count;
            }
        }
    }
    if let Some(configured_servers) = configured {
        for server in configured_servers {
            rows.entry(server.clone()).or_default();
        }
    }
    let items = rows
        .into_iter()
        .map(|(server, row)| {
            let invoked_sessions = row.invoked.len();
            let is_configured = configured.is_some_and(|set| set.contains(&server));
            // Local config shows which servers are configured now, not which historical
            // sessions loaded them; never invent loaded_sessions or coverage_pct.
            let estimated_schema_tokens = is_configured.then_some(1_500);
            let recommendation = if invoked_sessions == 0 && is_configured {
                tr(language, "gov.mcp.unused_configured")
            } else if row.failed > 0 {
                tr(language, "gov.mcp.investigate_failures")
            } else {
                tr(language, "gov.mcp.material_usage")
            };
            McpGovernanceItem {
                server,
                loaded_sessions: None,
                invoked_sessions,
                tool_calls: row.calls,
                failed_calls: row.failed,
                coverage_pct: None,
                estimated_schema_tokens,
                recommendation: recommendation.to_string(),
                confidence: tr(language, "gov.mcp.confidence").to_string(),
            }
        })
        .collect();
    let methodology = if configured.is_some_and(|set| !set.is_empty()) {
        tr(language, "gov.mcp.methodology_with_config")
    } else {
        tr(language, "gov.mcp.methodology")
    };
    McpGovernance {
        items,
        methodology: methodology.to_string(),
    }
}

pub fn context_trends(sessions: &[Session]) -> ContextTrend {
    context_trends_with_language(sessions, Language::En)
}

pub fn context_trends_with_language(sessions: &[Session], language: Language) -> ContextTrend {
    let mut totals = ContextAggregate::default();
    let mut projects: BTreeMap<String, ContextAggregate> = BTreeMap::new();
    for session in sessions {
        let project = project_name(session);
        add_context_session(&mut totals, session);
        add_context_session(projects.entry(project).or_default(), session);
    }
    let totals_view = context_totals(&totals);
    let mut projects = projects
        .into_iter()
        .map(|(project, value)| ProjectContextTrend {
            project,
            sessions: value.sessions,
            avg_context_utilization_pct: if value.sessions == 0 {
                0.0
            } else {
                round4(value.context / value.sessions as f64)
            },
            cache_effectiveness_pct: pct(
                value.cache_read,
                value.input + value.cache_write + value.cache_read,
            ),
            repeated_file_reads: value
                .files
                .values()
                .map(|count| count.saturating_sub(1))
                .sum(),
            read_to_write_ratio: ratio(value.reads, value.writes),
            cost_per_output_token: if value.output == 0 {
                0.0
            } else {
                round4(value.cost / value.output as f64)
            },
        })
        .collect::<Vec<_>>();
    projects.sort_by(|left, right| {
        right
            .sessions
            .cmp(&left.sessions)
            .then_with(|| left.project.cmp(&right.project))
    });
    ContextTrend {
        methodology: tr(language, "gov.context.methodology").to_string(),
        totals: totals_view,
        projects,
    }
}

pub fn delivery_evidence(sessions: &[Session]) -> DeliveryEvidence {
    delivery_evidence_inner(sessions, false, Language::En)
}

pub fn delivery_evidence_with_language(
    sessions: &[Session],
    language: Language,
) -> DeliveryEvidence {
    delivery_evidence_inner(sessions, false, language)
}

pub fn delivery_evidence_with_git(sessions: &[Session]) -> DeliveryEvidence {
    delivery_evidence_inner(sessions, true, Language::En)
}

pub fn delivery_evidence_with_git_and_language(
    sessions: &[Session],
    language: Language,
) -> DeliveryEvidence {
    delivery_evidence_inner(sessions, true, language)
}

fn delivery_evidence_inner(
    sessions: &[Session],
    inspect_git: bool,
    language: Language,
) -> DeliveryEvidence {
    let commits = if inspect_git {
        git_commits_by_root(sessions)
    } else {
        Default::default()
    };
    let mut summary = DeliverySummary::default();
    let mut records = Vec::new();
    for session in sessions {
        let project = resolve_project(session);
        let authority = &session.metrics.tool_authority;
        let matching_commits = commits
            .get(&project.root)
            .map(|commits| commits_for_session(commits, session))
            .unwrap_or_default();
        let (level, mut evidence, confidence) = if !matching_commits.is_empty() {
            (
                "strong",
                vec![Message::new("gov.delivery.commits_overlap")
                    .arg("count", matching_commits.len())
                    .render_or(language, "")],
                "medium",
            )
        } else if authority.get("external_publish").copied().unwrap_or(0) > 0 {
            (
                "medium",
                vec![tr(language, "gov.delivery.external_publish").to_string()],
                "medium",
            )
        } else if authority.get("git_write").copied().unwrap_or(0) > 0 {
            (
                "medium",
                vec![tr(language, "gov.delivery.git_write").to_string()],
                "medium",
            )
        } else if authority.get("write_files").copied().unwrap_or(0) > 0 {
            (
                "weak",
                vec![tr(language, "gov.delivery.write_files").to_string()],
                "medium",
            )
        } else if authority.get("network_access").copied().unwrap_or(0) > 0
            || session.metrics.tool_calls_total > 0
        {
            (
                "non_code",
                vec![tr(language, "gov.delivery.non_code").to_string()],
                "low",
            )
        } else {
            (
                "none",
                vec![tr(language, "gov.delivery.none").to_string()],
                "low",
            )
        };
        if inspect_git && matching_commits.is_empty() && !project.root.is_empty() {
            evidence.push(tr(language, "gov.delivery.no_overlap").to_string());
        }
        match level {
            "strong" => summary.strong += 1,
            "medium" => summary.medium += 1,
            "weak" => summary.weak += 1,
            "non_code" => summary.non_code += 1,
            _ => summary.none += 1,
        }
        records.push(SessionDeliveryEvidence {
            session: session.name.clone(),
            project: project.display_name,
            level: level.to_string(),
            evidence,
            confidence: Message::new("gov.delivery.confidence")
                .arg("confidence", confidence)
                .render_or(language, ""),
        });
    }
    records.sort_by(|left, right| {
        left.level
            .cmp(&right.level)
            .then_with(|| left.session.cmp(&right.session))
    });
    DeliveryEvidence {
        methodology: if inspect_git {
            tr(language, "gov.delivery.methodology_git")
        } else {
            tr(language, "gov.delivery.methodology_light")
        }
        .to_string(),
        summary,
        sessions: records,
    }
}

#[derive(Clone)]
struct GitCommit {
    timestamp: DateTime<Utc>,
}

fn git_commits_by_root(sessions: &[Session]) -> BTreeMap<String, Vec<GitCommit>> {
    let roots = sessions
        .iter()
        .map(resolve_project)
        .map(|project| project.root)
        .filter(|root| !root.is_empty())
        .collect::<BTreeSet<_>>();
    roots
        .into_iter()
        .filter_map(|root| git_commits(&root).map(|commits| (root, commits)))
        .collect()
}

fn git_commits(root: &str) -> Option<Vec<GitCommit>> {
    let output = Command::new("git")
        .args(["-C", root, "log", "--all", "--format=%ct"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| line.parse::<i64>().ok())
            .filter_map(|timestamp| DateTime::from_timestamp(timestamp, 0))
            .map(|timestamp| GitCommit { timestamp })
            .collect(),
    )
}

fn commits_for_session<'a>(commits: &'a [GitCommit], session: &Session) -> Vec<&'a GitCommit> {
    let Some(start) = parse_timestamp(&session.metrics.session_start) else {
        return Vec::new();
    };
    let end = parse_timestamp(&session.metrics.session_end).unwrap_or(start);
    let start = start - Duration::minutes(2);
    let end = end + Duration::minutes(5);
    commits
        .iter()
        .filter(|commit| commit.timestamp >= start && commit.timestamp <= end)
        .collect()
}

fn parse_timestamp(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|value| value.with_timezone(&Utc))
}

fn normalized_model(model: &str) -> String {
    if model.trim().is_empty() {
        "unknown".to_string()
    } else {
        model.to_string()
    }
}

#[allow(clippy::too_many_arguments)]
fn recommendation(
    id: &str,
    severity: &str,
    category: &str,
    title: &str,
    rationale: String,
    evidence: Vec<String>,
    estimated_savings_usd: f64,
    estimated_savings_tokens: i64,
    confidence: &str,
    action: &str,
    validation_command: &str,
) -> Recommendation {
    Recommendation {
        id: id.to_string(),
        priority: priority(severity).to_string(),
        severity: severity.to_string(),
        category: category.to_string(),
        title: title.to_string(),
        rationale,
        evidence,
        estimated_savings_usd: round4(estimated_savings_usd.max(0.0)),
        estimated_savings_tokens: estimated_savings_tokens.max(0),
        confidence: confidence.to_string(),
        action: action.to_string(),
        validation_command: validation_command.to_string(),
    }
}

fn recommendation_rank(item: &Recommendation) -> (u8, i64, i64, String) {
    (
        severity_rank(&item.severity),
        (item.estimated_savings_usd * 10_000.0) as i64,
        item.estimated_savings_tokens,
        item.title.clone(),
    )
}
fn severity_rank(value: &str) -> u8 {
    match value {
        "critical" => 4,
        "high" => 3,
        "warning" | "medium" => 2,
        _ => 1,
    }
}
fn priority(value: &str) -> &'static str {
    match severity_rank(value) {
        4 => "P0",
        3 => "P1",
        2 => "P2",
        _ => "P3",
    }
}
fn severity_from_cost(value: f64) -> &'static str {
    if value >= 10.0 {
        "high"
    } else {
        "medium"
    }
}
fn mcp_server_name(tool: &str) -> Option<String> {
    let tool = tool.trim();
    if let Some(value) = tool.strip_prefix("mcp__") {
        return value
            .split("__")
            .next()
            .filter(|value| !value.is_empty())
            .map(str::to_string);
    }
    if tool.starts_with("mcp_rca_mcp_") {
        return Some("rca-mcp".to_string());
    }
    None
}
fn pct(numerator: i64, denominator: i64) -> f64 {
    if denominator <= 0 {
        0.0
    } else {
        round4(numerator as f64 / denominator as f64 * 100.0)
    }
}
fn ratio(numerator: usize, denominator: usize) -> f64 {
    if denominator == 0 {
        0.0
    } else {
        round4(numerator as f64 / denominator as f64)
    }
}
fn add_context_session(aggregate: &mut ContextAggregate, session: &Session) {
    aggregate.sessions += 1;
    aggregate.context += session.diagnostics.context_utilization.utilization_pct;
    match session.diagnostics.context_utilization.risk_level.as_str() {
        "critical" => aggregate.critical += 1,
        "warning" => aggregate.warnings += 1,
        _ => {}
    }
    aggregate.cache_read += session.metrics.tokens_cache_r;
    aggregate.cache_write += session.metrics.tokens_cache_w;
    aggregate.input += session.metrics.tokens_input;
    aggregate.output += session.metrics.tokens_output;
    aggregate.cost += session.metrics.cost_estimated;
    aggregate.reads += session
        .metrics
        .tool_usage
        .iter()
        .filter(|(tool, _)| is_read_tool(tool))
        .map(|(_, count)| count)
        .sum::<usize>();
    aggregate.writes += session
        .metrics
        .tool_usage
        .iter()
        .filter(|(tool, _)| is_write_tool(tool))
        .map(|(_, count)| count)
        .sum::<usize>();
    for (file, count) in &session.metrics.file_usage {
        *aggregate.files.entry(file.clone()).or_default() += count;
    }
}
fn context_totals(value: &ContextAggregate) -> ContextTrendTotals {
    ContextTrendTotals {
        sessions: value.sessions,
        context_warning_sessions: value.warnings,
        context_critical_sessions: value.critical,
        repeated_file_reads: value
            .files
            .values()
            .map(|count| count.saturating_sub(1))
            .sum(),
        cache_effectiveness_pct: pct(
            value.cache_read,
            value.input + value.cache_write + value.cache_read,
        ),
        read_to_write_ratio: ratio(value.reads, value.writes),
        output_cost_per_million_tokens: if value.output == 0 {
            0.0
        } else {
            round4(value.cost / value.output as f64 * 1e6)
        },
    }
}
fn is_read_tool(tool: &str) -> bool {
    let tool = tool.to_ascii_lowercase();
    ["read", "glob", "grep", "find", "list", "view"]
        .iter()
        .any(|token| tool.contains(token))
}
fn is_write_tool(tool: &str) -> bool {
    let tool = tool.to_ascii_lowercase();
    ["write", "edit", "patch", "replace", "delete", "create"]
        .iter()
        .any(|token| tool.contains(token))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Diagnostics, Metrics, ToolWarning};

    fn session(name: &str) -> Session {
        Session {
            name: name.to_string(),
            path: format!("/tmp/{name}.jsonl"),
            cwd: "/tmp/project".to_string(),
            metrics: Metrics {
                model_used: "unknown".to_string(),
                tokens_input: 100,
                tokens_output: 20,
                cost_estimated: 1.0,
                ..Metrics::default()
            },
            anomalies: Vec::new(),
            health: 80,
            tool_warnings: Vec::new(),
            diagnostics: Diagnostics::default(),
        }
    }

    #[test]
    fn audit_marks_unknown_models_without_claiming_exact_pricing() {
        let audit = cost_audit(&[session("unknown-model")]);
        assert_eq!(audit.pricing_coverage.unpriced_or_unknown_sessions, 1);
        assert_eq!(audit.pricing_coverage.exact_pricing_pct, 0.0);
        assert_eq!(
            audit.by_provider_model[0].pricing_status,
            "unpriced_or_unknown"
        );
        let audit_json = serde_json::to_value(&audit).expect("cost audit json");
        assert_eq!(audit_json["stored_estimated_cost_usd"], 1.0);
        assert!(audit_json["current_estimated_cost_usd"].as_f64().is_some());
        assert!(
            audit_json["by_provider_model"][0]["stored_estimated_cost_usd"]
                .as_f64()
                .is_some()
        );
        let mut historical = session("unknown-model");
        historical.metrics.provenance.pricing_source = "historic price source".to_string();
        let session_audit = session_cost_audit(&historical);
        assert_eq!(session_audit.pricing_status, "unpriced_or_unknown");
        assert_eq!(session_audit.capability, "aggregate");
        assert_eq!(
            session_audit.pricing_source,
            pricing::pricing_source_for("unknown")
        );
        assert_eq!(session_audit.stored_pricing_source, "historic price source");
        assert!(session_audit.pricing_note.contains("generic"));
        let json = serde_json::to_value(&session_audit).expect("session audit json");
        assert_eq!(json["stored_estimated_cost_usd"], 1.0);
        assert!(json["estimated_cost_usd"].as_f64().is_some());
    }

    #[test]
    fn audit_marks_sqlite_multi_model_aggregates_without_exact_pricing() {
        let mut value = session("aggregate");
        value.metrics.model_used = "multiple".to_string();
        value.metrics.source_tool = "opencode_db".to_string();
        value.metrics.provenance.pricing_source = "SQLite aggregate: multiple models".to_string();
        let audit = session_cost_audit(&value);
        assert_eq!(audit.pricing_status, "aggregate_estimate");
        assert_eq!(audit.pricing_source, "unavailable: multiple models");
        assert_eq!(
            audit.stored_pricing_source,
            "SQLite aggregate: multiple models"
        );
        assert!(audit.rates_per_million_usd.is_none());
        assert!(audit.component_cost_usd.is_none());
        assert!(audit.estimated_cost_usd.is_none());
        assert_eq!(audit.stored_estimated_cost_usd, 1.0);
        assert!(audit.pricing_note.contains("multiple model IDs"));

        let aggregate = cost_audit(&[value]);
        assert!(aggregate.current_estimated_cost_usd.is_none());
        assert!(aggregate.by_provider_model[0].estimated_cost_usd.is_none());
        assert!(aggregate.by_provider_model[0].component_cost_usd.is_none());
    }

    #[test]
    fn recommendations_rank_context_pressure_before_low_severity_findings() {
        let mut pressured = session("pressured");
        pressured.diagnostics.context_utilization.risk_level = "critical".to_string();
        pressured.diagnostics.context_utilization.utilization_pct = 110.0;
        pressured
            .diagnostics
            .context_utilization
            .conversation_history = 1_000;
        let mut looping = session("looping");
        looping.diagnostics.loop_cost.total_loop_cost = 0.5;
        looping.diagnostics.loop_cost.loop_groups = 1;
        let items = recommendations(&[looping, pressured]);
        assert_eq!(items[0].category, "context");
        assert_eq!(items[0].priority, "P0");
    }

    #[test]
    fn mcp_governance_never_invents_loaded_coverage() {
        let mut value = session("mcp");
        value
            .metrics
            .tool_usage
            .insert("mcp__demo__lookup".to_string(), 2);
        value.tool_warnings.push(ToolWarning {
            tool_name: "mcp__demo__lookup".to_string(),
            pattern: "fail_retry_chain".to_string(),
            count: 1,
            detail: String::new(),
            severity: "high".to_string(),
            i18n: Default::default(),
        });
        let item = &mcp_governance(&[value]).items[0];
        assert_eq!(item.server, "demo");
        assert_eq!(item.invoked_sessions, 1);
        assert_eq!(item.loaded_sessions, None);
        assert_eq!(item.coverage_pct, None);
        assert_eq!(item.failed_calls, 1);
    }

    #[test]
    fn delivery_without_git_keeps_authority_evidence_heuristic() {
        let mut value = session("delivery");
        value
            .metrics
            .tool_authority
            .insert("git_write".to_string(), 1);
        let report = delivery_evidence(&[value]);
        assert_eq!(report.summary.medium, 1);
        assert!(report.methodology.contains("heuristic"));
        assert!(report.sessions[0].confidence.contains("not attributable"));
    }

    #[test]
    fn mcp_governance_with_configured_surfaces_unused_servers() {
        let mut used = session("mcp-used");
        used.metrics
            .tool_usage
            .insert("mcp__github__list_issues".to_string(), 3);
        let configured = BTreeSet::from(["github".to_string(), "ghost-server".to_string()]);
        let report = mcp_governance_with_configured(&[used], &configured, Language::En);
        let ghost = report
            .items
            .iter()
            .find(|item| item.server == "ghost-server")
            .expect("ghost server listed");
        assert_eq!(ghost.invoked_sessions, 0);
        assert_eq!(ghost.loaded_sessions, None);
        assert_eq!(ghost.coverage_pct, None);
        assert_eq!(ghost.estimated_schema_tokens, Some(1_500));
        assert!(ghost.recommendation.contains("never invoked"));

        let github = report
            .items
            .iter()
            .find(|item| item.server == "github")
            .expect("github server listed");
        assert_eq!(github.invoked_sessions, 1);
        assert_eq!(github.loaded_sessions, None);
        assert_eq!(github.coverage_pct, None);
    }

    #[test]
    fn toml_mcp_discovery_preserves_quoted_dotted_server_names() {
        let dir = std::env::temp_dir().join(format!("agenttrace-mcp-toml-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("config.toml");
        std::fs::write(
            &path,
            "[mcp_servers.github]\n[mcp_servers.\"team.tools\"]\n[mcp_servers.'corp.search'.env]\n",
        )
        .expect("write toml");
        let found = discover_configured_mcp_servers_from(&[path]);
        assert!(found.contains("github"));
        assert!(found.contains("team.tools"));
        assert!(found.contains("corp.search"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mixed_model_audit_splits_providers_accounts_remainder_and_reprices_per_model() {
        let mut mixed = session("mixed-session");
        mixed.metrics.source_tool = "claude_code".to_string();
        mixed.metrics.model_used = "claude-opus-5-5".to_string();
        mixed.metrics.provider = "anthropic".to_string();
        mixed.metrics.tokens_cache_w = 2_000_000;
        mixed.metrics.tokens_cache_w_1h = 1_000_000;
        mixed.metrics.tokens_input = 0;
        mixed.metrics.tokens_output = 0;
        let opus_rate = pricing::lookup_price("claude-opus-5-5");
        let haiku_rate = pricing::lookup_price("claude-haiku-5-5");
        let opus_cost = round4(opus_rate.cache_write_cost(1_000_000, 1_000_000));
        let haiku_cost = round4(haiku_rate.cache_write_cost(1_000_000, 0));
        mixed.metrics.cost_estimated = round4(opus_cost + haiku_cost);
        mixed.metrics.model_usage.insert(
            "claude-opus-5-5".to_string(),
            crate::ModelUsage {
                cache_write: 1_000_000,
                cache_write_1h: 1_000_000,
                cost_estimated: opus_cost,
                ..Default::default()
            },
        );
        mixed.metrics.model_usage.insert(
            "claude-haiku-5-5".to_string(),
            crate::ModelUsage {
                cache_write: 1_000_000,
                cost_estimated: haiku_cost,
                ..Default::default()
            },
        );
        let sa = session_cost_audit(&mixed);
        assert!(sa.rates_per_million_usd.is_none());
        assert_eq!(sa.estimated_cost_usd, Some(mixed.metrics.cost_estimated));
        assert_eq!(sa.pricing_status, "catalog_estimate");

        // Adding unattributed tokens creates a remainder row and lowers pricing coverage.
        mixed.metrics.tokens_input = 500;
        let audit = cost_audit(&[mixed.clone()]);
        assert_eq!(audit.by_provider_model.len(), 3);
        assert_eq!(audit.pricing_coverage.unpriced_or_unknown_sessions, 1);
        assert_eq!(audit.pricing_coverage.priced_sessions, 0);
        let incomplete_sa = session_cost_audit(&mixed);
        assert!(incomplete_sa.estimated_cost_usd.is_none());
        assert_eq!(incomplete_sa.pricing_status, "aggregate_estimate");

        // Secret exposure recommendation must never echo prompt-derived session.name.
        let mut leaky = session("my prompt with ghp_secret123");
        leaky
            .diagnostics
            .secret_findings
            .push(crate::SecretFinding {
                kind: "github_pat".to_string(),
                surface: "user".to_string(),
                count: 1,
            });
        let recs = recommendations(&[leaky]);
        let sec = recs
            .iter()
            .find(|r| r.id == "secret-exposure")
            .expect("secret recommendation");
        assert!(sec
            .evidence
            .iter()
            .all(|e| !e.contains("ghp_secret123") && !e.starts_with("session=")));
    }

    #[test]
    fn context_trends_includes_cache_write_in_denominator() {
        let mut s = session("cached");
        s.metrics.tokens_input = 100;
        s.metrics.tokens_cache_w = 100;
        s.metrics.tokens_cache_r = 800;
        let trends = context_trends(&[s]);
        assert!((trends.totals.cache_effectiveness_pct - 80.0).abs() < 0.01);
    }
}
