mod actions;
mod cli;
mod collectors;
mod config;
mod grouping;
mod model;
mod ui;

use actions::{collect_project_targets, kill_pid, restart_project, stop_project};
use clap::{Parser, Subcommand, ValueEnum};
use cli::{render_snapshot, CliRenderOptions, FilterKind};
use collectors::docker::{restart_container, stop_container};
use collectors::{collect_snapshot, CollectOptions};
use config::Config;
use std::io::{self, IsTerminal, Write};

#[derive(Parser, Debug)]
#[command(
    name = "stackwatch",
    version,
    about = "Monitor active ports, Docker containers, and databases grouped by project"
)]
struct Args {
    #[command(subcommand)]
    command: Option<Command>,

    /// Print snapshot once and exit instead of launching the TUI
    #[arg(long, global = true)]
    once: bool,

    /// Output machine-readable JSON (implies --once)
    #[arg(long, global = true)]
    json: bool,

    /// Filter by resource kind
    #[arg(long, value_enum, default_value_t = OnlyKind::All, global = true)]
    only: OnlyKind,

    /// Filter by project name (substring match)
    #[arg(short, long, global = true)]
    project: Option<String>,

    /// Filter across names, ports, images, or engines
    #[arg(short = 'f', long, global = true)]
    filter: Option<String>,

    /// Include System & IDE ports group
    #[arg(short = 's', long, global = true)]
    include_system: bool,

    /// Fetch live Docker CPU/Memory stats (slightly slower in CLI mode)
    #[arg(long, global = true)]
    stats: bool,

    /// Skip TCP reachability probes on database ports
    #[arg(long, global = true)]
    no_probe: bool,

    /// Auto-refresh interval in milliseconds for TUI or watch mode
    #[arg(long, global = true)]
    interval: Option<u64>,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Print active stack grouped by project and exit
    Ls,
    /// Show only active databases grouped by project
    Dbs,
    /// Show only active containers grouped by project
    Containers,
    /// Show only active ports grouped by project
    Ports,
    /// Continuously print snapshots in the terminal
    Watch,
    /// Stop an active project group, container, or PID
    Stop {
        /// Project name, container name/ID, or PID
        target: String,
        /// Skip interactive confirmation prompt
        #[arg(short, long)]
        yes: bool,
    },
    /// Restart an active project group's containers or a single container
    Restart {
        /// Project name or container name/ID
        target: String,
        /// Skip interactive confirmation prompt
        #[arg(short, long)]
        yes: bool,
    },
}

#[derive(Copy, Clone, Debug, ValueEnum)]
enum OnlyKind {
    All,
    Dbs,
    Containers,
    Ports,
}

impl From<OnlyKind> for FilterKind {
    fn from(v: OnlyKind) -> Self {
        match v {
            OnlyKind::All => FilterKind::All,
            OnlyKind::Dbs => FilterKind::Databases,
            OnlyKind::Containers => FilterKind::Containers,
            OnlyKind::Ports => FilterKind::Ports,
        }
    }
}

fn main() {
    let args = Args::parse();
    let mut cfg = Config::load();
    if let Some(ms) = args.interval {
        cfg.refresh_ms = ms;
    }
    if args.no_probe {
        cfg.probe_db_latency = false;
    }

    let filter_kind = match args.command {
        Some(Command::Dbs) => FilterKind::Databases,
        Some(Command::Containers) => FilterKind::Containers,
        Some(Command::Ports) => FilterKind::Ports,
        _ => FilterKind::from(args.only),
    };

    let include_system = args.include_system || cfg.include_system_by_default;

    let is_snapshot_cmd = args.once
        || args.json
        || matches!(
            args.command,
            Some(Command::Ls | Command::Dbs | Command::Containers | Command::Ports)
        );

    match args.command {
        Some(Command::Watch) => {
            run_watch_loop(&cfg, filter_kind, &args, include_system);
            return;
        }
        Some(Command::Stop { ref target, yes }) => {
            run_target_action(&cfg, target, yes, false);
            return;
        }
        Some(Command::Restart { ref target, yes }) => {
            run_target_action(&cfg, target, yes, true);
            return;
        }
        _ => {}
    }

    if is_snapshot_cmd || !std::io::stdout().is_terminal() {
        let snap = collect_snapshot(
            &cfg,
            &CollectOptions {
                probe_db_latency: cfg.probe_db_latency,
                include_docker_stats: args.stats,
            },
        );
        let rendered = render_snapshot(
            &snap,
            &CliRenderOptions {
                filter_kind,
                project_filter: args.project,
                search: args.filter,
                include_system,
                json: args.json,
            },
        );
        println!("{rendered}");
        return;
    }

    let initial_query = args.filter.or(args.project);
    if let Err(err) = ui::run_tui(cfg, filter_kind, include_system, args.stats, initial_query) {
        eprintln!("stackwatch TUI error: {err}");
        std::process::exit(1);
    }
}

