use crate::{
    extract_tool_call_files, normalize_tool_args, round4, Event, Language, Message, Metrics,
    RiskSignal, SecretFinding, Session,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Diagnostics {
    pub loop_cost: LoopCost,
    pub loop_fingerprints: Vec<LoopFingerprint>,
    pub tool_latencies: Vec<ToolLatency>,
    pub context_utilization: ContextUtilization,
    pub large_params: Vec<LargeParam>,
    pub unused_tools: Vec<UnusedTool>,
    pub stuck_patterns: Vec<StuckPattern>,
    pub steps: Vec<TraceStep>,
    /// Zero-leak secret exposure counts (never stores secret values).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secret_findings: Vec<SecretFinding>,
    /// High-risk shell or credential-path signals (never stores raw args).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub risk_signals: Vec<RiskSignal>,
    /// File re-reads, junk-directory reads, edit churn, and edit-without-read signals.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub file_inefficiencies: Vec<FileInefficiency>,
    /// Alternating A-B-A-B tool cycles (for example repeated Edit -> Bash failure loops).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub alternating_loops: Vec<AlternatingLoop>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileInefficiency {
    pub kind: String,
    pub target: String,
    pub count: usize,
    pub severity: String,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Message::is_empty")]
    pub i18n: Message,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlternatingLoop {
    pub tool_a: String,
    pub tool_b: String,
    pub cycles: usize,
    pub severity: String,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Message::is_empty")]
    pub i18n: Message,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraceStep {
    pub kind: String,
    pub name: String,
    pub started_at: String,
    pub ended_at: String,
    pub duration_sec: f64,
    pub status: String,
    pub tokens: i64,
    pub call_id: String,
    pub parent_id: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LoopCost {
    pub retry_cost: f64,
    pub tool_loop_cost: f64,
    pub total_loop_cost: f64,
    pub retry_events: usize,
    pub loop_groups: usize,
    pub loop_type: String,
    pub turns: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoopFingerprint {
    pub tool_name: String,
    pub result_hash: String,
    pub count: usize,
    pub first_index: usize,
    pub last_index: usize,
    pub severity: String,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Message::is_empty")]
    pub i18n: Message,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolLatency {
    pub tool_name: String,
    pub count: usize,
    pub avg_sec: f64,
    pub p95_sec: f64,
    pub max_sec: f64,
    pub min_sec: f64,
    /// Results that explicitly report a timeout.
    pub timeouts: usize,
    /// Calls with no matching result (interrupted, truncated, or unparsed); completion is unknown.
    #[serde(default)]
    pub unmatched: usize,
    pub is_slow: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ContextUtilization {
    pub estimated_total: usize,
    pub tool_definitions: usize,
    pub conversation_history: usize,
    pub system_prompt: usize,
    pub available_for_task: usize,
    pub utilization_pct: f64,
    pub risk_level: String,
    pub suggestion: String,
    #[serde(default, skip_serializing_if = "Message::is_empty")]
    pub suggestion_i18n: Message,
    /// `"measured_peak_tokens"` when computed from usage records, `"estimated_from_text"` otherwise.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub measurement: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LargeParam {
    pub tool_name: String,
    pub size: usize,
    pub risk: String,
    pub timestamp: String,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Message::is_empty")]
    pub i18n: Message,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnusedTool {
    pub tool_name: String,
    pub call_count: usize,
    pub level: String,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Message::is_empty")]
    pub i18n: Message,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StuckPattern {
    pub pattern: String,
    pub description: String,
    pub severity: String,
    #[serde(default, skip_serializing_if = "Message::is_empty")]
    pub i18n: Message,
}

impl StuckPattern {
    fn new(pattern: &str, severity: &str, message: Message) -> Self {
        Self {
            pattern: pattern.to_string(),
            description: message.render_or(Language::En, ""),
            severity: severity.to_string(),
            i18n: message,
        }
    }

    pub fn description_for(&self, language: Language) -> String {
        self.i18n.render_or(language, &self.description)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct FixSuggestion {
    pub title: String,
    pub description: String,
    pub action: String,
    pub severity: String,
    pub category: String,
}

impl FixSuggestion {
    /// Localized (title, description, action).
    pub fn text_for(&self, language: Language) -> (String, String, String) {
        let part = |field: &str, english: &str| {
            Message::new(&format!("msg.fix.{}.{field}", self.category)).render_or(language, english)
        };
        (
            part("title", &self.title),
            part("description", &self.description),
            part("action", &self.action),
        )
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct CostAlert {
    pub triggered: bool,
    pub level: String,
    pub message: String,
    pub current: f64,
    pub baseline: f64,
    pub ratio: f64,
    #[serde(default, skip_serializing_if = "Message::is_empty")]
    pub i18n: Message,
}

impl CostAlert {
    pub fn message_for(&self, language: Language) -> String {
        self.i18n.render_or(language, &self.message)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct FindingEvidence {
    pub kind: String,
    pub value: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SessionFinding {
    pub kind: String,
    pub value: f64,
    pub detail: String,
    pub severity: String,
    pub evidence: Vec<FindingEvidence>,
}

#[derive(Debug, Clone, Serialize)]
pub struct InspectFirst {
    pub reason: &'static str,
    pub index: usize,
}

const ATTENTION_FAIL_MIN: usize = 3;
const ATTENTION_FAIL_RATE: f64 = 0.2;
const ATTENTION_COST_USD: f64 = 10.0;
const ATTENTION_P95_GAP_SEC: f64 = 120.0;

// Ordering doubles as triage priority: the first matching signal is the one shown.
// Context risk is intentionally excluded because its estimate is a heuristic.
pub fn inspect_reason(session: &Session) -> &'static str {
    let metrics = &session.metrics;
    let fail_rate = metrics.tool_calls_fail as f64 / metrics.tool_calls_total.max(1) as f64;
    if session.health < 50 {
        "critical"
    } else if metrics.tool_calls_fail >= ATTENTION_FAIL_MIN && fail_rate >= ATTENTION_FAIL_RATE {
        "failures"
    } else if session
        .anomalies
        .iter()
        .any(|anomaly| anomaly.severity == "high" && anomaly.kind != "hanging")
    {
        "anomaly"
    } else if session
        .diagnostics
        .loop_fingerprints
        .iter()
        .any(|loop_| matches!(loop_.severity.as_str(), "high" | "critical"))
    {
        "loops"
    } else if metrics.cost_estimated >= ATTENTION_COST_USD {
        "cost"
    } else if p95_gap(session) >= ATTENTION_P95_GAP_SEC {
        "latency"
    } else {
        "ok"
    }
}

pub fn needs_attention(session: &Session) -> bool {
    inspect_reason(session) != "ok"
}

pub fn attention_priority(session: &Session) -> u8 {
    match inspect_reason(session) {
        "critical" | "anomaly" | "failures" | "loops" => 1,
        "latency" | "cost" => 2,
        _ => 3,
    }
}

pub fn attention_rank(
    session: &Session,
) -> (u8, i32, std::cmp::Reverse<usize>, std::cmp::Reverse<u64>) {
    (
        attention_priority(session),
        session.health,
        std::cmp::Reverse(session.anomalies.len() + session.metrics.tool_calls_fail),
        std::cmp::Reverse(session.metrics.cost_estimated.to_bits()),
    )
}

pub fn inspect_first(sessions: &[Session]) -> Vec<InspectFirst> {
    let mut items = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    let candidates = [
        (
            "critical",
            inspect_by(
                sessions,
                |session| session.health < 50,
                |left, right| {
                    right
                        .health
                        .cmp(&left.health)
                        .then_with(|| cmp_cost(left, right))
                },
            ),
        ),
        (
            "anomaly",
            inspect_by(
                sessions,
                |session| !session.anomalies.is_empty(),
                |left, right| {
                    left.anomalies
                        .len()
                        .cmp(&right.anomalies.len())
                        .then_with(|| right.health.cmp(&left.health))
                        .then_with(|| cmp_cost(left, right))
                },
            ),
        ),
        (
            "failures",
            inspect_by(
                sessions,
                |session| session.metrics.tool_calls_fail > 0,
                |left, right| {
                    left.metrics
                        .tool_calls_fail
                        .cmp(&right.metrics.tool_calls_fail)
                        .then_with(|| right.health.cmp(&left.health))
                        .then_with(|| cmp_cost(left, right))
                },
            ),
        ),
        ("cost", inspect_by(sessions, |_| true, cmp_cost)),
        (
            "latency",
            inspect_by(
                sessions,
                |session| session.metrics.duration_sec > 0.0 || p95_gap(session) > 0.0,
                |left, right| {
                    left.metrics
                        .duration_sec
                        .total_cmp(&right.metrics.duration_sec)
                        .then_with(|| p95_gap(left).total_cmp(&p95_gap(right)))
                        .then_with(|| cmp_cost(left, right))
                },
            ),
        ),
    ];
    for (reason, index) in candidates {
        if let Some(index) = index.filter(|index| seen.insert(*index)) {
            items.push(InspectFirst { reason, index });
        }
    }
    items
}

fn inspect_by(
    sessions: &[Session],
    include: fn(&Session) -> bool,
    compare: fn(&Session, &Session) -> std::cmp::Ordering,
) -> Option<usize> {
    sessions
        .iter()
        .enumerate()
        .filter(|(_, session)| include(session))
        .max_by(|(left_index, left), (right_index, right)| {
            compare(left, right).then_with(|| right_index.cmp(left_index))
        })
        .map(|(index, _)| index)
}

fn cmp_cost(left: &Session, right: &Session) -> std::cmp::Ordering {
    left.metrics
        .cost_estimated
        .total_cmp(&right.metrics.cost_estimated)
        .then_with(|| crate::total_tokens(left).cmp(&crate::total_tokens(right)))
}

fn p95_gap(session: &Session) -> f64 {
    let mut gaps = session
        .metrics
        .gaps_sec
        .iter()
        .copied()
        .filter(|value| value.is_finite() && *value > 0.0)
        .collect::<Vec<_>>();
    gaps.sort_by(f64::total_cmp);
    let index = ((gaps.len() as f64) * 0.95) as usize;
    gaps.get(index.min(gaps.len().saturating_sub(1)))
        .copied()
        .unwrap_or(0.0)
}

pub(crate) fn analyze_diagnostics(events: &[Event], metrics: &Metrics) -> Diagnostics {
    Diagnostics {
        loop_cost: loop_cost(events, metrics),
        loop_fingerprints: loop_fingerprints(events),
        tool_latencies: tool_latencies(events),
        context_utilization: context_utilization(events, metrics),
        large_params: large_params(events),
        unused_tools: unused_tools(events),
        stuck_patterns: stuck_patterns(events, metrics),
        steps: trace_steps(events, &metrics.model_used),
        secret_findings: crate::secrets::scan_secret_findings(events),
        risk_signals: crate::secrets::scan_risk_signals(events),
        file_inefficiencies: file_inefficiencies(events),
        alternating_loops: alternating_loops(events),
    }
}

fn trace_steps(events: &[Event], _model: &str) -> Vec<TraceStep> {
    let results = events
        .iter()
        .filter(|event| event.role == "tool" && !event.tool_call_id.is_empty())
        .map(|event| (event.tool_call_id.as_str(), event))
        .collect::<HashMap<_, _>>();
    let mut steps = events
        .iter()
        .flat_map(|event| event.tool_calls.iter().map(move |call| (event, call)))
        .map(|(event, call)| {
            let result = results.get(call.id.as_str());
            let duration_sec = parse_time(&event.timestamp)
                .zip(result.and_then(|event| parse_time(&event.timestamp)))
                .map(|(start, end)| (end - start).num_milliseconds() as f64 / 1000.0)
                .filter(|duration| (0.0..3600.0).contains(duration))
                .unwrap_or(0.0);
            TraceStep {
                kind: "tool".to_string(),
                name: call.name.clone(),
                started_at: event.timestamp.clone(),
                ended_at: result
                    .map(|event| event.timestamp.clone())
                    .unwrap_or_default(),
                duration_sec,
                status: match result {
                    Some(event) if event.is_error => "error",
                    Some(_) => "ok",
                    None => "missing",
                }
                .to_string(),
                tokens: 0,
                call_id: call.id.clone(),
                parent_id: String::new(),
            }
        })
        .collect::<Vec<_>>();
    // ponytail: keep the failure boundary, add pagination only if users need full local traces.
    if steps.len() > 200 {
        let omitted = steps.len() - 200;
        steps = steps.split_off(omitted);
        steps.insert(
            0,
            TraceStep {
                kind: "meta".to_string(),
                name: format!("{omitted} earlier tool steps omitted"),
                started_at: String::new(),
                ended_at: String::new(),
                duration_sec: 0.0,
                status: "truncated".to_string(),
                tokens: 0,
                call_id: String::new(),
                parent_id: String::new(),
            },
        );
    }
    steps
}

macro_rules! localized_detail {
    ($($ty:ty),*) => {$(
        impl $ty {
            pub fn detail_for(&self, language: Language) -> String {
                self.i18n.render_or(language, &self.detail)
            }
        }
    )*};
}

localized_detail!(
    LoopFingerprint,
    LargeParam,
    UnusedTool,
    FileInefficiency,
    AlternatingLoop
);

impl ContextUtilization {
    pub fn suggestion_for(&self, language: Language) -> String {
        self.suggestion_i18n.render_or(language, &self.suggestion)
    }
}

pub fn fix_suggestions(session: &Session) -> Vec<FixSuggestion> {
    let mut fixes = Vec::new();
    let total = session.metrics.tool_calls_total;
    for anomaly in &session.anomalies {
        let (title, description, action, category) = match anomaly.kind.as_str() {
            "hanging" => (
                "Add tool timeout",
                "Long gaps indicate an unbounded operation.",
                "Add cancellation and a bounded timeout to long-running tools.",
                "hanging",
            ),
            "tool_failures" if total > 0 => (
                "Reduce tool failures",
                "Repeated failures increase latency and cost.",
                "Inspect failed arguments and stop retrying unchanged calls.",
                "tool_failure",
            ),
            "shallow_thinking" => (
                "Add an explicit plan",
                "The session executed risky steps with little planning evidence.",
                "Plan and verify the risky steps before execution.",
                "thinking",
            ),
            "redaction" => (
                "Review redacted reasoning",
                "Redacted reasoning limits failure attribution.",
                "Check whether missing reasoning hides the failure boundary.",
                "redaction",
            ),
            "no_tools" => (
                "Use available tools",
                "The session did not inspect concrete artifacts.",
                "Inspect concrete artifacts instead of relying on chat-only reasoning.",
                "no_tools",
            ),
            _ => continue,
        };
        fixes.push(FixSuggestion {
            title: title.to_string(),
            description: description.to_string(),
            action: action.to_string(),
            severity: anomaly.severity.clone(),
            category: category.to_string(),
        });
    }
    fixes
}

pub fn predict_cost_anomaly(history: &[Session], current: &Session) -> CostAlert {
    let costs = history
        .iter()
        .filter(|session| session.path != current.path && session.metrics.assistant_turns > 0)
        .map(|session| session.metrics.cost_estimated / session.metrics.assistant_turns as f64)
        .collect::<Vec<_>>();
    if costs.is_empty() || current.metrics.assistant_turns == 0 {
        let message = Message::new("msg.cost_alert.no_history");
        return CostAlert {
            level: "info".to_string(),
            message: message.render_or(Language::En, ""),
            i18n: message,
            ..CostAlert::default()
        };
    }
    let baseline = costs.iter().sum::<f64>() / costs.len() as f64;
    let value = current.metrics.cost_estimated / current.metrics.assistant_turns as f64;
    let ratio = if baseline > 0.0 {
        value / baseline
    } else {
        0.0
    };
    let loop_pct = loop_waste_percent(
        current.diagnostics.loop_cost.total_loop_cost,
        current.metrics.cost_estimated,
    );
    let ratio_message = || Message::new("msg.cost_alert.ratio").arg("ratio", format!("{ratio:.1}"));
    let loop_message =
        || Message::new("msg.cost_alert.loop_waste").arg("pct", format!("{loop_pct:.0}"));
    let (triggered, level, message) = if ratio > 3.0 {
        (true, "critical", ratio_message())
    } else if ratio > 2.0 {
        (true, "warning", ratio_message())
    } else if loop_pct > 50.0 {
        (true, "critical", loop_message())
    } else if loop_pct > 30.0 {
        (true, "warning", loop_message())
    } else {
        (false, "info", ratio_message())
    };
    CostAlert {
        triggered,
        level: level.to_string(),
        message: message.render_or(Language::En, ""),
        i18n: message,
        current: value,
        baseline,
        ratio,
    }
}

pub fn session_findings(session: &Session, history: &[Session]) -> Vec<SessionFinding> {
    let diagnostics = &session.diagnostics;
    let mut findings = Vec::new();
    if diagnostics.loop_cost.loop_groups > 0 {
        findings.push(finding(
            "loop",
            diagnostics.loop_cost.total_loop_cost,
            "",
            "high",
            "repeated_groups",
            diagnostics.loop_cost.loop_groups.to_string(),
        ));
    }
    if session.metrics.tool_calls_fail > 0 {
        findings.push(finding(
            "retry",
            session.metrics.tool_calls_fail as f64,
            "",
            if session.metrics.tool_calls_fail >= 3 {
                "high"
            } else {
                "medium"
            },
            "failed_calls",
            session.metrics.tool_calls_fail.to_string(),
        ));
    }
    if let Some(latency) = diagnostics
        .tool_latencies
        .iter()
        .filter(|item| item.max_sec >= 5.0 || item.timeouts > 0)
        .max_by(|left, right| left.max_sec.total_cmp(&right.max_sec))
    {
        findings.push(finding(
            "latency",
            latency.max_sec,
            &latency.tool_name,
            if latency.timeouts > 0 {
                "high"
            } else {
                "medium"
            },
            "slowest_tool",
            latency.tool_name.clone(),
        ));
    }
    if matches!(
        diagnostics.context_utilization.risk_level.as_str(),
        "warning" | "critical"
    ) {
        findings.push(finding(
            "context",
            diagnostics.context_utilization.utilization_pct,
            "",
            &diagnostics.context_utilization.risk_level,
            "context_used",
            format!("{:.0}%", diagnostics.context_utilization.utilization_pct),
        ));
    }
    if let Some(largest) = diagnostics.large_params.iter().max_by_key(|item| item.size) {
        findings.push(finding(
            "large_params",
            (largest.size / 1024) as f64,
            &largest.tool_name,
            &largest.risk,
            "largest_input",
            format!("{} KB", largest.size / 1024),
        ));
    }
    if let Some(pattern) = diagnostics.stuck_patterns.first() {
        findings.push(finding(
            "stuck",
            0.0,
            &pattern.description,
            &pattern.severity,
            "pattern",
            pattern.pattern.replace('_', " "),
        ));
    }
    if let Some(cycle) = diagnostics.alternating_loops.first() {
        findings.push(finding(
            "alternating_loop",
            cycle.cycles as f64,
            &cycle.detail,
            &cycle.severity,
            "cycle",
            format!("{}<->{} ({}x)", cycle.tool_a, cycle.tool_b, cycle.cycles),
        ));
    }
    if session.metrics.cache_bust_events > 0 {
        findings.push(finding(
            "cache_bust",
            session.metrics.cache_bust_cost,
            "",
            if session.metrics.cache_bust_cost >= 1.0 {
                "high"
            } else {
                "medium"
            },
            "cache_bust_events",
            format!(
                "{} (${:.2})",
                session.metrics.cache_bust_events, session.metrics.cache_bust_cost
            ),
        ));
    }
    if !diagnostics.secret_findings.is_empty() {
        let total: usize = diagnostics.secret_findings.iter().map(|f| f.count).sum();
        let kinds = diagnostics
            .secret_findings
            .iter()
            .map(|f| f.kind.as_str())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>()
            .join(", ");
        findings.push(finding(
            "secret_exposure",
            total as f64,
            &kinds,
            "high",
            "secret_kinds",
            format!("{total} ({kinds})"),
        ));
    }
    if let Some(risk) = diagnostics
        .risk_signals
        .iter()
        .find(|r| r.severity == "high")
        .or_else(|| diagnostics.risk_signals.first())
    {
        findings.push(finding(
            "risk_signal",
            risk.count as f64,
            &risk.tool_name,
            &risk.severity,
            "signal",
            format!("{} ({}x)", risk.kind, risk.count),
        ));
    }
    let alert = predict_cost_anomaly(history, session);
    if alert.triggered {
        findings.push(finding(
            "cost",
            session.metrics.cost_estimated,
            &alert.message,
            &alert.level,
            "session_cost",
            format!("${:.2}", session.metrics.cost_estimated),
        ));
    }
    findings
}

fn finding(
    kind: &str,
    value: f64,
    detail: &str,
    severity: &str,
    evidence_kind: &str,
    evidence_value: String,
) -> SessionFinding {
    SessionFinding {
        kind: kind.to_string(),
        value,
        detail: detail.to_string(),
        severity: severity.to_string(),
        evidence: vec![FindingEvidence {
            kind: evidence_kind.to_string(),
            value: evidence_value,
        }],
    }
}

pub fn loop_waste_percent(loop_cost: f64, total_cost: f64) -> f64 {
    if !total_cost.is_finite() || total_cost <= 0.0 {
        return 0.0;
    }
    loop_cost.clamp(0.0, total_cost) / total_cost * 100.0
}

/// Shared tool-result error classification used by metrics and loop/file diagnostics.
pub(crate) fn tool_result_is_error(event: &Event) -> bool {
    if event.is_error {
        return true;
    }
    if event.content.is_empty() {
        return false;
    }
    if let Ok(serde_json::Value::Object(obj)) =
        serde_json::from_str::<serde_json::Value>(&event.content)
    {
        if obj.get("success") == Some(&serde_json::Value::Bool(false))
            || obj
                .get("error")
                .is_some_and(|value| !matches!(value, serde_json::Value::Null))
        {
            return true;
        }
    }
    false
}

fn loop_cost(events: &[Event], metrics: &Metrics) -> LoopCost {
    let total_cost = metrics.cost_estimated;
    let failed_ids: BTreeSet<&str> = events
        .iter()
        .filter(|event| {
            event.role == "tool" && tool_result_is_error(event) && !event.tool_call_id.is_empty()
        })
        .map(|event| event.tool_call_id.as_str())
        .collect();

    let mut last_name = "";
    let mut last_args = String::new();
    let mut last_surface = String::new();
    let mut consecutive = 0usize;
    let mut max_consecutive = 0usize;
    let mut max_tool = String::new();
    let mut retries = 0usize;
    let mut loop_groups = 0usize;
    let mut excess_calls = 0usize;

    let close_run = |consecutive: usize,
                     last_name: &str,
                     max_consecutive: &mut usize,
                     max_tool: &mut String,
                     loop_groups: &mut usize,
                     excess_calls: &mut usize| {
        if consecutive >= 3 {
            *loop_groups += 1;
            *excess_calls += consecutive - 1;
            if consecutive > *max_consecutive {
                *max_consecutive = consecutive;
                *max_tool = last_name.to_string();
            }
        }
    };

    for call in events.iter().flat_map(|event| &event.tool_calls) {
        let norm_args = normalize_tool_args(&call.args);
        let surface = extract_tool_call_files(&call.args)
            .into_iter()
            .next()
            .unwrap_or_default();
        let failed = !call.id.is_empty() && failed_ids.contains(call.id.as_str());
        // Require repeated args or shared target on failed retries so unrelated failed calls
        // on distinct files (e.g., Read a.rs -> Read b.rs -> Read c.rs) don't merge into a loop.
        let same_target = !surface.is_empty() && surface == last_surface;
        let same_loop = call.name == last_name
            && (norm_args == last_args
                || (failed && same_target)
                || (!is_benign_exploration_tool(&call.name) && norm_args.is_empty()));
        if same_loop {
            consecutive += 1;
            if consecutive >= 3 {
                retries += 1;
            }
        } else {
            close_run(
                consecutive,
                last_name,
                &mut max_consecutive,
                &mut max_tool,
                &mut loop_groups,
                &mut excess_calls,
            );
            consecutive = 1;
            last_name = &call.name;
        }
        last_args = norm_args;
        last_surface = surface;
    }
    close_run(
        consecutive,
        last_name,
        &mut max_consecutive,
        &mut max_tool,
        &mut loop_groups,
        &mut excess_calls,
    );

    // Derive loop waste from actual measured per-turn / per-call session cost
    // rather than fixed dollar constants.
    let assistant_turns = metrics
        .assistant_turns
        .max(events.iter().filter(|e| e.role == "assistant").count())
        .max(1);
    let total_calls = metrics
        .tool_calls_total
        .max(events.iter().map(|e| e.tool_calls.len()).sum())
        .max(1);
    let cost_per_turn = if total_cost.is_finite() && total_cost > 0.0 {
        total_cost / assistant_turns as f64
    } else {
        0.0
    };
    let calls_per_turn = (total_calls as f64 / assistant_turns as f64).max(1.0);
    let cost_per_call = cost_per_turn / calls_per_turn;

    let retry_raw = retries as f64 * cost_per_call;
    let tool_raw = excess_calls.saturating_sub(retries) as f64 * cost_per_call;
    let raw_total = tool_raw + retry_raw;
    let total = if total_cost.is_finite() && total_cost > 0.0 {
        round4(raw_total.min(total_cost))
    } else {
        0.0
    };
    let scale = if raw_total > 0.0 {
        total / raw_total
    } else {
        0.0
    };
    LoopCost {
        retry_cost: round4(retry_raw * scale),
        tool_loop_cost: round4(tool_raw * scale),
        total_loop_cost: total,
        retry_events: retries,
        loop_groups,
        loop_type: if max_consecutive >= 3 {
            format!("{max_tool}_loop")
        } else {
            String::new()
        },
        turns: max_consecutive,
    }
}

fn is_benign_exploration_tool(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    [
        "read", "view", "grep", "rg", "glob", "find", "list", "search", "ls", "cat",
    ]
    .iter()
    .any(|token| lower.contains(token))
}

fn is_read_file_tool(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    ["read", "view", "open", "cat"]
        .iter()
        .any(|token| lower.contains(token))
        && !lower.contains("write")
        && !lower.contains("edit")
}

fn is_edit_file_tool(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    ["edit", "patch", "replace"]
        .iter()
        .any(|token| lower.contains(token))
}

fn is_write_or_edit_tool(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    ["write", "edit", "patch", "replace", "create_file"]
        .iter()
        .any(|token| lower.contains(token))
}

const JUNK_DIRS: &[&str] = &[
    "node_modules",
    ".git",
    "dist",
    "build",
    "target",
    ".venv",
    "__pycache__",
    "vendor",
    ".next",
];

fn matching_junk_dir(path: &str) -> Option<&'static str> {
    path.split('/').find_map(|segment| {
        JUNK_DIRS
            .iter()
            .copied()
            .find(|junk| segment.eq_ignore_ascii_case(junk))
    })
}

/// Produces an opaque redacted file reference (`file#<8-hex>` + safe extension) so
/// private filenames or path arguments are never persisted in diagnostics or reports.
fn redacted_file_ref(path: &str) -> String {
    let short_hash = format!("{:08x}", hash(path));
    let ext = path
        .rsplit('/')
        .next()
        .and_then(|base| base.rsplit_once('.'))
        .map(|(_, e)| e)
        .filter(|e| !e.is_empty() && e.len() <= 8 && e.bytes().all(|b| b.is_ascii_alphanumeric()));
    match ext {
        Some(ext) => format!("file#{short_hash} (.{ext})"),
        None => format!("file#{short_hash}"),
    }
}

/// Detects repeated file re-reads, junk-directory reads, edit churn, and edit-without-read.
fn file_inefficiencies(events: &[Event]) -> Vec<FileInefficiency> {
    let mut read_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut edit_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut junk_counts: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut read_before: BTreeSet<String> = BTreeSet::new();
    let mut edited_without_read: BTreeSet<String> = BTreeSet::new();
    let mut pending_reads: HashMap<&str, Vec<String>> = HashMap::new();
    let has_tool_results = events.iter().any(|e| e.role == "tool");

    for event in events {
        if event.role == "tool" {
            if !event.tool_call_id.is_empty() {
                if let Some(files) = pending_reads.remove(event.tool_call_id.as_str()) {
                    // 仅成功的读取结果才计入 read_before，失败读取不抑制 edit_without_read 告警
                    if !tool_result_is_error(event) {
                        for file in files {
                            read_before.insert(file);
                        }
                    }
                }
            }
            continue;
        }
        for call in &event.tool_calls {
            let files = extract_tool_call_files(&call.args);
            if files.is_empty() {
                continue;
            }
            let is_read = is_read_file_tool(&call.name);
            let is_edit = is_edit_file_tool(&call.name);
            let is_write = is_write_or_edit_tool(&call.name);
            let mut deferred_read_files = Vec::new();
            for file in files {
                if let Some(junk) = matching_junk_dir(&file) {
                    if is_read || is_benign_exploration_tool(&call.name) {
                        *junk_counts.entry(junk).or_insert(0) += 1;
                    }
                }
                if is_read {
                    *read_counts.entry(file.clone()).or_insert(0) += 1;
                    if has_tool_results && !call.id.is_empty() {
                        deferred_read_files.push(file);
                    } else {
                        read_before.insert(file);
                    }
                } else if is_write {
                    if is_edit && !read_before.contains(&file) {
                        edited_without_read.insert(file.clone());
                    }
                    *edit_counts.entry(file).or_insert(0) += 1;
                }
            }
            if !deferred_read_files.is_empty() {
                pending_reads.insert(call.id.as_str(), deferred_read_files);
            }
        }
    }

    let mut out = Vec::new();
    for (file, count) in read_counts {
        if count >= 5 {
            let target = redacted_file_ref(&file);
            let severity = if count >= 10 { "high" } else { "medium" };
            let i18n = Message::new("msg.file_inefficiency.duplicate_read")
                .arg("target", &target)
                .arg("count", count);
            out.push(FileInefficiency {
                kind: "duplicate_read".to_string(),
                target,
                count,
                severity: severity.to_string(),
                detail: i18n.render_or(Language::En, ""),
                i18n,
            });
        }
    }
    for (dir, count) in junk_counts {
        if count >= 3 {
            let severity = if count >= 10 { "high" } else { "medium" };
            let i18n = Message::new("msg.file_inefficiency.junk_dir_read")
                .arg("target", dir)
                .arg("count", count);
            out.push(FileInefficiency {
                kind: "junk_dir_read".to_string(),
                target: dir.to_string(),
                count,
                severity: severity.to_string(),
                detail: i18n.render_or(Language::En, ""),
                i18n,
            });
        }
    }
    for (file, count) in edit_counts {
        if count >= 4 {
            let target = redacted_file_ref(&file);
            let severity = if count >= 8 { "high" } else { "medium" };
            let i18n = Message::new("msg.file_inefficiency.edit_churn")
                .arg("target", &target)
                .arg("count", count);
            out.push(FileInefficiency {
                kind: "edit_churn".to_string(),
                target,
                count,
                severity: severity.to_string(),
                detail: i18n.render_or(Language::En, ""),
                i18n,
            });
        }
    }
    if edited_without_read.len() >= 3 {
        let count = edited_without_read.len();
        let severity = if count >= 6 { "high" } else { "medium" };
        let i18n = Message::new("msg.file_inefficiency.edit_without_read").arg("count", count);
        out.push(FileInefficiency {
            kind: "edit_without_read".to_string(),
            target: format!("{count} files"),
            count,
            severity: severity.to_string(),
            detail: i18n.render_or(Language::En, ""),
            i18n,
        });
    }
    out.sort_by(|a, b| {
        b.count
            .cmp(&a.count)
            .then_with(|| a.kind.cmp(&b.kind))
            .then_with(|| a.target.cmp(&b.target))
    });
    out
}

/// Detects A-B-A-B-A-B alternating tool loops (3+ cycles) where at least one step fails
/// or touches a repeated file/argument surface (avoiding false positives on normal multi-file refactoring).
fn alternating_loops(events: &[Event]) -> Vec<AlternatingLoop> {
    let failed_ids: BTreeSet<&str> = events
        .iter()
        .filter(|event| {
            event.role == "tool" && tool_result_is_error(event) && !event.tool_call_id.is_empty()
        })
        .map(|event| event.tool_call_id.as_str())
        .collect();
    let seq: Vec<(&str, bool, String)> = events
        .iter()
        .flat_map(|event| &event.tool_calls)
        .map(|call| {
            let failed = !call.id.is_empty() && failed_ids.contains(call.id.as_str());
            let files = extract_tool_call_files(&call.args);
            let surface = files
                .first()
                .cloned()
                .unwrap_or_else(|| normalize_tool_args(&call.args));
            (call.name.as_str(), failed, surface)
        })
        .collect();

    let mut out = Vec::new();
    let mut i = 0;
    while i + 5 < seq.len() {
        let a = seq[i].0;
        let b = seq[i + 1].0;
        if a.is_empty() || b.is_empty() || a == b {
            i += 1;
            continue;
        }
        let mut end = i + 2;
        while end < seq.len() {
            let expected = if (end - i) % 2 == 0 { a } else { b };
            if seq[end].0 == expected {
                end += 1;
            } else {
                break;
            }
        }
        let len = end - i;
        let cycles = len / 2;
        if cycles >= 3 {
            let slice = &seq[i..end];
            let has_failure = slice.iter().any(|(_, failed, _)| *failed);
            let repeated_surface = slice
                .iter()
                .filter(|(_, _, s)| !s.is_empty())
                .fold(HashMap::<&str, usize>::new(), |mut acc, (_, _, s)| {
                    *acc.entry(s.as_str()).or_insert(0) += 1;
                    acc
                })
                .values()
                .any(|&c| c >= 3);
            if has_failure || repeated_surface {
                let severity = if cycles >= 4 { "high" } else { "medium" };
                let i18n = Message::new("msg.alternating_loop")
                    .arg("tool_a", a)
                    .arg("tool_b", b)
                    .arg("cycles", cycles);
                out.push(AlternatingLoop {
                    tool_a: a.to_string(),
                    tool_b: b.to_string(),
                    cycles,
                    severity: severity.to_string(),
                    detail: i18n.render_or(Language::En, ""),
                    i18n,
                });
            }
            // 若以奇数尾项结束，则保留尾项作为下一段交替循环（如 A B ... A C A C A C）的起点
            i = if len % 2 == 1 { end - 1 } else { end };
        } else {
            i += 1;
        }
    }
    out
}

fn loop_fingerprints(events: &[Event]) -> Vec<LoopFingerprint> {
    let results = events
        .iter()
        .filter(|event| event.role == "tool" && !event.tool_call_id.is_empty())
        .map(|event| (event.tool_call_id.as_str(), hash(&event.content)))
        .collect::<HashMap<_, _>>();
    let pairs = events
        .iter()
        .flat_map(|event| &event.tool_calls)
        .filter_map(|call| {
            results
                .get(call.id.as_str())
                .map(|hash| (call.name.as_str(), *hash))
        })
        .collect::<Vec<_>>();
    let mut out = Vec::new();
    let mut start = 0;
    while start < pairs.len() {
        let mut end = start + 1;
        while end < pairs.len() && pairs[end] == pairs[start] {
            end += 1;
        }
        let count = end - start;
        if count >= 3 {
            out.push(LoopFingerprint {
                tool_name: pairs[start].0.to_string(),
                result_hash: format!("{:x}", pairs[start].1),
                count,
                first_index: start,
                last_index: end - 1,
                severity: if count >= 5 { "critical" } else { "high" }.to_string(),
                detail: format!(
                    "Tool '{}' returned the same result {count} times",
                    pairs[start].0
                ),
                i18n: Message::new("msg.loop_fingerprint")
                    .arg("tool", pairs[start].0)
                    .arg("count", count),
            });
        }
        start = end;
    }
    out
}

const TIMEOUT_MARKERS: &[&str] = &["timed out", "deadline exceeded"];

fn result_reports_timeout(event: &Event) -> bool {
    let json = serde_json::from_str::<serde_json::Value>(&event.content).ok();
    let error = json
        .as_ref()
        .and_then(|value| value.get("error"))
        .filter(|value| match value {
            serde_json::Value::Null => false,
            serde_json::Value::String(text) => !text.trim().is_empty(),
            _ => true,
        });
    let failed = event.is_error
        || error.is_some()
        || json.as_ref().and_then(|value| value.get("success"))
            == Some(&serde_json::Value::Bool(false));
    if !failed {
        return false;
    }
    // When the result names its error, only that error describes the failure; other
    // fields (for example earlier command output) may mention timeouts incidentally.
    // JSON results without an error message carry no timeout evidence.
    let reported = match (error, &json) {
        (Some(serde_json::Value::String(text)), _) => text.clone(),
        (Some(value), _) => value.to_string(),
        (None, Some(serde_json::Value::Object(obj))) => {
            match obj.get("message").and_then(serde_json::Value::as_str) {
                Some(message) => message.to_string(),
                None => return false,
            }
        }
        (None, _) => event.content.clone(),
    };
    // A bare "timeout" is only trusted as the whole error text; as a substring it
    // also matches messages like "invalid timeout setting".
    if reported.trim().eq_ignore_ascii_case("timeout") {
        return true;
    }
    let reported = reported.to_ascii_lowercase();
    TIMEOUT_MARKERS
        .iter()
        .any(|marker| reported.contains(marker))
}

fn tool_latencies(events: &[Event]) -> Vec<ToolLatency> {
    let results = events
        .iter()
        .filter(|event| !event.tool_call_id.is_empty())
        .filter_map(|event| {
            parse_time(&event.timestamp).map(|time| {
                (
                    event.tool_call_id.as_str(),
                    (time, result_reports_timeout(event)),
                )
            })
        })
        .collect::<HashMap<_, _>>();
    // (accepted durations, matched calls, explicit timeouts, unmatched calls)
    let mut values: BTreeMap<String, (Vec<f64>, usize, usize, usize)> = BTreeMap::new();
    for event in events {
        let Some(start) = parse_time(&event.timestamp) else {
            continue;
        };
        for call in &event.tool_calls {
            let entry = values.entry(call.name.clone()).or_default();
            match results.get(call.id.as_str()) {
                Some((end, timed_out)) => {
                    entry.1 += 1;
                    let seconds = (*end - start).num_milliseconds() as f64 / 1000.0;
                    if (0.0..3600.0).contains(&seconds) {
                        entry.0.push(seconds);
                    }
                    if *timed_out {
                        entry.2 += 1;
                    }
                }
                None => entry.3 += 1,
            }
        }
    }
    let mut out = values
        .into_iter()
        .map(|(tool_name, (mut values, matched, timeouts, unmatched))| {
            values.sort_by(f64::total_cmp);
            let count = matched + unmatched;
            let avg_sec = if values.is_empty() {
                0.0
            } else {
                values.iter().sum::<f64>() / values.len() as f64
            };
            let p95_sec = values
                .get(((values.len() as f64 * 0.95).ceil() as usize).saturating_sub(1))
                .copied()
                .unwrap_or(0.0);
            ToolLatency {
                tool_name,
                count,
                avg_sec,
                p95_sec,
                max_sec: values.last().copied().unwrap_or(0.0),
                min_sec: values.first().copied().unwrap_or(0.0),
                timeouts,
                unmatched,
                is_slow: p95_sec > 30.0,
            }
        })
        .collect::<Vec<_>>();
    out.sort_by(|a, b| {
        b.max_sec
            .total_cmp(&a.max_sec)
            .then_with(|| a.tool_name.cmp(&b.tool_name))
    });
    out
}

fn context_utilization(events: &[Event], metrics: &Metrics) -> ContextUtilization {
    let total = if metrics.peak_context_limit > 0 {
        metrics.peak_context_limit
    } else {
        crate::pricing::context_window_for(&metrics.model_used).max(1)
    };
    let unique_tools = events
        .iter()
        .flat_map(|event| &event.tool_calls)
        .map(|call| call.name.as_str())
        .collect::<BTreeSet<_>>()
        .len();
    let est_tools = unique_tools.max(8) * 300;
    let est_system = 12_000usize;

    let (tools, system, history, used, measurement) = if metrics.peak_prompt_tokens > 0 {
        // Measured peak single-turn prompt tokens (`input + cache_write + cache_read`).
        let used = metrics.peak_prompt_tokens as usize;
        let tools = est_tools.min(used);
        let system = est_system.min(used.saturating_sub(tools));
        let history = used.saturating_sub(tools + system);
        (tools, system, history, used, "measured_peak_tokens")
    } else {
        let history = events
            .iter()
            .map(|event| event.content.len() + event.reasoning.len())
            .sum::<usize>()
            / 4;
        let used = est_tools + history + est_system;
        (est_tools, est_system, history, used, "estimated_from_text")
    };
    let available = total.saturating_sub(used);
    let utilization_pct = used as f64 / total as f64 * 100.0;
    let risk_level = if utilization_pct >= 90.0 {
        "critical"
    } else if utilization_pct >= 75.0 {
        "warning"
    } else {
        "good"
    };
    ContextUtilization {
        estimated_total: total,
        tool_definitions: tools,
        conversation_history: history,
        system_prompt: system,
        available_for_task: available,
        utilization_pct,
        risk_level: risk_level.to_string(),
        suggestion: if risk_level != "good" {
            "Reduce conversation or tool context before continuing.".to_string()
        } else {
            String::new()
        },
        suggestion_i18n: if risk_level != "good" {
            Message::new("msg.context.reduce")
        } else {
            Message::default()
        },
        measurement: measurement.to_string(),
    }
}

fn large_params(events: &[Event]) -> Vec<LargeParam> {
    events
        .iter()
        .flat_map(|event| event.tool_calls.iter().map(move |call| (event, call)))
        .filter_map(|(event, call)| {
            let size = call.args.len();
            (size > 10_000).then(|| LargeParam {
                tool_name: call.name.clone(),
                size,
                risk: if size > 50_000 { "high" } else { "medium" }.to_string(),
                timestamp: event.timestamp.clone(),
                detail: format!("Tool '{}' received {size} bytes of arguments", call.name),
                i18n: Message::new("msg.large_param")
                    .arg("tool", &call.name)
                    .arg("size", size),
            })
        })
        .collect()
}

fn unused_tools(events: &[Event]) -> Vec<UnusedTool> {
    let mut usage = BTreeMap::new();
    for call in events.iter().flat_map(|event| &event.tool_calls) {
        *usage.entry(call.name.clone()).or_insert(0) += 1;
    }
    usage
        .into_iter()
        .filter(|(_, count)| *count <= 2)
        .map(|(tool_name, call_count)| UnusedTool {
            tool_name,
            call_count,
            level: "rare".to_string(),
            detail: format!("Tool was used {call_count} time(s)."),
            i18n: Message::new("msg.unused_tool").arg("count", call_count),
        })
        .collect()
}

fn stuck_patterns(events: &[Event], metrics: &Metrics) -> Vec<StuckPattern> {
    let mut out = Vec::new();
    let long_gaps = metrics.gaps_sec.iter().filter(|gap| **gap > 120.0).count();
    if long_gaps >= 3 {
        out.push(StuckPattern::new(
            "long_gaps",
            "critical",
            Message::new("msg.stuck.long_gaps").arg("count", long_gaps),
        ));
    }
    let mut content = BTreeMap::new();
    for event in events
        .iter()
        .filter(|event| event.role == "assistant" && event.content.len() > 50)
    {
        *content
            .entry(event.content.chars().take(50).collect::<String>())
            .or_insert(0) += 1;
    }
    for count in content.into_values().filter(|count| *count >= 4) {
        out.push(StuckPattern::new(
            "repeated_response",
            "warning",
            Message::new("msg.stuck.repeated_response").arg("count", count),
        ));
    }
    let result_ids = events
        .iter()
        .filter(|event| event.role == "tool")
        .map(|event| event.tool_call_id.as_str())
        .collect::<std::collections::HashSet<_>>();
    let zombies = events
        .iter()
        .flat_map(|event| &event.tool_calls)
        .filter(|call| !call.id.is_empty() && !result_ids.contains(call.id.as_str()))
        .count();
    if zombies > 0 {
        out.push(StuckPattern::new(
            "zombie_tool_calls",
            "warning",
            Message::new("msg.stuck.zombie_tool_calls").arg("count", zombies),
        ));
    }
    out
}

fn parse_time(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|time| time.with_timezone(&Utc))
}

fn hash(value: &str) -> u32 {
    value.bytes().take(200).fold(5381_u32, |hash, byte| {
        hash.wrapping_mul(33).wrapping_add(byte as u32)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ToolCall;

    fn call(id: &str, ts: &str) -> Event {
        Event {
            role: "assistant".to_string(),
            timestamp: ts.to_string(),
            tool_calls: vec![ToolCall {
                id: id.to_string(),
                name: "bash".to_string(),
                args: String::new(),
            }],
            ..Event::default()
        }
    }

    fn result(id: &str, ts: &str, content: &str, is_error: bool) -> Event {
        Event {
            role: "tool".to_string(),
            tool_call_id: id.to_string(),
            timestamp: ts.to_string(),
            content: content.to_string(),
            is_error,
            ..Event::default()
        }
    }

    #[test]
    fn call_without_result_is_unmatched_not_timeout() {
        let latency = tool_latencies(&[call("a", "2026-01-01T00:00:00Z")]);
        assert_eq!(latency[0].unmatched, 1);
        assert_eq!(latency[0].timeouts, 0);
        assert_eq!(latency[0].count, 1);
    }

    #[test]
    fn explicit_timeout_result_counts_as_timeout() {
        let latency = tool_latencies(&[
            call("a", "2026-01-01T00:00:00Z"),
            result(
                "a",
                "2026-01-01T00:02:00Z",
                "Command timed out after 120s",
                true,
            ),
            call("b", "2026-01-01T00:03:00Z"),
            result(
                "b",
                "2026-01-01T00:03:01Z",
                r#"{"error":"deadline exceeded"}"#,
                false,
            ),
        ]);
        assert_eq!(latency[0].timeouts, 2);
        assert_eq!(latency[0].unmatched, 0);
        assert_eq!(latency[0].count, 2);
    }

    #[test]
    fn successful_result_mentioning_timeout_is_not_a_timeout() {
        let latency = tool_latencies(&[
            call("a", "2026-01-01T00:00:00Z"),
            result(
                "a",
                "2026-01-01T00:00:01Z",
                "set timeout = 30 in config",
                false,
            ),
            call("b", "2026-01-01T00:00:02Z"),
            result(
                "b",
                "2026-01-01T00:00:03Z",
                r#"{"success":true,"error":"","output":"set timeout=30"}"#,
                false,
            ),
        ]);
        assert_eq!(latency[0].timeouts, 0);
        assert_eq!(latency[0].unmatched, 0);
    }

    #[test]
    fn timeout_word_inside_other_errors_is_not_a_timeout() {
        let latency = tool_latencies(&[
            call("a", "2026-01-01T00:00:00Z"),
            result(
                "a",
                "2026-01-01T00:00:01Z",
                r#"{"success":false,"error":"invalid timeout setting"}"#,
                false,
            ),
            call("b", "2026-01-01T00:00:02Z"),
            result("b", "2026-01-01T00:00:03Z", r#"{"error":"timeout"}"#, false),
            call("c", "2026-01-01T00:00:04Z"),
            result("c", "2026-01-01T00:00:05Z", "timeout", true),
            call("d", "2026-01-01T00:00:06Z"),
            result(
                "d",
                "2026-01-01T00:00:07Z",
                r#"{"error":"invalid option","output":"previous command timed out"}"#,
                false,
            ),
            call("e", "2026-01-01T00:00:08Z"),
            result(
                "e",
                "2026-01-01T00:00:09Z",
                r#"{"success":false,"message":"invalid option","output":"previous command timed out"}"#,
                false,
            ),
            call("f", "2026-01-01T00:00:10Z"),
            result(
                "f",
                "2026-01-01T00:00:11Z",
                r#"{"success":false,"message":"request timed out"}"#,
                false,
            ),
        ]);
        assert_eq!(latency[0].timeouts, 3);
    }

    #[test]
    fn late_timeout_result_still_counts_toward_call_count() {
        let latency = tool_latencies(&[
            call("a", "2026-01-01T00:00:00Z"),
            result("a", "2026-01-01T02:00:00Z", "Command timed out", true),
        ]);
        assert_eq!(latency[0].count, 1);
        assert_eq!(latency[0].timeouts, 1);
        assert_eq!(latency[0].max_sec, 0.0);
    }

    #[test]
    fn detects_loop_latency_large_params_and_stuck_signals() {
        let mut events = vec![Event {
            role: "user".to_string(),
            timestamp: "2026-01-01T00:00:00Z".to_string(),
            ..Event::default()
        }];
        for index in 0..4 {
            events.push(Event {
                role: "assistant".to_string(),
                timestamp: format!("2026-01-01T00:00:0{}Z", index * 2 + 1),
                content: "same response long enough to qualify as repeated assistant output"
                    .to_string(),
                tool_calls: vec![ToolCall {
                    id: index.to_string(),
                    name: "bash".to_string(),
                    args: "x".repeat(10_001),
                }],
                ..Event::default()
            });
            events.push(Event {
                role: "tool".to_string(),
                tool_call_id: index.to_string(),
                content: "same failure".to_string(),
                is_error: true,
                timestamp: format!("2026-01-01T00:00:0{}Z", index * 2 + 2),
                ..Event::default()
            });
        }
        let metrics = Metrics {
            model_used: "gpt-5.1".to_string(),
            cost_estimated: 0.1,
            ..Metrics::default()
        };
        let diagnostics = analyze_diagnostics(&events, &metrics);
        assert_eq!(diagnostics.loop_fingerprints[0].count, 4);
        assert_eq!(diagnostics.loop_fingerprints[0].first_index, 0);
        assert_eq!(diagnostics.loop_fingerprints[0].last_index, 3);
        assert!(!diagnostics.loop_fingerprints[0].result_hash.is_empty());
        assert!(diagnostics.loop_cost.total_loop_cost > 0.0);
        assert_eq!(diagnostics.loop_cost.loop_type, "bash_loop");
        assert_eq!(diagnostics.loop_cost.turns, 4);
        assert_eq!(diagnostics.tool_latencies[0].count, 4);
        assert_eq!(diagnostics.tool_latencies[0].min_sec, 1.0);
        assert_eq!(diagnostics.large_params.len(), 4);
        assert!(!diagnostics.large_params[0].timestamp.is_empty());
        assert!(!diagnostics.large_params[0].detail.is_empty());
        assert!(diagnostics
            .stuck_patterns
            .iter()
            .any(|item| item.pattern == "repeated_response"));
    }

    #[test]
    fn trace_steps_keep_metadata_without_content_or_args() {
        let events = vec![
            Event {
                role: "assistant".to_string(),
                content: "private response".to_string(),
                timestamp: "2026-01-01T00:00:00Z".to_string(),
                tool_calls: vec![crate::ToolCall {
                    id: "call-1".to_string(),
                    name: "shell".to_string(),
                    args: "secret=true".to_string(),
                }],
                ..Event::default()
            },
            Event {
                role: "tool".to_string(),
                content: "private result".to_string(),
                timestamp: "2026-01-01T00:00:02Z".to_string(),
                tool_call_id: "call-1".to_string(),
                ..Event::default()
            },
        ];
        let steps = trace_steps(&events, "gpt-test");
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0].name, "shell");
        assert_eq!(steps[0].duration_sec, 2.0);
        let json = serde_json::to_string(&steps).unwrap();
        assert!(!json.contains("private"));
        assert!(!json.contains("secret"));
    }

    #[test]
    fn session_findings_reuse_diagnostic_rules() {
        let mut session = Session {
            name: "failed".to_string(),
            path: "failed".to_string(),
            metrics: Metrics {
                tool_calls_fail: 3,
                ..Metrics::default()
            },
            anomalies: Vec::new(),
            health: 70,
            tool_warnings: Vec::new(),
            diagnostics: Diagnostics::default(),
            cwd: String::new(),
        };
        session.diagnostics.loop_cost.loop_groups = 1;
        let findings = session_findings(&session, &[]);
        assert!(findings.iter().any(|finding| finding.kind == "loop"));
        assert!(findings
            .iter()
            .any(|finding| finding.kind == "retry" && finding.severity == "high"));
    }

    #[test]
    fn cost_alert_exposes_structured_baseline() {
        let historical = session_with_cost("old", 2, 0.2);
        let current = session_with_cost("new", 2, 0.8);
        let alert = predict_cost_anomaly(&[historical], &current);
        assert!(alert.triggered);
        assert_eq!(alert.current, 0.4);
        assert_eq!(alert.baseline, 0.1);
        assert_eq!(alert.ratio, 4.0);
    }

    #[test]
    fn attention_membership_excludes_ordinary_sessions() {
        let ordinary = session_with_cost("ordinary", 1, 0.05);
        let mut long_but_fine = session_with_cost("long", 1, 0.05);
        long_but_fine.metrics.duration_sec = 3_600.0;
        long_but_fine.metrics.gaps_sec = [vec![5.0; 40], vec![900.0]].concat();
        let mut one_failure = session_with_cost("one-failure", 1, 0.05);
        one_failure.metrics.tool_calls_total = 40;
        one_failure.metrics.tool_calls_fail = 1;
        let mut delayed = session_with_cost("delayed", 1, 0.05);
        delayed.metrics.gaps_sec = vec![150.0];
        let mut unhealthy = session_with_cost("unhealthy", 1, 0.05);
        unhealthy.health = 30;
        assert!(!needs_attention(&ordinary));
        assert!(!needs_attention(&long_but_fine));
        assert!(!needs_attention(&one_failure));
        assert_eq!(inspect_reason(&delayed), "latency");
        assert!(needs_attention(&delayed));
        assert!(needs_attention(&unhealthy));
    }

    #[test]
    fn inspect_reason_matches_inspect_first_priority() {
        let mut critical = session_with_cost("critical", 1, 0.1);
        critical.health = 20;
        let mut failing = session_with_cost("failing", 1, 5.0);
        failing.metrics.tool_calls_total = 10;
        failing.metrics.tool_calls_fail = 4;
        let costly = session_with_cost("costly", 1, 19.0);
        assert_eq!(inspect_reason(&critical), "critical");
        assert_eq!(inspect_reason(&failing), "failures");
        assert_eq!(inspect_reason(&costly), "cost");
        assert!(attention_rank(&critical) < attention_rank(&failing));
        assert!(attention_rank(&failing) < attention_rank(&costly));
        let ranked = inspect_first(&[costly, failing, critical]);
        assert_eq!(ranked[0].reason, "critical");
        assert_eq!(ranked[1].reason, "failures");
    }

    fn session_with_cost(path: &str, turns: usize, cost: f64) -> Session {
        Session {
            name: path.to_string(),
            path: path.to_string(),
            metrics: Metrics {
                assistant_turns: turns,
                cost_estimated: cost,
                ..Metrics::default()
            },
            anomalies: Vec::new(),
            health: 100,
            tool_warnings: Vec::new(),
            diagnostics: Diagnostics::default(),
            cwd: String::new(),
        }
    }

    #[test]
    fn loop_cost_scales_with_real_session_cost_and_ignores_distinct_reads() {
        let mut read_events = Vec::new();
        for idx in 0..5 {
            read_events.push(Event {
                role: "assistant".to_string(),
                tool_calls: vec![ToolCall {
                    id: format!("r{idx}"),
                    name: "Read".to_string(),
                    args: format!(r#"{{"file_path":"src/file_{idx}.rs"}}"#),
                }],
                ..Event::default()
            });
        }
        let metrics = Metrics {
            assistant_turns: 5,
            tool_calls_total: 5,
            cost_estimated: 10.0,
            ..Metrics::default()
        };
        let distinct = analyze_diagnostics(&read_events, &metrics);
        assert_eq!(distinct.loop_cost.loop_groups, 0);
        assert_eq!(distinct.loop_cost.total_loop_cost, 0.0);

        // True loop on a $20/10-turn session must reflect real per-turn cost (~$10+), not $0.15.
        let mut stuck_events = Vec::new();
        for idx in 0..6 {
            stuck_events.push(Event {
                role: "assistant".to_string(),
                tool_calls: vec![ToolCall {
                    id: format!("b{idx}"),
                    name: "Bash".to_string(),
                    args: r#"{"command":"cargo test"}"#.to_string(),
                }],
                ..Event::default()
            });
        }
        let expensive = Metrics {
            assistant_turns: 10,
            tool_calls_total: 10,
            cost_estimated: 20.0,
            ..Metrics::default()
        };
        let diag = analyze_diagnostics(&stuck_events, &expensive);
        assert_eq!(diag.loop_cost.loop_groups, 1);
        assert!(
            diag.loop_cost.total_loop_cost >= 5.0,
            "expected measured loop cost >= $5, got {}",
            diag.loop_cost.total_loop_cost
        );
    }

    #[test]
    fn detects_alternating_loops_and_file_inefficiencies_and_measured_context() {
        let mut events = Vec::new();
        for idx in 0..6 {
            events.push(Event {
                role: "assistant".to_string(),
                tool_calls: vec![ToolCall {
                    id: format!("e{idx}"),
                    name: "Edit".to_string(),
                    args: r#"{"file_path":"src/app.rs"}"#.to_string(),
                }],
                ..Event::default()
            });
            events.push(Event {
                role: "assistant".to_string(),
                tool_calls: vec![ToolCall {
                    id: format!("t{idx}"),
                    name: "Bash".to_string(),
                    args: r#"{"command":"cargo test"}"#.to_string(),
                }],
                ..Event::default()
            });
            events.push(Event {
                role: "tool".to_string(),
                tool_call_id: format!("t{idx}"),
                content: "test failed".to_string(),
                is_error: true,
                ..Event::default()
            });
        }
        for idx in 0..5 {
            events.push(Event {
                role: "assistant".to_string(),
                tool_calls: vec![ToolCall {
                    id: format!("rd{idx}"),
                    name: "Read".to_string(),
                    args: r#"{"file_path":"src/lib.rs"}"#.to_string(),
                }],
                ..Event::default()
            });
        }
        for idx in 0..3 {
            events.push(Event {
                role: "assistant".to_string(),
                tool_calls: vec![ToolCall {
                    id: format!("jk{idx}"),
                    name: "Read".to_string(),
                    args: format!(r#"{{"file_path":"node_modules/pkg/index_{idx}.js"}}"#),
                }],
                ..Event::default()
            });
        }
        let metrics = Metrics {
            model_used: "claude-opus-5-5".to_string(),
            peak_prompt_tokens: 250_000,
            ..Metrics::default()
        };
        let diag = analyze_diagnostics(&events, &metrics);
        assert!(diag
            .alternating_loops
            .iter()
            .any(|c| c.tool_a == "Edit" && c.tool_b == "Bash" && c.cycles == 6));
        assert!(diag.file_inefficiencies.iter().any(|f| {
            f.kind == "duplicate_read"
                && f.target.starts_with("file#")
                && f.target.ends_with("(.rs)")
                && !f.target.contains("lib.rs")
                && !f.detail.contains("lib.rs")
                && f.count == 5
        }));
        assert!(diag
            .file_inefficiencies
            .iter()
            .any(|f| f.kind == "junk_dir_read" && f.target == "node_modules" && f.count == 3));
        assert!(diag.file_inefficiencies.iter().any(|f| {
            f.kind == "edit_churn"
                && f.target.starts_with("file#")
                && !f.target.contains("app.rs")
                && f.count == 6
        }));
        // Measured peak prompt tokens on 1M window -> 25% utilization, "good" (not critical!).
        assert_eq!(diag.context_utilization.measurement, "measured_peak_tokens");
        assert_eq!(diag.context_utilization.estimated_total, 1_000_000);
        assert!((diag.context_utilization.utilization_pct - 25.0).abs() < 0.01);
        assert_eq!(diag.context_utilization.risk_level, "good");
    }
}
