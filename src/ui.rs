use crate::actions::{
    collect_project_targets, kill_pid, restart_project, stop_project, ProjectActionTargets,
};
use crate::cli::{format_bytes, format_container_ports, FilterKind};
use crate::collectors::docker::{fetch_container_logs, restart_container, stop_container};
use crate::collectors::{collect_snapshot, CollectOptions};
use crate::config::Config;
use crate::model::{
    ContainerInfo, DatabaseInstance, HealthState, PortEntry, ProjectGroup, ProjectKind, Snapshot,
};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Clear, List, ListItem, ListState, Paragraph, Tabs, Wrap,
};
use ratatui::{Frame, Terminal};
use std::collections::HashSet;
use std::io;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
enum RowTarget {
    Project(usize),
    Database(usize, usize),
    Container(usize, usize),
    Port(usize, usize),
}

#[derive(Debug, Clone)]
struct DisplayRow {
    target: RowTarget,
    line: Line<'static>,
}

#[derive(Debug, Clone)]
enum ConfirmAction {
    RestartContainer { id: String, name: String },
    StopContainer { id: String, name: String },
    KillProcess { pid: u32, name: String },
    RestartProject(ProjectActionTargets),
    StopProject(ProjectActionTargets),
}

enum ModalState {
    None,
    Help,
    Logs {
        title: String,
        lines: Vec<String>,
        scroll: usize,
    },
    Confirm(ConfirmAction),
}

enum CollectorMsg {
    RefreshNow { include_stats: bool },
    Stop,
}

struct App {
    config: Config,
    snapshot: Snapshot,
    active_tab: FilterKind,
    include_system: bool,
    include_stats: bool,
    paused: bool,
    collapsed_projects: HashSet<String>,
    selected_idx: usize,
    list_state: ListState,
    search_mode: bool,
    search_query: String,
    modal: ModalState,
    status_banner: Option<(String, bool, Instant)>,
    cmd_tx: Sender<CollectorMsg>,
    snap_rx: Receiver<Snapshot>,
    action_tx: Sender<(String, bool)>,
    action_rx: Receiver<(String, bool)>,
}

impl App {
    fn new(
        config: Config,
        initial: Snapshot,
        active_tab: FilterKind,
        include_system: bool,
        include_stats: bool,
        initial_query: String,
        cmd_tx: Sender<CollectorMsg>,
        snap_rx: Receiver<Snapshot>,
    ) -> Self {
        let mut collapsed_projects = HashSet::new();
        collapsed_projects.insert("System & IDE".to_string());

        let mut list_state = ListState::default();
        list_state.select(Some(0));
        let (action_tx, action_rx) = mpsc::channel();

        Self {
            config,
            snapshot: initial,
            active_tab,
            include_system,
            include_stats,
            paused: false,
            collapsed_projects,
            selected_idx: 0,
            list_state,
            search_mode: false,
            search_query: initial_query,
            modal: ModalState::None,
            status_banner: None,
            cmd_tx,
            snap_rx,
            action_tx,
            action_rx,
        }
    }

    fn set_banner(&mut self, msg: impl Into<String>, is_error: bool) {
        self.status_banner = Some((msg.into(), is_error, Instant::now()));
    }

