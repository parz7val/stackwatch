use crate::model::{HealthState, ProjectKind, Snapshot};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterKind {
    All,
    Databases,
    Containers,
    Ports,
}

pub struct CliRenderOptions {
    pub filter_kind: FilterKind,
    pub project_filter: Option<String>,
    pub search: Option<String>,
    pub include_system: bool,
    pub json: bool,
}

pub fn render_snapshot(snapshot: &Snapshot, opts: &CliRenderOptions) -> String {
    if opts.json {
        let filtered = filtered_snapshot(snapshot, opts);
        return serde_json::to_string_pretty(&filtered).unwrap_or_else(|_| "{}".to_string());
    }

    let mut out = String::new();
    let s = &snapshot.summary;
    out.push_str(&format!(
        "\x1b[1;36mstackwatch\x1b[0m  \x1b[2m{} ({}ms)\x1b[0m  projects:\x1b[1m{}\x1b[0m  dbs:\x1b[1;32m{}\x1b[0m  containers:\x1b[1;34m{}\x1b[0m  ports:\x1b[1;33m{}\x1b[0m",
        snapshot.collected_at,
        snapshot.collection_ms,
        s.dev_projects,
        s.active_databases,
        s.active_containers,
        s.active_ports
    ));
    if !snapshot.docker_available {
        if let Some(ref err) = snapshot.docker_error {
            out.push_str(&format!("  \x1b[31m[docker offline: {err}]\x1b[0m"));
        }
    }
    out.push('\n');

    let filtered = filtered_snapshot(snapshot, opts);
    if filtered.projects.is_empty() {
        out.push_str("\x1b[2mNo active resources match the current filter.\x1b[0m\n");
        return out;
    }

    for group in &filtered.projects {
        let dir_hint = group
            .working_dir
            .as_deref()
            .map(|d| format!(" \x1b[2m({d})\x1b[0m"))
            .unwrap_or_default();

        out.push_str(&format!(
            "\n\x1b[1;37m▸ {}\x1b[0m \x1b[2m[{}]\x1b[0m{}  \x1b[2mdb:{} ctr:{} port:{}\x1b[0m\n",
            group.name,
            group.kind.label(),
            dir_hint,
            group.databases.len(),
            group.containers.len(),
            group.ports.len()
        ));

        if matches!(opts.filter_kind, FilterKind::All | FilterKind::Databases)
            && !group.databases.is_empty()
        {
            for db in &group.databases {
                let lat = db
                    .latency_ms
                    .map(|ms| format!(" \x1b[32m{:.1}ms\x1b[0m", ms))
                    .unwrap_or_default();
                let health_col = health_ansi(db.health);
                out.push_str(&format!(
                    "  \x1b[32m[DB]\x1b[0m  {:<12} {:<28} {}{:<9}\x1b[0m  {}{}\n",
                    db.engine.label(),
                    truncate(&db.name, 28),
                    health_col,
                    db.health.badge(),
                    db.connection_hint,
                    lat
                ));
            }
        }

        if matches!(opts.filter_kind, FilterKind::All | FilterKind::Containers)
            && !group.containers.is_empty()
        {
            for c in &group.containers {
                let ports_str = format_container_ports(c);
                let health_col = health_ansi(c.health);
                let stats_str = c
                    .stats
                    .as_ref()
                    .map(|st| {
                        format!(
                            " \x1b[2mcpu:{:.1}% mem:{}\x1b[0m",
                            st.cpu_percent,
                            format_bytes(st.mem_used_bytes)
                        )
                    })
                    .unwrap_or_default();
                out.push_str(&format!(
                    "  \x1b[34m[CTR]\x1b[0m {:<30} {}{:<9}\x1b[0m  \x1b[2m{}\x1b[0m  {}{}\n",
                    truncate(&c.name, 30),
                    health_col,
                    c.health.badge(),
                    truncate(&c.image, 36),
                    ports_str,
                    stats_str
                ));
            }
        }

        if matches!(opts.filter_kind, FilterKind::All | FilterKind::Ports)
            && !group.ports.is_empty()
        {
            for p in &group.ports {
                let addrs = p.bind_addrs.join(",");
                let owner = if let Some(ref cname) = p.container_name {
                    format!("-> container {cname}:{}", p.container_port.unwrap_or(p.port))
                } else if let Some(pid) = p.pid {
                    format!("{} (pid {})", p.process_name, pid)
                } else {
                    p.process_name.clone()
                };
                out.push_str(&format!(
                    "  \x1b[33m[PRT]\x1b[0m {:<4} {:<6} {:<18} {}\n",
                    p.protocol,
                    p.port,
                    truncate(&addrs, 18),
                    owner
                ));
            }
        }
    }

    out
}

