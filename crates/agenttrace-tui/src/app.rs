#![cfg_attr(not(test), allow(dead_code))]

use agenttrace_core::{
    attention_priority, attention_rank, average_health, canonical_sessions, clear_session_cache,
    compute_overview, compute_overview_iter, context_trends_with_language,
    cost_audit_with_language, data_health, delivery_evidence_with_git_and_language, format_cost,
    format_tokens, inspect_first, inspect_reason, load_cached_sessions_from_cache,
    load_session_cache, load_sessions_with_progress, load_sessions_with_progress_from_cache_mode,
    mcp_governance_with_language, needs_attention, project_name, recommendations_with_language,
    resolve_project, session_capability, session_cost_audit, session_matches_time_range,
    total_tokens, ContextTrend, CostAudit, DataHealth, DeliveryEvidence, Language, LoadOptions,
    LoadProgress, LoadReport, McpGovernance, Overview, Recommendation, Session, SessionCache,
    TimeRange,
};
#[cfg(test)]
use agenttrace_core::{
    fix_suggestions, predict_cost_anomaly, render_waste_report_with_language,
    report_compare_with_language, report_text_with_language, VERSION,
};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
#[cfg(test)]
use ratatui::layout::Direction;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Cell, Paragraph, Row, Table, TableState, Wrap};
use ratatui::{DefaultTerminal, Frame};
use std::borrow::Borrow;
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

const POLL_INTERVAL: Duration = Duration::from_millis(120);
const AUTO_REFRESH_INTERVAL: Duration = Duration::from_secs(10);
const LOAD_BATCH_SIZE: usize = 8;
enum LoadMessage {
    Progress(Vec<LoadProgress>),
    Complete(anyhow::Result<(bool, LoadReport)>),
}

pub fn run(sessions_dir: &str) -> anyhow::Result<()> {
    run_with_language(sessions_dir, None)
}

pub fn run_with_language(sessions_dir: &str, language: Option<&str>) -> anyhow::Result<()> {
    let label = if sessions_dir.trim().is_empty() {
        "auto-discovery"
    } else {
        sessions_dir
    };
    let mut app = App::new_loading(label, sessions_dir.to_string());
    if let Some(language) = parse_language(language) {
        app.language = language;
    }
    run_with_app(app)
}

pub fn run_with_sessions(sessions: Vec<Session>, label: &str) -> anyhow::Result<()> {
    run_with_app(App::new(sessions, label, None))
}

fn parse_language(value: Option<&str>) -> Option<Language> {
    Language::parse(value?)
}

fn run_with_app(app: App) -> anyhow::Result<()> {
    let mut terminal = ratatui::init();
    let result = run_app(&mut terminal, app);
    ratatui::restore();
    result
}

fn run_app(terminal: &mut DefaultTerminal, mut app: App) -> anyhow::Result<()> {
    // Tests construct `App` directly and keep motion off for deterministic frames.
    app.motion = Motion::adaptive();
    let mut dirty = true;
    let mut next_frame: Option<Instant> = None;
    let mut last_draw: Option<Instant> = None;
    loop {
        dirty |= app.poll_pending_load();
        dirty |= app.poll_governance_delivery();
        dirty |= app.poll_auto_refresh()?;
        dirty |= app.expire_notice();
        let now = Instant::now();
        if !app.motion.enabled() {
            dirty |= app.pending_load.is_some();
        }
        dirty |= next_frame.is_some_and(|deadline| now >= deadline);
        // Input bursts never draw faster than the motion frame cap.
        let throttled = app.motion.enabled()
            && last_draw.is_some_and(|last| now.duration_since(last) < app.motion.frame_interval());
        if dirty && !throttled {
            // Synchronized output: the terminal swaps whole frames, so fast
            // animation frames never show half-painted rows (tearing).
            let synced = app.motion.enabled();
            if synced {
                crossterm::execute!(
                    std::io::stdout(),
                    crossterm::terminal::BeginSynchronizedUpdate
                )?;
            }
            let started = Instant::now();
            terminal.draw(|frame| render_explorer(frame, &mut app))?;
            if synced {
                crossterm::execute!(
                    std::io::stdout(),
                    crossterm::terminal::EndSynchronizedUpdate
                )?;
            }
            app.motion.record_frame(started, started.elapsed());
            dirty = false;
            last_draw = Some(now);
            let interval = app.motion.frame_interval();
            // Ask as of the render start: a draw that straddles a transition's end
            // still gets one more frame to show the settled state.
            next_frame = app.motion.next_frame_delay(started).map(|delay| {
                // Schedule from the previous deadline, not from when we woke up:
                // OS timers overshoot by ~1ms, which would otherwise cap 120 FPS
                // near 105. Fall back to `now` after a stall so we don't burst.
                // Only an elapsed frame deadline is reused, never a later one
                // such as a pending notice fade.
                match next_frame {
                    Some(deadline)
                        if delay == interval && deadline <= now && deadline + interval > now =>
                    {
                        deadline + interval
                    }
                    _ => now + delay,
                }
            });
        } else if dirty {
            let catch_up = last_draw.map(|last| last + app.motion.frame_interval());
            next_frame = match (next_frame, catch_up) {
                (Some(left), Some(right)) => Some(left.min(right)),
                (left, right) => left.or(right),
            };
        }
        let mut timeout = event_poll_timeout(&app);
        if let Some(deadline) = next_frame {
            timeout = timeout.min(deadline.saturating_duration_since(Instant::now()));
        }
        if event::poll(timeout)? {
            if app.handle_explorer_event(event::read()?)? {
                break;
            }
            dirty = true;
        }
    }
    Ok(())
}