    fn build_rows(&self) -> Vec<DisplayRow> {
        let q = self.search_query.trim().to_ascii_lowercase();
        let has_q = !q.is_empty();
        let mut rows = Vec::new();

        for (pi, group) in self.snapshot.projects.iter().enumerate() {
            if !self.include_system && group.kind == ProjectKind::SystemIde {
                continue;
            }

            let dbs: Vec<(usize, &DatabaseInstance)> = if matches!(
                self.active_tab,
                FilterKind::All | FilterKind::Databases
            ) {
                group
                    .databases
                    .iter()
                    .enumerate()
                    .filter(|(_, d)| !has_q || matches_db(&group.name, d, &q))
                    .collect()
            } else {
                Vec::new()
            };

            let ctrs: Vec<(usize, &ContainerInfo)> = if matches!(
                self.active_tab,
                FilterKind::All | FilterKind::Containers
            ) {
                group
                    .containers
                    .iter()
                    .enumerate()
                    .filter(|(_, c)| !has_q || matches_container(&group.name, c, &q))
                    .collect()
            } else {
                Vec::new()
            };

            let ports: Vec<(usize, &PortEntry)> = if matches!(
                self.active_tab,
                FilterKind::All | FilterKind::Ports
            ) {
                group
                    .ports
                    .iter()
                    .enumerate()
                    .filter(|(_, p)| !has_q || matches_port(&group.name, p, &q))
                    .collect()
            } else {
                Vec::new()
            };

            if dbs.is_empty() && ctrs.is_empty() && ports.is_empty() {
                continue;
            }

            let is_collapsed = !has_q && self.collapsed_projects.contains(&group.name);
            let arrow = if is_collapsed { "▸" } else { "▾" };

            let unhealthy = group
                .containers
                .iter()
                .filter(|c| c.health == HealthState::Unhealthy)
                .count();

            let mut header_spans = vec![
                Span::styled(
                    format!("{arrow} {} ", group.name),
                    Style::default()
                        .fg(Color::White)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("[{}] ", group.kind.label()),
                    Style::default().fg(Color::DarkGray),
                ),
                Span::styled(
                    format!("db:{} ", dbs.len()),
                    Style::default().fg(if dbs.is_empty() {
                        Color::DarkGray
                    } else {
                        Color::Green
                    }),
                ),
                Span::styled(
                    format!("ctr:{} ", ctrs.len()),
                    Style::default().fg(if ctrs.is_empty() {
                        Color::DarkGray
                    } else {
                        Color::Cyan
                    }),
                ),
                Span::styled(
                    format!("port:{}", ports.len()),
                    Style::default().fg(if ports.is_empty() {
                        Color::DarkGray
                    } else {
                        Color::Yellow
                    }),
                ),
            ];
            if unhealthy > 0 {
                header_spans.push(Span::styled(
                    format!("  !{unhealthy} unhealthy"),
                    Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                ));
            }

            rows.push(DisplayRow {
                target: RowTarget::Project(pi),
                line: Line::from(header_spans),
            });

            if is_collapsed {
                continue;
            }

            for (di, db) in dbs {
                let lat = db
                    .latency_ms
                    .map(|ms| format!(" {:.1}ms", ms))
                    .unwrap_or_default();
                let line = Line::from(vec![
                    Span::raw("  "),
                    Span::styled(
                        "[DB ] ",
                        Style::default()
                            .fg(Color::Green)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!("{:<12} ", db.engine.label()),
                        Style::default().fg(Color::LightGreen),
                    ),
                    Span::styled(
                        format!("{:<24} ", fit(&db.name, 24)),
                        Style::default().fg(Color::White),
                    ),
                    Span::styled(
                        format!("{:<9} ", db.health.badge()),
                        Style::default().fg(health_color(db.health)),
                    ),
                    Span::styled(
                        format!("{}{}", db.connection_hint, lat),
                        Style::default().fg(Color::Gray),
                    ),
                ]);
                rows.push(DisplayRow {
                    target: RowTarget::Database(pi, di),
                    line,
                });
            }

            for (ci, c) in ctrs {
                let stats_str = c
                    .stats
                    .as_ref()
                    .map(|st| {
                        format!(
                            "  {:.1}%/{}",
                            st.cpu_percent,
                            format_bytes(st.mem_used_bytes)
                        )
                    })
                    .unwrap_or_default();
                let ports_str = format_container_ports(c);
                let line = Line::from(vec![
                    Span::raw("  "),
                    Span::styled(
                        "[CTR] ",
                        Style::default()
                            .fg(Color::Cyan)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!("{:<26} ", fit(&c.name, 26)),
                        Style::default().fg(Color::White),
                    ),
                    Span::styled(
                        format!("{:<9} ", c.health.badge()),
                        Style::default().fg(health_color(c.health)),
                    ),
                    Span::styled(
                        format!("{:<22} ", fit(&ports_str, 22)),
                        Style::default().fg(Color::Yellow),
                    ),
                    Span::styled(
                        format!("{}{}", fit(&c.image, 26), stats_str),
                        Style::default().fg(Color::DarkGray),
                    ),
                ]);
                rows.push(DisplayRow {
                    target: RowTarget::Container(pi, ci),
                    line,
                });
            }

            for (ri, p) in ports {
                let owner = if let Some(ref cname) = p.container_name {
                    format!("docker:{cname}:{}", p.container_port.unwrap_or(p.port))
                } else if let Some(pid) = p.pid {
                    format!("{} (pid {pid})", p.process_name)
                } else {
                    p.process_name.clone()
                };
                let addrs = p.bind_addrs.join(",");
                let line = Line::from(vec![
                    Span::raw("  "),
                    Span::styled(
                        "[PRT] ",
                        Style::default()
                            .fg(Color::Yellow)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!("{:<4} {:<6} ", p.protocol, p.port),
                        Style::default().fg(Color::LightYellow),
                    ),
                    Span::styled(
                        format!("{:<16} ", fit(&addrs, 16)),
                        Style::default().fg(Color::Gray),
                    ),
                    Span::styled(owner, Style::default().fg(Color::White)),
                ]);
                rows.push(DisplayRow {
                    target: RowTarget::Port(pi, ri),
                    line,
                });
            }
        }

        rows
    }

    fn clamp_selection(&mut self, row_count: usize) {
        if row_count == 0 {
            self.selected_idx = 0;
            self.list_state.select(None);
        } else {
            if self.selected_idx >= row_count {
                self.selected_idx = row_count - 1;
            }
            self.list_state.select(Some(self.selected_idx));
        }
    }
}

pub fn run_tui(
    config: Config,
    active_tab: FilterKind,
    include_system: bool,
    include_stats: bool,
    initial_query: Option<String>,
) -> Result<(), Box<dyn std::error::Error>> {
    let initial = collect_snapshot(
        &config,
        &CollectOptions {
            probe_db_latency: config.probe_db_latency,
            include_docker_stats: include_stats,
        },
    );

    let (cmd_tx, cmd_rx) = mpsc::channel::<CollectorMsg>();
    let (snap_tx, snap_rx) = mpsc::channel::<Snapshot>();

    let bg_config = config.clone();
    std::thread::spawn(move || {
        while let Ok(msg) = cmd_rx.recv() {
            match msg {
                CollectorMsg::RefreshNow { include_stats } => {
                    let snap = collect_snapshot(
                        &bg_config,
                        &CollectOptions {
                            probe_db_latency: bg_config.probe_db_latency,
                            include_docker_stats: include_stats,
                        },
                    );
                    if snap_tx.send(snap).is_err() {
                        break;
                    }
                }
                CollectorMsg::Stop => break,
            }
        }
    });

    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let mut app = App::new(
        config,
        initial,
        active_tab,
        include_system,
        include_stats,
        initial_query.unwrap_or_default(),
        cmd_tx,
        snap_rx,
    );

    let res = event_loop(&mut terminal, &mut app);

    let _ = app.cmd_tx.send(CollectorMsg::Stop);
    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    terminal.show_cursor()?;

    res
}