fn run_watch_loop(cfg: &Config, filter_kind: FilterKind, args: &Args, include_system: bool) {
    let interval = std::time::Duration::from_millis(cfg.refresh_ms.max(500));
    loop {
        let snap = collect_snapshot(
            cfg,
            &CollectOptions {
                probe_db_latency: cfg.probe_db_latency,
                include_docker_stats: args.stats,
            },
        );
        let rendered = render_snapshot(
            &snap,
            &CliRenderOptions {
                filter_kind,
                project_filter: args.project.clone(),
                search: args.filter.clone(),
                include_system,
                json: args.json,
            },
        );
        print!("\x1b[2J\x1b[H{rendered}");
        let _ = std::io::Write::flush(&mut std::io::stdout());
        std::thread::sleep(interval);
    }
}

fn confirm_cli(prompt: &str, skip_prompt: bool) -> bool {
    if skip_prompt {
        return true;
    }
    print!("{prompt} [y/N]: ");
    let _ = io::stdout().flush();
    let mut input = String::new();
    if io::stdin().read_line(&mut input).is_err() {
        return false;
    }
    matches!(input.trim().to_ascii_lowercase().as_str(), "y" | "yes" | "s" | "si")
}

fn run_target_action(cfg: &Config, target: &str, yes: bool, is_restart: bool) {
    let snap = collect_snapshot(
        cfg,
        &CollectOptions {
            probe_db_latency: false,
            include_docker_stats: false,
        },
    );

    let lower = target.to_ascii_lowercase();

    // 1. Match project group (excluding System & IDE)
    if let Some(group) = snap
        .projects
        .iter()
        .find(|g| g.name.to_ascii_lowercase() == lower)
    {
        match collect_project_targets(group) {
            Ok(targets) => {
                if is_restart {
                    if targets.containers.is_empty() {
                        eprintln!("'{}' has no Docker containers to restart.", targets.project);
                        std::process::exit(1);
                    }
                    let prompt = format!(
                        "Restart {} container(s) in project '{}'?",
                        targets.containers.len(),
                        targets.project
                    );
                    if !confirm_cli(&prompt, yes) {
                        println!("Cancelled.");
                        return;
                    }
                    let (msg, is_err) = restart_project(&cfg.docker_socket, &targets);
                    println!("{msg}");
                    if is_err {
                        std::process::exit(1);
                    }
                } else {
                    let prompt = format!(
                        "Stop ENTIRE project '{}' ({} container(s), {} local process(es))?",
                        targets.project,
                        targets.containers.len(),
                        targets.processes.len()
                    );
                    if !confirm_cli(&prompt, yes) {
                        println!("Cancelled.");
                        return;
                    }
                    let (msg, is_err) = stop_project(&cfg.docker_socket, &targets);
                    println!("{msg}");
                    if is_err {
                        std::process::exit(1);
                    }
                }
            }
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
        return;
    }

    // 2. Match individual active container by name or short ID
    for group in &snap.projects {
        if let Some(c) = group.containers.iter().find(|c| {
            c.name.to_ascii_lowercase() == lower
                || c.short_id.eq_ignore_ascii_case(target)
                || c.id.eq_ignore_ascii_case(target)
        }) {
            let verb = if is_restart { "Restart" } else { "Stop" };
            if !confirm_cli(&format!("{verb} container '{}'?", c.name), yes) {
                println!("Cancelled.");
                return;
            }
            let res = if is_restart {
                restart_container(&cfg.docker_socket, &c.id)
            } else {
                stop_container(&cfg.docker_socket, &c.id)
            };
            match res {
                Ok(()) => println!("{verb}ped container {}", c.name),
                Err(e) => {
                    eprintln!("{verb} failed: {e}");
                    std::process::exit(1);
                }
            }
            return;
        }
    }

    // 3. Match individual local PID (stop only)
    if let Ok(pid) = target.trim_start_matches("pid:").parse::<u32>() {
        if is_restart {
            eprintln!("Local host process PID {pid} cannot be auto-restarted.");
            std::process::exit(1);
        }
        for group in &snap.projects {
            if let Some(p) = group
                .ports
                .iter()
                .find(|p| p.pid == Some(pid) && p.container_id.is_none())
            {
                if !confirm_cli(
                    &format!("Send SIGTERM to '{}' (pid {pid})?", p.process_name),
                    yes,
                ) {
                    println!("Cancelled.");
                    return;
                }
                match kill_pid(pid) {
                    Ok(()) => println!("Sent SIGTERM to {} (pid {pid})", p.process_name),
                    Err(e) => {
                        eprintln!("{e}");
                        std::process::exit(1);
                    }
                }
                return;
            }
        }
    }

    eprintln!("No active project, container, or port PID matched '{target}'.");
    std::process::exit(1);
}
