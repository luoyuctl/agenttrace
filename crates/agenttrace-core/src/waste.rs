use crate::i18n::{tr, Message};
use crate::{
    format_cost, format_tokens, loop_waste_percent, pricing, round4, AlternatingLoop,
    FileInefficiency, Metrics, ReportLanguage, RiskSignal, SecretFinding, Session, VERSION,
};
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct CacheEfficiency {
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    #[serde(skip_serializing_if = "is_zero_i64")]
    pub cache_write_1h_tokens: i64,
    pub total_input_tokens: i64,
    pub hit_rate: f64,
    pub wasted_cost: f64,
    #[serde(skip_serializing_if = "is_zero_usize")]
    pub cache_bust_events: usize,
    #[serde(skip_serializing_if = "is_zero_f64")]
    pub cache_bust_cost: f64,
    pub rating: &'static str,
}

fn is_zero_i64(value: &i64) -> bool {
    *value == 0
}

fn is_zero_usize(value: &usize) -> bool {
    *value == 0
}

fn is_zero_f64(value: &f64) -> bool {
    *value == 0.0
}

#[derive(Debug, Clone, Serialize)]
pub struct ToolBloatItem {
    pub tool_name: String,
    pub call_count: usize,
    pub total_cost: f64,
    pub is_redundant: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ToolBloatAnalysis {
    pub tools_per_turn: f64,
    pub bloat_score: i32,
    pub bloat_level: &'static str,
    pub top_bloat: Vec<ToolBloatItem>,
}

#[derive(Debug, Clone, Serialize)]
pub struct StuckPattern {
    #[serde(skip)]
    description: Message,
    #[serde(rename = "description")]
    pub english: String,
    pub severity: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct WasteReport {
    pub cache: CacheEfficiency,
    pub bloat: ToolBloatAnalysis,
    pub stuck: Vec<StuckPattern>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub file_inefficiencies: Vec<FileInefficiency>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub alternating_loops: Vec<AlternatingLoop>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub secret_findings: Vec<SecretFinding>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub risk_signals: Vec<RiskSignal>,
    pub waste_score: i32,
    pub waste_level: &'static str,
    pub total_wasted: f64,
    #[serde(skip)]
    summary: Message,
    #[serde(skip)]
    top_actions: Vec<Message>,
}

pub fn compute_waste_report(session: &Session) -> WasteReport {
    let cache = analyze_cache_efficiency(&session.metrics);
    let bloat = analyze_tool_bloat(&session.metrics);
    let mut stuck = detect_stuck_from_metrics(&session.metrics);
    stuck.extend(
        session
            .diagnostics
            .stuck_patterns
            .iter()
            .map(|item| StuckPattern {
                description: item.i18n.clone(),
                english: item.description.clone(),
                severity: if item.severity == "critical" {
                    "critical"
                } else {
                    "warning"
                },
            }),
    );
    let file_inefficiencies = session.diagnostics.file_inefficiencies.clone();
    let alternating_loops = session.diagnostics.alternating_loops.clone();
    let secret_findings = session.diagnostics.secret_findings.clone();
    let risk_signals = session.diagnostics.risk_signals.clone();

    let loop_cost = session.diagnostics.loop_cost.total_loop_cost;
    let loop_percent = loop_waste_percent(loop_cost, session.metrics.cost_estimated);
    // Avoid double-counting overlapping cache-bust / loop / bloat estimates above session cost.
    let mut total_wasted = cache.wasted_cost + loop_cost;
    if bloat.bloat_score > 50 {
        total_wasted += session.metrics.cost_estimated * 0.05;
    }
    if session.metrics.cost_estimated.is_finite() && session.metrics.cost_estimated > 0.0 {
        total_wasted = total_wasted.min(session.metrics.cost_estimated);
    }
    total_wasted = round4(total_wasted);

    let mut score = match cache.rating {
        "none" => 20.0,
        "poor" => 15.0,
        "good" => 5.0,
        _ => 0.0,
    };
    score += bloat.bloat_score as f64 * 0.25;
    score += loop_percent * 0.6;
    if score > 30.0 {
        score = 30.0;
    }
    let mut stuck_score = stuck.len() as f64 * 7.0;
    for item in &stuck {
        if item.severity == "critical" {
            stuck_score += 5.0;
        }
    }
    stuck_score += alternating_loops.len() as f64 * 8.0;
    if stuck_score > 25.0 {
        stuck_score = 25.0;
    }
    score += stuck_score;
    let file_penalty: f64 = file_inefficiencies
        .iter()
        .map(|item| if item.severity == "high" { 8.0 } else { 4.0 })
        .sum::<f64>()
        .min(20.0);
    score += file_penalty;
    if cache.cache_bust_events > 0 {
        score += (cache.cache_bust_events as f64 * 4.0).min(12.0);
    }
    if cache.total_input_tokens >= 20_000 && cache.hit_rate < 30.0 {
        score += 6.0;
    }
    let waste_score = (score as i32).clamp(0, 100);
    let waste_level = match waste_score {
        70.. => "red",
        40..=69 => "orange",
        15..=39 => "yellow",
        _ => "green",
    };
    let summary = match waste_level {
        "green" => Message::new("waste.msg.summary_green"),
        "yellow" => {
            Message::new("waste.msg.summary_yellow").arg("hit", format!("{:.0}", cache.hit_rate))
        }
        "orange" => Message::new("waste.msg.summary_orange")
            .arg("wasted", format!("{total_wasted:.2}"))
            .arg("loops", format!("{loop_percent:.0}"))
            .arg("tools", format!("{:.1}", bloat.tools_per_turn)),
        _ => Message::new("waste.msg.summary_red")
            .arg("wasted", format!("{total_wasted:.2}"))
            .arg("loops", format!("{loop_percent:.0}"))
            .arg("stuck", stuck.len() + alternating_loops.len()),
    };

    let mut top_actions = Vec::new();
    if cache.rating == "none" || cache.rating == "poor" {
        top_actions.push(cache_suggestion(cache.rating));
    }
    if cache.cache_bust_events > 0 {
        top_actions.push(
            Message::new("waste.msg.cache_bust")
                .arg("count", cache.cache_bust_events)
                .arg("cost", format!("{:.2}", cache.cache_bust_cost)),
        );
    }
    if bloat.bloat_level == "severe" || bloat.bloat_level == "high" {
        if let Some(top) = bloat.top_bloat.first() {
            top_actions.push(
                Message::new("waste.msg.top_tool")
                    .arg("tool", format!("{:?}", top.tool_name))
                    .arg("count", top.call_count),
            );
        } else {
            top_actions.push(bloat_suggestion(bloat.bloat_level));
        }
    }
    if loop_percent > 20.0 {
        top_actions.push(
            Message::new("waste.msg.loop_waste")
                .arg("cost", format!("{loop_cost:.2}"))
                .arg("pct", format!("{loop_percent:.0}")),
        );
    }
    if let Some(cycle) = alternating_loops.first() {
        top_actions.push(
            Message::new("waste.msg.alternating_loop")
                .arg("tool_a", &cycle.tool_a)
                .arg("tool_b", &cycle.tool_b)
                .arg("cycles", cycle.cycles),
        );
    }
    for action in file_inefficiencies
        .iter()
        .filter_map(|item| match item.kind.as_str() {
            "duplicate_read" => Some(
                Message::new("waste.msg.duplicate_read")
                    .arg("target", &item.target)
                    .arg("count", item.count),
            ),
            "junk_dir_read" => Some(
                Message::new("waste.msg.junk_dir_read")
                    .arg("target", &item.target)
                    .arg("count", item.count),
            ),
            "edit_churn" => Some(
                Message::new("waste.msg.edit_churn")
                    .arg("target", &item.target)
                    .arg("count", item.count),
            ),
            "edit_without_read" => {
                Some(Message::new("waste.msg.edit_without_read").arg("count", item.count))
            }
            _ => None,
        })
        .take(2)
    {
        top_actions.push(action);
    }
    let secret_count: usize = secret_findings.iter().map(|f| f.count).sum();
    if secret_count > 0 {
        top_actions.push(Message::new("waste.msg.secrets_found").arg("count", secret_count));
    }
    if top_actions.is_empty() {
        top_actions.push(Message::new("waste.msg.optimal"));
    }

    WasteReport {
        cache,
        bloat,
        stuck,
        file_inefficiencies,
        alternating_loops,
        secret_findings,
        risk_signals,
        waste_score,
        waste_level,
        total_wasted,
        summary,
        top_actions,
    }
}

pub fn render_waste_report(session: &Session) -> String {
    render_waste_report_with_language(session, ReportLanguage::En)
}

pub fn render_waste_report_with_language(session: &Session, language: ReportLanguage) -> String {
    waste_report_text(&compute_waste_report(session), language)
}

pub fn render_waste_json_with_language(session: &Session, language: ReportLanguage) -> String {
    let report = compute_waste_report(session);
    // Deliberately omit prompt-derived `session.name` so sensitive user prompt text never leaks.
    let payload = serde_json::json!({
        "version": VERSION,
        "waste_score": report.waste_score,
        "waste_level": report.waste_level,
        "total_wasted_usd": report.total_wasted,
        "summary": report.summary.render_or(language, ""),
        "cache": report.cache,
        "bloat": report.bloat,
        "stuck": report.stuck.iter().map(|item| serde_json::json!({
            "severity": item.severity,
            "description": item.description.render_or(language, &item.english),
        })).collect::<Vec<_>>(),
        "file_inefficiencies": report.file_inefficiencies.iter().map(|item| serde_json::json!({
            "kind": item.kind,
            "target": item.target,
            "count": item.count,
            "severity": item.severity,
            "detail": item.detail_for(language),
        })).collect::<Vec<_>>(),
        "alternating_loops": report.alternating_loops.iter().map(|item| serde_json::json!({
            "tool_a": item.tool_a,
            "tool_b": item.tool_b,
            "cycles": item.cycles,
            "severity": item.severity,
            "detail": item.detail_for(language),
        })).collect::<Vec<_>>(),
        "secret_findings": report.secret_findings,
        "risk_signals": report.risk_signals,
        "top_actions": report.top_actions.iter().map(|a| a.render_or(language, "")).collect::<Vec<_>>(),
    });
    serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".to_string())
}

fn analyze_cache_efficiency(metrics: &Metrics) -> CacheEfficiency {
    // `tokens_input` is uncached input across all normalized parsers, so total prompt input
    // is the sum of uncached input + cache write + cache read.
    let total_prompt_input =
        metrics.tokens_input.max(0) + metrics.tokens_cache_w.max(0) + metrics.tokens_cache_r.max(0);
    let hit_rate = if total_prompt_input > 0 {
        (metrics.tokens_cache_r.max(0) as f64 / total_prompt_input as f64 * 100.0).clamp(0.0, 100.0)
    } else {
        0.0
    };
    let price = pricing::lookup_price(&metrics.model_used);
    // Only attribute uncached-input waste when prompt volume is substantial (>=20k)
    // and cache hit rate falls below the 80% target, plus measured idle-gap cache rewrites.
    let uncached_waste = if total_prompt_input >= 20_000 && hit_rate < 80.0 {
        let target_cached = total_prompt_input as f64 * 0.80;
        let shortfall = (target_cached - metrics.tokens_cache_r.max(0) as f64)
            .clamp(0.0, metrics.tokens_input.max(0) as f64);
        shortfall / 1e6 * (price.input - price.cr).max(0.0)
    } else {
        0.0
    };
    // Keep idle cache-bust estimates in `cache_bust_cost` separately from uncached-input waste
    // so they are not double-counted when combined with loop waste in `total_wasted_usd`.
    let wasted_cost = round4(uncached_waste);
    let rating = if hit_rate >= 80.0 {
        "excellent"
    } else if hit_rate >= 40.0 {
        "good"
    } else if metrics.tokens_cache_w > 0 || metrics.tokens_cache_r > 0 {
        "poor"
    } else {
        "none"
    };
    CacheEfficiency {
        cache_read_tokens: metrics.tokens_cache_r,
        cache_write_tokens: metrics.tokens_cache_w,
        cache_write_1h_tokens: metrics.tokens_cache_w_1h,
        total_input_tokens: total_prompt_input,
        hit_rate,
        wasted_cost,
        cache_bust_events: metrics.cache_bust_events,
        cache_bust_cost: metrics.cache_bust_cost,
        rating,
    }
}

fn analyze_tool_bloat(metrics: &Metrics) -> ToolBloatAnalysis {
    let tools_per_turn = if metrics.assistant_turns > 0 {
        metrics.tool_calls_total as f64 / metrics.assistant_turns as f64
    } else {
        0.0
    };
    let avg_cost_per_turn = if metrics.assistant_turns > 0 && metrics.cost_estimated > 0.0 {
        metrics.cost_estimated / metrics.assistant_turns as f64
    } else {
        0.0
    };
    let (bloat_score, bloat_level) = if tools_per_turn > 5.0 {
        (90, "severe")
    } else if tools_per_turn > 3.0 {
        (65, "high")
    } else if tools_per_turn > 1.5 {
        (35, "medium")
    } else {
        (10, "low")
    };
    let mut tools = metrics.tool_usage.iter().collect::<Vec<_>>();
    tools.sort_by(|a, b| b.1.cmp(a.1));
    let top_bloat = tools
        .into_iter()
        .take(5)
        .map(|(tool_name, call_count)| ToolBloatItem {
            tool_name: tool_name.clone(),
            call_count: *call_count,
            total_cost: avg_cost_per_turn * *call_count as f64,
            is_redundant: *call_count > metrics.assistant_turns && metrics.assistant_turns > 0,
        })
        .collect();
    ToolBloatAnalysis {
        tools_per_turn,
        bloat_score,
        bloat_level,
        top_bloat,
    }
}

fn detect_stuck_from_metrics(metrics: &Metrics) -> Vec<StuckPattern> {
    let long_gaps = metrics.gaps_sec.iter().filter(|gap| **gap > 120.0).count();
    if long_gaps >= 3 {
        let description = Message::new("waste.msg.stuck_gaps").arg("count", long_gaps);
        vec![StuckPattern {
            english: description.render_or(ReportLanguage::En, ""),
            description,
            severity: "critical",
        }]
    } else {
        Vec::new()
    }
}

fn waste_report_text(report: &WasteReport, language: ReportLanguage) -> String {
    let sep = "━".repeat(60);
    let mut out = String::new();
    out.push_str(&sep);
    out.push('\n');
    out.push_str(&format!(
        "  AGENTTRACE v{} - {}\n",
        VERSION,
        tr(language, "waste.waste_analysis")
    ));
    out.push_str(&sep);
    out.push('\n');
    out.push('\n');
    out.push_str(&format!(
        "  {}: {}/100 ({} {})\n",
        tr(language, "waste.score"),
        report.waste_score,
        level_emoji(report.waste_level),
        waste_level_label(report.waste_level, language)
    ));
    out.push_str(&format!(
        "  {}: {}\n",
        tr(language, "waste.wasted"),
        format_cost(report.total_wasted)
    ));
    out.push_str(&format!("  {}\n", waste_summary(report, language)));
    out.push('\n');
    out.push_str(tr(language, "waste.cache"));
    out.push_str(&format!(
        "  {} ({} {:.0}%, {} {} / {} {})\n",
        cache_rating_label(report.cache.rating, language),
        tr(language, "waste.hit"),
        report.cache.hit_rate,
        format_tokens(report.cache.cache_read_tokens),
        tr(language, "waste.read"),
        format_tokens(report.cache.total_input_tokens),
        tr(language, "waste.input")
    ));
    if report.cache.wasted_cost > 0.0 {
        out.push_str(&format!(
            "  {}: {}\n",
            tr(language, "waste.cache_waste"),
            format_cost(report.cache.wasted_cost)
        ));
    }
    if report.cache.cache_bust_events > 0 {
        out.push_str(&format!(
            "{}{}x ({})\n",
            tr(language, "waste.cache_busts"),
            report.cache.cache_bust_events,
            format_cost(report.cache.cache_bust_cost)
        ));
    }
    out.push_str(&format!(
        "  {}: {}\n",
        tr(language, "waste.suggestion"),
        cache_suggestion(report.cache.rating).render_or(language, "")
    ));
    out.push('\n');
    out.push_str(tr(language, "waste.tool_bloat"));
    out.push_str(&format!(
        "  {} ({:.1} {})\n",
        bloat_level_label(report.bloat.bloat_level, language),
        report.bloat.tools_per_turn,
        tr(language, "waste.tools_turn")
    ));
    for item in &report.bloat.top_bloat {
        let redundant = if item.is_redundant {
            tr(language, "waste.redundant")
        } else {
            ""
        };
        out.push_str(&format!(
            "    {:<25} {:>3}x {}{}\n",
            item.tool_name,
            item.call_count,
            format_cost(item.total_cost),
            redundant
        ));
    }
    if !report.file_inefficiencies.is_empty() {
        out.push('\n');
        out.push_str(tr(language, "waste.file_waste"));
        for item in report.file_inefficiencies.iter().take(6) {
            out.push_str(&format!(
                "  [{}] {}\n",
                severity_label(&item.severity, language),
                item.detail_for(language)
            ));
        }
    }
    out.push('\n');
    out.push_str(tr(language, "waste.stuck"));
    if report.stuck.is_empty() && report.alternating_loops.is_empty() {
        out.push_str(tr(language, "waste.none"));
    } else {
        for stuck in &report.stuck {
            out.push_str(&format!(
                "  [{}] {}\n",
                severity_label(stuck.severity, language),
                stuck.description.render_or(language, &stuck.english)
            ));
        }
        for cycle in &report.alternating_loops {
            out.push_str(&format!(
                "  [{}] {}\n",
                severity_label(&cycle.severity, language),
                cycle.detail_for(language)
            ));
        }
    }
    if !report.secret_findings.is_empty() || !report.risk_signals.is_empty() {
        out.push('\n');
        out.push_str(tr(language, "waste.secrets"));
        for finding in &report.secret_findings {
            out.push_str(&format!(
                "  [{}] {} ({}, {}x)\n",
                severity_label("high", language),
                finding.kind,
                finding.surface,
                finding.count
            ));
        }
        for risk in &report.risk_signals {
            out.push_str(&format!(
                "  [{}] {} via {} ({}x)\n",
                severity_label(&risk.severity, language),
                risk.kind,
                risk.tool_name,
                risk.count
            ));
        }
    }
    out.push('\n');
    out.push_str(tr(language, "waste.actions"));
    for (index, action) in report.top_actions.iter().enumerate() {
        out.push_str(&format!(
            "  {}. {}\n",
            index + 1,
            action.render_or(language, "")
        ));
    }
    out.push('\n');
    out.push_str(&sep);
    out.push('\n');
    out
}

fn waste_summary(report: &WasteReport, language: ReportLanguage) -> String {
    report.summary.render_or(language, "")
}

fn cache_suggestion(rating: &str) -> Message {
    Message::new(match rating {
        "excellent" => "waste.msg.cache_excellent",
        "good" => "waste.msg.cache_good",
        "poor" => "waste.msg.cache_poor",
        _ => "waste.msg.cache_none",
    })
}

fn severity_label(severity: &str, language: ReportLanguage) -> &str {
    if language == ReportLanguage::En {
        return severity;
    }
    match severity {
        "critical" => "严重",
        "warning" => "警告",
        "high" => "高",
        "medium" => "中",
        _ => severity,
    }
}

fn cache_rating_label(rating: &str, language: ReportLanguage) -> &'static str {
    match rating {
        "excellent" => tr(language, "waste.excellent"),
        "good" => tr(language, "waste.good"),
        "poor" => tr(language, "waste.poor"),
        _ => tr(language, "waste.none_2"),
    }
}

fn bloat_level_label(level: &str, language: ReportLanguage) -> &'static str {
    match level {
        "severe" => tr(language, "waste.severe"),
        "high" => tr(language, "waste.high"),
        "medium" => tr(language, "waste.medium"),
        _ => tr(language, "waste.low"),
    }
}