fn event_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    app: &mut App,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut last_tick = Instant::now();
    let refresh_interval = Duration::from_millis(app.config.refresh_ms.max(500));

    loop {
        while let Ok(new_snap) = app.snap_rx.try_recv() {
            app.snapshot = new_snap;
        }

        while let Ok((msg, is_err)) = app.action_rx.try_recv() {
            app.set_banner(msg, is_err);
            let _ = app.cmd_tx.send(CollectorMsg::RefreshNow {
                include_stats: app.include_stats,
            });
        }

        if let Some((_, _, at)) = &app.status_banner {
            if at.elapsed() > Duration::from_secs(5) {
                app.status_banner = None;
            }
        }

        let rows = app.build_rows();
        app.clamp_selection(rows.len());

        terminal.draw(|f| draw_ui(f, app, &rows))?;

        if !app.paused && last_tick.elapsed() >= refresh_interval {
            let _ = app.cmd_tx.send(CollectorMsg::RefreshNow {
                include_stats: app.include_stats,
            });
            last_tick = Instant::now();
        }

        if event::poll(Duration::from_millis(120))? {
            if let Event::Key(key) = event::read()? {
                if key.kind != KeyEventKind::Press {
                    continue;
                }

                if handle_key(app, &rows, key.code, key.modifiers) {
                    break;
                }
            }
        }
    }

    Ok(())
}

