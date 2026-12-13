use super::*;
use ratatui::widgets::Clear;
use std::fs;
use std::path::Path;

const VIEW_CHOICES: [ExplorerView; 8] = [
    ExplorerView::Attention,
    ExplorerView::Recent,
    ExplorerView::All,
    ExplorerView::Projects,
    ExplorerView::Context,
    ExplorerView::Storage,
    ExplorerView::Cost,
    ExplorerView::Tools,
];

const DETAIL_SECTIONS: [DetailSection; 4] = [
    DetailSection::Summary,
    DetailSection::Timeline,
    DetailSection::Context,
    DetailSection::Files,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExplorerLayout {
    Compact,
    Standard,
    Wide,
}

impl ExplorerLayout {
    fn for_area(area: Rect) -> Self {
        if area.width >= 150 && area.height >= 28 {
            Self::Wide
        } else if area.width >= 100 && area.height >= 16 {
            Self::Standard
        } else {
            Self::Compact
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct VisibleTotals {
    sessions: usize,
    tokens: i64,
    cost: f64,
    attention: usize,
    secret_sessions: usize,
    security_alerts: usize,
}

impl App {
    pub(super) fn visible_totals(&self) -> VisibleTotals {
        if let Some((generation, totals)) = self.totals_cache.get() {
            if generation == self.filter_generation {
                return totals;
            }
        }
        let visible = self.visible_sessions();
        let totals = VisibleTotals {
            sessions: visible.len(),
            tokens: total_tokens_all(&visible),
            cost: visible
                .iter()
                .map(|session| session.metrics.cost_estimated)
                .sum(),
            attention: visible
                .iter()
                .filter(|session| needs_attention(session))
                .count(),
            secret_sessions: visible
                .iter()
                .filter(|session| theme::session_secret_count(session) > 0)
                .count(),
            security_alerts: visible
                .iter()
                .filter(|session| theme::session_security_signal_count(session) > 0)
                .count(),
        };
        self.totals_cache
            .set(Some((self.filter_generation, totals)));
        totals
    }

    pub(super) fn expire_notice(&mut self) -> bool {
        if self
            .notice
            .as_ref()
            .and_then(|(_, expiry)| *expiry)
            .is_some_and(|expiry| Instant::now() >= expiry)
        {
            self.notice = None;
            return true;
        }
        false
    }

    pub(super) fn handle_explorer_event(&mut self, event: Event) -> anyhow::Result<bool> {
        if let Event::Paste(text) = event {
            if self.mode == InputMode::Search {
                self.input.push_str(&text.replace(['\r', '\n'], " "));
                self.apply_search_input();
                self.explorer_selected = 0;
            } else if self.searchable_overlay() {
                self.input.push_str(&text.replace(['\r', '\n'], " "));
                self.overlay_selected = 0;
            }
            return Ok(false);
        }
        let Event::Key(key) = event else {
            return Ok(false);
        };
        if key.kind != KeyEventKind::Press {
            return Ok(false);
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            return Ok(true);
        }
        if self.mode == InputMode::Search {
            let quit = self.handle_search_key(key);
            self.explorer_selected = 0;
            return Ok(quit);
        }
        if self.explorer_overlay != ExplorerOverlay::None {
            return self.handle_explorer_overlay(key);
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('k') {
            self.open_explorer_overlay(ExplorerOverlay::Command);
            return Ok(false);
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('r') {
            self.reload(true)?;
            return Ok(false);
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('d') {
            self.move_explorer(8);
            return Ok(false);
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('u') {
            self.move_explorer(-8);
            return Ok(false);
        }
        match key.code {
            KeyCode::Char('q') | KeyCode::Char('Q') => return Ok(true),
            KeyCode::Char(' ') => self.toggle_compare_anchor(),
            KeyCode::Char('d') if self.compare_anchor.is_some() => {
                self.compare_open = true;
                self.scroll = 0;
            }
            KeyCode::Char('D') => self.compare_with_previous_project_session(),
            KeyCode::Char(':') => self.open_explorer_overlay(ExplorerOverlay::Command),
            KeyCode::Char('/') => {
                self.capture_search_snapshot();
                self.mode = InputMode::Search;
                self.input.clone_from(&self.query);
                self.input_original.clone_from(&self.query);
            }
            KeyCode::Char('v') => self.open_explorer_overlay(ExplorerOverlay::ViewPicker),
            KeyCode::Char('f') => self.open_explorer_overlay(ExplorerOverlay::Filter),
            KeyCode::Char('?') => self.open_explorer_overlay(ExplorerOverlay::Help),
            KeyCode::Char('r') => self.reload(false)?,
            KeyCode::Char('e') if self.explorer_detail == Some(DetailSection::Summary) => {
                self.raw_report_expanded = !self.raw_report_expanded;
                self.scroll = 0;
            }
            KeyCode::Char('y') if self.explorer_detail.is_some() => {
                if let Some(session) = self.explorer_session() {
                    let summary = share_summary(session);
                    self.notice = Some(match copy_summary(&summary) {
                        Ok(()) => (
                            self.t("tui.summary_copied").to_string(),
                            Some(Instant::now() + Duration::from_secs(2)),
                        ),
                        Err(error) => (format!("{}: {error}", self.t("tui.copy_failed")), None),
                    });
                }
            }
            KeyCode::Char('L') => self.toggle_language(),
            KeyCode::Char('l') if self.explorer_detail.is_none() => self.toggle_language(),
            KeyCode::Char('!') => {
                self.filter_critical_sessions();
                self.explorer_selected = 0;
                self.preview_scroll = 0;
            }
            KeyCode::Char('$') => {
                self.filter_costly_sessions();
                self.explorer_selected = 0;
                self.preview_scroll = 0;
            }
            KeyCode::Char('s') if self.explorer_view == ExplorerView::Projects => {
                if let Some(project) = self.explorer_session().map(resolve_project) {
                    self.project_filter.clear();
                    self.project_id_filter = project.id;
                    self.refresh_filtered();
                    self.explorer_view = ExplorerView::All;
                    self.explorer_selected = 0;
                    self.preview_scroll = 0;
                    self.status =
                        format!("{}: {}", self.t("tui.project_filter"), project.display_name);
                }
            }
            KeyCode::Char('s') => {
                self.filter_selected_source();
                self.explorer_selected = 0;
                self.preview_scroll = 0;
            }
            KeyCode::Char('S') => {
                self.filter_top_driver(DriverKind::Source);
                self.explorer_selected = 0;
                self.preview_scroll = 0;
            }
            KeyCode::Char('M') => {
                self.filter_top_driver(DriverKind::Model);
                self.explorer_selected = 0;
                self.preview_scroll = 0;
            }
            KeyCode::Char('R') => self.cycle_range(),
            // 快捷数字键：主列表 1-8 切视图，详情页 1-4 切标签页
            KeyCode::Char(c @ '1'..='8')
                if self.explorer_detail.is_none() && !self.compare_open =>
            {
                let idx = (c as u8 - b'1') as usize;
                if let Some(&view) = VIEW_CHOICES.get(idx) {
                    self.set_explorer_view(view);
                }
            }
            KeyCode::Char(c @ '1'..='4')
                if self.explorer_detail.is_some() && !self.compare_open =>
            {
                let idx = (c as u8 - b'1') as usize;
                if let Some(&section) = DETAIL_SECTIONS.get(idx) {
                    self.explorer_detail = Some(section);
                    self.scroll = 0;
                }
            }
            KeyCode::Tab | KeyCode::Char(']')
                if self.explorer_detail.is_none() && !self.compare_open =>
            {
                self.cycle_explorer_view(1);
            }
            KeyCode::BackTab | KeyCode::Char('[')
                if self.explorer_detail.is_none() && !self.compare_open =>
            {
                self.cycle_explorer_view(-1);
            }
            KeyCode::Tab if self.explorer_detail.is_some() && !self.compare_open => {
                self.cycle_detail_section(1);
            }
            KeyCode::BackTab if self.explorer_detail.is_some() && !self.compare_open => {
                self.cycle_detail_section(-1);
            }
            KeyCode::Char('g') | KeyCode::Home => {
                if self.explorer_detail.is_some() || self.compare_open {
                    self.scroll = 0;
                } else {
                    self.explorer_selected = 0;
                    self.selected = 0;
                    self.preview_scroll = 0;
                }
            }
            KeyCode::Char('G') | KeyCode::End => {
                let count = self.explorer_indices().len();
                if count > 0 && self.explorer_detail.is_none() && !self.compare_open {
                    self.explorer_selected = count - 1;
                    self.selected = self.explorer_selected;
                    self.preview_scroll = 0;
                }
            }
            KeyCode::Char('J') if self.explorer_detail.is_none() && !self.compare_open => {
                self.preview_scroll = self.preview_scroll.saturating_add(4);
            }
            KeyCode::Char('K') if self.explorer_detail.is_none() && !self.compare_open => {
                self.preview_scroll = self.preview_scroll.saturating_sub(4);
            }
            KeyCode::Esc if self.compare_open => {
                self.compare_open = false;
                self.scroll = 0;
            }
            KeyCode::Esc if self.notice.is_some() => {
                self.notice = None;
            }
            KeyCode::Esc => {
                if self.explorer_detail.take().is_none() && self.has_filters() {
                    self.clear_filters();
                    self.refresh_filtered();
                    self.explorer_selected = 0;
                    self.preview_scroll = 0;
                    self.status = self.t("tui.filter_cleared").to_string();
                }
            }
            KeyCode::Enter => {
                if self.explorer_detail.is_none() && self.explorer_session().is_some() {
                    self.explorer_detail = Some(DetailSection::Summary);
                    self.scroll = 0;
                }
            }
            KeyCode::Char('j') if self.explorer_detail.is_some() => self.move_detail_session(1),
            KeyCode::Char('k') if self.explorer_detail.is_some() => self.move_detail_session(-1),
            KeyCode::Down if self.explorer_detail.is_some() || self.compare_open => {
                self.scroll = self.scroll.saturating_add(1)
            }
            KeyCode::Up if self.explorer_detail.is_some() || self.compare_open => {
                self.scroll = self.scroll.saturating_sub(1)
            }
            KeyCode::Down | KeyCode::Char('j') => self.move_explorer(1),
            KeyCode::Up | KeyCode::Char('k') => self.move_explorer(-1),
            KeyCode::PageDown => {
                if self.explorer_detail.is_some() || self.compare_open {
                    self.scroll = self.scroll.saturating_add(8);
                } else {
                    self.preview_scroll = self.preview_scroll.saturating_add(8);
                }
            }
            KeyCode::PageUp => {
                if self.explorer_detail.is_some() || self.compare_open {
                    self.scroll = self.scroll.saturating_sub(8);
                } else {
                    self.preview_scroll = self.preview_scroll.saturating_sub(8);
                }
            }
            KeyCode::Right if self.explorer_detail.is_some() => self.move_detail_section(1),
            KeyCode::Left | KeyCode::Char('h') if self.explorer_detail.is_some() => {
                self.move_detail_section(-1)
            }
            KeyCode::Char('l') if self.explorer_detail.is_some() => self.move_detail_section(1),
            _ => {}
        }
        Ok(false)
    }

    fn session_key(session: &Session) -> String {
        format!("{}\n{}", session.path, session.metrics.session_start)
    }

    fn toggle_compare_anchor(&mut self) {
        let Some(session) = self.explorer_session() else {
            return;
        };
        let key = Self::session_key(session);
        if self.compare_anchor.as_deref() == Some(key.as_str()) {
            self.compare_anchor = None;
            self.compare_open = false;
            self.status = self.t("tui.comparison_cleared").to_string();
        } else {
            self.compare_anchor = Some(key);
            self.compare_open = false;
            self.status = self
                .t("tui.comparison_start_selected_move_to_another_sessio")
                .to_string();
        }
    }

    fn compare_with_previous_project_session(&mut self) {
        let Some(current) = self.explorer_session() else {
            return;
        };
        let current_key = Self::session_key(current);
        let Some(current_start) = (!current.metrics.session_start.is_empty())
            .then_some(current.metrics.session_start.as_str())
        else {
            self.status = self
                .t("tui.this_session_has_no_timestamp_for_a")
                .to_string();
            return;
        };
        let project = resolve_project(current).id;
        let anchor = self
            .sessions
            .iter()
            .filter(|session| {
                resolve_project(session).id == project
                    && Self::session_key(session) != current_key
                    && !session.metrics.session_start.is_empty()
                    && session.metrics.session_start.as_str() < current_start
            })
            .max_by(|left, right| {
                left.metrics
                    .session_start
                    .cmp(&right.metrics.session_start)
                    .then_with(|| Self::session_key(left).cmp(&Self::session_key(right)))
            })
            .map(Self::session_key);
        if let Some(anchor) = anchor {
            self.compare_anchor = Some(anchor);
            self.compare_open = true;
            self.scroll = 0;
        } else {
            self.status = self
                .t("tui.this_is_the_earliest_session_from_this")
                .to_string();
        }
    }

    fn move_detail_session(&mut self, delta: isize) {
        let count = self.explorer_indices().len();
        if count == 0 {
            return;
        }
        self.explorer_selected = self
            .explorer_selected
            .saturating_add_signed(delta)
            .min(count - 1);
        self.selected = self.explorer_selected;
        self.scroll = 0;
    }

    pub(super) fn compare_sessions(&self) -> Option<[Session; 2]> {
        let anchor = self.compare_anchor.as_deref()?;
        let left = self
            .sessions
            .iter()
            .find(|session| Self::session_key(session) == anchor)?
            .clone();
        let right = self.explorer_session()?.clone();
        (Self::session_key(&left) != Self::session_key(&right)).then_some([left, right])
    }

    fn open_explorer_overlay(&mut self, overlay: ExplorerOverlay) {
        self.explorer_overlay = overlay;
        self.overlay_selected = match overlay {
            ExplorerOverlay::ViewPicker => VIEW_CHOICES
                .iter()
                .position(|view| *view == self.explorer_view)
                .unwrap_or(0),
            _ => 0,
        };
        self.input.clear();
    }

    fn searchable_overlay(&self) -> bool {
        matches!(
            self.explorer_overlay,
            ExplorerOverlay::Command
                | ExplorerOverlay::ProjectPicker
                | ExplorerOverlay::SourcePicker
        )
    }

    fn filter_choices(&self) -> Vec<(String, String)> {
        let mut values = BTreeMap::new();
        for session in &self.sessions {
            let (id, label) = if self.explorer_overlay == ExplorerOverlay::ProjectPicker {
                let project = resolve_project(session);
                (project.id, project.display_name)
            } else {
                let source = session.metrics.source_tool.clone();
                (source.clone(), source)
            };
            if !id.is_empty() {
                values.insert(id, label);
            }
        }
        let query = self.input.to_lowercase();
        std::iter::once((String::new(), self.t("tui.any").to_string()))
            .chain(values)
            .filter(|(id, label)| format!("{label} {id}").to_lowercase().contains(&query))
            .collect()
    }

    fn handle_explorer_overlay(&mut self, key: KeyEvent) -> anyhow::Result<bool> {
        match key.code {
            KeyCode::Esc => {
                self.explorer_overlay = if matches!(
                    self.explorer_overlay,
                    ExplorerOverlay::ProjectPicker | ExplorerOverlay::SourcePicker
                ) {
                    ExplorerOverlay::Filter
                } else {
                    ExplorerOverlay::None
                };
                self.input.clear();
                self.overlay_selected = 0;
            }
            KeyCode::Backspace if self.searchable_overlay() => {
                self.input.pop();
                self.overlay_selected = 0;
            }
            KeyCode::Char(c) if self.searchable_overlay() => {
                self.input.push(c);
                self.overlay_selected = 0;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                let max = self.overlay_item_count().saturating_sub(1);
                self.overlay_selected = (self.overlay_selected + 1).min(max);
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.overlay_selected = self.overlay_selected.saturating_sub(1);
            }
            KeyCode::Char('x') if self.explorer_overlay == ExplorerOverlay::Filter => {
                self.clear_filters();
                self.refresh_filtered();
                self.explorer_selected = 0;
            }
            KeyCode::Enter => self.activate_explorer_overlay()?,
            _ => {}
        }
        Ok(false)
    }

    fn overlay_item_count(&self) -> usize {
        match self.explorer_overlay {
            ExplorerOverlay::ViewPicker => VIEW_CHOICES.len(),
            ExplorerOverlay::Filter => 6,
            ExplorerOverlay::Command => self.command_choices().len(),
            ExplorerOverlay::ProjectPicker | ExplorerOverlay::SourcePicker => {
                self.filter_choices().len()
            }
            ExplorerOverlay::Help | ExplorerOverlay::None => 1,
        }
    }

    fn activate_explorer_overlay(&mut self) -> anyhow::Result<()> {
        match self.explorer_overlay {
            ExplorerOverlay::ProjectPicker | ExplorerOverlay::SourcePicker => {
                if let Some((id, _)) = self.filter_choices().get(self.overlay_selected) {
                    if self.explorer_overlay == ExplorerOverlay::ProjectPicker {
                        self.project_filter.clear();
                        self.project_id_filter.clone_from(id);
                    } else {
                        self.source_filter.clone_from(id);
                    }
                    self.refresh_filtered();
                    self.explorer_selected = 0;
                    self.open_explorer_overlay(ExplorerOverlay::Filter);
                }
            }
            ExplorerOverlay::ViewPicker => {
                if let Some(view) = VIEW_CHOICES.get(self.overlay_selected) {
                    self.set_explorer_view(*view);
                }
                self.explorer_overlay = ExplorerOverlay::None;
            }
            ExplorerOverlay::Filter => {
                match self.overlay_selected {
                    0 => self.cycle_health_filter(),
                    1 => {
                        self.open_explorer_overlay(ExplorerOverlay::SourcePicker);
                        return Ok(());
                    }
                    2 => {
                        self.open_explorer_overlay(ExplorerOverlay::ProjectPicker);
                        return Ok(());
                    }
                    3 => self.cycle_range(),
                    4 => {
                        self.issue_filter = if self.issue_filter == "context" {
                            String::new()
                        } else {
                            "context".to_string()
                        };
                        self.refresh_filtered();
                    }
                    5 => {
                        self.clear_filters();
                        self.refresh_filtered();
                    }
                    _ => {}
                }
                self.explorer_selected = 0;
                self.explorer_overlay = ExplorerOverlay::None;
            }
            ExplorerOverlay::Command => {
                let choices = self.command_choices();
                if let Some((_, command)) = choices.get(self.overlay_selected) {
                    match *command {
                        "view:attention" => self.explorer_view = ExplorerView::Attention,
                        "view:context" => self.explorer_view = ExplorerView::Context,
                        "view:projects" => self.explorer_view = ExplorerView::Projects,
                        "view:storage" => self.explorer_view = ExplorerView::Storage,
                        "view:cost" => self.explorer_view = ExplorerView::Cost,
                        "view:tools" => self.explorer_view = ExplorerView::Tools,
                        "filter:context" => {
                            self.issue_filter = "context".to_string();
                            self.refresh_filtered();
                        }
                        "clear" => {
                            self.clear_filters();
                            self.refresh_filtered();
                        }
                        "language" => self.toggle_language(),
                        "reload" => self.reload(false)?,
                        _ => {}
                    }
                }
                self.explorer_detail = None;
                self.explorer_selected = 0;
                self.preview_scroll = 0;
                self.explorer_overlay = ExplorerOverlay::None;
                self.input.clear();
            }
            ExplorerOverlay::Help | ExplorerOverlay::None => {
                self.explorer_overlay = ExplorerOverlay::None;
            }
        }
        Ok(())
    }

    fn command_choices(&self) -> Vec<(&'static str, &'static str)> {
        let query = self.input.to_ascii_lowercase();
        i18n::command_choices(self.language)
            .into_iter()
            .filter(|(label, _)| query.is_empty() || label.to_ascii_lowercase().contains(&query))
            .collect()
    }

    fn set_explorer_view(&mut self, view: ExplorerView) {
        self.explorer_view = view;
        self.explorer_detail = None;
        self.explorer_selected = 0;
        self.selected = 0;
        self.preview_scroll = 0;
    }

    fn cycle_explorer_view(&mut self, delta: isize) {
        let len = VIEW_CHOICES.len() as isize;
        let current = VIEW_CHOICES
            .iter()
            .position(|view| *view == self.explorer_view)
            .unwrap_or(0) as isize;
        let next = (current + delta).rem_euclid(len) as usize;
        self.set_explorer_view(VIEW_CHOICES[next]);
    }

    fn cycle_detail_section(&mut self, delta: isize) {
        let len = DETAIL_SECTIONS.len() as isize;
        let current = self
            .explorer_detail
            .and_then(|section| DETAIL_SECTIONS.iter().position(|item| *item == section))
            .unwrap_or(0) as isize;
        let next = (current + delta).rem_euclid(len) as usize;
        self.explorer_detail = Some(DETAIL_SECTIONS[next]);
        self.scroll = 0;
    }

    pub(super) fn move_explorer(&mut self, delta: isize) {
        if self.explorer_detail.is_some() || self.compare_open {
            self.scroll = if delta > 0 {
                self.scroll.saturating_add(delta as u16)
            } else {
                self.scroll.saturating_sub((-delta) as u16)
            };
            return;
        }
        let count = self.explorer_indices().len();
        if count == 0 {
            self.explorer_selected = 0;
        } else {
            let next = self
                .explorer_selected
                .saturating_add_signed(delta)
                .min(count - 1);
            if next != self.explorer_selected {
                self.preview_scroll = 0;
            }
            self.explorer_selected = next;
            self.selected = self.explorer_selected;
        }
    }

    fn move_detail_section(&mut self, delta: isize) {
        let current = self
            .explorer_detail
            .and_then(|section| DETAIL_SECTIONS.iter().position(|item| *item == section))
            .unwrap_or(0);
        let next = current
            .saturating_add_signed(delta)
            .min(DETAIL_SECTIONS.len() - 1);
        self.explorer_detail = Some(DETAIL_SECTIONS[next]);
        self.scroll = 0;
    }

    pub(super) fn project_totals(&self) -> std::collections::HashMap<String, ProjectTotals> {
        let mut totals: std::collections::HashMap<String, ProjectTotals> =
            std::collections::HashMap::new();
        let mut names: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        for index in &self.filtered {
            let session = &self.sessions[*index];
            let identity = resolve_project(session);
            let entry = totals.entry(identity.id.clone()).or_insert_with(|| {
                *names.entry(identity.display_name.clone()).or_insert(0) += 1;
                ProjectTotals {
                    label: identity.display_name.clone(),
                    root: identity.root.clone(),
                    ..ProjectTotals::default()
                }
            });
            entry.count += 1;
            entry.cost += session.metrics.cost_estimated;
        }
        for entry in totals.values_mut() {
            if names.get(&entry.label).copied().unwrap_or(0) > 1 {
                if let Some(parent) = Path::new(&entry.root)
                    .parent()
                    .and_then(Path::file_name)
                    .and_then(|name| name.to_str())
                {
                    entry.label = format!("{parent}/{}", entry.label);
                }
            }
        }
        totals
    }

    /// Memoized per (filter generation, view): rendering asks for this several
    /// times per frame and sorting thousands of sessions would blow the frame budget.
    pub(super) fn explorer_indices(&self) -> Vec<usize> {
        let key = (self.filter_generation, self.explorer_view);
        if let Some((cached_key, indices)) = self.indices_cache.borrow().as_ref() {
            if *cached_key == key {
                return indices.clone();
            }
        }
        let indices = self.compute_explorer_indices();
        *self.indices_cache.borrow_mut() = Some((key, indices.clone()));
        indices
    }

    fn compute_explorer_indices(&self) -> Vec<usize> {
        let mut indices = self.filtered.clone();
        if self.explorer_view == ExplorerView::Storage {
            let mut paths = std::collections::HashSet::new();
            indices.retain(|index| paths.insert(self.sessions[*index].path.clone()));
        }
        match self.explorer_view {
            ExplorerView::Attention => {
                indices.retain(|index| needs_attention(&self.sessions[*index]));
                indices.sort_by_key(|index| attention_rank(&self.sessions[*index]));
            }
            ExplorerView::Projects => {
                let mut projects: std::collections::HashMap<String, (usize, f64)> =
                    std::collections::HashMap::new();
                for index in &indices {
                    let session = &self.sessions[*index];
                    let entry = projects
                        .entry(resolve_project(session).id)
                        .or_insert((*index, 0.0));
                    entry.1 += session.metrics.cost_estimated;
                    if session.metrics.session_start > self.sessions[entry.0].metrics.session_start
                    {
                        entry.0 = *index;
                    }
                }
                let mut grouped = projects.into_iter().collect::<Vec<_>>();
                grouped.sort_by(|(a_id, a), (b_id, b)| {
                    (a_id == "unknown")
                        .cmp(&(b_id == "unknown"))
                        .then_with(|| b.1.total_cmp(&a.1))
                        .then_with(|| a_id.cmp(b_id))
                });
                indices = grouped.into_iter().map(|(_, (index, _))| index).collect();
            }

            ExplorerView::Context => indices.sort_by(|a, b| {
                self.sessions[*b]
                    .diagnostics
                    .context_utilization
                    .utilization_pct
                    .partial_cmp(
                        &self.sessions[*a]
                            .diagnostics
                            .context_utilization
                            .utilization_pct,
                    )
                    .unwrap_or(Ordering::Equal)
            }),
            ExplorerView::Storage => indices.sort_by_key(|index| {
                std::cmp::Reverse(self.file_meta(&self.sessions[*index]).size)
            }),
            ExplorerView::Cost => indices.sort_by(|a, b| {
                self.sessions[*b]
                    .metrics
                    .cost_estimated
                    .partial_cmp(&self.sessions[*a].metrics.cost_estimated)
                    .unwrap_or(Ordering::Equal)
            }),
            ExplorerView::Tools => indices.sort_by_key(|index| {
                std::cmp::Reverse(self.sessions[*index].metrics.tool_calls_fail)
            }),
            ExplorerView::Recent | ExplorerView::All => {}
        }
        if self.explorer_view == ExplorerView::Recent {
            indices.truncate(25);
        }
        indices
    }

    pub(super) fn explorer_session(&self) -> Option<&Session> {
        self.explorer_indices()
            .get(self.explorer_selected)
            .and_then(|index| self.sessions.get(*index))
    }
}

pub(super) fn render_explorer(frame: &mut Frame<'_>, app: &mut App) {
    let area = frame.area();
    if area.width < 64 || area.height < 18 {
        frame.render_widget(
            Paragraph::new(app.t("tui.window_is_too_small_make_it_at")),
            area,
        );
        return;
    }
    let show_both_tabs_and_filters = app.has_filters()
        && area.height >= 26
        && app.explorer_detail.is_none()
        && !app.compare_open;
    let compact_detail_header =
        !app.has_filters() && (app.explorer_detail.is_some() || app.compare_open);
    let header_height = if show_both_tabs_and_filters {
        4
    } else if compact_detail_header {
        2
    } else {
        3
    };
    let rows = Layout::vertical([
        Constraint::Length(header_height),
        Constraint::Min(8),
        Constraint::Length(3),
    ])
    .split(area);
    let loading = app.pending_load.is_some() && !app.load_state.showing_cached;
    let scene = Scene {
        view: app.explorer_view,
        detail: app.explorer_detail,
        compare: app.compare_open,
        expanded: app.raw_report_expanded && app.explorer_detail.is_some(),
        loading,
        overlay: app.explorer_overlay,
        selected: app.explorer_selected,
        generation: app.load_generation,
        notice: app
            .notice
            .as_ref()
            .map(|(message, _)| motion::notice_key(message)),
        notice_expiry: app.notice.as_ref().and_then(|(_, expiry)| *expiry),
    };
    let ambient = app.pending_load.is_some() || app.governance_delivery_pending();
    app.motion.begin_frame(scene, ambient, Instant::now());
    render_explorer_header(frame, app, rows[0], show_both_tabs_and_filters);
    if loading {
        shared::render_loading_status(frame, app, rows[1]);
    } else if app.compare_open {
        render_compare(frame, app, rows[1]);
    } else if let Some(section) = app.explorer_detail {
        render_explorer_detail(frame, app, section, rows[1]);
    } else {
        render_explorer_master(frame, app, rows[1]);
    }
    app.motion.apply_content(frame.buffer_mut(), rows[1]);
    render_explorer_footer(frame, app, rows[2]);
    app.motion.apply_notice(frame.buffer_mut());
    if app.explorer_overlay == ExplorerOverlay::None {
        app.motion.apply_reveal(frame.buffer_mut(), area);
    }
    render_explorer_overlay(frame, app, area);
}

fn render_compare(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let Some([left, right]) = app.compare_sessions() else {
        frame.render_widget(
            Paragraph::new(app.t("tui.choose_a_different_session_to_compare"))
                .style(theme::style_subtle()),
            area.inner(ratatui::layout::Margin {
                horizontal: 2,
                vertical: 1,
            }),
        );
        return;
    };
    let inner = area.inner(ratatui::layout::Margin {
        horizontal: 2,
        vertical: 1,
    });
    let cost_delta = right.metrics.cost_estimated - left.metrics.cost_estimated;
    let duration_delta = right.metrics.duration_sec - left.metrics.duration_sec;
    let token_delta = total_tokens(&right) - total_tokens(&left);
    let fail_delta = right.metrics.tool_calls_fail as i64 - left.metrics.tool_calls_fail as i64;
    let health_delta = right.health - left.health;
    let ctx_left = left.diagnostics.context_utilization.utilization_pct;
    let ctx_right = right.diagnostics.context_utilization.utilization_pct;
    let ctx_delta = ctx_right - ctx_left;
    let cache_left = theme::cache_hit_ratio(&left);
    let cache_right = theme::cache_hit_ratio(&right);
    let (verdict, verdict_color) = if cost_delta > 0.0 && duration_delta > 0.0 {
        (
            app.t("tui.the_second_session_was_slower_and_cost"),
            theme::CRIT,
        )
    } else if cost_delta > 0.0 {
        (app.t("tui.the_second_session_cost_more"), theme::WARN)
    } else if duration_delta > 0.0 {
        (app.t("tui.the_second_session_was_slower"), theme::WARN)
    } else {
        (
            app.t("tui.the_second_session_was_faster_or_cheaper"),
            theme::OK,
        )
    };

    let fmt_ratio = |r: Option<f64>| {
        r.map(|v| format!("{:.0}%", v * 100.0))
            .unwrap_or_else(|| "—".to_string())
    };
    let (cache_delta_text, cache_delta_style) = match (cache_left, cache_right) {
        (Some(a), Some(b)) => {
            let diff = (b - a) * 100.0;
            (format!("{diff:+.0}pp"), theme::delta_style(diff, false))
        }
        _ => ("—".to_string(), theme::style_muted()),
    };

    let fmt_signed_cost = |d: f64| {
        if d.abs() < 1e-9 {
            "$0".to_string()
        } else if d > 0.0 {
            format!("+{}", format_compact_cost(d))
        } else {
            format!("-{}", format_compact_cost(-d))
        }
    };
    let fmt_signed_tokens = |d: i64| {
        if d == 0 {
            "0".to_string()
        } else if d > 0 {
            format!("+{}", format_tokens(d))
        } else {
            format!("-{}", format_tokens(-d))
        }
    };
    let fmt_signed_dur = |d: f64| {
        if !d.is_finite() || d.abs() < 0.05 {
            "0s".to_string()
        } else if d > 0.0 {
            format!("+{}", format_duration(d))
        } else {
            format!("-{}", format_duration(-d))
        }
    };

    let name_cap = (inner.width as usize).saturating_sub(28).max(14);
    let metric_w = if inner.width < 68 { 14 } else { 18 };
    let val_w = if inner.width < 68 { 13 } else { 16 };
    let compare_row = |label: &str,
                       a_text: String,
                       a_style: Style,
                       b_text: String,
                       b_style: Style,
                       d_text: String,
                       d_style: Style|
     -> Line<'static> {
        Line::from(vec![
            Span::styled(pad_display_width(label, metric_w), theme::style_subtle()),
            Span::raw("  "),
            Span::styled(pad_display_width(&a_text, val_w), a_style),
            Span::raw("  "),
            Span::styled(pad_display_width(&b_text, val_w), b_style),
            Span::raw("  "),
            Span::styled(d_text, d_style),
        ])
    };

    let mut lines = vec![
        theme::section_heading(app.t("tui.compare_sessions"), inner.width),
        Line::from(vec![
            theme::pill("A", theme::ACCENT),
            Span::raw(" "),
            Span::styled(short(&left.name, name_cap), theme::style_bold()),
            Span::styled(
                format!(
                    "  {} · {}",
                    display_session_source(&left),
                    short(&left.metrics.model_used, 24)
                ),
                theme::style_muted(),
            ),
        ]),
        Line::from(vec![
            theme::pill("B", theme::COST_HIGH),
            Span::raw(" "),
            Span::styled(short(&right.name, name_cap), theme::style_bold()),
            Span::styled(
                format!(
                    "  {} · {}",
                    display_session_source(&right),
                    short(&right.metrics.model_used, 24)
                ),
                theme::style_muted(),
            ),
        ]),
        Line::raw(""),
        Line::from(vec![theme::dot_tag(verdict, verdict_color)]),
        Line::raw(""),
        Line::from(vec![
            Span::styled(
                pad_display_width(app.t("tui.ui.compare_metric"), metric_w),
                theme::style_accent_bold(),
            ),
            Span::raw("  "),
            Span::styled(
                pad_display_width(app.t("tui.ui.compare_baseline"), val_w),
                theme::style_accent_bold(),
            ),
            Span::raw("  "),
            Span::styled(
                pad_display_width(app.t("tui.ui.compare_candidate"), val_w),
                theme::style_accent_bold(),
            ),
            Span::raw("  "),
            Span::styled(app.t("tui.ui.compare_delta"), theme::style_accent_bold()),
        ]),
        Line::styled(
            "─".repeat((inner.width as usize).min(metric_w + val_w * 2 + 18)),
            theme::style_muted(),
        ),
        compare_row(
            app.t("tui.health"),
            left.health.to_string(),
            Style::default().fg(health_color(left.health)),
            right.health.to_string(),
            Style::default().fg(health_color(right.health)),
            format!("{health_delta:+}"),
            theme::delta_style(f64::from(health_delta), false),
        ),
        compare_row(
            app.t("tui.cost_4"),
            format_compact_cost(left.metrics.cost_estimated),
            Style::default(),
            format_compact_cost(right.metrics.cost_estimated),
            Style::default(),
            fmt_signed_cost(cost_delta),
            theme::delta_style(cost_delta, true),
        ),
        compare_row(
            app.t("tui.tokens_2"),
            format_tokens(total_tokens(&left)),
            Style::default(),
            format_tokens(total_tokens(&right)),
            Style::default(),
            fmt_signed_tokens(token_delta),
            theme::delta_style(token_delta as f64, true),
        ),
        compare_row(
            app.t("tui.ui.cache_hit"),
            fmt_ratio(cache_left),
            Style::default(),
            fmt_ratio(cache_right),
            Style::default(),
            cache_delta_text,
            cache_delta_style,
        ),
        compare_row(
            app.t("tui.tool_failures_2"),
            left.metrics.tool_calls_fail.to_string(),
            Style::default(),
            right.metrics.tool_calls_fail.to_string(),
            Style::default(),
            format!("{fail_delta:+}"),
            theme::delta_style(fail_delta as f64, true),
        ),
        compare_row(
            app.t("tui.time_2"),
            format_duration(left.metrics.duration_sec),
            Style::default(),
            format_duration(right.metrics.duration_sec),
            Style::default(),
            fmt_signed_dur(duration_delta),
            theme::delta_style(duration_delta, true),
        ),
        compare_row(
            app.t("tui.context_2"),
            format_context_pct(ctx_left),
            Style::default(),
            format_context_pct(ctx_right),
            Style::default(),
            format!("{ctx_delta:+.0}pp"),
            theme::delta_style(ctx_delta, true),
        ),
        Line::raw(""),
        Line::styled(
            app.t("tui.positive_numbers_mean_the_second_session_used"),
            theme::style_muted(),
        ),
    ];

    let total_rows = wrapped_line_count(&lines, inner.width);
    let max_scroll = total_rows.saturating_sub(inner.height as usize) as u16;
    let scroll = app.scroll.min(max_scroll);
    if total_rows > inner.height as usize && scroll == 0 {
        let hint = format!(" ↓ {}", app.t("tui.scroll"));
        let hint_w = unicode_width::UnicodeWidthStr::width(hint.as_str()) as u16;
        if inner.width > hint_w + 12 {
            let mut heading =
                theme::section_heading(app.t("tui.compare_sessions"), inner.width - hint_w);
            heading.spans.push(Span::styled(hint, theme::style_muted()));
            lines[0] = heading;
        }
    }
    frame.render_widget(
        Paragraph::new(lines)
            .scroll((scroll, 0))
            .wrap(Wrap { trim: false }),
        inner,
    );
}

/// Computes visual row count after word/CJK wrapping to match `Paragraph::wrap(Wrap { trim: false })`.
fn wrapped_line_count(lines: &[Line<'_>], width: u16) -> usize {
    let max_w = width as usize;
    if max_w == 0 {
        return lines.len();
    }
    lines
        .iter()
        .map(|line| {
            let mut row_count = 1usize;
            let mut col = 0usize;
            let mut word = String::new();
            let flush_word = |word: &mut String, col: &mut usize, row_count: &mut usize| {
                if word.is_empty() {
                    return;
                }
                let w = unicode_width::UnicodeWidthStr::width(word.as_str());
                if *col > 0 && *col + w > max_w {
                    *row_count += 1;
                    *col = 0;
                }
                if w <= max_w {
                    *col += w;
                } else {
                    for ch in word.chars() {
                        let cw = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
                        if *col + cw > max_w && *col > 0 {
                            *row_count += 1;
                            *col = 0;
                        }
                        *col += cw;
                    }
                }
                word.clear();
            };
            for span in &line.spans {
                for ch in span.content.chars() {
                    if ch == '\n' {
                        flush_word(&mut word, &mut col, &mut row_count);
                        row_count += 1;
                        col = 0;
                    } else if ch.is_whitespace() {
                        flush_word(&mut word, &mut col, &mut row_count);
                        let cw = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(1);
                        if col + cw > max_w && col > 0 {
                            row_count += 1;
                            col = 0;
                        }
                        col += cw;
                    } else {
                        word.push(ch);
                    }
                }
            }
            flush_word(&mut word, &mut col, &mut row_count);
            row_count
        })
        .sum()
}

fn render_explorer_header(
    frame: &mut Frame<'_>,
    app: &App,
    area: Rect,
    show_both_tabs_and_filters: bool,
) {
    let title = i18n::explorer_view_label(app.explorer_view, app.language);
    let totals = app.visible_totals();
    let filter_line = if app.has_filters() {
        let filters = format!(
            "{}/{} · [{}] · {}",
            app.filtered.len(),
            app.sessions.len(),
            active_filter_summary(app, app.language),
            app.t("tui.f_edit")
        );
        Line::from(vec![
            Span::styled(
                "⚑ ",
                Style::default()
                    .fg(theme::WARN)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                short(&filters, area.width.saturating_sub(2) as usize),
                Style::default().fg(theme::WARN),
            ),
        ])
    } else {
        Line::raw("")
    };

    let brand_line = if area.width < 130 {
        let summary = format!(
            " · {} · {} {} · {}",
            range_label(app.range_filter, app.language),
            rolled_count(app, "header.sessions", totals.sessions as f64),
            app.t("tui.sessions"),
            format_compact_cost(app.motion.counter(
                "header.cost",
                totals.cost,
                motion::COUNTER_DURATION,
            ))
        );
        let used = 15 + unicode_width::UnicodeWidthStr::width(title);
        let mut spans = vec![
            Span::styled("◆ ", theme::style_accent_bold()),
            Span::styled("AgentTrace", theme::style_accent_bold()),
            Span::styled(" · ", theme::style_muted()),
            Span::styled(title, theme::style_accent_bold()),
            Span::styled(
                short(&summary, (area.width as usize).saturating_sub(used)),
                theme::style_subtle(),
            ),
        ];
        if totals.security_alerts > 0 && area.width >= 96 {
            spans.push(Span::styled(
                format!(" · ⚑{}", totals.security_alerts),
                Style::default()
                    .fg(theme::CRIT)
                    .add_modifier(Modifier::BOLD),
            ));
        }
        Line::from(spans)
    } else {
        let mut spans = vec![
            Span::styled("◆ ", theme::style_accent_bold()),
            Span::styled("AgentTrace", theme::style_accent_bold()),
            Span::styled("  │  ", theme::style_muted()),
            Span::styled(title, theme::style_accent_bold()),
            Span::styled("  │  ", theme::style_muted()),
            Span::raw(range_summary(app)),
        ];
        if totals.security_alerts > 0 {
            let badge_label = if totals.secret_sessions == totals.security_alerts {
                app.t("tui.ui.secrets_badge")
            } else {
                app.t("tui.ui.security_alerts_badge")
            };
            spans.push(Span::styled(
                format!(" · ⚑ {} {badge_label}", totals.security_alerts),
                Style::default()
                    .fg(theme::CRIT)
                    .add_modifier(Modifier::BOLD),
            ));
        }
        spans.push(Span::styled("  │  ", theme::style_muted()));
        spans.push(Span::styled(
            shared::load_summary_line(app),
            theme::style_subtle(),
        ));
        spans.push(Span::styled(app.t("tui.search"), theme::style_muted()));
        Line::from(spans)
    };

    let tab_line = view_tab_strip_line(app, area.width);
    let lines = if show_both_tabs_and_filters {
        vec![brand_line, tab_line, filter_line]
    } else if app.has_filters() {
        vec![brand_line, filter_line]
    } else if app.explorer_detail.is_none() && !app.compare_open {
        vec![brand_line, tab_line]
    } else {
        vec![brand_line]
    };

    frame.render_widget(Paragraph::new(lines).block(bottom_rule()), area);
}

/// Interactive view tab bar (`1 Look here first  2 Recent  3 All ...`) sliding
/// smoothly around the active view so narrow terminals never clip mid-label.
fn view_tab_strip_line(app: &App, width: u16) -> Line<'static> {
    let max_width = width as usize;
    let active_idx = VIEW_CHOICES
        .iter()
        .position(|v| *v == app.explorer_view)
        .unwrap_or(0);
    let mut tab_widths: Vec<(usize, String, usize)> = VIEW_CHOICES
        .iter()
        .enumerate()
        .map(|(i, view)| {
            let label = i18n::explorer_view_tab_label(*view, app.language);
            let text = format!("{} {label}", i + 1);
            let w = unicode_width::UnicodeWidthStr::width(text.as_str()) + 2;
            (i, text, w)
        })
        .collect();
    // 优先保证当前激活标签完整可见，再向左右扩展放入尽量多的相邻视图标签
    let mut start = active_idx;
    let mut end = active_idx;
    let mut used = tab_widths[active_idx].2;
    loop {
        let mut grew = false;
        if end + 1 < tab_widths.len() && used + 1 + tab_widths[end + 1].2 <= max_width {
            end += 1;
            used += 1 + tab_widths[end].2;
            grew = true;
        }
        if start > 0 && used + 1 + tab_widths[start - 1].2 <= max_width {
            start -= 1;
            used += 1 + tab_widths[start].2;
            grew = true;
        }
        if !grew {
            break;
        }
    }
    let mut spans = Vec::new();
    for (idx, text, _) in tab_widths.drain(start..=end) {
        if !spans.is_empty() {
            spans.push(Span::raw(" "));
        }
        if idx == active_idx {
            spans.push(theme::pill(text, theme::ACCENT));
        } else if let Some((num, label)) = text.split_once(' ') {
            spans.push(Span::styled(format!(" {num}"), theme::style_accent()));
            spans.push(Span::styled(format!(" {label} "), theme::style_subtle()));
        } else {
            spans.push(Span::styled(format!(" {text} "), theme::style_subtle()));
        }
    }
    Line::from(spans)
}

fn range_summary(app: &App) -> String {
    let VisibleTotals {
        sessions,
        tokens,
        cost,
        attention,
        ..
    } = app.visible_totals();
    format!(
        "{} · {} {} · {} · {} · {} {}",
        range_label(app.range_filter, app.language),
        rolled_count(app, "header.sessions", sessions as f64),
        app.t("tui.sessions"),
        format_tokens(rolled_count(app, "header.tokens", tokens as f64)),
        format_compact_cost(
            app.motion
                .counter("header.cost", cost, motion::COUNTER_DURATION)
        ),
        rolled_count(app, "header.attention", attention as f64),
        app.t("tui.need_attention")
    )
}

fn rolled_count(app: &App, key: &'static str, target: f64) -> i64 {
    app.motion
        .counter(key, target, motion::COUNTER_DURATION)
        .round() as i64
}

/// Daily visible cost for the last `days` days, oldest first.
fn cost_trend(app: &App, days: usize) -> Vec<f64> {
    let today = chrono::Local::now().date_naive();
    let key = (app.load_generation, app.filter_generation);
    if let Some(cache) = app.motion.trend_cache.borrow().as_ref() {
        if cache.generation == key.0 ^ key.1.rotate_left(32) && cache.day == today {
            return cache.buckets.clone();
        }
    }
    let mut buckets = vec![0.0; days];
    for session in app.visible_sessions() {
        let Ok(start) = chrono::DateTime::parse_from_rfc3339(&session.metrics.session_start) else {
            continue;
        };
        let day = start.with_timezone(&chrono::Local).date_naive();
        let age = (today - day).num_days();
        if (0..days as i64).contains(&age) {
            buckets[days - 1 - age as usize] += session.metrics.cost_estimated.max(0.0);
        }
    }
    *app.motion.trend_cache.borrow_mut() = Some(motion::TrendCache {
        generation: key.0 ^ key.1.rotate_left(32),
        day: today,
        buckets: buckets.clone(),
    });
    buckets
}

const SPARK_LEVELS: [&str; 8] = ["▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"];

fn cost_trend_line(app: &App, width: u16) -> Line<'static> {
    const DAYS: usize = 14;
    let label = app.t("tui.cost_trend_14d");
    let needed = unicode_width::UnicodeWidthStr::width(label) + DAYS + 12;
    if (width as usize) < needed {
        return Line::raw("");
    }
    let buckets = cost_trend(app, DAYS);
    let max = buckets.iter().copied().fold(0.0_f64, f64::max);
    // An all-flat sparkline only adds noise; keep the old blank spacer instead.
    if max <= 0.0 {
        return Line::raw("");
    }
    let mut spans = vec![Span::styled(
        format!("{label} "),
        Style::default().fg(Color::DarkGray),
    )];
    for (index, value) in buckets.iter().enumerate() {
        let level = if max > 0.0 { value / max } else { 0.0 } * app.motion.spark_growth(index);
        if *value <= 0.0 || level <= 0.0 {
            spans.push(Span::styled("▁", Style::default().fg(Color::DarkGray)));
            continue;
        }
        let step = ((level * 7.0).round() as usize).min(7);
        let mut style = Style::default().fg(Color::Cyan);
        if index == DAYS - 1 {
            style = style.add_modifier(Modifier::BOLD);
        }
        spans.push(Span::styled(SPARK_LEVELS[step], style));
    }
    spans.push(Span::styled(
        format!(" {}", format_compact_cost(buckets[DAYS - 1])),
        Style::default().fg(Color::Gray),
    ));
    Line::from(spans)
}

fn render_explorer_master(frame: &mut Frame<'_>, app: &App, area: Rect) {
    match ExplorerLayout::for_area(area) {
        ExplorerLayout::Compact => render_explorer_list(frame, app, area),
        ExplorerLayout::Standard => {
            let columns =
                Layout::horizontal([Constraint::Percentage(55), Constraint::Percentage(45)])
                    .split(area);
            render_explorer_list(frame, app, columns[0]);
            render_explorer_preview(frame, app, columns[1]);
        }
        ExplorerLayout::Wide => {
            let list_width = (area.width * 9 / 20).clamp(56, 96);
            let columns = Layout::horizontal([Constraint::Length(list_width), Constraint::Min(72)])
                .split(area);
            render_explorer_list(frame, app, columns[0]);
            render_explorer_preview(frame, app, columns[1]);
        }
    }
}

fn render_explorer_list(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let indices = app.explorer_indices();
    let content_width = area.width.saturating_sub(2);
    let sparkline = cost_trend_line(app, content_width);
    let has_sparkline = !sparkline.spans.is_empty();
    let header_rows = if has_sparkline { 3 } else { 2 };
    let visible = area.height.saturating_sub(header_rows + 1) as usize;
    let start = if indices.len() <= visible {
        0
    } else {
        app.explorer_selected
            .saturating_sub(visible / 2)
            .min(indices.len().saturating_sub(visible))
    };

    let mut lines = vec![explorer_list_header_line(app, &indices, content_width)];
    if has_sparkline {
        lines.push(sparkline);
    }
    let has_scrollbar = indices.len() > visible && visible > 0;
    let row_width = if has_scrollbar {
        area.width.saturating_sub(1)
    } else {
        area.width
    };
    lines.push(explorer_column_header(app, row_width));

    let focused = app.explorer_overlay == ExplorerOverlay::None && app.mode == InputMode::Normal;
    let project_totals =
        (app.explorer_view == ExplorerView::Projects).then(|| app.project_totals());
    for (row_offset, (position, index)) in indices
        .iter()
        .enumerate()
        .skip(start)
        .take(visible)
        .enumerate()
    {
        let session = &app.sessions[*index];
        let selected = position == app.explorer_selected;
        let pinned = app
            .compare_anchor
            .as_deref()
            .is_some_and(|anchor| anchor == App::session_key(session));
        let mut row = explorer_row_spans(
            app,
            session,
            selected,
            focused,
            pinned,
            row_width,
            project_totals.as_ref(),
        );
        if let Some((glyph, style)) =
            theme::scrollbar_glyph(row_offset, visible, indices.len(), start)
        {
            row.push(Span::styled(glyph, style));
        }
        if selected {
            let y = area.y + lines.len() as u16;
            if y < area.bottom() {
                app.motion.selected_row.set(Some(Rect::new(
                    area.x,
                    y,
                    row_width.saturating_sub(1),
                    1,
                )));
            }
        }
        lines.push(Line::from(row));
    }
    if indices.is_empty() {
        let message = if app.explorer_view == ExplorerView::Attention && !app.filtered.is_empty() {
            app.t("tui.nothing_needs_attention_right_now")
        } else {
            app.t("tui.no_sessions_match_the_current_filter")
        };
        lines.push(Line::raw(""));
        lines.push(Line::styled(format!("  {message}"), theme::style_subtle()));
    }
    let divider = if ExplorerLayout::for_area(frame.area()) == ExplorerLayout::Compact {
        Block::default()
    } else {
        right_rule()
    };
    frame.render_widget(
        Paragraph::new(lines).block(divider.border_style(Style::default().fg(if focused {
            theme::ACCENT
        } else {
            theme::MUTED
        }))),
        area,
    );
}

fn explorer_list_header_line(app: &App, indices: &[usize], width: u16) -> Line<'static> {
    let counter = if indices.is_empty() {
        "0/0".to_string()
    } else {
        format!("{}/{}", app.explorer_selected + 1, indices.len())
    };
    let counter_w = counter.len();
    let avail = (width as usize).saturating_sub(counter_w + 2);
    let title = format!(
        "{} ({})",
        i18n::explorer_list_title(app.explorer_view, app.language),
        indices.len()
    );
    let mut spans = vec![Span::styled(short(&title, avail), theme::style_bold())];
    let mut used = unicode_width::UnicodeWidthStr::width(spans[0].content.as_ref());

    if app.explorer_view == ExplorerView::Attention && !indices.is_empty() {
        let urgent = indices
            .iter()
            .filter(|index| attention_priority(&app.sessions[**index]) == 1)
            .count();
        let slow = indices
            .iter()
            .filter(|index| inspect_reason(&app.sessions[**index]) == "latency")
            .count();
        let costly = indices
            .iter()
            .filter(|index| inspect_reason(&app.sessions[**index]) == "cost")
            .count();
        for (count, label, color) in [
            (urgent, app.t("tui.urgent"), theme::CRIT),
            (slow, app.t("tui.slow"), theme::LATENCY),
            (costly, app.t("tui.costly"), theme::COST_HIGH),
        ] {
            let chunk = format!(" · {count} {label}");
            let chunk_w = unicode_width::UnicodeWidthStr::width(chunk.as_str());
            if used + chunk_w <= avail {
                spans.push(Span::styled(" · ", theme::style_muted()));
                spans.push(Span::styled(
                    format!("{count} {label}"),
                    Style::default().fg(if count > 0 { color } else { theme::MUTED }),
                ));
                used += chunk_w;
            }
        }
    }
    let gap = (width as usize).saturating_sub(used + counter_w);
    if gap >= 1 {
        spans.push(Span::raw(" ".repeat(gap)));
        spans.push(Span::styled(counter, theme::style_muted()));
    }
    Line::from(spans)
}

fn explorer_column_header(app: &App, width: u16) -> Line<'static> {
    let name_width = (width as usize)
        .saturating_sub(ROW_VALUE_WIDTH + 12)
        .max(10);
    let muted = theme::style_muted();
    if app.explorer_view == ExplorerView::Projects {
        let proj_w = name_width.saturating_sub(10).max(8);
        return Line::from(vec![
            Span::styled("  ", muted),
            Span::styled(
                pad_display_width(app.t("tui.ui.col_project"), proj_w),
                muted,
            ),
            Span::styled(
                format!("{}  ", pad_left_display_width(app.t("tui.ui.col_runs"), 8)),
                muted,
            ),
            Span::styled(
                pad_display_width(app.t("tui.ui.col_spend"), ROW_VALUE_WIDTH),
                muted,
            ),
            Span::styled(pad_left_display_width(app.t("tui.ui.col_health"), 6), muted),
        ]);
    }
    let signal_col = match app.explorer_view {
        ExplorerView::Attention => app.t("tui.ui.col_signal"),
        ExplorerView::Context => app.t("tui.ui.col_context"),
        ExplorerView::Storage => app.t("tui.ui.col_size"),
        ExplorerView::Cost => app.t("tui.ui.col_spend"),
        ExplorerView::Tools => app.t("tui.ui.col_failures"),
        ExplorerView::Recent | ExplorerView::All => app.t("tui.ui.col_source"),
        ExplorerView::Projects => unreachable!(),
    };
    Line::from(vec![
        Span::styled("  ", muted),
        Span::styled(
            pad_display_width(app.t("tui.ui.col_session"), name_width),
            muted,
        ),
        Span::styled("  ", muted),
        Span::styled(pad_display_width(signal_col, ROW_VALUE_WIDTH), muted),
        Span::styled(pad_left_display_width(app.t("tui.ui.col_health"), 6), muted),
    ])
}

fn render_explorer_preview(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let Some(session) = app.explorer_session() else {
        frame.render_widget(
            Paragraph::new(app.t("tui.nothing_selected")).style(theme::style_muted()),
            area.inner(ratatui::layout::Margin {
                horizontal: 3,
                vertical: 1,
            }),
        );
        return;
    };
    let inner = area.inner(ratatui::layout::Margin {
        horizontal: 3,
        vertical: 1,
    });
    let mut lines = match app.explorer_view {
        ExplorerView::Projects => project_preview_lines(app, session, inner.width),
        ExplorerView::Context => context_preview_lines(session, app.language, inner.width),
        ExplorerView::Storage => storage_preview_lines(app, session, inner.width),
        ExplorerView::Cost => cost_preview_lines(session, app.language, inner.width),
        ExplorerView::Tools => tools_preview_lines(session, app.language, inner.width),
        ExplorerView::Attention | ExplorerView::Recent | ExplorerView::All => {
            default_preview_lines(app, session, inner.width)
        }
    };
    // 按实际折行后的视觉行数判断溢出并限制最大滚动偏移
    let wrapped_rows = wrapped_line_count(&lines, inner.width);
    if wrapped_rows > inner.height as usize {
        if let Some(first) = lines.first_mut() {
            let hint = if app.preview_scroll > 0 {
                format!("↕ +{}", app.preview_scroll)
            } else {
                format!("↓ {}", app.t("tui.ui.preview_more"))
            };
            let used: usize = first
                .spans
                .iter()
                .map(|s| unicode_width::UnicodeWidthStr::width(s.content.as_ref()))
                .sum();
            let hint_w = unicode_width::UnicodeWidthStr::width(hint.as_str());
            let gap = (inner.width as usize).saturating_sub(used + hint_w);
            if gap >= 2 {
                first.spans.push(Span::raw(" ".repeat(gap)));
                first.spans.push(Span::styled(hint, theme::style_muted()));
            }
        }
    }
    let total_rows = wrapped_line_count(&lines, inner.width);
    let max_scroll = total_rows.saturating_sub(inner.height as usize) as u16;
    let scroll = app.preview_scroll.min(max_scroll);
    frame.render_widget(
        Paragraph::new(lines)
            .scroll((scroll, 0))
            .wrap(Wrap { trim: false }),
        inner,
    );
}

fn default_preview_lines(app: &App, session: &Session, width: u16) -> Vec<Line<'static>> {
    let metrics = &session.metrics;
    let context = &session.diagnostics.context_utilization;
    let reason = inspect_reason(session);
    let reason_label = i18n::inspect_reason_label(reason, app.language);
    let secrets = theme::session_secret_count(session);
    let bar_w = (width as usize / 3).clamp(10, 20);

    let mut eyebrow = vec![
        Span::styled(app.t("tui.why_look_here"), theme::style_accent_bold()),
        Span::raw("  "),
        theme::dot_tag(reason_label, reason_color(reason)),
    ];
    if secrets > 0 {
        eyebrow.push(Span::raw("  "));
        eyebrow.push(theme::pill(
            format!("⚑ {secrets} {}", app.t("tui.ui.secrets_badge")),
            theme::CRIT,
        ));
    }
    if metrics.model_usage.len() > 1 {
        eyebrow.push(Span::raw("  "));
        eyebrow.push(Span::styled(
            format!(
                "⇄ {} ({})",
                app.t("tui.ui.mixed_models"),
                metrics.model_usage.len()
            ),
            Style::default().fg(theme::COST_HIGH),
        ));
    }

    let mut lines = vec![
        Line::from(eyebrow),
        Line::styled(short(&session.name, width as usize), theme::style_bold()),
        Line::raw(""),
    ];
    let meta_w = theme::aligned_label_width(
        &[
            app.t("tui.agent"),
            app.t("tui.project"),
            app.t("tui.model"),
            app.t("tui.ui.provider"),
        ],
        12,
    );
    lines.push(theme::kv_line(
        app.t("tui.agent"),
        meta_w,
        display_session_source(session),
        Style::default(),
    ));
    lines.push(theme::kv_line(
        app.t("tui.project"),
        meta_w,
        project_name(session),
        Style::default(),
    ));
    let model_display = if !metrics.provider.is_empty() {
        format!("{}  ({})", metrics.model_used, metrics.provider)
    } else {
        metrics.model_used.clone()
    };
    lines.push(theme::kv_line(
        app.t("tui.model"),
        meta_w,
        short(&model_display, (width as usize).saturating_sub(meta_w + 2)),
        Style::default(),
    ));
    lines.push(Line::raw(""));

    let rolled_health = app
        .motion
        .counter(
            "preview.health",
            f64::from(session.health),
            motion::PREVIEW_COUNTER_DURATION,
        )
        .round() as i64;
    let rolled_context = app.motion.counter(
        "preview.context",
        context.utilization_pct,
        motion::PREVIEW_COUNTER_DURATION,
    );
    let rolled_cost = app.motion.counter(
        "preview.cost",
        metrics.cost_estimated,
        motion::PREVIEW_COUNTER_DURATION,
    );

    let gauge_w = theme::aligned_label_width(
        &[
            app.t("tui.health_3"),
            app.t("tui.context_2"),
            app.t("tui.ui.cache_hit"),
            app.t("tui.spend"),
        ],
        12,
    );
    lines.push(theme::bar_row(
        app.t("tui.health_3"),
        gauge_w,
        (rolled_health as f64 / 100.0).clamp(0.0, 1.0),
        bar_w,
        health_color(session.health),
        format!("{rolled_health}/100"),
        None,
    ));
    let ctx_source = if context.measurement == "measured_peak_tokens" {
        app.t("tui.ui.measured_peak")
    } else {
        app.t("tui.ui.estimated_source")
    };
    lines.push(theme::bar_row(
        app.t("tui.context_2"),
        gauge_w,
        (rolled_context / 100.0).clamp(0.0, 1.0),
        bar_w,
        risk_color(&context.risk_level),
        format_context_pct(rolled_context),
        Some(format!(
            "{} · {ctx_source}",
            i18n::risk_label(&context.risk_level, app.language)
        )),
    ));
    if let Some(hit) = theme::cache_hit_ratio(session) {
        let mut cache_notes = Vec::new();
        if metrics.tokens_cache_w_1h > 0 {
            cache_notes.push(format!("1h {}", format_tokens(metrics.tokens_cache_w_1h)));
        }
        if metrics.cache_bust_events > 0 {
            cache_notes.push(format!(
                "{} {}",
                metrics.cache_bust_events,
                app.t("tui.ui.cache_busts")
            ));
        }
        lines.push(theme::bar_row(
            app.t("tui.ui.cache_hit"),
            gauge_w,
            hit,
            bar_w,
            theme::cache_hit_color(hit),
            format!("{:.0}%", hit * 100.0),
            (!cache_notes.is_empty()).then(|| cache_notes.join(" · ")),
        ));
    }
    lines.push(Line::from(vec![
        Span::styled(
            format!("{}  ", pad_display_width(app.t("tui.spend"), gauge_w)),
            theme::style_muted(),
        ),
        Span::styled(
            format_compact_cost(rolled_cost),
            Style::default()
                .fg(cost_color(metrics.cost_estimated))
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled("  ·  ", theme::style_muted()),
        Span::styled(format!("{} ", app.t("tui.time_2")), theme::style_muted()),
        Span::styled(format_duration(metrics.duration_sec), theme::style_bold()),
    ]));

    lines.push(Line::raw(""));
    lines.push(theme::section_heading(app.t("tui.what_s_going_on"), width));
    lines.push(Line::styled(
        primary_finding(session, app.language),
        Style::default()
            .fg(reason_color(reason))
            .add_modifier(Modifier::BOLD),
    ));

    lines.push(Line::raw(""));
    lines.push(theme::section_heading(app.t("tui.what_we_saw"), width));
    for (bullet_color, evidence) in styled_explorer_evidence(session, app.language)
        .into_iter()
        .take(6)
    {
        lines.push(Line::from(vec![
            Span::styled("• ", Style::default().fg(bullet_color)),
            Span::raw(evidence),
        ]));
    }

    lines.push(Line::raw(""));
    lines.push(theme::section_heading(app.t("tui.what_to_do"), width));
    lines.push(Line::raw(explorer_recommendation(session, app.language)));
    lines
}

fn project_preview_lines(app: &App, session: &Session, width: u16) -> Vec<Line<'static>> {
    let identity = resolve_project(session);
    let sessions = app
        .visible_sessions()
        .into_iter()
        .filter(|item| resolve_project(item).id == identity.id)
        .collect::<Vec<_>>();
    let cost: f64 = sessions
        .iter()
        .map(|item| item.metrics.cost_estimated)
        .sum();
    let tokens = total_tokens_all(&sessions);
    let attention = sessions.iter().filter(|item| needs_attention(item)).count();
    let average = if sessions.is_empty() {
        0.0
    } else {
        sessions.iter().map(|item| item.health as f64).sum::<f64>() / sessions.len() as f64
    };
    let bar_w = (width as usize / 3).clamp(10, 18);

    let mut lines = vec![
        Line::styled(app.t("tui.project_summary"), theme::style_accent_bold()),
        Line::styled(
            short(&identity.display_name, width as usize),
            theme::style_bold(),
        ),
        Line::styled(short(&identity.root, width as usize), theme::style_muted()),
        Line::raw(""),
    ];

    let lw = theme::aligned_label_width(
        &[
            app.t("tui.sessions_2"),
            app.t("tui.estimated_spend"),
            app.t("tui.tokens_2"),
            app.t("tui.average_health"),
            app.t("tui.need_attention_2"),
        ],
        16,
    );
    lines.push(theme::kv_line(
        app.t("tui.sessions_2"),
        lw,
        sessions.len().to_string(),
        theme::style_bold(),
    ));
    lines.push(theme::kv_line(
        app.t("tui.estimated_spend"),
        lw,
        format_compact_cost(cost),
        Style::default()
            .fg(cost_color(cost))
            .add_modifier(Modifier::BOLD),
    ));
    lines.push(theme::kv_line(
        app.t("tui.tokens_2"),
        lw,
        format_tokens(tokens),
        Style::default(),
    ));
    lines.push(theme::bar_row(
        app.t("tui.average_health"),
        lw,
        (average / 100.0).clamp(0.0, 1.0),
        bar_w,
        health_color(average.round() as i32),
        format!("{average:.0}"),
        None,
    ));
    lines.push(theme::kv_line(
        app.t("tui.need_attention_2"),
        lw,
        attention.to_string(),
        if attention > 0 {
            Style::default()
                .fg(theme::CRIT)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme::OK)
        },
    ));

    // 按模型拆分本项目花费（混合模型会话按 model_usage 精确分摊）
    let mut model_spend: BTreeMap<String, f64> = BTreeMap::new();
    let mut source_counts: BTreeMap<String, usize> = BTreeMap::new();
    for item in &sessions {
        let split_cost: f64 = item
            .metrics
            .model_usage
            .values()
            .map(|u| u.cost_estimated)
            .sum();
        if !item.metrics.model_usage.is_empty()
            && (split_cost > 0.0 || item.metrics.cost_estimated == 0.0)
        {
            for (model, usage) in &item.metrics.model_usage {
                *model_spend.entry(model.clone()).or_default() += usage.cost_estimated;
            }
        } else {
            let model = driver_model(item);
            *model_spend.entry(model).or_default() += item.metrics.cost_estimated;
        }
        *source_counts
            .entry(display_session_source(item))
            .or_default() += 1;
    }
    let mut models = model_spend.into_iter().collect::<Vec<_>>();
    models.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    if !models.is_empty() {
        lines.push(Line::raw(""));
        lines.push(theme::section_heading(app.t("tui.ui.top_models"), width));
        let top_cost = models[0].1.max(1e-9);
        for (model, spend) in models.into_iter().take(4) {
            let ratio = if cost > 0.0 { spend / top_cost } else { 0.0 };
            lines.push(theme::bar_row(
                &short(&model, 18),
                18,
                ratio,
                bar_w.min(14),
                cost_color(spend),
                format_compact_cost(spend),
                None,
            ));
        }
    }

    let mut sources = source_counts.into_iter().collect::<Vec<_>>();
    sources.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    if !sources.is_empty() {
        lines.push(Line::raw(""));
        lines.push(theme::section_heading(app.t("tui.ui.top_sources"), width));
        let max_cnt = sources[0].1.max(1) as f64;
        for (src, cnt) in sources.into_iter().take(4) {
            lines.push(theme::bar_row(
                &short(&src, 18),
                18,
                cnt as f64 / max_cnt,
                bar_w.min(14),
                theme::ACCENT,
                cnt.to_string(),
                None,
            ));
        }
    }

    lines.push(Line::raw(""));
    lines.push(Line::styled(
        app.t("tui.press_s_to_show_only_this_project"),
        theme::style_accent(),
    ));
    lines
}

fn context_preview_lines(session: &Session, language: Language, width: u16) -> Vec<Line<'static>> {
    let value = &session.diagnostics.context_utilization;
    let risk_col = risk_color(&value.risk_level);
    let bar_w = (width as usize / 3).clamp(10, 22);
    let source_tag = if value.measurement == "measured_peak_tokens" {
        text(language, "tui.ui.measured_peak")
    } else {
        text(language, "tui.ui.estimated_source")
    };

    let mut lines = vec![
        Line::from(vec![
            Span::styled(
                text(language, "tui.context_filling_up"),
                theme::style_accent_bold(),
            ),
            Span::raw("  "),
            theme::pill(i18n::risk_label(&value.risk_level, language), risk_col),
        ]),
        Line::styled(short(&session.name, width as usize), theme::style_bold()),
        Line::raw(""),
    ];

    let lw = theme::aligned_label_width(
        &[
            text(language, "tui.used"),
            text(language, "tui.ui.context_window"),
            text(language, "tui.estimated_total"),
            text(language, "tui.conversation"),
            text(language, "tui.system_prompt"),
            text(language, "tui.tool_definitions"),
            text(language, "tui.room_left"),
        ],
        16,
    );
    let window_tokens =
        (value.estimated_total + value.available_for_task).max(value.estimated_total);
    lines.push(theme::bar_row(
        text(language, "tui.used"),
        lw,
        (value.utilization_pct / 100.0).clamp(0.0, 1.0),
        bar_w,
        risk_col,
        format_context_pct(value.utilization_pct),
        Some(if window_tokens > 0 {
            format!("{} · {source_tag}", format_tokens(window_tokens as i64))
        } else {
            source_tag.to_string()
        }),
    ));
    let total_denom = window_tokens.max(1) as f64;
    lines.push(theme::kv_line(
        text(language, "tui.estimated_total"),
        lw,
        format_tokens(value.estimated_total as i64),
        theme::style_bold(),
    ));
    for (label, tokens, color) in [
        (
            text(language, "tui.conversation"),
            value.conversation_history,
            theme::ACCENT,
        ),
        (
            text(language, "tui.system_prompt"),
            value.system_prompt,
            theme::LATENCY,
        ),
        (
            text(language, "tui.tool_definitions"),
            value.tool_definitions,
            theme::WARN,
        ),
        (
            text(language, "tui.room_left"),
            value.available_for_task,
            theme::OK,
        ),
    ] {
        lines.push(theme::bar_row(
            label,
            lw,
            tokens as f64 / total_denom,
            bar_w.min(16),
            color,
            format_tokens(tokens as i64),
            None,
        ));
    }

    lines.push(Line::raw(""));
    lines.push(theme::section_heading(
        text(language, "tui.what_s_taking_space"),
        width,
    ));
    if session.diagnostics.large_params.is_empty() {
        lines.push(Line::styled(
            text(language, "tui.no_oversized_tool_arguments_showed_up"),
            theme::style_subtle(),
        ));
    } else {
        for item in session.diagnostics.large_params.iter().take(5) {
            lines.push(Line::from(vec![
                Span::styled("• ", Style::default().fg(theme::WARN)),
                Span::styled(item.tool_name.clone(), theme::style_bold()),
                Span::styled(
                    format!("  ({})", format_bytes(item.size as u64)),
                    theme::style_muted(),
                ),
            ]));
        }
    }

    lines.push(Line::raw(""));
    lines.push(theme::section_heading(
        text(language, "tui.did_it_compact"),
        width,
    ));
    lines.push(Line::styled(
        text(language, "tui.we_didn_t_see_a_compaction_event"),
        theme::style_subtle(),
    ));
    let suggestion = value.suggestion_for(language);
    if !suggestion.trim().is_empty() && value.risk_level != "good" {
        lines.push(Line::raw(""));
        lines.push(Line::styled(suggestion, Style::default().fg(risk_col)));
    }
    lines
}

fn storage_preview_lines(app: &App, session: &Session, width: u16) -> Vec<Line<'static>> {
    let language = app.language;
    let meta = app.file_meta(session);
    let size = meta.size;
    let modified = meta
        .modified
        .map(format_modified)
        .unwrap_or_else(|| text(language, "tui.unknown").to_string());
    let max_size = app
        .explorer_indices()
        .iter()
        .take(50)
        .map(|idx| app.file_meta(&app.sessions[*idx]).size)
        .max()
        .unwrap_or(size)
        .max(1);
    let size_color = if size >= 20 * 1024 * 1024 {
        theme::CRIT
    } else if size >= 5 * 1024 * 1024 {
        theme::WARN
    } else {
        theme::ACCENT
    };
    let bar_w = (width as usize / 3).clamp(10, 20);
    let lw = theme::aligned_label_width(
        &[
            text(language, "tui.size"),
            text(language, "tui.last_changed"),
        ],
        KV_LABEL_MAX,
    );
    vec![
        Line::styled(
            text(language, "tui.on_this_machine"),
            theme::style_accent_bold(),
        ),
        Line::styled(short(&session.name, width as usize), theme::style_bold()),
        Line::raw(""),
        theme::bar_row(
            text(language, "tui.size"),
            lw,
            size as f64 / max_size as f64,
            bar_w,
            size_color,
            format_bytes(size),
            None,
        ),
        theme::kv_line(
            text(language, "tui.last_changed"),
            lw,
            modified,
            theme::style_subtle(),
        ),
        Line::raw(""),
        theme::section_heading(text(language, "tui.session_file"), width),
        Line::styled(session.path.clone(), theme::style_subtle()),
        Line::raw(""),
        theme::section_heading(text(language, "tui.workspace"), width),
        Line::styled(
            if session.cwd.is_empty() {
                resolve_project(session).root
            } else {
                session.cwd.clone()
            },
            theme::style_subtle(),
        ),
        Line::raw(""),
        theme::section_heading(text(language, "tui.safe_to_know"), width),
        Line::styled(
            text(language, "tui.look_or_archive_it_yourself_agenttrace_never"),
            theme::style_muted(),
        ),
    ]
}