pub fn filtered_snapshot(snapshot: &Snapshot, opts: &CliRenderOptions) -> Snapshot {
    let proj_q = opts.project_filter.as_deref().map(|s| s.to_ascii_lowercase());
    let search_q = opts.search.as_deref().map(|s| s.to_ascii_lowercase());

    let mut projects = Vec::new();
    for g in &snapshot.projects {
        if !opts.include_system && g.kind == ProjectKind::SystemIde {
            continue;
        }
        if let Some(ref pq) = proj_q {
            if !g.name.to_ascii_lowercase().contains(pq) {
                continue;
            }
        }

        let mut cloned = g.clone();
        match opts.filter_kind {
            FilterKind::All => {}
            FilterKind::Databases => {
                cloned.containers.clear();
                cloned.ports.clear();
            }
            FilterKind::Containers => {
                cloned.databases.clear();
                cloned.ports.clear();
            }
            FilterKind::Ports => {
                cloned.databases.clear();
                cloned.containers.clear();
            }
        }

        if let Some(ref sq) = search_q {
            let group_matches = cloned.name.to_ascii_lowercase().contains(sq);
            if !group_matches {
                cloned.databases.retain(|d| {
                    d.name.to_ascii_lowercase().contains(sq)
                        || d.engine.label().to_ascii_lowercase().contains(sq)
                        || d.connection_hint.to_ascii_lowercase().contains(sq)
                });
                cloned.containers.retain(|c| {
                    c.name.to_ascii_lowercase().contains(sq)
                        || c.image.to_ascii_lowercase().contains(sq)
                        || c.ports.iter().any(|p| {
                            p.host_port.map(|hp| hp.to_string().contains(sq)).unwrap_or(false)
                        })
                });
                cloned.ports.retain(|p| {
                    p.port.to_string().contains(sq)
                        || p.process_name.to_ascii_lowercase().contains(sq)
                        || p.container_name
                            .as_deref()
                            .map(|c| c.to_ascii_lowercase().contains(sq))
                            .unwrap_or(false)
                });
            }
        }

        if cloned.total_items() > 0 {
            projects.push(cloned);
        }
    }

    let mut out = snapshot.clone();
    out.projects = projects;
    out
}

pub fn format_container_ports(c: &crate::model::ContainerInfo) -> String {
    if c.ports.is_empty() {
        return String::from("no exposed ports");
    }
    let parts: Vec<String> = c
        .ports
        .iter()
        .map(|p| match p.host_port {
            Some(hp) if hp == p.container_port => format!(":{hp}"),
            Some(hp) => format!(":{hp}->{}", p.container_port),
            None => format!("internal:{}", p.container_port),
        })
        .collect();
    parts.join(", ")
}

pub fn format_bytes(bytes: u64) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.1}G", b / GIB)
    } else {
        format!("{:.0}M", b / MIB)
    }
}

fn health_ansi(h: HealthState) -> &'static str {
    match h {
        HealthState::Healthy => "\x1b[32m",
        HealthState::Running => "\x1b[36m",
        HealthState::Starting => "\x1b[33m",
        HealthState::Unhealthy => "\x1b[31m",
        HealthState::Unknown => "\x1b[2m",
    }
}

fn truncate(s: &str, max_len: usize) -> String {
    if s.chars().count() <= max_len {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_len.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}