fn handle_key(
    app: &mut App,
    rows: &[DisplayRow],
    code: KeyCode,
    modifiers: KeyModifiers,
) -> bool {
    if modifiers.contains(KeyModifiers::CONTROL) && code == KeyCode::Char('c') {
        return true;
    }

    // Modal handling first
    match &mut app.modal {
        ModalState::Help => {
            if matches!(code, KeyCode::Esc | KeyCode::Char('?') | KeyCode::Char('q') | KeyCode::Enter) {
                app.modal = ModalState::None;
            }
            return false;
        }
        ModalState::Logs { scroll, lines, .. } => {
            match code {
                KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('l') => {
                    app.modal = ModalState::None;
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    if *scroll + 1 < lines.len() {
                        *scroll += 1;
                    }
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    *scroll = scroll.saturating_sub(1);
                }
                KeyCode::PageDown => {
                    *scroll = (*scroll + 15).min(lines.len().saturating_sub(1));
                }
                KeyCode::PageUp => {
                    *scroll = scroll.saturating_sub(15);
                }
                KeyCode::Char('g') => *scroll = 0,
                KeyCode::Char('G') => *scroll = lines.len().saturating_sub(1),
                _ => {}
            }
            return false;
        }
        ModalState::Confirm(action) => {
            let action_clone = action.clone();
            match code {
                KeyCode::Char('y') | KeyCode::Char('Y') => {
                    app.modal = ModalState::None;
                    execute_confirmed_action(app, action_clone);
                }
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                    app.modal = ModalState::None;
                }
                _ => {}
            }
            return false;
        }
        ModalState::None => {}
    }

    // Search input mode
    if app.search_mode {
        match code {
            KeyCode::Esc => {
                app.search_mode = false;
                app.search_query.clear();
            }
            KeyCode::Enter => {
                app.search_mode = false;
            }
            KeyCode::Backspace => {
                app.search_query.pop();
            }
            KeyCode::Char(c) => {
                app.search_query.push(c);
            }
            _ => {}
        }
        return false;
    }

    match code {
        KeyCode::Char('q') => return true,
        KeyCode::Esc => {
            if !app.search_query.is_empty() {
                app.search_query.clear();
            }
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if !rows.is_empty() && app.selected_idx + 1 < rows.len() {
                app.selected_idx += 1;
            }
        }
        KeyCode::Up | KeyCode::Char('k') => {
            app.selected_idx = app.selected_idx.saturating_sub(1);
        }
        KeyCode::PageDown => {
            if !rows.is_empty() {
                app.selected_idx = (app.selected_idx + 12).min(rows.len() - 1);
            }
        }
        KeyCode::PageUp => {
            app.selected_idx = app.selected_idx.saturating_sub(12);
        }
        KeyCode::Char('g') | KeyCode::Home => app.selected_idx = 0,
        KeyCode::Char('G') | KeyCode::End => {
            if !rows.is_empty() {
                app.selected_idx = rows.len() - 1;
            }
        }
        KeyCode::Enter => {
            if let Some(row) = rows.get(app.selected_idx) {
                if let RowTarget::Project(pi) = row.target {
                    if let Some(name) = app.snapshot.projects.get(pi).map(|p| p.name.clone()) {
                        toggle_collapse(app, &name);
                    }
                }
            }
        }
        KeyCode::Left => {
            if let Some(row) = rows.get(app.selected_idx) {
                let pi = project_idx_of(&row.target);
                if let Some(proj) = app.snapshot.projects.get(pi) {
                    app.collapsed_projects.insert(proj.name.clone());
                }
            }
        }
        KeyCode::Right => {
            if let Some(row) = rows.get(app.selected_idx) {
                let pi = project_idx_of(&row.target);
                if let Some(proj) = app.snapshot.projects.get(pi) {
                    app.collapsed_projects.remove(&proj.name);
                }
            }
        }
        KeyCode::Char('c') => {
            for p in &app.snapshot.projects {
                app.collapsed_projects.insert(p.name.clone());
            }
        }
        KeyCode::Char('e') => {
            app.collapsed_projects.clear();
        }
        KeyCode::Char('1') => app.active_tab = FilterKind::All,
        KeyCode::Char('2') => app.active_tab = FilterKind::Databases,
        KeyCode::Char('3') => app.active_tab = FilterKind::Containers,
        KeyCode::Char('4') => app.active_tab = FilterKind::Ports,
        KeyCode::Tab => {
            app.active_tab = match app.active_tab {
                FilterKind::All => FilterKind::Databases,
                FilterKind::Databases => FilterKind::Containers,
                FilterKind::Containers => FilterKind::Ports,
                FilterKind::Ports => FilterKind::All,
            };
        }
        KeyCode::Char('s') => {
            app.include_system = !app.include_system;
        }
        KeyCode::Char('t') => {
            app.include_stats = !app.include_stats;
            let _ = app.cmd_tx.send(CollectorMsg::RefreshNow {
                include_stats: app.include_stats,
            });
        }
        KeyCode::Char(' ') => {
            app.paused = !app.paused;
        }
        KeyCode::Char('r') => {
            let _ = app.cmd_tx.send(CollectorMsg::RefreshNow {
                include_stats: app.include_stats,
            });
            app.set_banner("Refreshing...", false);
        }
        KeyCode::Char('/') => {
            app.search_mode = true;
        }
        KeyCode::Char('?') => {
            app.modal = ModalState::Help;
        }
        KeyCode::Char('l') => {
            if let Some(row) = rows.get(app.selected_idx) {
                open_logs_for_row(app, &row.target);
            }
        }
        KeyCode::Char('R') => {
            if let Some(row) = rows.get(app.selected_idx) {
                match row.target {
                    RowTarget::Project(pi) => {
                        if let Some(group) = app.snapshot.projects.get(pi) {
                            match collect_project_targets(group) {
                                Ok(targets) if targets.containers.is_empty() => {
                                    app.set_banner(
                                        format!(
                                            "'{}' has no Docker containers to restart",
                                            targets.project
                                        ),
                                        true,
                                    );
                                }
                                Ok(targets) => {
                                    app.modal = ModalState::Confirm(
                                        ConfirmAction::RestartProject(targets),
                                    );
                                }
                                Err(err) => app.set_banner(err, true),
                            }
                        }
                    }
                    _ => {
                        if let Some((id, name)) = selected_container_id_name(app, &row.target) {
                            app.modal =
                                ModalState::Confirm(ConfirmAction::RestartContainer { id, name });
                        } else if selected_pid_name(app, &row.target).is_some() {
                            app.set_banner(
                                "Local host processes cannot be auto-restarted (stop with K)",
                                true,
                            );
                        }
                    }
                }
            }
        }
        KeyCode::Char('K') | KeyCode::Char('x') => {
            if let Some(row) = rows.get(app.selected_idx) {
                match row.target {
                    RowTarget::Project(pi) => {
                        if let Some(group) = app.snapshot.projects.get(pi) {
                            match collect_project_targets(group) {
                                Ok(targets) => {
                                    app.modal =
                                        ModalState::Confirm(ConfirmAction::StopProject(targets));
                                }
                                Err(err) => app.set_banner(err, true),
                            }
                        }
                    }
                    _ => {
                        if let Some((id, name)) = selected_container_id_name(app, &row.target) {
                            app.modal =
                                ModalState::Confirm(ConfirmAction::StopContainer { id, name });
                        } else if let Some((pid, name)) = selected_pid_name(app, &row.target) {
                            app.modal =
                                ModalState::Confirm(ConfirmAction::KillProcess { pid, name });
                        }
                    }
                }
            }
        }
        _ => {}
    }

    false
}

fn toggle_collapse(app: &mut App, name: &str) {
    if !app.collapsed_projects.remove(name) {
        app.collapsed_projects.insert(name.to_string());
    }
}

fn project_idx_of(target: &RowTarget) -> usize {
    match *target {
        RowTarget::Project(pi)
        | RowTarget::Database(pi, _)
        | RowTarget::Container(pi, _)
        | RowTarget::Port(pi, _) => pi,
    }
}

fn selected_container_id_name(app: &App, target: &RowTarget) -> Option<(String, String)> {
    match *target {
        RowTarget::Container(pi, ci) => {
            let c = app.snapshot.projects.get(pi)?.containers.get(ci)?;
            Some((c.id.clone(), c.name.clone()))
        }
        RowTarget::Database(pi, di) => {
            let d = app.snapshot.projects.get(pi)?.databases.get(di)?;
            Some((d.container_id.clone()?, d.name.clone()))
        }
        RowTarget::Port(pi, ri) => {
            let p = app.snapshot.projects.get(pi)?.ports.get(ri)?;
            Some((
                p.container_id.clone()?,
                p.container_name.clone().unwrap_or_else(|| p.process_name.clone()),
            ))
        }
        RowTarget::Project(_) => None,
    }
}

fn selected_pid_name(app: &App, target: &RowTarget) -> Option<(u32, String)> {
    match *target {
        RowTarget::Port(pi, ri) => {
            let p = app.snapshot.projects.get(pi)?.ports.get(ri)?;
            if p.container_id.is_some() {
                return None;
            }
            Some((p.pid?, p.process_name.clone()))
        }
        RowTarget::Database(pi, di) => {
            let d = app.snapshot.projects.get(pi)?.databases.get(di)?;
            if d.container_id.is_some() {
                return None;
            }
            Some((d.pid?, d.name.clone()))
        }
        _ => None,
    }
}

