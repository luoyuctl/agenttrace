//! Semantic color tokens and reusable styled visual primitives for the TUI.
//!
//! Uses only standard terminal ANSI palette colors so rendering stays legible on
//! both dark and light terminal themes and harmonizes with `motion.rs`.

use super::*;

// Semantic color palette
pub(super) const ACCENT: Color = Color::Cyan;
pub(super) const OK: Color = Color::Green;
pub(super) const WARN: Color = Color::Yellow;
pub(super) const CRIT: Color = Color::LightRed;
pub(super) const COST_HIGH: Color = Color::Magenta;
pub(super) const LATENCY: Color = Color::LightBlue;
pub(super) const MUTED: Color = Color::DarkGray;
pub(super) const SUBTLE: Color = Color::Gray;

pub(super) fn style_accent() -> Style {
    Style::default().fg(ACCENT)
}

pub(super) fn style_accent_bold() -> Style {
    Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)
}

pub(super) fn style_bold() -> Style {
    Style::default().add_modifier(Modifier::BOLD)
}

pub(super) fn style_muted() -> Style {
    Style::default().fg(MUTED)
}

pub(super) fn style_subtle() -> Style {
    Style::default().fg(SUBTLE)
}

/// High-contrast solid pill badge (` Black on Color `), legible on dark and light themes.
pub(super) fn pill(label: impl Into<String>, bg: Color) -> Span<'static> {
    Span::styled(
        format!(" {} ", label.into()),
        Style::default()
            .fg(Color::Black)
            .bg(bg)
            .add_modifier(Modifier::BOLD),
    )
}

/// Lightweight inline status tag (`● label`) for dense rows and headers.
pub(super) fn dot_tag(label: impl Into<String>, fg: Color) -> Span<'static> {
    Span::styled(
        format!("● {}", label.into()),
        Style::default().fg(fg).add_modifier(Modifier::BOLD),
    )
}

/// Renders a section heading with a subtle left accent bar and trailing hairline rule:
/// `▎ Title ────────────────────`
pub(super) fn section_heading(title: &str, width: u16) -> Line<'static> {
    let title_width = unicode_width::UnicodeWidthStr::width(title);
    let rule_len = (width as usize).saturating_sub(title_width + 4);
    let mut spans = vec![
        Span::styled("▎ ", style_accent_bold()),
        Span::styled(title.to_string(), style_accent_bold()),
    ];
    if rule_len >= 3 {
        spans.push(Span::raw(" "));
        spans.push(Span::styled("─".repeat(rule_len), style_muted()));
    }
    Line::from(spans)
}

/// Renders a crisp Unicode horizontal progress bar `[████░░░░]` as styled spans.
pub(super) fn bar_spans(ratio: f64, width: usize, fg: Color) -> Vec<Span<'static>> {
    let clamped = if ratio.is_finite() {
        ratio.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let filled = ((clamped * width as f64).round() as usize).min(width);
    let empty = width.saturating_sub(filled);
    let mut spans = Vec::with_capacity(2);
    if filled > 0 {
        spans.push(Span::styled("█".repeat(filled), Style::default().fg(fg)));
    }
    if empty > 0 {
        spans.push(Span::styled("░".repeat(empty), style_muted()));
    }
    spans
}

/// Renders a labeled progress gauge line:
/// `Label       ████████░░░░  68%  extra`
pub(super) fn bar_row(
    label: &str,
    label_width: usize,
    ratio: f64,
    bar_width: usize,
    fg: Color,
    value: String,
    suffix: Option<String>,
) -> Line<'static> {
    let mut spans = vec![
        Span::styled(pad_display_width(label, label_width), style_muted()),
        Span::raw("  "),
    ];
    spans.extend(bar_spans(ratio, bar_width, fg));
    spans.push(Span::raw(" "));
    spans.push(Span::styled(
        value,
        Style::default().fg(fg).add_modifier(Modifier::BOLD),
    ));
    if let Some(extra) = suffix.filter(|s| !s.is_empty()) {
        spans.push(Span::styled(format!("  {extra}"), style_subtle()));
    }
    Line::from(spans)
}