fn cost_preview_lines(session: &Session, language: Language, width: u16) -> Vec<Line<'static>> {
    let audit = session_cost_audit(session);
    let unavailable = text(language, "tui.not_available");
    let hero_val = audit
        .estimated_cost_usd
        .unwrap_or(audit.stored_estimated_cost_usd);
    let current_cost = audit
        .estimated_cost_usd
        .map(format_compact_cost)
        .unwrap_or_else(|| unavailable.to_string());
    let diff_val = audit
        .estimated_cost_usd
        .map(|cost| cost - audit.stored_estimated_cost_usd);
    let difference = diff_val
        .map(format_compact_cost)
        .unwrap_or_else(|| unavailable.to_string());
    let status_color = match audit.pricing_status.as_str() {
        "catalog_estimate" => theme::OK,
        "fallback_estimate" | "aggregate_estimate" => theme::WARN,
        _ => theme::CRIT,
    };
    let bar_w = (width as usize / 4).clamp(8, 16);

    let mut lines = vec![
        Line::from(vec![
            Span::styled(
                text(language, "tui.estimated_spend"),
                theme::style_accent_bold(),
            ),
            Span::raw("  "),
            Span::styled(
                format_compact_cost(hero_val),
                Style::default()
                    .fg(cost_color(hero_val))
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::styled(short(&session.name, width as usize), theme::style_bold()),
        Line::raw(""),
    ];

    lines.push(theme::section_heading(
        text(language, "tui.split_by_token_type"),
        width,
    ));
    let tok_lw = theme::aligned_label_width(
        &[
            text(language, "tui.input_tokens"),
            text(language, "tui.output_tokens"),
            text(language, "tui.cache_write_2"),
            text(language, "tui.cache_read_2"),
            text(language, "tui.total_counted"),
        ],
        KV_LABEL_MAX,
    );
    let total_tok = audit.tokens.total.max(1) as f64;
    let comp = audit.component_cost_usd.as_ref();
    let token_rows = [
        (
            text(language, "tui.input_tokens"),
            audit.tokens.input,
            comp.map(|c| c.input),
            theme::ACCENT,
        ),
        (
            text(language, "tui.output_tokens"),
            audit.tokens.output,
            comp.map(|c| c.output),
            theme::COST_HIGH,
        ),
        (
            text(language, "tui.cache_write_2"),
            audit.tokens.cache_write,
            comp.map(|c| c.cache_write),
            theme::WARN,
        ),
        (
            text(language, "tui.cache_read_2"),
            audit.tokens.cache_read,
            comp.map(|c| c.cache_read),
            theme::OK,
        ),
    ];
    for (label, tok, usd, color) in token_rows {
        let extra = usd.map(format_compact_cost);
        lines.push(theme::bar_row(
            label,
            tok_lw,
            tok as f64 / total_tok,
            bar_w,
            color,
            format_tokens(tok),
            extra,
        ));
    }
    lines.push(theme::kv_line(
        text(language, "tui.total_counted"),
        tok_lw,
        format_tokens(audit.tokens.total),
        theme::style_bold(),
    ));

    if let Some(rate) = audit.rates_per_million_usd.as_ref() {
        lines.push(Line::styled(
            format!(
                "{}  {} ${:.2}  {} ${:.2}  {} ${:.2}  {} ${:.2}",
                text(language, "tui.price_per_1m_tokens"),
                text(language, "tui.in"),
                rate.input,
                text(language, "tui.out"),
                rate.output,
                text(language, "tui.cache_write"),
                rate.cache_write,
                text(language, "tui.cache_read"),
                rate.cache_read
            ),
            theme::style_muted(),
        ));
    }

    if let Some(hit) = theme::cache_hit_ratio(session) {
        let mut extra = Vec::new();
        if session.metrics.tokens_cache_w_1h > 0 {
            extra.push(format!(
                "{} {}",
                text(language, "tui.ui.cache_write_1h"),
                format_tokens(session.metrics.tokens_cache_w_1h)
            ));
        }
        if session.metrics.cache_bust_events > 0 {
            extra.push(format!(
                "{} {} ({})",
                session.metrics.cache_bust_events,
                text(language, "tui.ui.cache_busts"),
                format_compact_cost(session.metrics.cache_bust_cost)
            ));
        }
        lines.push(theme::bar_row(
            text(language, "tui.ui.cache_hit"),
            tok_lw,
            hit,
            bar_w,
            theme::cache_hit_color(hit),
            format!("{:.0}%", hit * 100.0),
            (!extra.is_empty()).then(|| extra.join(" · ")),
        ));
    }

    if session.metrics.model_usage.len() > 1 {
        lines.push(Line::raw(""));
        lines.push(theme::section_heading(
            text(language, "tui.ui.model_breakdown"),
            width,
        ));
        let mut models: Vec<(&String, &agenttrace_core::ModelUsage)> =
            session.metrics.model_usage.iter().collect();
        models.sort_by(|a, b| {
            b.1.cost_estimated
                .total_cmp(&a.1.cost_estimated)
                .then_with(|| a.0.cmp(b.0))
        });
        let max_model_cost = models
            .first()
            .map(|(_, u)| u.cost_estimated)
            .unwrap_or(1.0)
            .max(1e-9);
        for (model, usage) in models.into_iter().take(5) {
            let model_tokens = usage.input + usage.output + usage.cache_write + usage.cache_read;
            lines.push(theme::bar_row(
                &short(model, 18),
                18,
                usage.cost_estimated / max_model_cost,
                bar_w.min(12),
                cost_color(usage.cost_estimated),
                format_compact_cost(usage.cost_estimated),
                Some(format_tokens(model_tokens)),
            ));
        }
    }

    lines.push(Line::raw(""));
    lines.push(theme::section_heading(
        text(language, "tui.price_sources"),
        width,
    ));
    let src_lw = theme::aligned_label_width(
        &[
            text(language, "tui.current_rates"),
            text(language, "tui.stored_estimate"),
            text(language, "tui.price_status"),
            text(language, "tui.how_complete_the_data_is"),
            text(language, "tui.source_model"),
        ],
        KV_LABEL_MAX,
    );
    lines.push(theme::kv_line(
        text(language, "tui.current_rates"),
        src_lw,
        audit.pricing_source.clone(),
        Style::default(),
    ));
    lines.push(theme::kv_line(
        text(language, "tui.stored_estimate"),
        src_lw,
        audit.stored_pricing_source.clone(),
        theme::style_subtle(),
    ));
    lines.push(theme::kv_line(
        text(language, "tui.price_status"),
        src_lw,
        i18n::pricing_status_label(&audit.pricing_status, language).to_string(),
        Style::default()
            .fg(status_color)
            .add_modifier(Modifier::BOLD),
    ));
    lines.push(theme::kv_line(
        text(language, "tui.how_complete_the_data_is"),
        src_lw,
        i18n::capability_label(audit.capability, language).to_string(),
        theme::style_subtle(),
    ));
    let source_model = if !session.metrics.provider.is_empty() {
        format!(
            "{} / {} ({})",
            audit.provider, audit.model, session.metrics.provider
        )
    } else {
        format!("{} / {}", audit.provider, audit.model)
    };
    lines.push(theme::kv_line(
        text(language, "tui.source_model"),
        src_lw,
        source_model,
        Style::default(),
    ));

    lines.push(Line::raw(""));
    let audit_lw = theme::aligned_label_width(
        &[
            text(language, "tui.historical_stored_estimate"),
            text(language, "tui.current_rate_estimate"),
            text(language, "tui.difference"),
            text(language, "tui.note"),
            text(language, "tui.why_they_differ"),
        ],
        KV_LABEL_MAX,
    );
    lines.push(theme::kv_line(
        text(language, "tui.historical_stored_estimate"),
        audit_lw,
        format_compact_cost(audit.stored_estimated_cost_usd),
        theme::style_subtle(),
    ));
    lines.push(theme::kv_line(
        text(language, "tui.current_rate_estimate"),
        audit_lw,
        current_cost,
        theme::style_bold(),
    ));
    lines.push(theme::kv_line(
        text(language, "tui.difference"),
        audit_lw,
        difference,
        diff_val
            .map(|d| theme::delta_style(d, true))
            .unwrap_or_else(theme::style_muted),
    ));
    lines.push(theme::kv_line(
        text(language, "tui.note"),
        audit_lw,
        text(
            language,
            match audit.pricing_status.as_str() {
                "catalog_estimate" => "tui.pricing_note.catalog_estimate",
                "fallback_estimate" => "tui.pricing_note.fallback_estimate",
                "aggregate_estimate" => "tui.pricing_note.aggregate_estimate",
                _ => "tui.pricing_note.unknown",
            },
        )
        .to_string(),
        theme::style_subtle(),
    ));
    lines.push(theme::kv_line(
        text(language, "tui.why_they_differ"),
        audit_lw,
        audit.pricing_note,
        theme::style_muted(),
    ));
    lines.push(Line::raw(""));
    lines.push(Line::styled(
        text(language, "tui.this_is_a_local_estimate_from_token"),
        theme::style_muted(),
    ));
    lines
}

fn tools_preview_lines(session: &Session, language: Language, width: u16) -> Vec<Line<'static>> {
    let m = &session.metrics;
    let bar_w = (width as usize / 3).clamp(10, 18);
    let mut lines = vec![
        Line::styled(
            text(language, "tui.tool_trouble"),
            theme::style_accent_bold(),
        ),
        Line::styled(short(&session.name, width as usize), theme::style_bold()),
        Line::raw(""),
    ];

    let lw = theme::aligned_label_width(
        &[
            text(language, "tui.ui.tool_success_rate"),
            text(language, "tui.calls"),
            text(language, "tui.failed"),
            text(language, "tui.repeat_loops"),
        ],
        KV_LABEL_MAX,
    );
    if m.tool_calls_total > 0 {
        let rate = m.tool_calls_ok as f64 / m.tool_calls_total as f64;
        let rate_color = if rate >= 0.95 {
            theme::OK
        } else if rate >= 0.80 {
            theme::WARN
        } else {
            theme::CRIT
        };
        lines.push(theme::bar_row(
            text(language, "tui.ui.tool_success_rate"),
            lw,
            rate,
            bar_w,
            rate_color,
            format!("{:.0}%", rate * 100.0),
            Some(format!("{}/{}", m.tool_calls_ok, m.tool_calls_total)),
        ));
    }
    lines.push(theme::kv_line(
        text(language, "tui.calls"),
        lw,
        format!(
            "{}  ({} {} · {} {})",
            m.tool_calls_total,
            m.tool_calls_ok,
            text(language, "tui.succeeded"),
            m.tool_calls_fail,
            text(language, "tui.failed")
        ),
        if m.tool_calls_fail > 0 {
            Style::default().fg(theme::CRIT)
        } else {
            Style::default()
        },
    ));
    let alt_loops = session.diagnostics.alternating_loops.len();
    let loop_summary = if alt_loops > 0 {
        format!(
            "{}  ·  {alt_loops} {}",
            session.diagnostics.loop_cost.loop_groups,
            text(language, "tui.ui.alternating_loops")
        )
    } else {
        session.diagnostics.loop_cost.loop_groups.to_string()
    };
    lines.push(theme::kv_line(
        text(language, "tui.repeat_loops"),
        lw,
        loop_summary,
        if session.diagnostics.loop_cost.loop_groups > 0 || alt_loops > 0 {
            Style::default()
                .fg(theme::WARN)
                .add_modifier(Modifier::BOLD)
        } else {
            theme::style_subtle()
        },
    ));

    lines.push(Line::raw(""));
    lines.push(theme::section_heading(
        text(language, "tui.most_used_tools"),
        width,
    ));
    let mut usage = m.tool_usage.iter().collect::<Vec<_>>();
    usage.sort_by_key(|(_, count)| std::cmp::Reverse(**count));
    if usage.is_empty() {
        lines.push(Line::styled(
            text(language, "tui.no_tool_calls_showed_up"),
            theme::style_subtle(),
        ));
    } else {
        let max_cnt = (*usage[0].1).max(1) as f64;
        for (name, count) in usage.into_iter().take(6) {
            lines.push(theme::bar_row(
                &short(name, 18),
                18,
                *count as f64 / max_cnt,
                bar_w.min(14),
                theme::ACCENT,
                format!("{count:>4}"),
                None,
            ));
        }
    }

    lines.push(Line::raw(""));
    lines.push(theme::section_heading(
        text(language, "tui.slowest_tools"),
        width,
    ));
    let mut latency = session
        .diagnostics
        .tool_latencies
        .iter()
        .collect::<Vec<_>>();
    latency.sort_by(|a, b| b.p95_sec.partial_cmp(&a.p95_sec).unwrap_or(Ordering::Equal));
    if latency.is_empty() {
        lines.push(Line::styled(
            text(language, "tui.no_timing_samples_showed_up"),
            theme::style_subtle(),
        ));
    } else {
        for item in latency.into_iter().take(6) {
            let dur_col = theme::duration_color(item.p95_sec);
            let mut spans = vec![
                Span::styled(
                    format!("{:>7}  ", format_duration(item.p95_sec)),
                    Style::default().fg(dur_col).add_modifier(Modifier::BOLD),
                ),
                Span::raw(short(&item.tool_name, (width as usize).saturating_sub(20))),
            ];
            if item.timeouts > 0 {
                spans.push(Span::styled(
                    text(language, "tui.timeout"),
                    Style::default()
                        .fg(theme::CRIT)
                        .add_modifier(Modifier::BOLD),
                ));
            } else if item.unmatched > 0 {
                spans.push(Span::styled(
                    text(language, "tui.no_result"),
                    Style::default().fg(theme::WARN),
                ));
            }
            lines.push(Line::from(spans));
        }
    }

    if !session.diagnostics.file_inefficiencies.is_empty() {
        lines.push(Line::raw(""));
        lines.push(theme::section_heading(
            text(language, "tui.ui.file_inefficiencies"),
            width,
        ));
        for item in session.diagnostics.file_inefficiencies.iter().take(4) {
            let kind_label = i18n::file_inefficiency_kind_label(&item.kind, language);
            let detail = if item.target.is_empty() {
                format!("  {}", item.detail_for(language))
            } else {
                format!(
                    "  {} ({}x)",
                    short(&item.target, (width as usize).saturating_sub(26)),
                    item.count
                )
            };
            lines.push(Line::from(vec![
                Span::styled("• ", Style::default().fg(theme::WARN)),
                Span::styled(kind_label, Style::default().fg(theme::WARN)),
                Span::raw(detail),
            ]));
        }
    }

    if theme::session_security_signal_count(session) > 0 {
        lines.push(Line::raw(""));
        lines.push(theme::section_heading(
            text(language, "tui.ui.security_alerts"),
            width,
        ));
        let secret_total = theme::session_secret_count(session);
        if secret_total > 0 {
            lines.push(Line::from(vec![
                Span::styled(
                    "⚑ ",
                    Style::default()
                        .fg(theme::CRIT)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!(
                        "{secret_total} {}",
                        text(language, "tui.ui.secrets_redacted_note")
                    ),
                    Style::default().fg(theme::CRIT),
                ),
            ]));
        }
        for sig in session.diagnostics.risk_signals.iter().take(3) {
            lines.push(Line::from(vec![
                Span::styled("• ", Style::default().fg(theme::CRIT)),
                Span::raw(format!(
                    "{} ({}x)",
                    i18n::risk_signal_kind_label(&sig.kind, language),
                    sig.count
                )),
            ]));
        }
    }
    lines
}

fn render_explorer_detail(frame: &mut Frame<'_>, app: &App, section: DetailSection, area: Rect) {
    let Some(session) = app.explorer_session() else {
        return;
    };
    let header_height = if area.height < 24 { 3 } else { 4 };
    let rows =
        Layout::vertical([Constraint::Length(header_height), Constraint::Min(4)]).split(area);

    // 详情头部：左侧返回箭头 + 会话名，右侧健康/费用/位置徽章
    let total = app.explorer_indices().len();
    let pos_badge = if total > 0 {
        format!("{}/{}", app.explorer_selected + 1, total)
    } else {
        String::new()
    };
    let right_badges_str = format!(
        "● {}  {}  {}",
        session.health,
        format_compact_cost(session.metrics.cost_estimated),
        pos_badge
    );
    let right_w = unicode_width::UnicodeWidthStr::width(right_badges_str.as_str());
    let name_width = (rows[0].width as usize).saturating_sub(right_w + 8).max(12);
    let title_str = short(&session.name, name_width);
    let title_w = unicode_width::UnicodeWidthStr::width(title_str.as_str());
    let gap = (rows[0].width as usize).saturating_sub(title_w + 3 + right_w + 1);
    let mut header_spans = vec![
        Span::styled("←  ", theme::style_accent_bold()),
        Span::styled(title_str, theme::style_bold()),
    ];
    if gap >= 2 {
        header_spans.push(Span::raw(" ".repeat(gap)));
        header_spans.push(theme::dot_tag(
            session.health.to_string(),
            health_color(session.health),
        ));
        header_spans.push(Span::styled("  ", theme::style_muted()));
        header_spans.push(Span::styled(
            format_compact_cost(session.metrics.cost_estimated),
            Style::default()
                .fg(cost_color(session.metrics.cost_estimated))
                .add_modifier(Modifier::BOLD),
        ));
        if !pos_badge.is_empty() {
            header_spans.push(Span::styled(format!("  {pos_badge}"), theme::style_muted()));
        }
    }

    let mut tabs = Vec::new();
    for (idx, item) in DETAIL_SECTIONS.iter().enumerate() {
        if idx > 0 {
            tabs.push(Span::raw("  "));
        }
        let label = i18n::detail_section_label(*item, app.language);
        let tab_text = format!("{} {label}", idx + 1);
        if *item == section {
            tabs.push(theme::pill(tab_text, theme::ACCENT));
        } else {
            tabs.push(Span::styled(format!(" {}", idx + 1), theme::style_accent()));
            tabs.push(Span::styled(format!(" {label} "), theme::style_subtle()));
        }
    }

    frame.render_widget(
        Paragraph::new(vec![Line::from(header_spans), Line::from(tabs)]).block(bottom_rule()),
        rows[0],
    );

    let content = rows[1].inner(ratatui::layout::Margin {
        horizontal: if rows[1].width < 90 { 1 } else { 2 },
        vertical: 1,
    });
    if ExplorerLayout::for_area(content) == ExplorerLayout::Wide {
        let columns = Layout::horizontal([Constraint::Percentage(68), Constraint::Percentage(32)])
            .split(content);
        render_detail_section(frame, app, session, section, columns[0]);
        render_detail_sidebar(frame, app, session, columns[1]);
    } else {
        render_detail_section(frame, app, session, section, content);
    }
}

fn render_detail_section(
    frame: &mut Frame<'_>,
    app: &App,
    session: &Session,
    section: DetailSection,
    area: Rect,
) {
    if section == DetailSection::Timeline {
        render_timeline_table(frame, app, session, area);
        return;
    }
    let lines = match section {
        DetailSection::Summary => detail_summary_lines(app, session, area.width),
        DetailSection::Context => detail_context_lines(session, app.language, area.width),
        DetailSection::Files => detail_files_lines(app, session, area.width),
        DetailSection::Timeline => unreachable!(),
    };
    frame.render_widget(
        Paragraph::new(lines)
            .scroll((app.scroll, 0))
            .wrap(Wrap { trim: false }),
        area,
    );
}

fn detail_summary_lines(app: &App, session: &Session, width: u16) -> Vec<Line<'static>> {
    let language = app.language;
    let reason = inspect_reason(session);
    let context = &session.diagnostics.context_utilization;
    let bar_w = (width as usize / 3).clamp(12, 24);
    let mut lines = vec![
        theme::section_heading(app.t("tui.what_s_going_on"), width),
        Line::styled(
            primary_finding(session, language),
            Style::default()
                .fg(reason_color(reason))
                .add_modifier(Modifier::BOLD),
        ),
        Line::raw(""),
    ];

    if app.raw_report_expanded {
        lines.push(theme::section_heading(app.t("tui.numbers"), width));
        let lw = theme::aligned_label_width(
            &[
                app.t("tui.health_3"),
                app.t("tui.context_2"),
                app.t("tui.ui.cache_hit"),
            ],
            12,
        );
        lines.push(theme::bar_row(
            app.t("tui.health_3"),
            lw,
            (f64::from(session.health) / 100.0).clamp(0.0, 1.0),
            bar_w,
            health_color(session.health),
            format!("{}/100", session.health),
            Some(format!(
                "{} {}  ·  {} {}",
                app.t("tui.cost_4"),
                format_compact_cost(session.metrics.cost_estimated),
                app.t("tui.time_2"),
                format_duration(session.metrics.duration_sec),
            )),
        ));
        lines.push(theme::bar_row(
            app.t("tui.context_2"),
            lw,
            (context.utilization_pct / 100.0).clamp(0.0, 1.0),
            bar_w,
            risk_color(&context.risk_level),
            format_context_pct(context.utilization_pct),
            Some(i18n::risk_label(&context.risk_level, language).to_string()),
        ));
        if let Some(hit) = theme::cache_hit_ratio(session) {
            lines.push(theme::bar_row(
                app.t("tui.ui.cache_hit"),
                lw,
                hit,
                bar_w,
                theme::cache_hit_color(hit),
                format!("{:.0}%", hit * 100.0),
                (session.metrics.cache_bust_events > 0).then(|| {
                    format!(
                        "{} {}",
                        session.metrics.cache_bust_events,
                        app.t("tui.ui.cache_busts")
                    )
                }),
            ));
        }
        lines.push(Line::styled(
            health_explanation(session, language),
            theme::style_subtle(),
        ));
        lines.push(Line::raw(""));
    }

    lines.push(theme::section_heading(app.t("tui.what_we_saw"), width));
    for (bullet_color, item) in styled_explorer_evidence(session, language) {
        lines.push(Line::from(vec![
            Span::styled("• ", Style::default().fg(bullet_color)),
            Span::raw(item),
        ]));
    }

    lines.push(Line::raw(""));
    lines.push(theme::section_heading(app.t("tui.what_to_do"), width));
    lines.push(Line::raw(explorer_recommendation(session, language)));

    if app.raw_report_expanded {
        let audit = session_cost_audit(session);
        lines.push(Line::raw(""));
        lines.push(theme::section_heading(
            app.t("tui.how_complete_this_is"),
            width,
        ));
        lines.push(Line::from(vec![
            Span::styled(
                i18n::capability_label(session_capability(session), language),
                theme::style_bold(),
            ),
            Span::styled(" · ", theme::style_muted()),
            Span::styled(
                i18n::inspect_reason_label(reason, language),
                Style::default().fg(reason_color(reason)),
            ),
            Span::styled(" · ", theme::style_muted()),
            Span::styled(
                i18n::pricing_status_label(&audit.pricing_status, language),
                theme::style_subtle(),
            ),
        ]));
        lines.push(Line::styled(
            format!(
                "{}: {} · {}: {} · {}: {} · {}: {}",
                text(language, "tui.tokens"),
                i18n::provenance_label(&session.metrics.provenance.tokens, language),
                text(language, "tui.time"),
                i18n::provenance_label(&session.metrics.provenance.duration, language),
                text(language, "tui.tool_results"),
                i18n::provenance_label(&session.metrics.provenance.tool_results, language),
                text(language, "tui.cost_2"),
                i18n::provenance_label(&session.metrics.provenance.cost, language)
            ),
            theme::style_muted(),
        ));
    } else {
        lines.push(Line::raw(""));
        lines.push(Line::styled(
            app.t("tui.e_full_report_y_copy_safe_summary"),
            theme::style_muted(),
        ));
    }
    lines
}