fn open_logs_for_row(app: &mut App, target: &RowTarget) {
    let Some((id, name)) = selected_container_id_name(app, target) else {
        app.set_banner("Logs are only available for Docker containers", true);
        return;
    };
    match fetch_container_logs(&app.config.docker_socket, &id, 120) {
        Ok(lines) => {
            let scroll = lines.len().saturating_sub(1);
            app.modal = ModalState::Logs {
                title: format!("Logs: {name}"),
                lines,
                scroll,
            };
        }
        Err(e) => app.set_banner(format!("Failed to read logs: {e}"), true),
    }
}

fn execute_confirmed_action(app: &mut App, action: ConfirmAction) {
    let socket = app.config.docker_socket.clone();
    let tx = app.action_tx.clone();
    let pending_msg = match &action {
        ConfirmAction::RestartContainer { name, .. } => format!("Restarting {name}..."),
        ConfirmAction::StopContainer { name, .. } => format!("Stopping {name}..."),
        ConfirmAction::KillProcess { pid, name } => format!("Stopping {name} (pid {pid})..."),
        ConfirmAction::RestartProject(t) => {
            format!("Restarting project '{}' ({} containers)...", t.project, t.containers.len())
        }
        ConfirmAction::StopProject(t) => {
            format!(
                "Stopping project '{}' ({} containers, {} processes)...",
                t.project,
                t.containers.len(),
                t.processes.len()
            )
        }
    };
    app.set_banner(pending_msg, false);

    std::thread::spawn(move || {
        let result = match action {
            ConfirmAction::RestartContainer { id, name } => match restart_container(&socket, &id) {
                Ok(()) => (format!("Restarted container {name}"), false),
                Err(e) => (format!("Restart failed: {e}"), true),
            },
            ConfirmAction::StopContainer { id, name } => match stop_container(&socket, &id) {
                Ok(()) => (format!("Stopped container {name}"), false),
                Err(e) => (format!("Stop failed: {e}"), true),
            },
            ConfirmAction::KillProcess { pid, name } => match kill_pid(pid) {
                Ok(()) => (format!("Sent SIGTERM to {name} (pid {pid})"), false),
                Err(e) => (e, true),
            },
            ConfirmAction::RestartProject(targets) => restart_project(&socket, &targets),
            ConfirmAction::StopProject(targets) => stop_project(&socket, &targets),
        };
        let _ = tx.send(result);
    });
}

fn draw_ui(f: &mut Frame, app: &mut App, rows: &[DisplayRow]) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Length(3),
            Constraint::Min(8),
            Constraint::Length(2),
        ])
        .split(f.area());

    draw_header(f, app, chunks[0]);
    draw_tabs(f, app, chunks[1]);

    if chunks[2].width >= 105 {
        let body = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(63), Constraint::Percentage(37)])
            .split(chunks[2]);
        draw_list(f, app, rows, body[0]);
        draw_inspector(f, app, rows, body[1]);
    } else {
        let body = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Percentage(65), Constraint::Percentage(35)])
            .split(chunks[2]);
        draw_list(f, app, rows, body[0]);
        draw_inspector(f, app, rows, body[1]);
    }

    draw_footer(f, app, chunks[3]);

    match &app.modal {
        ModalState::None => {}
        ModalState::Help => draw_help_modal(f),
        ModalState::Logs {
            title,
            lines,
            scroll,
        } => draw_logs_modal(f, title, lines, *scroll),
        ModalState::Confirm(action) => draw_confirm_modal(f, action),
    }
}

fn draw_header(f: &mut Frame, app: &App, area: Rect) {
    let s = &app.snapshot.summary;
    let state_span = if app.paused {
        Span::styled(
            " PAUSED ",
            Style::default()
                .bg(Color::Yellow)
                .fg(Color::Black)
                .add_modifier(Modifier::BOLD),
        )
    } else {
        Span::styled(
            " LIVE ",
            Style::default()
                .bg(Color::Green)
                .fg(Color::Black)
                .add_modifier(Modifier::BOLD),
        )
    };

    let docker_span = if app.snapshot.docker_available {
        Span::styled(" docker:ok ", Style::default().fg(Color::Green))
    } else {
        Span::styled(" docker:offline ", Style::default().fg(Color::Red))
    };

    let mut spans = vec![
        Span::styled(
            " STACKWATCH ",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        state_span,
        Span::styled(
            format!(
                " {} ({}ms)  ",
                app.snapshot.collected_at, app.snapshot.collection_ms
            ),
            Style::default().fg(Color::DarkGray),
        ),
        Span::styled(
            format!("Projects:{}  ", s.dev_projects),
            Style::default().fg(Color::White).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("DBs:{}  ", s.active_databases),
            Style::default().fg(Color::Green).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("Containers:{}  ", s.active_containers),
            Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("Ports:{}  ", s.active_ports),
            Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD),
        ),
        docker_span,
    ];

    if s.unhealthy_count > 0 {
        spans.push(Span::styled(
            format!(" UNHEALTHY:{} ", s.unhealthy_count),
            Style::default()
                .bg(Color::Red)
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ));
    }

    let header = Paragraph::new(Line::from(spans)).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::DarkGray))
            .title(" Active Only • Grouped by Project "),
    );
    f.render_widget(header, area);
}