/// Renders a styled key-value line respecting CJK display width.
pub(super) fn kv_line(
    label: &str,
    label_width: usize,
    value: String,
    value_style: Style,
) -> Line<'static> {
    let padded = if unicode_width::UnicodeWidthStr::width(label) > label_width {
        format!("{label}  ")
    } else {
        format!("{}  ", pad_display_width(label, label_width))
    };
    Line::from(vec![
        Span::styled(padded, style_muted()),
        Span::styled(value, value_style),
    ])
}

/// Computes optimal aligned label column width for a set of labels (capped to keep narrow panes clean).
pub(super) fn aligned_label_width(labels: &[&str], max_cap: usize) -> usize {
    labels
        .iter()
        .map(|label| unicode_width::UnicodeWidthStr::width(*label))
        .filter(|width| *width <= max_cap)
        .max()
        .unwrap_or(8)
}

/// Computes prompt cache hit ratio in 0..=1 using the canonical denominator
/// `input + cache_write + cache_read`. Returns `None` if no prompt tokens exist.
pub(super) fn cache_hit_ratio(session: &Session) -> Option<f64> {
    let m = &session.metrics;
    let denom = m.tokens_input + m.tokens_cache_w + m.tokens_cache_r;
    if denom <= 0 {
        None
    } else {
        Some((m.tokens_cache_r as f64 / denom as f64).clamp(0.0, 1.0))
    }
}

pub(super) fn cache_hit_color(ratio: f64) -> Color {
    if ratio >= 0.60 {
        OK
    } else if ratio >= 0.25 {
        WARN
    } else {
        CRIT
    }
}

/// Returns semantic style for a comparison delta (`lower_is_better`: true for cost/time/failures).
pub(super) fn delta_style(delta: f64, lower_is_better: bool) -> Style {
    if !delta.is_finite() || delta.abs() < 1e-9 {
        return style_muted();
    }
    let improved = if lower_is_better {
        delta < 0.0
    } else {
        delta > 0.0
    };
    if improved {
        Style::default().fg(OK).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(CRIT).add_modifier(Modifier::BOLD)
    }
}

/// Returns the scrollbar glyph (`┃` thumb, `│` track) for row `row_idx` of a scrollable list.
pub(super) fn scrollbar_glyph(
    row_idx: usize,
    visible: usize,
    total: usize,
    start: usize,
) -> Option<(&'static str, Style)> {
    if total <= visible || visible == 0 {
        return None;
    }
    let thumb_len = ((visible * visible) / total).max(1).min(visible);
    let max_start = total.saturating_sub(visible);
    let track_span = visible.saturating_sub(thumb_len);
    let thumb_start = (start.min(max_start) * track_span + max_start / 2)
        .checked_div(max_start)
        .unwrap_or(0);
    if row_idx >= thumb_start && row_idx < thumb_start + thumb_len {
        Some(("┃", style_accent()))
    } else {
        Some(("│", style_muted()))
    }
}

/// Color for step duration in timeline views.
pub(super) fn duration_color(seconds: f64) -> Color {
    if seconds >= 30.0 {
        CRIT
    } else if seconds >= 5.0 {
        WARN
    } else {
        SUBTLE
    }
}

/// Total detected secret patterns across a session (never accesses or exposes secret bytes).
pub(super) fn session_secret_count(session: &Session) -> usize {
    session
        .diagnostics
        .secret_findings
        .iter()
        .map(|f| f.count)
        .sum()
}

/// Total security/risk signals (secret findings + risky shell/credential patterns).
pub(super) fn session_security_signal_count(session: &Session) -> usize {
    session_secret_count(session) + session.diagnostics.risk_signals.len()
}