fn detail_context_lines(session: &Session, language: Language, width: u16) -> Vec<Line<'static>> {
    let value = &session.diagnostics.context_utilization;
    let risk_col = risk_color(&value.risk_level);
    let bar_w = (width as usize / 3).clamp(12, 24);
    let source_tag = if value.measurement == "measured_peak_tokens" {
        text(language, "tui.ui.measured_peak")
    } else {
        text(language, "tui.ui.estimated_source")
    };
    let window_tokens =
        (value.estimated_total + value.available_for_task).max(value.estimated_total);
    let mut lines = vec![
        theme::section_heading(text(language, "tui.context_2"), width),
        theme::bar_row(
            text(language, "tui.used"),
            10,
            (value.utilization_pct / 100.0).clamp(0.0, 1.0),
            bar_w,
            risk_col,
            format_context_pct(value.utilization_pct),
            Some(if window_tokens > 0 {
                format!(
                    "{} · {} · {source_tag}",
                    i18n::risk_label(&value.risk_level, language),
                    format_tokens(window_tokens as i64)
                )
            } else {
                format!(
                    "{} · {source_tag}",
                    i18n::risk_label(&value.risk_level, language)
                )
            }),
        ),
        Line::raw(""),
    ];
    let raw = explorer_detail_context(session, language);
    for (idx, line) in raw.lines().enumerate() {
        if idx == 0 {
            continue;
        }
        let trimmed = line.trim_start();
        if trimmed == text(language, "tui.what_s_taking_space")
            || trimmed == text(language, "tui.did_it_compact")
        {
            lines.push(theme::section_heading(trimmed, width));
        } else if let Some(rest) = trimmed.strip_prefix("• ") {
            lines.push(Line::from(vec![
                Span::styled("• ", Style::default().fg(theme::WARN)),
                Span::raw(rest.to_string()),
            ]));
        } else {
            lines.push(Line::raw(line.to_string()));
        }
    }
    lines
}