fn draw_tabs(f: &mut Frame, app: &App, area: Rect) {
    let split = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Min(40), Constraint::Length(36)])
        .split(area);

    let tab_titles = vec![
        "1:All",
        "2:Databases",
        "3:Containers",
        "4:Ports",
    ];
    let selected = match app.active_tab {
        FilterKind::All => 0,
        FilterKind::Databases => 1,
        FilterKind::Containers => 2,
        FilterKind::Ports => 3,
    };
    let tabs = Tabs::new(tab_titles)
        .select(selected)
        .block(Block::default().borders(Borders::ALL).title(" View "))
        .style(Style::default().fg(Color::Gray))
        .highlight_style(
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        );
    f.render_widget(tabs, split[0]);

    let sys_label = if app.include_system { "ON " } else { "OFF" };
    let stats_label = if app.include_stats { "ON " } else { "OFF" };
    let toggles = Paragraph::new(Line::from(vec![
        Span::styled(" [s] Sys/IDE:", Style::default().fg(Color::Gray)),
        Span::styled(
            sys_label,
            Style::default().fg(if app.include_system {
                Color::Yellow
            } else {
                Color::DarkGray
            }),
        ),
        Span::styled("  [t] Stats:", Style::default().fg(Color::Gray)),
        Span::styled(
            stats_label,
            Style::default().fg(if app.include_stats {
                Color::Green
            } else {
                Color::DarkGray
            }),
        ),
    ]))
    .block(Block::default().borders(Borders::ALL).title(" Toggles "));
    f.render_widget(toggles, split[1]);
}

fn draw_list(f: &mut Frame, app: &mut App, rows: &[DisplayRow], area: Rect) {
    let items: Vec<ListItem> = rows.iter().map(|r| ListItem::new(r.line.clone())).collect();
    let title = if app.search_query.is_empty() {
        format!(" Active Stack ({} rows) ", rows.len())
    } else {
        format!(" Filter: '{}' ({} rows) ", app.search_query, rows.len())
    };
    let list = List::new(items)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Cyan))
                .title(title),
        )
        .highlight_style(
            Style::default()
                .bg(Color::Rgb(30, 48, 68))
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("▶ ");
    f.render_stateful_widget(list, area, &mut app.list_state);
}

fn draw_inspector(f: &mut Frame, app: &App, rows: &[DisplayRow], area: Rect) {
    let lines = if let Some(row) = rows.get(app.selected_idx) {
        build_inspector_lines(&app.snapshot, &row.target)
    } else {
        vec![Line::from(Span::styled(
            "No active items match the current view/filter.",
            Style::default().fg(Color::DarkGray),
        ))]
    };

    let inspector = Paragraph::new(lines)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::DarkGray))
                .title(" Inspector "),
        )
        .wrap(Wrap { trim: true });
    f.render_widget(inspector, area);
}

fn build_inspector_lines(snapshot: &Snapshot, target: &RowTarget) -> Vec<Line<'static>> {
    match *target {
        RowTarget::Project(pi) => {
            let Some(g) = snapshot.projects.get(pi) else {
                return Vec::new();
            };
            project_inspector(g)
        }
        RowTarget::Database(pi, di) => {
            let Some(g) = snapshot.projects.get(pi) else {
                return Vec::new();
            };
            let Some(d) = g.databases.get(di) else {
                return Vec::new();
            };
            let mut out = vec![
                kv("Type", "Active Database", Color::Green),
                kv("Project", &d.project, Color::White),
                kv("Engine", d.engine.label(), Color::LightGreen),
                kv("Name", &d.name, Color::White),
                kv("Health", d.health.badge(), health_color(d.health)),
                kv("Status", &d.status, Color::Gray),
                kv("Endpoint", &d.connection_hint, Color::Yellow),
                kv("Image/Path", &d.image_or_path, Color::Gray),
            ];
            if let Some(ms) = d.latency_ms {
                out.push(kv("TCP Probe", &format!("{ms:.2} ms"), Color::Green));
            }
            if !d.networks.is_empty() {
                out.push(kv("Networks", &d.networks.join(", "), Color::Cyan));
            }
            if let Some(pid) = d.pid {
                out.push(kv("PID", &pid.to_string(), Color::White));
            }
            if let Some(ref cid) = d.container_id {
                out.push(kv("Container", &cid.chars().take(12).collect::<String>(), Color::Cyan));
                out.push(Line::from(""));
                out.push(Line::from(Span::styled(
                    "Press [l] logs, [R] restart, [K] stop",
                    Style::default().fg(Color::DarkGray),
                )));
            }
            out
        }
        RowTarget::Container(pi, ci) => {
            let Some(g) = snapshot.projects.get(pi) else {
                return Vec::new();
            };
            let Some(c) = g.containers.get(ci) else {
                return Vec::new();
            };
            let mut out = vec![
                kv("Type", "Active Container", Color::Cyan),
                kv("Project", &g.name, Color::White),
                kv("Name", &c.name, Color::White),
                kv("ID", &c.short_id, Color::DarkGray),
                kv("Image", &c.image, Color::Gray),
                kv("Health", c.health.badge(), health_color(c.health)),
                kv("Status", &c.status, Color::Gray),
                kv("Ports", &format_container_ports(c), Color::Yellow),
            ];
            if let Some(ref svc) = c.compose_service {
                out.push(kv("Service", svc, Color::Cyan));
            }
            if let Some(ref wd) = c.working_dir {
                out.push(kv("Workdir", wd, Color::Gray));
            }
            if !c.networks.is_empty() {
                out.push(kv("Networks", &c.networks.join(", "), Color::Cyan));
            }
            if let Some(ref st) = c.stats {
                out.push(kv(
                    "CPU / Mem",
                    &format!(
                        "{:.2}% | {} / {}",
                        st.cpu_percent,
                        format_bytes(st.mem_used_bytes),
                        format_bytes(st.mem_limit_bytes)
                    ),
                    Color::LightGreen,
                ));
            }
            if !c.mount_sources.is_empty() {
                out.push(kv("Bind Mounts", &c.mount_sources.join(", "), Color::DarkGray));
            }
            out.push(Line::from(""));
            out.push(Line::from(Span::styled(
                "Press [l] logs, [R] restart, [K] stop",
                Style::default().fg(Color::DarkGray),
            )));
            out
        }
        RowTarget::Port(pi, ri) => {
            let Some(g) = snapshot.projects.get(pi) else {
                return Vec::new();
            };
            let Some(p) = g.ports.get(ri) else {
                return Vec::new();
            };
            let mut out = vec![
                kv("Type", "Active Listening Port", Color::Yellow),
                kv("Project", &p.project, Color::White),
                kv("Socket", &format!("{}:{}", p.protocol, p.port), Color::LightYellow),
                kv("Bind Addrs", &p.bind_addrs.join(", "), Color::Gray),
                kv("Owner", &p.process_name, Color::White),
            ];
            if let Some(pid) = p.pid {
                out.push(kv("PID", &pid.to_string(), Color::White));
            }
            if let Some(ref cname) = p.container_name {
                out.push(kv("Container", cname, Color::Cyan));
            }
            if let Some(ref cwd) = p.cwd {
                out.push(kv("CWD", cwd, Color::Gray));
            }
            if let Some(ref cmd) = p.cmdline {
                out.push(kv("Cmdline", cmd, Color::DarkGray));
            }
            out
        }
    }
}