fn bloat_suggestion(level: &str) -> Message {
    Message::new(match level {
        "severe" => "waste.msg.bloat_severe",
        "high" => "waste.msg.bloat_high",
        "medium" => "waste.msg.bloat_medium",
        _ => "waste.msg.bloat_lean",
    })
}

fn waste_level_label(level: &str, language: ReportLanguage) -> &'static str {
    match level {
        "red" => tr(language, "waste.severe_2"),
        "orange" => tr(language, "waste.high_2"),
        "yellow" => tr(language, "waste.moderate"),
        _ => tr(language, "waste.low_2"),
    }
}

fn level_emoji(level: &str) -> &'static str {
    match level {
        "red" => "🔴",
        "orange" => "🟠",
        "yellow" => "🟡",
        _ => "🟢",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waste_report_supports_chinese() {
        let session = Session {
            name: "会话".to_string(),
            path: "/tmp/session.jsonl".to_string(),
            cwd: String::new(),
            metrics: Metrics::default(),
            anomalies: Vec::new(),
            health: 100,
            tool_warnings: Vec::new(),
            diagnostics: crate::Diagnostics::default(),
        };

        let report = render_waste_report_with_language(&session, ReportLanguage::Zh);
        assert!(report.contains("浪费分析"));
        assert!(report.contains("建议动作"));
        assert!(!report.contains("Waste Analysis"));
    }

    #[test]
    fn cache_hit_rate_uses_total_prompt_input_and_never_exceeds_100() {
        let mut metrics = Metrics {
            model_used: "claude-sonnet-4-6".to_string(),
            tokens_input: 500,
            tokens_cache_w: 49_500,
            tokens_cache_r: 950_000,
            ..Metrics::default()
        };
        let eff = analyze_cache_efficiency(&metrics);
        assert!(
            (eff.hit_rate - 95.0).abs() < 0.01,
            "hit_rate={}",
            eff.hit_rate
        );
        assert_eq!(eff.rating, "excellent");
        assert_eq!(eff.wasted_cost, 0.0);

        // 100% cache hit (zero uncached input) must rate excellent, not none.
        metrics.tokens_input = 0;
        metrics.tokens_cache_w = 0;
        metrics.tokens_cache_r = 500_000;
        let full_hit = analyze_cache_efficiency(&metrics);
        assert!((full_hit.hit_rate - 100.0).abs() < 0.01);
        assert_eq!(full_hit.rating, "excellent");
    }
}