fn detail_files_lines(app: &App, session: &Session, width: u16) -> Vec<Line<'static>> {
    let language = app.language;
    let meta = app.file_meta(session);
    let modified = meta
        .modified
        .map(format_modified)
        .unwrap_or_else(|| text(language, "tui.unknown").to_string());
    let lw = theme::aligned_label_width(
        &[
            text(language, "tui.size"),
            text(language, "tui.last_changed"),
        ],
        KV_LABEL_MAX,
    );
    let bar_w = (width as usize / 4).clamp(8, 16);

    let mut lines = vec![
        theme::section_heading(text(language, "tui.session_file"), width),
        Line::styled(session.path.clone(), theme::style_subtle()),
        Line::styled(session.cwd.clone(), theme::style_muted()),
        Line::raw(""),
        theme::kv_line(
            text(language, "tui.size"),
            lw,
            format_bytes(meta.size),
            theme::style_bold(),
        ),
        theme::kv_line(
            text(language, "tui.last_changed"),
            lw,
            modified,
            theme::style_subtle(),
        ),
    ];

    if !session.diagnostics.file_inefficiencies.is_empty() {
        lines.push(Line::raw(""));
        lines.push(theme::section_heading(
            text(language, "tui.ui.file_inefficiencies"),
            width,
        ));
        for item in &session.diagnostics.file_inefficiencies {
            let kind_label = i18n::file_inefficiency_kind_label(&item.kind, language);
            let detail = if item.target.is_empty() {
                item.detail_for(language)
            } else {
                format!("{} ({}x)", item.target, item.count)
            };
            lines.push(Line::from(vec![
                Span::styled("• ", Style::default().fg(theme::WARN)),
                Span::styled(
                    format!("{kind_label} "),
                    Style::default()
                        .fg(theme::WARN)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw(detail),
            ]));
        }
    }

    lines.push(Line::raw(""));
    lines.push(theme::section_heading(
        text(language, "tui.files_it_touched"),
        width,
    ));
    let mut files = session.metrics.file_usage.iter().collect::<Vec<_>>();
    files.sort_by_key(|(_, count)| std::cmp::Reverse(**count));
    if files.is_empty() {
        lines.push(Line::styled(
            text(language, "tui.none_observed"),
            theme::style_subtle(),
        ));
    } else {
        let max_cnt = (*files[0].1).max(1) as f64;
        for (path, count) in files.iter().take(30) {
            let mut spans = vec![Span::styled(
                format!("{count:>4}  "),
                theme::style_accent_bold(),
            )];
            spans.extend(theme::bar_spans(
                **count as f64 / max_cnt,
                bar_w.min(10),
                if **count >= 5 {
                    theme::WARN
                } else {
                    theme::ACCENT
                },
            ));
            spans.push(Span::raw(format!("  {path}")));
            lines.push(Line::from(spans));
        }
    }

    lines.push(Line::raw(""));
    lines.push(theme::section_heading(
        text(language, "tui.possible_repeated_reads"),
        width,
    ));
    let repeated: Vec<_> = files
        .into_iter()
        .filter(|(_, count)| **count >= 3)
        .take(10)
        .collect();
    if repeated.is_empty() {
        lines.push(Line::styled(
            text(language, "tui.no_file_appeared_3_or_more_times"),
            theme::style_subtle(),
        ));
    } else {
        for (path, count) in repeated {
            lines.push(Line::from(vec![
                Span::styled(
                    format!("{count:>4}  "),
                    Style::default()
                        .fg(theme::WARN)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw(path.clone()),
            ]));
        }
    }
    lines.push(Line::raw(""));
    lines.push(Line::styled(
        text(language, "tui.this_count_comes_from_file_paths_in"),
        theme::style_muted(),
    ));
    lines
}

fn render_detail_sidebar(frame: &mut Frame<'_>, app: &App, session: &Session, area: Rect) {
    let audit = session_cost_audit(session);
    let context = &session.diagnostics.context_utilization;
    let bar_w = (area.width as usize / 3).clamp(8, 12);
    let mut text = vec![
        theme::section_heading(
            app.t("tui.session_at_a_glance"),
            area.width.saturating_sub(3),
        ),
        Line::raw(""),
        sidebar_field(
            app.t("tui.source"),
            display_session_source(session),
            Style::default(),
        ),
    ];
    if !session.metrics.provider.is_empty() {
        text.push(sidebar_field(
            app.t("tui.ui.provider"),
            session.metrics.provider.clone(),
            theme::style_subtle(),
        ));
    }
    text.extend([
        sidebar_field(
            app.t("tui.model"),
            session.metrics.model_used.clone(),
            Style::default(),
        ),
        theme::bar_row(
            app.t("tui.health_3"),
            9,
            (f64::from(session.health) / 100.0).clamp(0.0, 1.0),
            bar_w,
            health_color(session.health),
            session.health.to_string(),
            None,
        ),
        theme::bar_row(
            app.t("tui.context_2"),
            9,
            (context.utilization_pct / 100.0).clamp(0.0, 1.0),
            bar_w,
            risk_color(&context.risk_level),
            format!(
                "{} ({})",
                format_context_pct(context.utilization_pct),
                i18n::risk_label(&context.risk_level, app.language)
            ),
            None,
        ),
    ]);
    if let Some(hit) = theme::cache_hit_ratio(session) {
        text.push(theme::bar_row(
            app.t("tui.ui.cache_hit"),
            9,
            hit,
            bar_w,
            theme::cache_hit_color(hit),
            format!("{:.0}%", hit * 100.0),
            None,
        ));
    }
    text.extend([
        sidebar_field(
            app.t("tui.spend"),
            format_compact_cost(session.metrics.cost_estimated),
            Style::default()
                .fg(cost_color(session.metrics.cost_estimated))
                .add_modifier(Modifier::BOLD),
        ),
        sidebar_field(
            app.t("tui.time_2"),
            format_duration(session.metrics.duration_sec),
            Style::default(),
        ),
        sidebar_field(
            app.t("tui.tools"),
            format!(
                "{} / {} {}",
                session.metrics.tool_calls_fail,
                session.metrics.tool_calls_total,
                app.t("tui.failed")
            ),
            if session.metrics.tool_calls_fail > 0 {
                Style::default().fg(theme::CRIT)
            } else {
                Style::default()
            },
        ),
    ]);
    if theme::session_security_signal_count(session) > 0 {
        let secret_total = theme::session_secret_count(session);
        text.push(Line::raw(""));
        text.push(theme::section_heading(
            app.t("tui.ui.security_alerts"),
            area.width.saturating_sub(3),
        ));
        if secret_total > 0 {
            text.push(Line::styled(
                format!("⚑ {secret_total} {}", app.t("tui.ui.secrets_redacted_note")),
                Style::default()
                    .fg(theme::CRIT)
                    .add_modifier(Modifier::BOLD),
            ));
        }
        for sig in session.diagnostics.risk_signals.iter().take(2) {
            text.push(Line::styled(
                format!(
                    "• {} ({}x)",
                    i18n::risk_signal_kind_label(&sig.kind, app.language),
                    sig.count
                ),
                Style::default().fg(theme::CRIT),
            ));
        }
    }
    text.extend([
        Line::raw(""),
        theme::section_heading(app.t("tui.data_quality"), area.width.saturating_sub(3)),
        Line::raw(i18n::capability_label(audit.capability, app.language)),
        Line::styled(
            i18n::pricing_status_label(&audit.pricing_status, app.language),
            theme::style_subtle(),
        ),
        Line::styled(
            format!(
                "{}: {}",
                app.t("tui.tokens_2"),
                i18n::provenance_label(&session.metrics.provenance.tokens, app.language)
            ),
            theme::style_muted(),
        ),
        Line::styled(
            format!(
                "{}: {}",
                app.t("tui.time_2"),
                i18n::provenance_label(&session.metrics.provenance.duration, app.language)
            ),
            theme::style_muted(),
        ),
        Line::styled(
            format!(
                "{}: {}",
                app.t("tui.tool_results_2"),
                i18n::provenance_label(&session.metrics.provenance.tool_results, app.language)
            ),
            theme::style_muted(),
        ),
        Line::raw(""),
        theme::section_heading(app.t("tui.workspace"), area.width.saturating_sub(3)),
        Line::styled(
            if session.cwd.is_empty() {
                resolve_project(session).root
            } else {
                session.cwd.clone()
            },
            theme::style_subtle(),
        ),
        Line::raw(""),
        theme::section_heading(app.t("tui.session_file"), area.width.saturating_sub(3)),
        Line::styled(session.path.clone(), theme::style_subtle()),
    ]);
    frame.render_widget(
        Paragraph::new(text)
            .block(left_rule().padding(ratatui::widgets::Padding::left(2)))
            .wrap(Wrap { trim: false }),
        area,
    );
}

fn render_explorer_footer(frame: &mut Frame<'_>, app: &App, area: Rect) {
    if app.notice.is_some() && area.height >= 3 {
        app.motion
            .notice_row
            .set(Some(Rect::new(area.x, area.y + 2, area.width, 1)));
    }
    let text = if app.compare_open {
        app.t("tui.scroll_esc_back_space_clear_comparison_help")
            .to_string()
    } else if app.mode == InputMode::Search {
        format!(
            "/ {}   {}/{}",
            app.input,
            app.filtered.len(),
            app.sessions.len()
        )
    } else if app.explorer_detail.is_some() {
        app.t("tui.help_esc_back_section_scroll_e_full").to_string()
    } else {
        app.t("tui.help_search_f_filter_v_views_enter").to_string()
    };
    frame.render_widget(
        Paragraph::new(vec![
            key_hint_line(&text, app.mode == InputMode::Search, area.width),
            Line::styled(
                short(
                    app.notice
                        .as_ref()
                        .map(|(message, _)| message.as_str())
                        .unwrap_or(&app.status),
                    area.width as usize,
                ),
                Style::default().fg(
                    if app
                        .notice
                        .as_ref()
                        .is_some_and(|(_, expiry)| expiry.is_none())
                    {
                        Color::Red
                    } else {
                        Color::Cyan
                    },
                ),
            ),
        ])
        .block(top_rule()),
        area,
    );
}

fn render_explorer_overlay(frame: &mut Frame<'_>, app: &App, area: Rect) {
    if app.explorer_overlay == ExplorerOverlay::None {
        return;
    }
    let buffer = frame.buffer_mut();
    let partial = app.motion.backdrop_partial();
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            if let Some(cell) = buffer.cell_mut((x, y)) {
                if partial {
                    cell.modifier.insert(Modifier::DIM);
                } else {
                    cell.set_style(Style::default().fg(Color::DarkGray).bg(Color::Reset));
                }
            }
        }
    }
    let rect = centered_rect(
        area,
        78.min(area.width.saturating_sub(4)),
        // Content rows + 2 border rows, so overlays never carry empty tails.
        match app.explorer_overlay {
            ExplorerOverlay::ViewPicker => VIEW_CHOICES.len() as u16 + 6,
            ExplorerOverlay::Filter => 13,
            ExplorerOverlay::Command => app.command_choices().len().max(1) as u16 + 6,
            ExplorerOverlay::ProjectPicker | ExplorerOverlay::SourcePicker => 20,
            ExplorerOverlay::Help => 13,
            ExplorerOverlay::None => 0,
        }
        .min(area.height.saturating_sub(4)),
    );
    let rect = app.motion.overlay_rect(rect);
    // A double-width glyph starting one column left of the overlay would swallow its border.
    let guard = Rect::new(
        rect.x.saturating_sub(1),
        rect.y,
        rect.width + u16::from(rect.x > 0) + 1,
        rect.height,
    )
    .intersection(area);
    frame.render_widget(Clear, guard);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(Style::default().fg(Color::Cyan))
        .padding(ratatui::widgets::Padding::horizontal(1));
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    match app.explorer_overlay {
        ExplorerOverlay::ViewPicker => render_view_picker(frame, app, inner),
        ExplorerOverlay::Filter => render_filter_overlay(frame, app, inner),
        ExplorerOverlay::Command => render_command_overlay(frame, app, inner),
        ExplorerOverlay::Help => render_help_overlay(frame, app, inner),
        ExplorerOverlay::ProjectPicker | ExplorerOverlay::SourcePicker => {
            let choices = app.filter_choices();
            let visible = inner.height.saturating_sub(3) as usize;
            let start = app
                .overlay_selected
                .saturating_sub(visible.saturating_sub(1));
            let mut lines = vec![Line::raw(format!("/ {}▏", app.input))];
            for (index, (id, label)) in choices.iter().enumerate().skip(start).take(visible) {
                lines.push(overlay_row(index == app.overlay_selected, label, id));
            }
            if choices.is_empty() {
                lines.push(Line::raw(app.t("tui.no_matches")));
            }
            lines.push(Line::raw(app.t("tui.select_enter_apply_esc_back")));
            frame.render_widget(Paragraph::new(lines), inner);
        }
        ExplorerOverlay::None => {}
    }
    app.motion.apply_overlay(frame.buffer_mut(), rect);
}