fn project_inspector(g: &ProjectGroup) -> Vec<Line<'static>> {
    let mut out = vec![
        kv("Project", &g.name, Color::White),
        kv("Kind", g.kind.label(), Color::Cyan),
        kv(
            "Workdir",
            g.working_dir.as_deref().unwrap_or("-"),
            Color::Gray,
        ),
        kv(
            "Active",
            &format!(
                "{} DBs, {} Containers, {} Ports",
                g.databases.len(),
                g.containers.len(),
                g.ports.len()
            ),
            Color::Green,
        ),
    ];

    if !g.databases.is_empty() {
        out.push(Line::from(""));
        out.push(Line::from(Span::styled(
            "Active Databases:",
            Style::default()
                .fg(Color::Green)
                .add_modifier(Modifier::BOLD),
        )));
        for d in &g.databases {
            out.push(Line::from(format!("  • {} -> {}", d.engine.label(), d.connection_hint)));
        }
    }

    let exposed: Vec<String> = g
        .ports
        .iter()
        .filter(|p| !p.is_system)
        .map(|p| {
            if let Some(ref cname) = p.container_name {
                format!(":{} ({cname})", p.port)
            } else {
                format!(":{} ({})", p.port, p.process_name)
            }
        })
        .collect();
    if !exposed.is_empty() {
        out.push(Line::from(""));
        out.push(Line::from(Span::styled(
            "Host Ports:",
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        )));
        for ep in exposed.iter().take(12) {
            out.push(Line::from(format!("  • {ep}")));
        }
    }

    if g.kind != ProjectKind::SystemIde {
        out.push(Line::from(""));
        out.push(Line::from(Span::styled(
            "Group actions: [R] restart containers, [K] stop entire project",
            Style::default().fg(Color::DarkGray),
        )));
    }

    out
}

fn draw_footer(f: &mut Frame, app: &App, area: Rect) {
    let line = if app.search_mode {
        Line::from(vec![
            Span::styled(
                " / ",
                Style::default()
                    .bg(Color::Cyan)
                    .fg(Color::Black)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(format!(" {}_", app.search_query)),
            Span::styled(
                "   (Enter apply, Esc clear)",
                Style::default().fg(Color::DarkGray),
            ),
        ])
    } else if let Some((ref msg, is_err, _)) = app.status_banner {
        Line::from(Span::styled(
            format!(" {msg}"),
            Style::default()
                .fg(if is_err { Color::Red } else { Color::Green })
                .add_modifier(Modifier::BOLD),
        ))
    } else {
        Line::from(Span::styled(
            " ↑↓/jk Move  Enter Collapse  1-4 Tabs  / Search  l Logs  R Restart  x/K Stop  Space Pause  r Refresh  ? Help  q Quit",
            Style::default().fg(Color::Gray),
        ))
    };

    let footer = Paragraph::new(line);
    f.render_widget(footer, area);
}

fn draw_help_modal(f: &mut Frame) {
    let area = centered_rect(64, 65, f.area());
    f.render_widget(Clear, area);
    let cfg_path = Config::config_path()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| "~/.config/stackwatch/config.toml".to_string());
    let text = vec![
        Line::from(Span::styled(
            "Stackwatch Keybindings",
            Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from("  j / k / ↑ / ↓    Navigate rows"),
        Line::from("  Enter / ← / →    Expand / Collapse project"),
        Line::from("  e / c            Expand all / Collapse all"),
        Line::from("  1..4 / Tab       Switch view (All / DBs / Containers / Ports)"),
        Line::from("  /                Live filter across projects, ports, images, DBs"),
        Line::from("  s                Toggle System & IDE ports group"),
        Line::from("  t                Toggle Docker CPU/Memory stats"),
        Line::from("  l                View container logs (tail 120)"),
        Line::from("  R / x,K          Restart or Stop selected item OR entire project group"),
        Line::from("  Space / r        Pause auto-refresh / Refresh now"),
        Line::from("  q / Ctrl+C       Quit"),
        Line::from(""),
        Line::from(Span::styled(
            format!("Optional config: {cfg_path}"),
            Style::default().fg(Color::DarkGray),
        )),
        Line::from(Span::styled(
            "Press Esc or ? to close",
            Style::default().fg(Color::Yellow),
        )),
    ];
    let p = Paragraph::new(text)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Cyan))
                .title(" Help "),
        )
        .wrap(Wrap { trim: false });
    f.render_widget(p, area);
}