fn event_poll_timeout(app: &App) -> Duration {
    let notice_timeout = app
        .notice
        .as_ref()
        .and_then(|(_, expiry)| *expiry)
        .map(|expiry| expiry.saturating_duration_since(Instant::now()))
        .unwrap_or(Duration::from_secs(60));
    if app.pending_load.is_some() || app.governance_delivery_pending() {
        return POLL_INTERVAL.min(notice_timeout);
    }
    if app.reload_dir.is_none()
        || app.mode != InputMode::Normal
        || app.explorer_overlay != ExplorerOverlay::None
    {
        return notice_timeout;
    }
    notice_timeout.min(AUTO_REFRESH_INTERVAL.saturating_sub(app.last_auto_refresh.elapsed()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum View {
    Overview,
    List,
    Detail,
    Diagnostics,
    Diff,
    Governance(GovernancePanel),
    Help,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GovernancePanel {
    ActionCenter,
    Efficiency,
    Delivery,
}

#[derive(Default)]
struct GovernanceSnapshot {
    audit: Option<CostAudit>,
    recommendations: Option<Vec<Recommendation>>,
    mcp: Option<McpGovernance>,
    context: Option<ContextTrend>,
    delivery: Option<DeliveryEvidence>,
    delivery_pending: Option<Receiver<DeliveryEvidence>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InputMode {
    Normal,
    Search,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SortKey {
    Recent,
    Health,
    Cost,
    Turns,
    Failures,
    Source,
    Name,
    Anomalies,
}

#[derive(Debug, Clone, Copy)]
enum DriverKind {
    Source,
    Model,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExplorerView {
    Attention,
    Recent,
    All,
    Projects,
    Context,
    Storage,
    Cost,
    Tools,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DetailSection {
    Summary,
    Timeline,
    Context,
    Files,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExplorerOverlay {
    None,
    ViewPicker,
    Filter,
    Command,
    Help,
    ProjectPicker,
    SourcePicker,
}

struct App {
    sessions: Vec<Session>,
    overview: Overview,
    source_label: String,
    reload_dir: Option<String>,
    view: View,
    help_context: View,
    mode: InputMode,
    filtered: Vec<usize>,
    selected: usize,
    table_state: TableState,
    query: String,
    health_filter: String,
    source_filter: String,
    model_filter: String,
    project_filter: String,
    project_id_filter: String,
    range_filter: TimeRange,
    cost_filter: Option<(CostOp, f64)>,
    failure_filter: Option<(CostOp, i32)>,
    context_filter: Option<(CostOp, f64)>,
    anomaly_filter: Option<String>,
    capability_filter: String,
    issue_filter: String,
    input: String,
    input_original: String,
    search_snapshot: Option<SearchSnapshot>,
    status: String,
    notice: Option<(String, Option<Instant>)>,
    sort_key: SortKey,
    sort_desc: bool,
    scroll: u16,
    preview_scroll: u16,
    pending_load: Option<Receiver<LoadMessage>>,
    load_state: LoadState,
    language: Language,
    derived: OverviewDerived,
    raw_report_expanded: bool,
    governance: Option<GovernanceSnapshot>,
    governance_dirty: bool,
    explorer_view: ExplorerView,
    explorer_detail: Option<DetailSection>,
    explorer_overlay: ExplorerOverlay,
    explorer_selected: usize,
    overlay_selected: usize,
    last_auto_refresh: Instant,
    compare_anchor: Option<String>,
    compare_open: bool,
    initial_load: bool,
    load_generation: u64,
    filter_generation: u64,
    indices_cache: std::cell::RefCell<Option<IndicesCache>>,
    totals_cache: std::cell::Cell<Option<(u64, VisibleTotals)>>,
    file_meta_cache: std::cell::RefCell<std::collections::HashMap<String, FileMeta>>,
    motion: Motion,
}

/// Explorer row order keyed by (filter generation, view).
type IndicesCache = ((u64, ExplorerView), Vec<usize>);

#[derive(Debug, Clone, Default)]
struct OverviewDerived {
    health: DataHealth,
    average_health: f64,
    total_tokens: i64,
    total_duration: f64,
    p95_gap: f64,
    top_source: Option<DriverItem>,
    top_model: Option<DriverItem>,
    top_project: Option<DriverItem>,
    top_anomaly: Option<DriverItem>,
    inspect_first: Vec<InspectFirstItem>,
    tool_failure_sessions: usize,
    stuck_sessions: usize,
    context_risk_sessions: usize,
    loop_sessions: usize,
}

#[derive(Debug, Clone)]
struct SearchSnapshot {
    query: String,
    health_filter: String,
    source_filter: String,
    model_filter: String,
    project_filter: String,
    project_id_filter: String,
    range_filter: TimeRange,
    cost_filter: Option<(CostOp, f64)>,
    failure_filter: Option<(CostOp, i32)>,
    context_filter: Option<(CostOp, f64)>,
    anomaly_filter: Option<String>,
    capability_filter: String,
    issue_filter: String,
    explorer_selected: usize,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum CostOp {
    Gt,
    Gte,
    Lt,
    Lte,
    Eq,
}

#[derive(Debug, Clone, Default)]
struct LoadState {
    phase: LoadPhase,
    force: bool,
    source: String,
    discovered: usize,
    processed: usize,
    parsed: usize,
    skipped: usize,
    cache_hits: usize,
    cache_state: String,
    sources: Vec<(String, usize)>,
    showing_cached: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum LoadPhase {
    #[default]
    Idle,
    Discovering,
    Parsing,
    Ready,
    Failed,
}

impl App {
    fn new(sessions: Vec<Session>, source_label: &str, reload_dir: Option<String>) -> Self {
        let sessions = canonical_sessions(&sessions);
        let overview = compute_overview(&sessions);
        let mut app = Self {
            sessions,
            overview,
            source_label: source_label.to_string(),
            reload_dir,
            view: View::List,
            help_context: View::List,
            mode: InputMode::Normal,
            filtered: Vec::new(),
            selected: 0,
            table_state: TableState::default(),
            query: String::new(),
            health_filter: String::new(),
            source_filter: String::new(),
            model_filter: String::new(),
            project_filter: String::new(),
            project_id_filter: String::new(),
            range_filter: TimeRange::All,
            cost_filter: None,
            failure_filter: None,
            context_filter: None,
            anomaly_filter: None,
            capability_filter: String::new(),
            issue_filter: String::new(),
            input: String::new(),
            input_original: String::new(),
            search_snapshot: None,
            status: String::new(),
            notice: None,
            sort_key: SortKey::Recent,
            sort_desc: true,
            scroll: 0,
            preview_scroll: 0,
            pending_load: None,
            load_state: LoadState::default(),
            language: Language::En,
            derived: OverviewDerived::default(),
            raw_report_expanded: false,
            governance: None,
            governance_dirty: true,
            explorer_view: ExplorerView::Attention,
            explorer_detail: None,
            explorer_overlay: ExplorerOverlay::None,
            explorer_selected: 0,
            overlay_selected: 0,
            last_auto_refresh: Instant::now(),
            initial_load: false,
            compare_anchor: None,
            compare_open: false,
            load_generation: 0,
            filter_generation: 0,
            indices_cache: std::cell::RefCell::new(None),
            totals_cache: std::cell::Cell::new(None),
            file_meta_cache: std::cell::RefCell::new(std::collections::HashMap::new()),
            motion: Motion::disabled(),
        };
        app.refresh_filtered();
        app
    }

    fn new_loading(source_label: &str, reload_dir: String) -> Self {
        let dir = (!reload_dir.trim().is_empty()).then(|| std::path::Path::new(&reload_dir));
        let mut cache = load_session_cache();
        let sessions = load_cached_sessions_from_cache(dir, &mut cache);
        let mut app = Self::new(sessions, source_label, Some(reload_dir));
        app.language = saved_language();
        app.start_reload_with_cache(false, Some(cache));
        app.initial_load = true;
        app
    }

    fn handle_event(&mut self, event: Event) -> anyhow::Result<bool> {
        self.handle_explorer_event(event)
    }

    fn handle_search_key(&mut self, key: KeyEvent) -> bool {
        match key.code {
            KeyCode::Esc => {
                if let Some(snapshot) = self.search_snapshot.take() {
                    self.restore_search_snapshot(snapshot);
                } else {
                    self.query.clone_from(&self.input_original);
                    self.refresh_filtered();
                }
                self.mode = InputMode::Normal;
                self.input.clear();
                self.input_original.clear();
                self.status = self.t("tui.search_cancelled").to_string();
            }
            KeyCode::Enter => {
                self.apply_search_input();
                self.mode = InputMode::Normal;
                self.input.clear();
                self.input_original.clear();
                self.search_snapshot = None;
                self.status = if self.query.is_empty() {
                    self.t("tui.filter_cleared").to_string()
                } else {
                    format!("{}: {}", self.t("tui.filter"), self.query)
                };
            }
            KeyCode::Backspace => {
                self.input.pop();
                self.clear_invalid_structured_filter();
                self.apply_search_input();
            }
            KeyCode::Char(c) => {
                self.input.push(c);
                self.clear_invalid_structured_filter();
                self.apply_search_input();
            }
            _ => {}
        }
        false
    }

    fn capture_search_snapshot(&mut self) {
        self.search_snapshot = Some(SearchSnapshot {
            query: self.query.clone(),
            health_filter: self.health_filter.clone(),
            source_filter: self.source_filter.clone(),
            model_filter: self.model_filter.clone(),
            project_filter: self.project_filter.clone(),
            project_id_filter: self.project_id_filter.clone(),
            range_filter: self.range_filter,
            cost_filter: self.cost_filter,
            failure_filter: self.failure_filter,
            context_filter: self.context_filter,
            anomaly_filter: self.anomaly_filter.clone(),
            capability_filter: self.capability_filter.clone(),
            issue_filter: self.issue_filter.clone(),
            explorer_selected: self.explorer_selected,
        });
    }

    fn restore_search_snapshot(&mut self, snapshot: SearchSnapshot) {
        self.query = snapshot.query;
        self.health_filter = snapshot.health_filter;
        self.source_filter = snapshot.source_filter;
        self.model_filter = snapshot.model_filter;
        self.project_filter = snapshot.project_filter;
        self.project_id_filter = snapshot.project_id_filter;
        self.range_filter = snapshot.range_filter;
        self.cost_filter = snapshot.cost_filter;
        self.failure_filter = snapshot.failure_filter;
        self.context_filter = snapshot.context_filter;
        self.anomaly_filter = snapshot.anomaly_filter;
        self.capability_filter = snapshot.capability_filter;
        self.issue_filter = snapshot.issue_filter;
        self.explorer_selected = snapshot.explorer_selected;
        self.refresh_filtered();
    }

    fn apply_search_input(&mut self) {
        let value = self.input.trim().to_string();
        if !self.apply_structured_search(&value) {
            self.query = value;
        }
        self.refresh_filtered();
        self.view = View::List;
    }

    fn clear_invalid_structured_filter(&mut self) {
        let input = self.input.clone();
        let key = input
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        if self.apply_structured_search(input.trim()) {
            return;
        }
        match key.as_str() {
            "cost" => self.cost_filter = None,
            "health" => self.health_filter.clear(),
            "failed" | "failures" => self.failure_filter = None,
            "context" => self.context_filter = None,
            "source" => self.source_filter.clear(),
            "project" => self.project_filter.clear(),
            "model" => self.model_filter.clear(),
            "today" | "7d" | "30d" => self.range_filter = TimeRange::All,
            _ => {}
        }
    }

    fn apply_structured_search(&mut self, value: &str) -> bool {
        let lower = value.trim().to_ascii_lowercase();
        let mut fields = lower.splitn(2, char::is_whitespace);
        let key = fields.next().unwrap_or("");
        let rest = fields.next().unwrap_or("").trim();
        let recognized = match key {
            "cost" => parse_cost_filter(rest)
                .map(|filter| self.cost_filter = Some(filter))
                .is_some(),
            "health" => {
                if parse_health_filter(rest).is_some() {
                    self.health_filter = rest.to_string();
                    true
                } else {
                    false
                }
            }
            "failed" | "failures" => parse_numeric_i32_filter(rest)
                .map(|filter| self.failure_filter = Some(filter))
                .is_some(),
            "context" => parse_cost_filter(rest)
                .map(|filter| self.context_filter = Some(filter))
                .is_some(),
            "source" => {
                self.source_filter = rest.to_string();
                !rest.is_empty()
            }
            "project" => {
                self.project_filter = rest.to_string();
                self.project_id_filter.clear();
                !rest.is_empty()
            }
            "model" => {
                self.model_filter = rest.to_string();
                !rest.is_empty()
            }
            "today" if rest.is_empty() => {
                self.range_filter = TimeRange::Today;
                true
            }
            "7d" if rest.is_empty() => {
                self.range_filter = TimeRange::Days7;
                true
            }
            "30d" if rest.is_empty() => {
                self.range_filter = TimeRange::Days30;
                true
            }
            _ => false,
        };
        if recognized {
            self.query.clear();
            self.status = format!("{}: {value}", self.t("tui.filter"));
        }
        recognized
    }

    fn handle_normal_key(&mut self, key: KeyEvent) -> anyhow::Result<bool> {
        self.handle_explorer_event(Event::Key(key))
    }

    fn t(&self, key: &'static str) -> &'static str {
        text(self.language, key)
    }

    fn toggle_language(&mut self) {
        self.language = self.language.toggle();
        self.governance_dirty = true;
        if let Err(error) = save_language(self.language) {
            self.status = format!("{}: {error}", UiText::LanguageSaveFailed.get(self.language));
            return;
        }
        self.status = self.t("tui.status.language_saved").to_string();
    }

    fn run_command(&mut self, command: &str) -> anyhow::Result<bool> {
        let command = command.trim();
        let lower = command.to_ascii_lowercase();
        match lower.as_str() {
            "" => {}
            "q" | "quit" | "exit" => return Ok(true),
            "0" | "overview" => self.view = View::Overview,
            "1" | "list" => self.view = View::List,
            "2" | "detail" => {
                if self.selected_session().is_some() {
                    self.view = View::Detail;
                    self.scroll = 0;
                }
            }
            "3" | "diagnostics" | "waste" => {
                if self.selected_session().is_some() {
                    self.view = View::Diagnostics;
                    self.scroll = 0;
                }
            }
            "4" | "diff" => self.view = View::Diff,
            "5" | "governance" | "action" | "audit" | "recommend" | "recommendations" => {
                self.open_governance(GovernancePanel::ActionCenter)
            }
            "6" | "8" | "efficiency" | "mcp" | "mcp-governance" | "context" | "context-trends" => {
                self.open_governance(GovernancePanel::Efficiency)
            }
            "7" | "9" | "delivery" | "delivery-evidence" => {
                self.open_governance(GovernancePanel::Delivery)
            }
            "help" | "?" => {
                self.help_context = self.view;
                self.view = View::Help;
            }
            "first" | "inspect" => {
                self.select_inspect_item(0);
            }
            "clear" | "reset" => {
                self.clear_filters();
                self.refresh_filtered();
                self.view = View::List;
                self.status = self.t("tui.filter_cleared").to_string();
            }
            "reload" | "r" => self.reload(false)?,
            "critical" => {
                self.health_filter = "crit".to_string();
                self.refresh_filtered();
                self.view = View::List;
                self.status = self.t("tui.filter_health_critical").to_string();
            }
            "anomalies" | "anomaly" => {
                self.anomaly_filter = Some(String::new());
                self.refresh_filtered();
                self.view = View::List;
                self.status = self.t("tui.filter_anomalies").to_string();
            }
            _ if lower.starts_with("first ") || lower.starts_with("inspect ") => {
                let fields = command.split_whitespace().collect::<Vec<_>>();
                if fields.len() == 2 {
                    match fields[1].parse::<usize>() {
                        Ok(rank) if rank > 0 => {
                            self.select_inspect_item(rank - 1);
                        }
                        _ => self.status = self.t("tui.usage_inspect_1_5").to_string(),
                    }
                } else {
                    self.status = self.t("tui.usage_inspect_1_5").to_string();
                }
            }
            _ if lower.starts_with("search ") || lower.starts_with("filter ") => {
                let query = command
                    .split_once(' ')
                    .map(|(_, value)| value.trim())
                    .unwrap_or("");
                self.query = query.to_string();
                self.refresh_filtered();
                self.view = View::List;
                self.status = format!("{}: {}", self.t("tui.filter"), self.query);
            }
            _ if lower.starts_with("health ") => {
                let value = command_value(command);
                if parse_health_filter(&value).is_some() {
                    self.health_filter = value.to_ascii_lowercase();
                    self.refresh_filtered();
                    self.view = View::List;
                    self.status =
                        format!("{}: {}", self.t("tui.filter_health"), self.health_filter);
                } else {
                    self.status = self.t("tui.usage_health_good_warn_crit_80_90").to_string();
                }
            }
            _ if lower.starts_with("source ") => {
                self.source_filter = command_value(command);
                self.refresh_filtered();
                self.view = View::List;
                self.status = format!("{}: {}", self.t("tui.filter_source"), self.source_filter);
            }
            _ if lower.starts_with("model ") => {
                self.model_filter = command_value(command);
                self.refresh_filtered();
                self.view = View::List;
                self.status = format!("{}: {}", self.t("tui.filter_model"), self.model_filter);
            }
            _ if lower.starts_with("project ") => {
                self.project_filter = command_value(command);
                self.project_id_filter.clear();
                self.refresh_filtered();
                self.view = View::List;
                self.status = format!("{}: {}", self.t("tui.filter_project"), self.project_filter);
            }
            _ if lower.starts_with("range ") => {
                let value = command_value(command);
                if let Some(range) = TimeRange::parse(&value) {
                    self.range_filter = range;
                    self.refresh_filtered();
                    self.status = format!(
                        "{}: {}",
                        self.t("tui.range"),
                        range_label(range, self.language)
                    );
                } else {
                    self.status = self.t("tui.usage_range_today_7d_30d_all").to_string();
                }
            }
            _ if lower.starts_with("cost ") => {
                let value = command_value(command);
                if let Some(filter) = parse_cost_filter(&value) {
                    self.cost_filter = Some(filter);
                    self.refresh_filtered();
                    self.view = View::List;
                    self.status = format!("{}: {}", self.t("tui.filter_cost"), value);
                } else {
                    self.status = self.t("tui.usage_cost_0_10_1_0_05").to_string();
                }
            }
            _ if lower.starts_with("anomaly ") || lower.starts_with("anomalies ") => {
                let value = command_value(command).to_ascii_lowercase();
                self.anomaly_filter = Some(value.clone());
                self.refresh_filtered();
                self.view = View::List;
                self.status = if value.is_empty() {
                    self.t("tui.filter_anomalies").to_string()
                } else {
                    format!("{}: {value}", self.t("tui.filter_anomaly"))
                };
            }
            _ if lower.starts_with("capability ") || lower.starts_with("data ") => {
                let value = command_value(command).to_ascii_lowercase();
                if matches!(value.as_str(), "detailed" | "aggregate" | "limited") {
                    self.capability_filter = value.clone();
                    self.refresh_filtered();
                    self.view = View::List;
                    self.status = format!("{}: {value}", self.t("tui.filter_capability"));
                } else {
                    self.status = self
                        .t("tui.usage_capability_detailed_aggregate_limited")
                        .to_string();
                }
            }
            _ if lower.starts_with("issues ") || lower.starts_with("issue ") => {
                let value = command_value(command).to_ascii_lowercase();
                if matches!(value.as_str(), "failures" | "stuck" | "context" | "loops") {
                    self.issue_filter = value.clone();
                    self.refresh_filtered();
                    self.view = View::List;
                    self.status = format!("{}: {value}", self.t("tui.filter_issue"));
                } else {
                    self.status = self
                        .t("tui.usage_issues_failures_stuck_context_loops")
                        .to_string();
                }
            }
            _ if lower.starts_with("top ") => match parse_sort_key(&command_value(command)) {
                Some(key) => self.set_sort_desc(key, true),
                None => {
                    self.status = self
                        .t("tui.usage_top_cost_turns_failures_health_source")
                        .to_string()
                }
            },
            _ if lower.starts_with("sort ") => {
                let fields = command.split_whitespace().collect::<Vec<_>>();
                if fields.len() < 2 || fields.len() > 3 {
                    self.status = self
                        .t("tui.usage_sort_health_cost_turns_failures_source")
                        .to_string();
                } else if let Some(key) = parse_sort_key(fields[1]) {
                    let desc = if fields.len() == 3 {
                        match fields[2].to_ascii_lowercase().as_str() {
                            "asc" => false,
                            "desc" => true,
                            _ => {
                                self.status = format!(
                                    "{}: {}",
                                    self.t("tui.unknown_sort_direction"),
                                    fields[2]
                                );
                                return Ok(false);
                            }
                        }
                    } else {
                        key != SortKey::Name
                    };
                    self.set_sort_desc(key, desc);
                } else {
                    self.status = self
                        .t("tui.usage_sort_health_cost_turns_failures_source")
                        .to_string();
                }
            }
            _ => {
                self.query = command.to_string();
                self.refresh_filtered();
                self.view = View::List;
                self.status = format!("{}: {}", self.t("tui.filter"), self.query);
            }
        }
        Ok(false)
    }

    fn reload(&mut self, force: bool) -> anyhow::Result<()> {
        self.start_reload(force);
        Ok(())
    }

    fn start_reload(&mut self, force: bool) {
        self.start_reload_with_cache(force, None);
    }

    fn start_reload_with_cache(&mut self, force: bool, cache: Option<SessionCache>) {
        if self.pending_load.is_some() {
            self.status = self.t("tui.reload_already_in_progress").to_string();
            return;
        }
        self.last_auto_refresh = Instant::now();
        let Some(dir) = self.reload_dir.as_deref() else {
            self.status = self
                .t("tui.reload_unavailable_for_this_session_source")
                .to_string();
            return;
        };
        let dir = dir.to_string();
        if force {
            self.sessions.clear();
            self.refresh_filtered();
        }
        let cache_state = if force {
            "cache bypass".to_string()
        } else {
            cache_state_label()
        };
        let (tx, rx) = mpsc::channel();
        self.pending_load = Some(rx);
        self.load_state = LoadState {
            phase: LoadPhase::Discovering,
            force,
            source: self.source_label.clone(),
            discovered: 0,
            processed: 0,
            parsed: 0,
            skipped: 0,
            cache_hits: 0,
            cache_state,
            sources: Vec::new(),
            showing_cached: !force && !self.sessions.is_empty(),
        };
        self.derived.health = data_health(&self.sessions, 0, 0);
        self.status = self
            .t(if force {
                "tui.status.force_reload"
            } else {
                "tui.status.loading_discovering"
            })
            .to_string();
        thread::spawn(move || {
            let mut batch = Vec::with_capacity(LOAD_BATCH_SIZE);
            let result = load_sessions_for_tui(&dir, force, cache, |progress| {
                batch.push(progress);
                if batch.len() == LOAD_BATCH_SIZE {
                    let _ = tx.send(LoadMessage::Progress(std::mem::take(&mut batch)));
                }
            });
            if !batch.is_empty() {
                let _ = tx.send(LoadMessage::Progress(batch));
            }
            let _ = tx.send(LoadMessage::Complete(result));
        });
    }

    fn poll_auto_refresh(&mut self) -> anyhow::Result<bool> {
        if self.reload_dir.is_none()
            || self.pending_load.is_some()
            || self.mode != InputMode::Normal
            || self.explorer_overlay != ExplorerOverlay::None
            || self.last_auto_refresh.elapsed() < AUTO_REFRESH_INTERVAL
        {
            return Ok(false);
        }
        self.last_auto_refresh = Instant::now();
        self.start_reload(false);
        Ok(true)
    }

    fn poll_pending_load(&mut self) -> bool {
        let Some(rx) = self.pending_load.take() else {
            return false;
        };
        let mut changed = false;
        loop {
            match rx.try_recv() {
                Ok(LoadMessage::Progress(progress)) => {
                    for progress in progress {
                        self.apply_load_progress(progress);
                    }
                    changed = true;
                }
                Ok(LoadMessage::Complete(Ok((force, report)))) => {
                    self.apply_loaded_sessions(report, force);
                    return true;
                }
                Ok(LoadMessage::Complete(Err(err))) => {
                    self.load_state.phase = LoadPhase::Failed;
                    self.status = format!("{}: {err}", self.t("tui.reload_failed"));
                    return true;
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.load_state.phase = LoadPhase::Failed;
                    self.status = self.t("tui.reload_failed_loader_disconnected").to_string();
                    return true;
                }
            }
        }
        if changed {
            self.finish_progress_batch();
            self.load_state.phase = LoadPhase::Parsing;
        }
        self.pending_load = Some(rx);
        changed
    }

    fn apply_load_progress(&mut self, progress: LoadProgress) {
        self.load_state.discovered = progress.discovered;
        self.load_state.processed = progress.processed;
        self.load_state.parsed = progress.parsed;
        self.load_state.skipped = progress.skipped;
        self.load_state.cache_hits = progress.cache_hits;
        if !self.load_state.showing_cached {
            if let Some(session) = progress.session {
                self.sessions.push(session);
            }
        }
    }

    fn finish_progress_batch(&mut self) {
        self.refresh_filtered();
        self.load_state.sources = source_counts(&self.sessions);
    }

    fn apply_loaded_sessions(&mut self, report: LoadReport, force: bool) {
        let was_refresh = self.load_state.showing_cached && !std::mem::take(&mut self.initial_load);
        let previous_count = self.sessions.len();
        let selected = self.selected_session().cloned();
        self.load_state.discovered = report.discovered;
        self.load_state.processed = report.discovered;
        self.load_state.skipped = report.skipped;
        self.load_state.cache_hits = report.cache_hits;
        self.sessions = report.sessions;
        self.load_generation = self.load_generation.wrapping_add(1);
        self.sessions
            .sort_by(|left, right| compare_sessions(left, right, SortKey::Recent, true));
        let selected_index = selected.as_ref().and_then(|selected| {
            self.sessions
                .iter()
                .position(|session| same_session(session, selected))
        });
        let selection_missing = selected.is_some() && selected_index.is_none();
        self.selected = 0;
        self.refresh_filtered();
        if let Some(position) = selected_index.and_then(|index| {
            self.explorer_indices()
                .iter()
                .position(|candidate| *candidate == index)
        }) {
            self.selected = position;
            self.explorer_selected = position;
            self.clamp_selection();
        } else if selection_missing {
            self.scroll = 0;
            self.view = View::List;
            self.explorer_detail = None;
            self.explorer_selected = 0;
        }
        self.load_state.phase = LoadPhase::Ready;
        self.load_state.showing_cached = false;
        self.load_state.force = force;
        self.load_state.parsed = self.sessions.len();
        self.load_state.sources = source_counts(&self.sessions);
        if self.compare_anchor.as_deref().is_some_and(|anchor| {
            !self.sessions.iter().any(|session| {
                format!("{}\n{}", session.path, session.metrics.session_start) == anchor
            })
        }) {
            self.compare_anchor = None;
            self.compare_open = false;
        }
        let new_sessions = self.sessions.len().saturating_sub(previous_count);
        self.status = if selection_missing {
            self.t("tui.reloaded_selected_session_is_no_longer_available")
                .to_string()
        } else if new_sessions > 0 && !force && was_refresh {
            format!(
                "{} {}",
                format_count(new_sessions as i64),
                self.t("tui.new_sessions_since_last_view")
            )
        } else if force {
            format!(
                "{} {} {} {} {}",
                self.t("tui.force_reloaded"),
                format_count(self.sessions.len() as i64),
                self.t("tui.sessions_from"),
                format_count(self.load_state.discovered as i64),
                self.t("tui.files")
            )
        } else {
            format!(
                "{} {} {} {} {}",
                self.t("tui.loaded"),
                format_count(self.sessions.len() as i64),
                self.t("tui.sessions_from"),
                format_count(self.load_state.discovered as i64),
                self.t("tui.files")
            )
        };
    }

    fn set_sort(&mut self, key: SortKey) {
        let selected = self
            .explorer_indices()
            .get(self.explorer_selected)
            .copied()
            .or_else(|| self.filtered.get(self.selected).copied());
        if self.sort_key == key {
            self.sort_desc = !self.sort_desc;
        } else {
            self.sort_key = key;
            self.sort_desc = key != SortKey::Name;
        }
        self.refresh_filtered();
        if let Some(position) = selected.and_then(|index| {
            self.explorer_indices()
                .iter()
                .position(|candidate| *candidate == index)
        }) {
            self.selected = position;
            self.explorer_selected = position;
            self.clamp_selection();
        }
        self.status = format!(
            "{} {}",
            self.t("tui.sorted_by"),
            sort_key_label(self.sort_key, self.language)
        );
        self.view = View::List;
        self.explorer_view = ExplorerView::All;
    }

    fn set_sort_desc(&mut self, key: SortKey, desc: bool) {
        self.sort_key = key;
        self.sort_desc = desc;
        self.refresh_filtered();
        self.status = format!(
            "{} {} {}",
            self.t("tui.sorted_by"),
            sort_key_label(self.sort_key, self.language),
            if self.sort_desc {
                self.t("tui.desc")
            } else {
                self.t("tui.asc")
            }
        );
        self.view = View::List;
        self.explorer_view = ExplorerView::All;
    }

    fn clear_filters(&mut self) {
        self.clear_triage_filters();
        self.source_filter.clear();
        self.model_filter.clear();
        self.project_filter.clear();
        self.project_id_filter.clear();
        self.range_filter = TimeRange::All;
        self.capability_filter.clear();
        self.issue_filter.clear();
    }

    fn clear_triage_filters(&mut self) {
        self.query.clear();
        self.health_filter.clear();
        self.cost_filter = None;
        self.failure_filter = None;
        self.context_filter = None;
        self.anomaly_filter = None;
    }

    fn has_filters(&self) -> bool {
        !self.query.is_empty()
            || !self.health_filter.is_empty()
            || !self.source_filter.is_empty()
            || !self.model_filter.is_empty()
            || !self.project_filter.is_empty()
            || !self.project_id_filter.is_empty()
            || self.range_filter != TimeRange::All
            || self.cost_filter.is_some()
            || self.failure_filter.is_some()
            || self.context_filter.is_some()
            || self.anomaly_filter.is_some()
            || !self.capability_filter.is_empty()
            || !self.issue_filter.is_empty()
    }

    fn cycle_health_filter(&mut self) {
        self.health_filter = match self.health_filter.as_str() {
            "" => "good".to_string(),
            "good" => "warn".to_string(),
            "warn" => "crit".to_string(),
            _ => String::new(),
        };
        self.refresh_filtered();
        self.view = View::List;
        self.status = if self.health_filter.is_empty() {
            self.t("tui.quick_health_filter_cleared").to_string()
        } else {
            format!(
                "{}: {}",
                self.t("tui.quick_health_filter"),
                health_filter_label(&self.health_filter, self.language)
            )
        };
    }

    fn cycle_range(&mut self) {
        self.range_filter = match self.range_filter {
            TimeRange::All => TimeRange::Today,
            TimeRange::Today => TimeRange::Days7,
            TimeRange::Days7 => TimeRange::Days30,
            TimeRange::Days30 => TimeRange::All,
        };
        self.refresh_filtered();
        self.status = format!(
            "{}: {}",
            self.t("tui.range"),
            range_label(self.range_filter, self.language)
        );
    }

    fn filter_selected_source(&mut self) {
        let Some(source) = self
            .selected_session()
            .map(|session| session.metrics.source_tool.clone())
            .filter(|source| !source.is_empty())
        else {
            self.status = UiText::CurrentSourceUnavailable
                .get(self.language)
                .to_string();
            return;
        };
        self.source_filter = source;
        self.refresh_filtered();
        self.view = View::List;
        self.status = format!(
            "{}: {}",
            self.t("tui.quick_source_filter"),
            display_source_label(&self.source_filter)
        );
    }

    fn filter_top_driver(&mut self, kind: DriverKind) {
        let sessions = self.visible_sessions();
        let value = match kind {
            DriverKind::Source => top_driver(&sessions, driver_source).map(|item| item.label),
            DriverKind::Model => top_driver(&sessions, driver_model).map(|item| item.label),
        };
        let Some(value) = value else { return };
        self.clear_filters();
        match kind {
            DriverKind::Source => self.source_filter = value.clone(),
            DriverKind::Model => self.model_filter = value.clone(),
        }
        self.refresh_filtered();
        self.view = View::List;
        self.status = format!("{}: {value}", self.t("tui.top_driver_filter"));
    }

    fn filter_costly_sessions(&mut self) {
        self.cost_filter = Some((CostOp::Gt, 0.0));
        self.refresh_filtered();
        self.view = View::List;
        self.status = self.t("tui.quick_cost_filter_0").to_string();
    }

    fn filter_critical_sessions(&mut self) {
        self.health_filter = "crit".to_string();
        self.refresh_filtered();
        self.view = View::List;
        self.status = self.t("tui.quick_critical_filter").to_string();
    }

    fn select_inspect_item(&mut self, rank: usize) -> bool {
        let Some(item) = self.derived.inspect_first.get(rank).cloned() else {
            self.status = if self.sessions.is_empty() {
                self.t("tui.no_sessions_loaded").to_string()
            } else {
                format!(
                    "{} {} {}",
                    self.t("tui.inspect_rank"),
                    rank + 1,
                    self.t("tui.unavailable")
                )
            };
            return false;
        };
        let Some(session) = self.sessions.get(item.index) else {
            self.status = self.t("tui.inspect_target_unavailable").to_string();
            return false;
        };
        let session_name = session.name.clone();
        let target_view = inspect_target_view(item.label);

        let Some(position) = self.filtered.iter().position(|idx| *idx == item.index) else {
            self.status = self.t("tui.inspect_target_hidden").to_string();
            return false;
        };
        self.selected = position;
        self.clamp_selection();
        self.view = target_view;
        self.scroll = 0;
        self.status = format!(
            "{} {} #{}: {}",
            self.t("tui.inspect"),
            inspect_label(item.label, self.language),
            rank + 1,
            short(&session_name, 36)
        );
        true
    }

    fn refresh_filtered(&mut self) {
        self.filter_generation = self.filter_generation.wrapping_add(1);
        // Reloads, progress batches and manual refreshes all pass through here,
        // so file sizes and mtimes are re-read after any of them.
        self.file_meta_cache.get_mut().clear();
        let query = self.query.trim().to_ascii_lowercase();
        let now = chrono::Utc::now();
        self.filtered = self
            .sessions
            .iter()
            .enumerate()
            .filter_map(|(idx, session)| {
                if self.session_visible(session, &query, now) {
                    Some(idx)
                } else {
                    None
                }
            })
            .collect();
        let sort_key = self.sort_key;
        let sort_desc = self.sort_desc;
        self.filtered.sort_by(|a, b| {
            compare_sessions(&self.sessions[*a], &self.sessions[*b], sort_key, sort_desc)
        });
        self.clamp_selection();
        self.explorer_selected = self
            .explorer_selected
            .min(self.filtered.len().saturating_sub(1));
        self.preview_scroll = 0;
        self.overview = compute_overview_iter(
            self.filtered
                .iter()
                .filter_map(|index| self.sessions.get(*index)),
        );
        self.governance_dirty = true;
        let visible = self.visible_sessions();
        let tool_failure_sessions = visible
            .iter()
            .filter(|session| session.metrics.tool_calls_fail > 0)
            .count();
        let stuck_sessions = visible
            .iter()
            .filter(|session| !session.diagnostics.stuck_patterns.is_empty())
            .count();
        let context_risk_sessions = visible
            .iter()
            .filter(|session| {
                matches!(
                    session.diagnostics.context_utilization.risk_level.as_str(),
                    "warning" | "critical"
                )
            })
            .count();
        let loop_sessions = visible
            .iter()
            .filter(|session| session.diagnostics.loop_cost.loop_groups > 0)
            .count();
        self.derived = OverviewDerived {
            health: data_health(
                &self.sessions,
                self.sessions.len() + self.load_state.skipped,
                self.load_state.cache_hits,
            ),
            average_health: average_health(&visible),
            total_tokens: total_tokens_all(&visible),
            total_duration: total_duration(&visible),
            p95_gap: p95_gap(&visible),
            top_source: top_driver(&visible, driver_source),
            top_model: top_driver(&visible, driver_model),
            top_project: top_driver(&visible, project_name),
            top_anomaly: top_anomaly_driver(&visible),
            inspect_first: inspect_first_items_for_app(self),
            tool_failure_sessions,
            stuck_sessions,
            context_risk_sessions,
            loop_sessions,
        };
    }

    fn session_visible(
        &self,
        session: &Session,
        query: &str,
        now: chrono::DateTime<chrono::Utc>,
    ) -> bool {
        (query.is_empty() || session_matches(session, query))
            && matches_health_filter(session, &self.health_filter)
            && matches_source_filter(session, &self.source_filter)
            && matches_text_filter(&session.metrics.model_used, &self.model_filter)
            && matches_text_filter(&project_name(session), &self.project_filter)
            && (self.project_id_filter.is_empty()
                || resolve_project(session).id == self.project_id_filter)
            && session_matches_time_range(session, self.range_filter, now)
            && matches_cost_filter(session, self.cost_filter)
            && self.failure_filter.is_none_or(|(op, value)| {
                compare_i32(session.metrics.tool_calls_fail as i32, op, value)
            })
            && self.context_filter.is_none_or(|(op, value)| {
                compare_f64(
                    session.diagnostics.context_utilization.utilization_pct,
                    op,
                    value,
                )
            })
            && matches_anomaly_filter(session, self.anomaly_filter.as_deref())
            && (self.capability_filter.is_empty()
                || session_capability(session) == self.capability_filter)
            && matches_issue_filter(session, &self.issue_filter)
    }

    fn clamp_selection(&mut self) {
        if self.filtered.is_empty() {
            self.selected = 0;
            self.table_state.select(None);
            return;
        }
        if self.selected >= self.filtered.len() {
            self.selected = self.filtered.len() - 1;
        }
        self.table_state.select(Some(self.selected));
    }

    fn move_next(&mut self) {
        self.move_explorer(1);
    }

    fn selected_session(&self) -> Option<&Session> {
        self.explorer_session().or_else(|| {
            self.filtered
                .get(self.selected.min(self.filtered.len().saturating_sub(1)))
                .and_then(|index| self.sessions.get(*index))
        })
    }

    fn visible_sessions(&self) -> Vec<&Session> {
        self.filtered
            .iter()
            .filter_map(|idx| self.sessions.get(*idx))
            .collect()
    }

    fn open_governance(&mut self, panel: GovernancePanel) {
        self.view = View::Governance(panel);
        self.scroll = 0;
    }

    fn next_governance_panel(&mut self) {
        let panel = match self.view {
            View::Governance(GovernancePanel::ActionCenter) => GovernancePanel::Efficiency,
            View::Governance(GovernancePanel::Efficiency) => GovernancePanel::Delivery,
            View::Governance(GovernancePanel::Delivery) => GovernancePanel::ActionCenter,
            _ => GovernancePanel::ActionCenter,
        };
        self.open_governance(panel);
    }

    fn ensure_governance(&mut self, panel: GovernancePanel) {
        if self.governance_dirty {
            self.governance = Some(GovernanceSnapshot::default());
            self.governance_dirty = false;
        }
        let snapshot = self
            .governance
            .get_or_insert_with(GovernanceSnapshot::default);
        let missing = match panel {
            GovernancePanel::ActionCenter => {
                snapshot.audit.is_none() || snapshot.recommendations.is_none()
            }
            GovernancePanel::Efficiency => snapshot.mcp.is_none() || snapshot.context.is_none(),
            GovernancePanel::Delivery => {
                snapshot.delivery.is_none() && snapshot.delivery_pending.is_none()
            }
        };
        if !missing {
            return;
        }
        let sessions = self.visible_sessions_cloned();
        match panel {
            GovernancePanel::ActionCenter => {
                let snapshot = self.governance.as_mut().expect("governance initialized");
                if snapshot.audit.is_none() {
                    snapshot.audit = Some(cost_audit_with_language(&sessions, self.language));
                }
                if snapshot.recommendations.is_none() {
                    snapshot.recommendations =
                        Some(recommendations_with_language(&sessions, self.language));
                }
            }
            GovernancePanel::Efficiency => {
                let snapshot = self.governance.as_mut().expect("governance initialized");
                if snapshot.mcp.is_none() {
                    snapshot.mcp = Some(mcp_governance_with_language(&sessions, self.language));
                }
                if snapshot.context.is_none() {
                    snapshot.context = Some(context_trends_with_language(&sessions, self.language));
                }
            }
            GovernancePanel::Delivery => {
                let (tx, rx) = mpsc::channel();
                self.governance
                    .as_mut()
                    .expect("governance initialized")
                    .delivery_pending = Some(rx);
                let language = self.language;
                thread::spawn(move || {
                    let _ = tx.send(delivery_evidence_with_git_and_language(&sessions, language));
                });
            }
        }
    }

    fn visible_sessions_cloned(&self) -> Vec<Session> {
        self.visible_sessions().into_iter().cloned().collect()
    }

    fn governance_delivery_pending(&self) -> bool {
        self.governance
            .as_ref()
            .is_some_and(|snapshot| snapshot.delivery_pending.is_some())
    }

    fn poll_governance_delivery(&mut self) -> bool {
        let Some(snapshot) = self.governance.as_mut() else {
            return false;
        };
        let Some(receiver) = snapshot.delivery_pending.take() else {
            return false;
        };
        match receiver.try_recv() {
            Ok(delivery) => {
                snapshot.delivery = Some(delivery);
                true
            }
            Err(mpsc::TryRecvError::Empty) => {
                snapshot.delivery_pending = Some(receiver);
                false
            }
            Err(mpsc::TryRecvError::Disconnected) => true,
        }
    }
}

fn language_preference_path() -> Option<std::path::PathBuf> {
    #[cfg(test)]
    let base = std::env::temp_dir().join(format!("agenttrace-tui-test-{}", std::process::id()));
    #[cfg(not(test))]
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|home| std::path::PathBuf::from(home).join(".config"))
        })?;
    Some(base.join("agenttrace").join("tui-language"))
}

fn saved_language() -> Language {
    language_preference_path()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .map(|value| match value.trim() {
            "zh" => Language::Zh,
            _ => Language::En,
        })
        .unwrap_or(Language::En)
}

fn save_language(language: Language) -> std::io::Result<()> {
    let Some(path) = language_preference_path() else {
        return Ok(());
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(
        path,
        match language {
            Language::En => "en\n",
            Language::Zh => "zh\n",
        },
    )
}

fn same_session(left: &Session, right: &Session) -> bool {
    left.path == right.path
        && left.name == right.name
        && left.metrics.session_start == right.metrics.session_start
}

fn text(language: Language, key: &'static str) -> &'static str {
    agenttrace_core::tr(language, key)
}

fn context_view_label(view: View, language: Language) -> &'static str {
    match view {
        View::Overview => text(language, "tui.overview"),
        View::List => text(language, "tui.list"),
        View::Detail => text(language, "tui.detail"),
        View::Diagnostics => text(language, "tui.diagnostics"),
        View::Diff => text(language, "tui.diff"),
        View::Governance(panel) => governance_panel_label(panel, language),
        View::Help => text(language, "tui.help"),
    }
}

fn governance_panel_label(panel: GovernancePanel, language: Language) -> &'static str {
    match panel {
        GovernancePanel::ActionCenter => text(language, "tui.action_center"),
        GovernancePanel::Efficiency => text(language, "tui.efficiency"),
        GovernancePanel::Delivery => text(language, "tui.delivery"),
    }
}

fn sort_key_label(key: SortKey, language: Language) -> &'static str {
    match key {
        SortKey::Recent => text(language, "tui.recent"),
        SortKey::Health => text(language, "tui.health"),
        SortKey::Cost => text(language, "tui.cost"),
        SortKey::Turns => text(language, "tui.turns"),
        SortKey::Failures => text(language, "tui.failures"),
        SortKey::Source => text(language, "tui.source"),
        SortKey::Name => text(language, "tui.name"),
        SortKey::Anomalies => text(language, "tui.anomalies"),
    }
}

fn health_filter_label(filter: &str, language: Language) -> String {
    match filter {
        "good" | "healthy" => text(language, "tui.good").to_string(),
        "warn" | "warning" => text(language, "tui.warning").to_string(),
        "crit" | "critical" => text(language, "tui.critical").to_string(),
        _ => filter.to_string(),
    }
}

fn range_label(range: TimeRange, language: Language) -> &'static str {
    match range {
        TimeRange::Today => text(language, "tui.today"),
        TimeRange::Days7 => text(language, "tui.n_7d"),
        TimeRange::Days30 => text(language, "tui.n_30d"),
        TimeRange::All => text(language, "tui.all"),
    }
}

fn cache_state_for_language(state: &str, language: Language) -> &'static str {
    match state {
        "cache warm" => text(language, "tui.cache_warm"),
        "cache bypass" => text(language, "tui.cache_bypass"),
        _ => text(language, "tui.cache_empty"),
    }
}

fn inspect_label(label: &str, language: Language) -> &'static str {
    match label {
        "critical" => text(language, "tui.critical"),
        "anomaly" => text(language, "tui.anomaly"),
        "failures" => text(language, "tui.failures_2"),
        "cost" => text(language, "tui.cost_2"),
        "latency" => text(language, "tui.latency"),
        _ => text(language, "tui.session"),
    }
}

fn load_sessions_for_tui(
    dir: &str,
    force: bool,
    cache: Option<SessionCache>,
    on_progress: impl FnMut(LoadProgress),
) -> anyhow::Result<(bool, LoadReport)> {
    if force {
        clear_session_cache()?;
    }
    let load_dir = if dir.trim().is_empty() {
        None
    } else {
        Some(std::path::Path::new(dir))
    };
    let report = if let Some(mut cache) = cache {
        load_sessions_with_progress_from_cache_mode(
            load_dir,
            &LoadOptions::default(),
            &mut cache,
            false,
            on_progress,
        )
    } else {
        load_sessions_with_progress(load_dir, &LoadOptions::default(), on_progress)
    };
    Ok((force, report))
}

#[path = "explorer.rs"]
mod explorer;
#[path = "filters.rs"]
mod filters;
#[path = "i18n.rs"]
mod i18n;
#[path = "motion.rs"]
mod motion;
#[cfg(test)]
#[path = "presentation.rs"]
mod presentation;
#[path = "shared.rs"]
mod shared;
#[path = "theme.rs"]
mod theme;

use explorer::*;
use filters::*;
#[cfg(test)]
use i18n::localized_anomaly;
use i18n::{localized_level, localized_step_kind, localized_step_status, UiText};
use motion::{Motion, Scene};
#[cfg(test)]
use presentation::*;
#[cfg(not(test))]
use shared::*;

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