fn render_view_picker(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let mut lines = vec![
        theme::section_heading(app.t("tui.switch_view"), area.width),
        Line::raw(""),
    ];
    for (index, view) in VIEW_CHOICES.iter().enumerate() {
        let active_dot = if *view == app.explorer_view {
            "● "
        } else {
            "  "
        };
        let label = format!(
            "[{}] {active_dot}{}",
            index + 1,
            i18n::explorer_view_label(*view, app.language)
        );
        lines.push(overlay_row_width(
            index == app.overlay_selected,
            &label,
            i18n::explorer_view_description(*view, app.language),
            24,
        ));
    }
    lines.push(Line::raw(""));
    lines.push(Line::styled(
        app.t("tui.select_enter_open_esc_close"),
        theme::style_subtle(),
    ));
    frame.render_widget(Paragraph::new(lines), area);
}

fn render_filter_overlay(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let any = app.t("tui.any");
    let rows = [
        (
            app.t("tui.health_3"),
            if app.health_filter.is_empty() {
                (any.to_string(), false)
            } else {
                (app.health_filter.clone(), true)
            },
        ),
        (
            app.t("tui.source"),
            if app.source_filter.is_empty() {
                (any.to_string(), false)
            } else {
                (app.source_filter.clone(), true)
            },
        ),
        (
            app.t("tui.project"),
            if active_project_filter_label(app).is_empty() {
                (any.to_string(), false)
            } else {
                (active_project_filter_label(app), true)
            },
        ),
        (
            app.t("tui.when"),
            (
                range_label(app.range_filter, app.language).to_string(),
                app.range_filter != TimeRange::All,
            ),
        ),
        (
            app.t("tui.context_risk"),
            if app.issue_filter == "context" {
                (app.t("tui.warning_and_critical").to_string(), true)
            } else {
                (any.to_string(), false)
            },
        ),
        (
            app.t("tui.reset_all"),
            (active_filter_summary(app, app.language), app.has_filters()),
        ),
    ];
    let mut lines = vec![
        theme::section_heading(app.t("tui.filter_sessions"), area.width),
        Line::raw(""),
    ];
    for (index, (label, (value, active))) in rows.iter().enumerate() {
        let selected = index == app.overlay_selected;
        if selected {
            lines.push(overlay_row(true, label, value));
        } else {
            let val_style = if *active {
                Style::default()
                    .fg(theme::WARN)
                    .add_modifier(Modifier::BOLD)
            } else {
                theme::style_muted()
            };
            lines.push(Line::from(vec![
                Span::raw(format!("  {}", pad_display_width(label, 20))),
                Span::styled(format!("  {value} "), val_style),
            ]));
        }
    }
    lines.push(Line::raw(""));
    lines.push(Line::from(vec![
        Span::styled(app.filtered.len().to_string(), theme::style_accent_bold()),
        Span::styled(
            format!(" {}", app.t("tui.matching_sessions")),
            theme::style_subtle(),
        ),
    ]));
    lines.push(Line::styled(
        app.t("tui.field_enter_change_x_clear_esc_close"),
        theme::style_muted(),
    ));
    frame.render_widget(Paragraph::new(lines), area);
}