fn draw_logs_modal(f: &mut Frame, title: &str, lines: &[String], scroll: usize) {
    let area = centered_rect(86, 80, f.area());
    f.render_widget(Clear, area);
    let visible_height = area.height.saturating_sub(2) as usize;
    let start = scroll.min(lines.len().saturating_sub(visible_height));
    let end = (start + visible_height).min(lines.len());
    let slice: Vec<Line> = lines[start..end]
        .iter()
        .map(|l| Line::from(l.as_str()))
        .collect();
    let p = Paragraph::new(slice)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Cyan))
                .title(format!(" {title} (j/k scroll, g/G top/bottom, Esc close) ")),
        )
        .wrap(Wrap { trim: false });
    f.render_widget(p, area);
}

fn draw_confirm_modal(f: &mut Frame, action: &ConfirmAction) {
    let area = centered_rect(60, 28, f.area());
    f.render_widget(Clear, area);
    let (prompt, detail) = match action {
        ConfirmAction::RestartContainer { name, .. } => (
            format!("Restart Docker container '{name}'?"),
            None,
        ),
        ConfirmAction::StopContainer { name, .. } => (
            format!("Stop Docker container '{name}'?"),
            None,
        ),
        ConfirmAction::KillProcess { pid, name } => (
            format!("Send SIGTERM to process '{name}' (pid {pid})?"),
            None,
        ),
        ConfirmAction::RestartProject(t) => {
            let skip = if t.processes.is_empty() {
                String::new()
            } else {
                format!(" ({} local process(es) skipped)", t.processes.len())
            };
            (
                format!("Restart all containers in project '{}'?", t.project),
                Some(format!("Targets: {} container(s){skip}", t.containers.len())),
            )
        }
        ConfirmAction::StopProject(t) => (
            format!("Stop ENTIRE project '{}'?", t.project),
            Some(format!(
                "Targets: {} container(s), {} local process(es)",
                t.containers.len(),
                t.processes.len()
            )),
        ),
    };
    let mut text = vec![
        Line::from(""),
        Line::from(Span::styled(
            prompt,
            Style::default().fg(Color::White).add_modifier(Modifier::BOLD),
        )),
    ];
    if let Some(d) = detail {
        text.push(Line::from(Span::styled(d, Style::default().fg(Color::Gray))));
    }
    text.push(Line::from(""));
    text.push(Line::from(Span::styled(
        "Press [y] to confirm or [n] / [Esc] to cancel.",
        Style::default().fg(Color::Yellow),
    )));
    let p = Paragraph::new(text)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Red))
                .title(" Confirm Action "),
        )
        .wrap(Wrap { trim: true });
    f.render_widget(p, area);
}

fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
    let popup_layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(r);

    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(popup_layout[1])[1]
}

fn kv(key: &str, val: &str, val_color: Color) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!("{key:<12}: "), Style::default().fg(Color::DarkGray)),
        Span::styled(val.to_string(), Style::default().fg(val_color)),
    ])
}

fn health_color(h: HealthState) -> Color {
    match h {
        HealthState::Healthy => Color::Green,
        HealthState::Running => Color::Cyan,
        HealthState::Starting => Color::Yellow,
        HealthState::Unhealthy => Color::Red,
        HealthState::Unknown => Color::DarkGray,
    }
}

fn fit(s: &str, max_len: usize) -> String {
    if s.chars().count() <= max_len {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_len.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn matches_db(project: &str, d: &DatabaseInstance, q: &str) -> bool {
    project.to_ascii_lowercase().contains(q)
        || d.name.to_ascii_lowercase().contains(q)
        || d.engine.label().to_ascii_lowercase().contains(q)
        || d.connection_hint.to_ascii_lowercase().contains(q)
        || d.host_port.map(|p| p.to_string().contains(q)).unwrap_or(false)
}

fn matches_container(project: &str, c: &ContainerInfo, q: &str) -> bool {
    project.to_ascii_lowercase().contains(q)
        || c.name.to_ascii_lowercase().contains(q)
        || c.image.to_ascii_lowercase().contains(q)
        || c.ports.iter().any(|p| {
            p.host_port.map(|hp| hp.to_string().contains(q)).unwrap_or(false)
                || p.container_port.to_string().contains(q)
        })
}

fn matches_port(project: &str, p: &PortEntry, q: &str) -> bool {
    project.to_ascii_lowercase().contains(q)
        || p.port.to_string().contains(q)
        || p.process_name.to_ascii_lowercase().contains(q)
        || p.container_name
            .as_deref()
            .map(|c| c.to_ascii_lowercase().contains(q))
            .unwrap_or(false)
}