fn render_command_overlay(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let mut lines = vec![
        Line::from(vec![
            Span::styled("> ", theme::style_accent_bold()),
            Span::styled(format!("{}▏", app.input), theme::style_bold()),
        ]),
        Line::raw(""),
    ];
    let choices = app.command_choices();
    for (index, (label, _)) in choices.iter().enumerate() {
        lines.push(overlay_row_width(
            index == app.overlay_selected,
            label,
            "",
            area.width.saturating_sub(4) as usize,
        ));
    }
    if choices.is_empty() {
        lines.push(Line::styled(app.t("tui.no_matches"), theme::style_muted()));
    }
    lines.push(Line::raw(""));
    lines.push(Line::styled(
        app.t("tui.select_enter_run_esc_close"),
        theme::style_subtle(),
    ));
    frame.render_widget(Paragraph::new(lines), area);
}

fn render_help_overlay(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let row = |pairs: &[(&str, &str)]| {
        let mut spans = Vec::new();
        for (key, label) in pairs {
            spans.push(Span::styled(
                format!("{:>9} ", key),
                Style::default()
                    .fg(theme::WARN)
                    .add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::raw(pad_display_width(label, 23)));
        }
        Line::from(spans)
    };
    let mut lines = vec![
        theme::section_heading(app.t("tui.keys"), area.width),
        Line::raw(""),
    ];
    if app.explorer_detail.is_some() {
        lines.push(row(&[
            ("j/k", app.t("tui.prev_next_session")),
            ("1-4/Tab", app.t("tui.ui.switch_tabs")),
        ]));
        lines.push(row(&[
            ("←/→", app.t("tui.sections")),
            ("↑/↓", app.t("tui.scroll")),
        ]));
        lines.push(row(&[
            ("e", app.t("tui.full_report")),
            ("y", app.t("tui.copy_safe_summary")),
        ]));
        lines.push(row(&[
            ("g/Home", app.t("tui.ui.jump_top_bottom")),
            ("L", app.t("tui.language")),
        ]));
    } else {
        lines.push(row(&[
            ("↑/↓/j/k", app.t("tui.select")),
            ("Enter", app.t("tui.open")),
        ]));
        lines.push(row(&[
            ("1-8/Tab", app.t("tui.ui.switch_views_hint")),
            ("g/G", app.t("tui.ui.jump_top_bottom")),
        ]));
        lines.push(row(&[
            ("PgDn/J/K", app.t("tui.ui.scroll_preview")),
            ("Space/d", app.t("tui.compare")),
        ]));
        lines.push(row(&[
            ("D", app.t("tui.previous_run")),
            ("l", app.t("tui.language")),
        ]));
    }
    lines.push(Line::raw(""));
    lines.push(row(&[
        ("/", app.t("tui.search_2")),
        ("f", app.t("tui.filter_2")),
    ]));
    lines.push(row(&[
        ("v", app.t("tui.views")),
        ("Ctrl+K", app.t("tui.commands")),
    ]));
    lines.push(row(&[
        ("R", app.t("tui.time_range")),
        ("r", app.t("tui.reload")),
    ]));
    lines.push(row(&[
        ("Esc", app.t("tui.back_close")),
        ("q", app.t("tui.quit")),
    ]));
    frame.render_widget(Paragraph::new(lines), area);
}

// Deliberately exclude titles, paths, arguments and log excerpts from clipboard output.
fn share_summary(session: &Session) -> String {
    format!("AgentTrace\nHealth: {}\nEstimated cost: ${:.4}\nDuration: {:.1}s\nTool failures: {}\nAnomalies: {}\n", session.health, session.metrics.cost_estimated, session.metrics.duration_sec, session.metrics.tool_calls_fail, session.anomalies.len())
}

fn copy_summary(summary: &str) -> anyhow::Result<()> {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let (program, args): (&str, &[&str]) = if cfg!(target_os = "macos") {
        ("pbcopy", &[])
    } else if cfg!(target_os = "windows") {
        ("clip.exe", &[])
    } else if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        ("wl-copy", &[])
    } else {
        ("xclip", &["-selection", "clipboard"])
    };
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let result = child
        .stdin
        .take()
        .ok_or_else(|| anyhow::anyhow!("clipboard input unavailable"))?
        .write_all(summary.as_bytes());
    let status = child.wait()?;
    result?;
    anyhow::ensure!(status.success(), "{program} exited with {status}");
    Ok(())
}

const ROW_VALUE_WIDTH: usize = 12;

#[derive(Debug, Clone, Default)]
pub(super) struct ProjectTotals {
    label: String,
    root: String,
    count: usize,
    cost: f64,
}

fn explorer_row_spans(
    app: &App,
    session: &Session,
    selected: bool,
    focused: bool,
    pinned: bool,
    width: u16,
    project_totals: Option<&std::collections::HashMap<String, ProjectTotals>>,
) -> Vec<Span<'static>> {
    let name_width = (width as usize)
        .saturating_sub(ROW_VALUE_WIDTH + 12)
        .max(10);
    let muted = theme::style_muted();
    let sel_bg = if focused { theme::ACCENT } else { theme::MUTED };
    let sel_style = Style::default()
        .fg(Color::Black)
        .bg(sel_bg)
        .add_modifier(Modifier::BOLD);
    let marker_span = if selected {
        Span::styled(if pinned { "◆ " } else { "▌ " }, sel_style)
    } else if pinned {
        Span::styled("◆ ", theme::style_accent_bold())
    } else {
        Span::raw("  ")
    };
    // 选中行保留健康度语义色彩徽章，同时维持与 motion.rs wipe_selection 一致的高亮条
    let health_span = if selected {
        Span::styled(
            format!("{:>4} ", session.health),
            Style::default()
                .fg(Color::Black)
                .bg(health_color(session.health))
                .add_modifier(Modifier::BOLD),
        )
    } else {
        Span::styled(
            format!("{:>4} ", session.health),
            Style::default()
                .fg(health_color(session.health))
                .add_modifier(Modifier::BOLD),
        )
    };

    if app.explorer_view == ExplorerView::Projects {
        let totals = project_totals
            .and_then(|totals| totals.get(&resolve_project(session).id))
            .cloned()
            .unwrap_or_default();
        let (count, cost) = (totals.count, totals.cost);
        let runs = format!("{count} {}", app.t("tui.runs"));
        let label_text = pad_display_width(&totals.label, name_width.saturating_sub(10).max(8));
        let runs_text = format!("{}  ", pad_left_display_width(&runs, 8));
        let cost_text = pad_display_width(&format_compact_cost(cost), ROW_VALUE_WIDTH);
        return if selected {
            vec![
                marker_span,
                Span::styled(label_text, sel_style),
                Span::styled(runs_text, sel_style),
                Span::styled(cost_text, sel_style),
                health_span,
            ]
        } else {
            vec![
                marker_span,
                Span::styled(label_text, theme::style_bold()),
                Span::styled(runs_text, muted),
                Span::styled(cost_text, Style::default().fg(cost_color(cost))),
                health_span,
            ]
        };
    }

    let (value, value_style) = match app.explorer_view {
        ExplorerView::Attention => {
            let reason = inspect_reason(session);
            (
                i18n::inspect_reason_label(reason, app.language).to_string(),
                Style::default().fg(reason_color(reason)),
            )
        }
        ExplorerView::Context => {
            let context = &session.diagnostics.context_utilization;
            (
                format_context_pct(context.utilization_pct),
                Style::default().fg(risk_color(&context.risk_level)),
            )
        }
        ExplorerView::Storage => (format_bytes(app.file_meta(session).size), muted),
        ExplorerView::Cost => (
            format_compact_cost(session.metrics.cost_estimated),
            Style::default().fg(cost_color(session.metrics.cost_estimated)),
        ),
        ExplorerView::Tools => (
            format!(
                "{} {}",
                session.metrics.tool_calls_fail,
                app.t("tui.failed_2")
            ),
            if session.metrics.tool_calls_fail > 0 {
                Style::default().fg(theme::CRIT)
            } else {
                muted
            },
        ),
        ExplorerView::Recent | ExplorerView::All => (display_session_source(session), muted),
        ExplorerView::Projects => unreachable!(),
    };
    let name_text = pad_display_width(&session.name, name_width);
    let value_text = pad_display_width(&value, ROW_VALUE_WIDTH);
    if selected {
        vec![
            marker_span,
            Span::styled(name_text, sel_style),
            Span::styled("  ", sel_style),
            Span::styled(value_text, sel_style),
            health_span,
        ]
    } else {
        vec![
            marker_span,
            Span::raw(name_text),
            Span::raw("  "),
            Span::styled(value_text, value_style),
            health_span,
        ]
    }
}

// Footer hints are "key label" pairs separated by two spaces; keys render bold cyan.
fn key_hint_line(text: &str, raw: bool, width: u16) -> Line<'static> {
    if raw {
        return Line::raw(text.to_string());
    }
    let mut spans = Vec::new();
    let mut used = 0;
    for (index, hint) in text
        .split("  ")
        .filter(|hint| !hint.trim().is_empty())
        .enumerate()
    {
        let hint = hint.trim();
        let separator = if index > 0 { 5 } else { 0 };
        let hint_width = unicode_width::UnicodeWidthStr::width(hint);
        if used + separator + hint_width > width as usize {
            break;
        }
        used += separator + hint_width;
        if index > 0 {
            spans.push(Span::styled("  ·  ", Style::default().fg(Color::DarkGray)));
        }
        match hint.split_once(' ') {
            Some((key, label)) => {
                spans.push(Span::styled(
                    key.to_string(),
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                ));
                spans.push(Span::styled(
                    format!(" {label}"),
                    Style::default().fg(Color::Gray),
                ));
            }
            None => spans.push(Span::raw(hint.to_string())),
        }
    }
    Line::from(spans)
}

/// Widest label column `kv_block` aligns to; a longer label keeps two spaces
/// instead of pushing every value right (and into a wrap) in narrow panes.
const KV_LABEL_MAX: usize = 14;

/// Aligns `label  value` rows on the widest label's display width, so blocks
/// line up in every language (CJK labels are twice as wide per character).
fn kv_block(rows: &[(&str, String)]) -> String {
    let width = rows
        .iter()
        .map(|(label, _)| unicode_width::UnicodeWidthStr::width(*label))
        .filter(|width| *width <= KV_LABEL_MAX)
        .max()
        .unwrap_or(0);
    rows.iter()
        .map(|(label, value)| {
            if unicode_width::UnicodeWidthStr::width(*label) > width {
                format!("{label}  {value}")
            } else {
                format!("{}  {value}", pad_display_width(label, width))
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Human-readable local time for file metadata.
fn format_modified(time: std::time::SystemTime) -> String {
    chrono::DateTime::<chrono::Local>::from(time)
        .format("%Y-%m-%d %H:%M")
        .to_string()
}

fn sidebar_field(label: &str, value: String, style: Style) -> Line<'static> {
    Line::from(vec![
        Span::styled(pad_display_width(label, 9), theme::style_muted()),
        Span::styled(value, style),
    ])
}

fn reason_color(reason: &str) -> Color {
    match reason {
        "critical" | "failures" => theme::CRIT,
        "anomaly" | "loops" => theme::WARN,
        "cost" => theme::COST_HIGH,
        "latency" => theme::LATENCY,
        _ => theme::MUTED,
    }
}

fn cost_color(cost: f64) -> Color {
    if cost >= 50.0 {
        theme::CRIT
    } else if cost >= 10.0 {
        theme::WARN
    } else if cost >= 1.0 {
        Color::White
    } else {
        theme::MUTED
    }
}

fn render_timeline_table(frame: &mut Frame<'_>, app: &App, session: &Session, area: Rect) {
    if session.diagnostics.steps.is_empty() {
        frame.render_widget(
            Paragraph::new(detail_timeline_empty(session, app.language))
                .scroll((app.scroll, 0))
                .wrap(Wrap { trim: false }),
            area,
        );
        return;
    }

    let compact = area.width < 90;
    let time_width = 14;
    let kind_width = if compact { 10 } else { 14 };
    let status_width = if compact { 10 } else { 14 };
    let fixed = time_width + kind_width + status_width + 12;
    let name_width = area.width.saturating_sub(fixed).max(18) as usize;
    let constraints = if compact {
        vec![
            Constraint::Length(kind_width),
            Constraint::Min(18),
            Constraint::Length(8),
            Constraint::Length(status_width),
        ]
    } else {
        vec![
            Constraint::Length(time_width),
            Constraint::Length(kind_width),
            Constraint::Min(18),
            Constraint::Length(8),
            Constraint::Length(status_width),
        ]
    };
    let steps = &session.diagnostics.steps;
    let visible_rows = area.height.saturating_sub(4) as usize;
    let start = (app.scroll as usize).min(steps.len());
    let mut previous_day = start
        .checked_sub(1)
        .and_then(|index| step_local_time(&steps[index].started_at))
        .map(|time| time.date_naive());
    let rows = steps
        .iter()
        .skip(start)
        .take(visible_rows)
        .map(|step| {
            let name = short(&step.name, name_width);
            let status = Cell::from(format!(
                "{} {}",
                step_status_icon(&step.status),
                localized_step_status(&step.status, app.language)
            ))
            .style(step_status_style(&step.status));
            let kind = localized_step_kind(&step.kind, app.language);
            let duration = Cell::from(format_duration(step.duration_sec))
                .style(Style::default().fg(theme::duration_color(step.duration_sec)));
            if compact {
                Row::new(vec![
                    Cell::from(kind).style(theme::style_subtle()),
                    Cell::from(name),
                    duration,
                    status,
                ])
            } else {
                let started = match step_local_time(&step.started_at) {
                    Some(time) => {
                        let day = time.date_naive();
                        let label = if previous_day == Some(day) {
                            time.format("%H:%M:%S").to_string()
                        } else {
                            time.format("%m-%d %H:%M:%S").to_string()
                        };
                        previous_day = Some(day);
                        label
                    }
                    None => short(&step.started_at, time_width as usize),
                };
                Row::new(vec![
                    Cell::from(started).style(theme::style_muted()),
                    Cell::from(kind).style(theme::style_subtle()),
                    Cell::from(name),
                    duration,
                    status,
                ])
            }
        })
        .collect::<Vec<_>>();
    let header = if compact {
        Row::new(vec![
            app.t("tui.type"),
            app.t("tui.step"),
            app.t("tui.time_2"),
            app.t("tui.result"),
        ])
    } else {
        Row::new(vec![
            app.t("tui.started"),
            app.t("tui.type"),
            app.t("tui.step"),
            app.t("tui.time_2"),
            app.t("tui.result"),
        ])
    }
    .style(theme::style_accent_bold())
    .bottom_margin(1);
    let end = (start + rows.len()).min(steps.len());
    let range_suffix = if steps.len() > visible_rows && !rows.is_empty() {
        format!(" · {}–{}/{}", start + 1, end, steps.len())
    } else {
        String::new()
    };
    let title = format!(
        "▎ {} · {} {}{range_suffix}",
        app.t("tui.what_happened"),
        steps.len(),
        app.t("tui.steps")
    );
    frame.render_widget(
        Table::new(rows, constraints)
            .header(header)
            .column_spacing(2)
            .block(Block::default().title(Line::styled(title, theme::style_accent_bold()))),
        area,
    );
}

fn step_local_time(value: &str) -> Option<chrono::DateTime<chrono::Local>> {
    chrono::DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|time| time.with_timezone(&chrono::Local))
}

fn step_status_icon(status: &str) -> &'static str {
    match status {
        "error" | "failed" | "fail" => "✗",
        "ok" | "success" => "✓",
        "missing" => "○",
        "truncated" => "…",
        _ => "·",
    }
}

fn step_status_style(status: &str) -> Style {
    match status {
        "error" | "failed" | "fail" => Style::default()
            .fg(theme::CRIT)
            .add_modifier(Modifier::BOLD),
        "ok" | "success" => Style::default().fg(theme::OK),
        "missing" | "truncated" => Style::default().fg(theme::WARN),
        _ => theme::style_muted(),
    }
}

pub(super) fn detail_timeline_empty(session: &Session, language: Language) -> String {
    let mut lines = vec![
        text(language, "tui.what_happened").to_string(),
        String::new(),
        text(language, "tui.this_session_didn_t_record_a_step").to_string(),
    ];
    for anomaly in &session.anomalies {
        lines.push(format!(
            "• [{}] {}",
            localized_level(&anomaly.severity, language),
            anomaly.detail_for(language)
        ));
    }
    lines.push(String::new());
    lines.push(text(language, "tui.we_didn_t_see_a_compaction_event").to_string());
    lines.join("\n")
}

pub(super) fn explorer_detail_context(session: &Session, language: Language) -> String {
    let value = &session.diagnostics.context_utilization;
    let params = session
        .diagnostics
        .large_params
        .iter()
        .take(10)
        .map(|item| format!("• {}", item.tool_name))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "{}\n\n{}\n\n{}\n{}\n\n{}\n{}\n\n{}",
        text(language, "tui.context_2"),
        kv_block(&[
            (
                text(language, "tui.estimated_total"),
                format_tokens(value.estimated_total as i64)
            ),
            (
                text(language, "tui.conversation_history"),
                format_tokens(value.conversation_history as i64)
            ),
            (
                text(language, "tui.system_prompt"),
                format_tokens(value.system_prompt as i64)
            ),
            (
                text(language, "tui.tool_definitions"),
                format_tokens(value.tool_definitions as i64)
            ),
            (
                text(language, "tui.room_left"),
                format_tokens(value.available_for_task as i64)
            ),
            (
                text(language, "tui.used"),
                format_context_pct(value.utilization_pct)
            ),
            (
                text(language, "tui.risk"),
                i18n::risk_label(&value.risk_level, language).to_string()
            ),
        ]),
        text(language, "tui.what_s_taking_space"),
        if params.is_empty() {
            text(language, "tui.none_observed").to_string()
        } else {
            params
        },
        text(language, "tui.did_it_compact"),
        text(language, "tui.we_didn_t_see_a_compaction_event",),
        value.suggestion_for(language)
    )
}

fn health_explanation(session: &Session, language: Language) -> String {
    let mut parts = Vec::new();
    if session.metrics.tool_calls_fail > 0 {
        parts.push(format!(
            "{} {}",
            session.metrics.tool_calls_fail,
            text(language, "tui.tool_failures")
        ));
    }
    if matches!(
        session.diagnostics.context_utilization.risk_level.as_str(),
        "warning" | "critical"
    ) {
        parts.push(format!(
            "{} {}",
            text(language, "tui.context"),
            format_context_pct(session.diagnostics.context_utilization.utilization_pct)
        ));
    }
    if session.diagnostics.loop_cost.loop_groups > 0 {
        parts.push(format!(
            "{} {}",
            session.diagnostics.loop_cost.loop_groups,
            text(language, "tui.repeat_loops_2")
        ));
    }
    if !session.anomalies.is_empty() {
        parts.push(format!(
            "{} {}",
            session.anomalies.len(),
            text(language, "tui.unusual_signals")
        ));
    }
    if parts.is_empty() {
        text(language, "tui.health_no_clear_penalty_found").to_string()
    } else {
        format!(
            "{}: {}",
            text(language, "tui.health_is_affected_by"),
            parts.join(", ")
        )
    }
}

fn primary_finding(session: &Session, language: Language) -> String {
    match inspect_reason(session) {
        "critical" => format!(
            "{} ({})",
            text(language, "tui.this_session_looks_unhealthy"),
            session.health
        ),
        "anomaly" => session
            .anomalies
            .first()
            .map(|anomaly| anomaly.detail_for(language))
            .unwrap_or_else(|| text(language, "tui.something_unusual_showed_up").to_string()),
        "failures" => format!(
            "{}: {}",
            text(language, "tui.tools_failed"),
            session.metrics.tool_calls_fail
        ),
        "context" => format!(
            "{} ({})",
            text(language, "tui.context_is_nearly_full"),
            format_context_pct(session.diagnostics.context_utilization.utilization_pct)
        ),
        "loops" => format!(
            "{}: {}",
            text(language, "tui.repeated_tool_loop"),
            session.diagnostics.loop_cost.loop_groups
        ),
        "latency" => format!(
            "{} {}",
            text(language, "tui.this_run_was_slow"),
            format_duration(session.metrics.duration_sec)
        ),
        "cost" => format!(
            "{} {}",
            text(language, "tui.this_was_the_most_expensive_session"),
            format_compact_cost(session.metrics.cost_estimated)
        ),
        "warning" => text(language, "tui.this_session_needs_a_closer_look").to_string(),
        _ => text(language, "tui.nothing_urgent_jumped_out").to_string(),
    }
}

fn styled_explorer_evidence(session: &Session, language: Language) -> Vec<(Color, String)> {
    let mut evidence = Vec::new();
    let context = &session.diagnostics.context_utilization;
    let secrets = theme::session_secret_count(session);
    if secrets > 0 {
        evidence.push((
            theme::CRIT,
            format!(
                "{secrets} {}",
                text(language, "tui.ui.secrets_redacted_note")
            ),
        ));
    }
    if session.metrics.tool_calls_fail > 0 {
        let rate = session.metrics.tool_calls_fail as f64
            / session.metrics.tool_calls_total.max(1) as f64
            * 100.0;
        evidence.push((
            theme::CRIT,
            format!(
                "{} / {} {} ({rate:.0}%)",
                session.metrics.tool_calls_fail,
                session.metrics.tool_calls_total,
                text(language, "tui.tool_calls_failed")
            ),
        ));
    }
    if context.utilization_pct > 0.0 && context.risk_level != "good" {
        evidence.push((
            risk_color(&context.risk_level),
            format!(
                "{} {} ({})",
                text(language, "tui.context_2"),
                format_context_pct(context.utilization_pct),
                i18n::risk_label(&context.risk_level, language)
            ),
        ));
    }
    if session.diagnostics.loop_cost.loop_groups > 0 {
        evidence.push((
            theme::WARN,
            format!(
                "{} {}",
                session.diagnostics.loop_cost.loop_groups,
                text(language, "tui.repeat_loops_2")
            ),
        ));
    }
    if !session.diagnostics.alternating_loops.is_empty() {
        evidence.push((
            theme::WARN,
            format!(
                "{} {}",
                session.diagnostics.alternating_loops.len(),
                text(language, "tui.ui.alternating_loops")
            ),
        ));
    }
    if session.metrics.cache_bust_events > 0 {
        evidence.push((
            theme::WARN,
            format!(
                "{} {} ({})",
                session.metrics.cache_bust_events,
                text(language, "tui.ui.cache_busts"),
                format_compact_cost(session.metrics.cache_bust_cost)
            ),
        ));
    }
    if let Some(first_ineff) = session.diagnostics.file_inefficiencies.first() {
        evidence.push((theme::WARN, first_ineff.detail_for(language)));
    }
    for anomaly in session
        .anomalies
        .iter()
        .filter(|anomaly| anomaly.kind != "tool_failures")
        .take(3)
    {
        let col = if anomaly.severity == "high" || anomaly.severity == "critical" {
            theme::CRIT
        } else {
            theme::WARN
        };
        evidence.push((col, anomaly.detail_for(language)));
    }
    if evidence.is_empty() {
        evidence.push((
            theme::MUTED,
            text(language, "tui.there_s_not_much_extra_detail_for").to_string(),
        ));
    }
    evidence
}

// Context size is a rough character-based estimate, shown as a floor rather than a precise overflow.
pub(super) fn format_context_pct(pct: f64) -> String {
    if pct > 100.0 {
        ">100%".to_string()
    } else {
        format!("{pct:.0}%")
    }
}

fn explorer_recommendation(session: &Session, language: Language) -> String {
    let context = &session.diagnostics.context_utilization;
    match inspect_reason(session) {
        "loops" => {
            return text(language, "tui.the_agent_repeated_the_same_call_check").to_string();
        }
        "cost" => {
            return text(language, "tui.check_the_spend_view_to_see_which").to_string();
        }
        "latency" => {
            return text(language, "tui.look_for_the_longest_gaps_in_what").to_string();
        }
        _ => {}
    }
    if session.metrics.tool_calls_fail > 0 {
        return text(language, "tui.check_the_failed_tool_calls_before_trying").to_string();
    }
    if !context.suggestion.trim().is_empty() && context.risk_level != "good" {
        return context.suggestion_for(language);
    }
    text(language, "tui.open_what_happened_and_check_the_recorded").to_string()
}

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct FileMeta {
    size: u64,
    modified: Option<std::time::SystemTime>,
}

impl App {
    /// Session file size and mtime, read once per path and reused by Storage
    /// rows, the preview, Files details and Storage sorting. Animation frames
    /// redraw these panes many times per second, so they must not stat the
    /// filesystem; the cache is cleared whenever sessions reload.
    pub(super) fn file_meta(&self, session: &Session) -> FileMeta {
        if let Some(meta) = self.file_meta_cache.borrow().get(&session.path) {
            return *meta;
        }
        let meta = fs::metadata(&session.path)
            .map(|value| FileMeta {
                size: value.len(),
                modified: value.modified().ok(),
            })
            .unwrap_or_default();
        self.file_meta_cache
            .borrow_mut()
            .insert(session.path.clone(), meta);
        meta
    }
}

fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let value = bytes as f64;
    if value >= GB {
        format!("{:.1} GB", value / GB)
    } else if value >= MB {
        format!("{:.1} MB", value / MB)
    } else if value >= KB {
        format!("{:.1} KB", value / KB)
    } else {
        format!("{bytes} B")
    }
}

fn risk_color(risk: &str) -> Color {
    match risk {
        "critical" => theme::CRIT,
        "warning" => theme::WARN,
        _ => theme::ACCENT,
    }
}

fn overlay_row(selected: bool, label: &str, description: &str) -> Line<'static> {
    overlay_row_width(selected, label, description, 20)
}

fn overlay_row_width(
    selected: bool,
    label: &str,
    description: &str,
    label_width: usize,
) -> Line<'static> {
    let (label_style, description_style) = if selected {
        (
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
            Style::default().fg(Color::Black).bg(Color::Cyan),
        )
    } else {
        (Style::default(), Style::default().fg(Color::DarkGray))
    };
    Line::from(vec![
        Span::styled(
            format!(
                "{} {}",
                if selected { "›" } else { " " },
                pad_display_width(label, label_width)
            ),
            label_style,
        ),
        Span::styled(format!("  {description} "), description_style),
    ])
}

fn centered_rect(area: Rect, width: u16, height: u16) -> Rect {
    Rect::new(
        area.x + area.width.saturating_sub(width) / 2,
        area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    )
}

fn bottom_rule() -> Block<'static> {
    Block::default()
        .borders(Borders::BOTTOM)
        .border_style(Style::default().fg(Color::DarkGray))
}

fn top_rule() -> Block<'static> {
    Block::default()
        .borders(Borders::TOP)
        .border_style(Style::default().fg(Color::DarkGray))
}

fn right_rule() -> Block<'static> {
    Block::default()
        .borders(Borders::RIGHT)
        .border_style(Style::default().fg(Color::DarkGray))
}

fn left_rule() -> Block<'static> {
    Block::default()
        .borders(Borders::LEFT)
        .border_style(Style::default().fg(Color::DarkGray))
}

#[cfg(test)]
mod interaction_tests {
    use super::*;

    #[test]
    fn initial_progress_remains_visible_after_first_batch() {
        use ratatui::{backend::TestBackend, Terminal};
        let mut app = App::new(agenttrace_core::demo_sessions().unwrap(), "demo", None);
        let (_tx, rx) = mpsc::channel();
        app.pending_load = Some(rx);
        app.load_state.showing_cached = false;
        app.load_state.discovered = 20;
        app.load_state.processed = 8;
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| render_explorer(frame, &mut app))
            .unwrap();
        assert!(format!("{:?}", terminal.backend().buffer()).contains("8/20 · 40%"));
        app.load_state.processed = 20;
        terminal
            .draw(|frame| render_explorer(frame, &mut app))
            .unwrap();
        assert!(format!("{:?}", terminal.backend().buffer()).contains("loading databases"));
    }

    #[test]
    fn notices_expire_without_busy_polling_and_filters_fit_narrow_header() {
        use ratatui::{backend::TestBackend, Terminal};
        let mut app = App::new(agenttrace_core::demo_sessions().unwrap(), "demo", None);
        app.notice = Some((
            "Copied".into(),
            Some(Instant::now() + Duration::from_secs(2)),
        ));
        assert!(event_poll_timeout(&app) <= Duration::from_secs(2));
        assert!(!app.expire_notice());
        app.notice.as_mut().unwrap().1 = Some(Instant::now() - Duration::from_secs(1));
        assert!(app.expire_notice());
        assert_eq!(event_poll_timeout(&app), Duration::from_secs(60));
        app.notice = Some(("Copy failed".into(), None));
        assert!(!app.expire_notice());
        app.handle_explorer_event(Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)))
            .unwrap();
        assert!(app.notice.is_none());
        app.source_filter = "hermes".into();
        app.refresh_filtered();
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| render_explorer(frame, &mut app))
            .unwrap();
        let screen = format!("{:?}", terminal.backend().buffer());
        assert!(screen.contains("source: hermes"));
        assert!(screen.contains("? Help"));
        let (_tx, rx) = mpsc::channel();
        app.pending_load = Some(rx);
        assert!(shared::load_summary_line(&app).contains("Refreshing"));
        assert!(event_poll_timeout(&app) <= POLL_INTERVAL);
    }

    #[test]
    fn searchable_projects_preserve_identity_and_refresh_reading_position() {
        let mut sessions = agenttrace_core::demo_sessions().unwrap();
        sessions[0].cwd = "/alpha/same".into();
        sessions[1].cwd = "/beta/same".into();
        let mut app = App::new(sessions.clone(), "demo", None);
        app.open_explorer_overlay(ExplorerOverlay::ProjectPicker);
        app.input = "beta".into();
        assert_eq!(app.filter_choices().len(), 1);
        app.activate_explorer_overlay().unwrap();
        assert_eq!(app.project_id_filter, resolve_project(&sessions[1]).id);
        assert_eq!(app.filtered.len(), 1);
        app.explorer_detail = Some(DetailSection::Summary);
        app.scroll = 7;
        app.apply_loaded_sessions(
            LoadReport {
                sessions,
                discovered: 3,
                ..Default::default()
            },
            false,
        );
        assert_eq!(app.scroll, 7);
        assert_eq!(app.explorer_detail, Some(DetailSection::Summary));
        assert_eq!(
            ExplorerLayout::for_area(Rect::new(0, 0, 120, 18)),
            ExplorerLayout::Standard
        );
        let summary = share_summary(app.explorer_session().unwrap());
        assert!(!summary.contains("beta"));
        assert!(!summary.contains(&app.explorer_session().unwrap().name));
    }
}
