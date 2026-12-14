use crate::collectors::database::{
    build_connection_hint, classify_process_db, probe_tcp_latency,
};
use crate::collectors::procfs::{ProcfsData, ProcessMeta};
use crate::config::Config;
use crate::model::{
    ContainerInfo, DatabaseInstance, DbEngine, DbSource, HealthState, PortEntry, ProjectGroup,
    ProjectKind, Protocol, Snapshot, SnapshotSummary,
};
use chrono::Local;
use std::collections::{BTreeMap, HashMap};
use std::net::IpAddr;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
struct ResolvedProject {
    name: String,
    kind: ProjectKind,
    working_dir: Option<String>,
}

pub fn build_snapshot(
    config: &Config,
    proc_data: ProcfsData,
    containers: Vec<ContainerInfo>,
    docker_available: bool,
    docker_error: Option<String>,
    probe_latency: bool,
    collection_ms: u64,
) -> Snapshot {
    let mut workdir_map: Vec<(PathBuf, String)> = Vec::new();
    let mut docker_port_map: HashMap<(Protocol, u16), (String, String, u16, ResolvedProject)> =
        HashMap::new();

    let mut groups_map: BTreeMap<String, ProjectGroup> = BTreeMap::new();

    // 1. Resolve and group active containers
    for container in containers {
        let resolved = resolve_container_project(&container, config);
        if let Some(ref wd) = resolved.working_dir {
            workdir_map.push((PathBuf::from(wd), resolved.name.clone()));
        }

        for p in &container.ports {
            if let Some(host_port) = p.host_port {
                docker_port_map.insert(
                    (p.protocol, host_port),
                    (
                        container.id.clone(),
                        container.name.clone(),
                        p.container_port,
                        resolved.clone(),
                    ),
                );
            }
        }

        let group = groups_map
            .entry(resolved.name.clone())
            .or_insert_with(|| ProjectGroup {
                name: resolved.name.clone(),
                kind: resolved.kind,
                working_dir: resolved.working_dir.clone(),
                databases: Vec::new(),
                containers: Vec::new(),
                ports: Vec::new(),
            });

        if group.working_dir.is_none() && resolved.working_dir.is_some() {
            group.working_dir = resolved.working_dir.clone();
        }
        if resolved.kind < group.kind {
            group.kind = resolved.kind;
        }

        // Database instance from container
        if let Some(ref engine) = container.db_engine {
            let db = build_container_db(&container, engine, &resolved.name);
            group.databases.push(db);
        }

        group.containers.push(container);
    }

    // Sort workdir_map longest path first for accurate prefix matching
    workdir_map.sort_by(|a, b| b.0.as_os_str().len().cmp(&a.0.as_os_str().len()));

    // 2. Deduplicate and correlate host listening sockets
    #[derive(Hash, PartialEq, Eq)]
    struct SocketKey {
        protocol: Protocol,
        port: u16,
        pid: Option<u32>,
    }

    struct SocketAccum {
        protocol: Protocol,
        port: u16,
        pid: Option<u32>,
        uid: u32,
        bind_addrs: Vec<String>,
    }

    let mut socket_groups: Vec<SocketAccum> = Vec::new();
    let mut key_to_idx: HashMap<SocketKey, usize> = HashMap::new();

    for sock in &proc_data.sockets {
        let pid = proc_data.inode_to_pid.get(&sock.inode).copied();
        let key = SocketKey {
            protocol: sock.protocol,
            port: sock.port,
            pid,
        };
        let addr_str = format_ip(&sock.local_ip);
        if let Some(&idx) = key_to_idx.get(&key) {
            let entry = &mut socket_groups[idx];
            if !entry.bind_addrs.contains(&addr_str) {
                entry.bind_addrs.push(addr_str);
            }
        } else {
            let idx = socket_groups.len();
            key_to_idx.insert(key, idx);
            socket_groups.push(SocketAccum {
                protocol: sock.protocol,
                port: sock.port,
                pid,
                uid: sock.uid,
                bind_addrs: vec![addr_str],
            });
        }
    }

    for acc in socket_groups {
        let proc_meta = acc.pid.and_then(|pid| proc_data.processes.get(&pid));
        let docker_match = docker_port_map.get(&(acc.protocol, acc.port));

        let is_docker_proxy = proc_meta
            .map(|m| m.comm == "docker-proxy")
            .unwrap_or(true);

        let (container_id, container_name, container_port, resolved, process_name, cmdline, cwd, is_system) =
            if let (true, Some((cid, cname, cport, proj))) = (is_docker_proxy, docker_match) {
                (
                    Some(cid.clone()),
                    Some(cname.clone()),
                    Some(*cport),
                    proj.clone(),
                    format!("docker:{}", cname),
                    None,
                    proj.working_dir.clone(),
                    false,
                )
            } else if let Some(meta) = proc_meta {
                let sys = config.is_system_process(&meta.comm)
                    || config.is_system_process(&meta.display_name);
                let proj = if sys {
                    ResolvedProject {
                        name: "System & IDE".to_string(),
                        kind: ProjectKind::SystemIde,
                        working_dir: None,
                    }
                } else {
                    resolve_process_project(meta, &workdir_map, config)
                };
                (
                    None,
                    None,
                    None,
                    proj,
                    meta.display_name.clone(),
                    meta.cmdline.clone(),
                    meta.cwd.clone(),
                    sys,
                )
            } else {
                // Root or unowned host listener not mapped to Docker
                let sys = true;
                (
                    None,
                    None,
                    None,
                    ResolvedProject {
                        name: "System & IDE".to_string(),
                        kind: ProjectKind::SystemIde,
                        working_dir: None,
                    },
                    format!("uid:{}", acc.uid),
                    None,
                    None,
                    sys,
                )
            };

        let mut bind_addrs = acc.bind_addrs;
        bind_addrs.sort();

        let port_entry = PortEntry {
            protocol: acc.protocol,
            port: acc.port,
            bind_addrs: bind_addrs.clone(),
            pid: acc.pid,
            uid: acc.uid,
            process_name: process_name.clone(),
            cmdline: cmdline.clone(),
            cwd: cwd.clone(),
            container_id: container_id.clone(),
            container_name: container_name.clone(),
            container_port,
            is_system,
            project: resolved.name.clone(),
        };

        let group = groups_map
            .entry(resolved.name.clone())
            .or_insert_with(|| ProjectGroup {
                name: resolved.name.clone(),
                kind: resolved.kind,
                working_dir: resolved.working_dir.clone(),
                databases: Vec::new(),
                containers: Vec::new(),
                ports: Vec::new(),
            });

        if group.working_dir.is_none() && resolved.working_dir.is_some() {
            group.working_dir = resolved.working_dir.clone();
        }

        // Local native database process detection
        if container_id.is_none() {
            if let Some(meta) = proc_meta {
                if let Some(engine) =
                    classify_process_db(&meta.comm, meta.cmdline.as_deref(), acc.port)
                {
                    let primary_host = bind_addrs.first().map(|s| s.as_str());
                    let hint = build_connection_hint(
                        &engine,
                        primary_host,
                        Some(acc.port),
                        None,
                        &[],
                        None,
                    );
                    group.databases.push(DatabaseInstance {
                        id: format!("pid:{}:{}", meta.pid, acc.port),
                        name: meta.display_name.clone(),
                        engine,
                        source: DbSource::LocalProcess,
                        project: resolved.name.clone(),
                        host_addr: primary_host.map(|s| s.to_string()),
                        host_port: Some(acc.port),
                        internal_port: None,
                        status: "active".to_string(),
                        health: HealthState::Running,
                        latency_ms: None,
                        connection_hint: hint,
                        container_id: None,
                        pid: Some(meta.pid),
                        image_or_path: meta
                            .cmdline
                            .clone()
                            .unwrap_or_else(|| meta.comm.clone()),
                        networks: Vec::new(),
                    });
                }
            }
        }

        group.ports.push(port_entry);
    }

    // 3. Open SQLite / DuckDB files held by active project processes
    for open_db in proc_data.open_db_files {
        let proj = proc_data
            .processes
            .get(&open_db.pid)
            .map(|m| resolve_process_project(m, &workdir_map, config))
            .unwrap_or_else(|| ResolvedProject {
                name: open_db.process_name.clone(),
                kind: ProjectKind::Standalone,
                working_dir: open_db.cwd.clone(),
            });

        let group = groups_map
            .entry(proj.name.clone())
            .or_insert_with(|| ProjectGroup {
                name: proj.name.clone(),
                kind: proj.kind,
                working_dir: proj.working_dir.clone(),
                databases: Vec::new(),
                containers: Vec::new(),
                ports: Vec::new(),
            });

        let file_name = Path::new(&open_db.path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&open_db.path)
            .to_string();

        let engine = if open_db.path.to_ascii_lowercase().ends_with(".duckdb") {
            DbEngine::Other("DuckDB".to_string())
        } else {
            DbEngine::Sqlite
        };

        group.databases.push(DatabaseInstance {
            id: format!("file:{}:{}", open_db.pid, open_db.path),
            name: format!("{} ({})", file_name, open_db.process_name),
            engine: engine.clone(),
            source: DbSource::OpenFile,
            project: proj.name,
            host_addr: None,
            host_port: None,
            internal_port: None,
            status: format!("open by pid {}", open_db.pid),
            health: HealthState::Running,
            latency_ms: None,
            connection_hint: build_connection_hint(&engine, None, None, None, &[], Some(&open_db.path)),
            container_id: None,
            pid: Some(open_db.pid),
            image_or_path: open_db.path,
            networks: Vec::new(),
        });
    }

    // 4. Sort items inside each project and optionally probe DB TCP latency in parallel
    let mut projects: Vec<ProjectGroup> = groups_map.into_values().collect();
    for g in &mut projects {
        g.databases.sort_by(|a, b| a.name.cmp(&b.name));
        g.containers.sort_by(|a, b| a.name.cmp(&b.name));
        g.ports.sort_by_key(|p| (p.port, p.protocol));
    }

    if probe_latency {
        probe_all_databases(&mut projects);
    }

    projects.sort_by(|a, b| {
        let rank = |k: ProjectKind| match k {
            ProjectKind::Compose | ProjectKind::Workspace => 0,
            ProjectKind::Standalone => 1,
            ProjectKind::SystemIde => 2,
        };
        rank(a.kind)
            .cmp(&rank(b.kind))
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
    });

    let summary = compute_summary(&projects);

    Snapshot {
        collected_at: Local::now().format("%H:%M:%S").to_string(),
        collection_ms,
        docker_available,
        docker_error,
        projects,
        summary,
        raw_container_labels: BTreeMap::new(),
    }
}

fn probe_all_databases(projects: &mut [ProjectGroup]) {
    let targets: Vec<(usize, usize, String, u16)> = projects
        .iter()
        .enumerate()
        .flat_map(|(gi, g)| {
            g.databases.iter().enumerate().filter_map(move |(di, d)| {
                let port = d.host_port?;
                let host = d.host_addr.as_deref().unwrap_or("127.0.0.1").to_string();
                Some((gi, di, host, port))
            })
        })
        .collect();

    if targets.is_empty() {
        return;
    }

    let results: Vec<(usize, usize, Option<f64>)> = std::thread::scope(|scope| {
        let handles: Vec<_> = targets
            .iter()
            .map(|(gi, di, host, port)| {
                scope.spawn(move || (*gi, *di, probe_tcp_latency(host, *port)))
            })
            .collect();
        handles.into_iter().filter_map(|h| h.join().ok()).collect()
    });

    for (gi, di, lat) in results {
        projects[gi].databases[di].latency_ms = lat;
    }
}

fn build_container_db(c: &ContainerInfo, engine: &DbEngine, project: &str) -> DatabaseInstance {
    // Prefer published host port; prefer TCP
    let primary_mapping = c
        .ports
        .iter()
        .find(|p| p.host_port.is_some() && p.protocol == Protocol::Tcp)
        .or_else(|| c.ports.iter().find(|p| p.protocol == Protocol::Tcp))
        .or_else(|| c.ports.first());

    let host_addr = primary_mapping.and_then(|p| p.host_ip.clone());
    let host_port = primary_mapping.and_then(|p| p.host_port);
    let internal_port = primary_mapping
        .map(|p| p.container_port)
        .or_else(|| engine.default_port());

    let connection_hint = build_connection_hint(
        engine,
        host_addr.as_deref(),
        host_port,
        internal_port,
        &c.networks,
        None,
    );

    DatabaseInstance {
        id: format!("container:{}", c.short_id),
        name: c.name.clone(),
        engine: engine.clone(),
        source: DbSource::Container,
        project: project.to_string(),
        host_addr,
        host_port,
        internal_port,
        status: c.status.clone(),
        health: c.health,
        latency_ms: None,
        connection_hint,
        container_id: Some(c.id.clone()),
        pid: None,
        image_or_path: c.image.clone(),
        networks: c.networks.clone(),
    }
}

fn resolve_container_project(c: &ContainerInfo, config: &Config) -> ResolvedProject {
    if let Some(alias) = config.aliases.get(&c.name) {
        return ResolvedProject {
            name: alias.clone(),
            kind: ProjectKind::Compose,
            working_dir: c.working_dir.clone(),
        };
    }

    if let Some(ref compose_proj) = c.compose_project {
        let name = config
            .aliases
            .get(compose_proj)
            .cloned()
            .unwrap_or_else(|| compose_proj.clone());
        return ResolvedProject {
            name,
            kind: ProjectKind::Compose,
            working_dir: c.working_dir.clone(),
        };
    }

    // Check non-default Docker networks (e.g. `myproj_default`)
    for net in &c.networks {
        if !matches!(net.as_str(), "bridge" | "host" | "none") {
            let trimmed = net
                .strip_suffix("_default")
                .or_else(|| net.strip_suffix("-default"))
                .unwrap_or(net);
            if !trimmed.is_empty() {
                let name = config
                    .aliases
                    .get(trimmed)
                    .cloned()
                    .unwrap_or_else(|| trimmed.to_string());
                return ResolvedProject {
                    name,
                    kind: ProjectKind::Compose,
                    working_dir: c.working_dir.clone(),
                };
            }
        }
    }

    // Check bind mounts under configured project roots
    for src in &c.mount_sources {
        if let Some((proj_name, proj_dir)) = match_project_roots(Path::new(src), config) {
            let name = config.aliases.get(&proj_name).cloned().unwrap_or(proj_name);
            return ResolvedProject {
                name,
                kind: ProjectKind::Workspace,
                working_dir: Some(proj_dir),
            };
        }
    }

    ResolvedProject {
        name: c.name.clone(),
        kind: ProjectKind::Standalone,
        working_dir: c.working_dir.clone(),
    }
}

fn resolve_process_project(
    meta: &ProcessMeta,
    workdir_map: &[(PathBuf, String)],
    config: &Config,
) -> ResolvedProject {
    if let Some(alias) = config.aliases.get(&meta.display_name) {
        return ResolvedProject {
            name: alias.clone(),
            kind: ProjectKind::Workspace,
            working_dir: meta.cwd.clone(),
        };
    }

    if let Some(ref cwd) = meta.cwd {
        let cwd_path = Path::new(cwd);

        // 1. Match against active Compose project working directories
        for (wd, proj_name) in workdir_map {
            if cwd_path.starts_with(wd) {
                return ResolvedProject {
                    name: proj_name.clone(),
                    kind: ProjectKind::Compose,
                    working_dir: Some(wd.to_string_lossy().into_owned()),
                };
            }
        }

        // 2. Match against configured project roots (longest prefix match)
        if let Some((proj_name, proj_dir)) = match_project_roots(cwd_path, config) {
            let name = config.aliases.get(&proj_name).cloned().unwrap_or(proj_name);
            return ResolvedProject {
                name,
                kind: ProjectKind::Workspace,
                working_dir: Some(proj_dir),
            };
        }

        // 3. Walk up from cwd looking for project markers (.git, Cargo.toml, package.json, etc.)
        if let Some((proj_name, proj_dir)) = find_project_marker(cwd_path) {
            let name = config.aliases.get(&proj_name).cloned().unwrap_or(proj_name);
            return ResolvedProject {
                name,
                kind: ProjectKind::Workspace,
                working_dir: Some(proj_dir),
            };
        }
    }

    // 4. Fallback: extract script folder if cmdline runs a local script (e.g. `node /tmp/imglyref/server`)
    if let Some(ref cmd) = meta.cmdline {
        for tok in cmd.split_whitespace().skip(1) {
            if !tok.starts_with('-') && tok.starts_with('/') {
                let p = Path::new(tok);
                if let Some((proj_name, proj_dir)) = match_project_roots(p, config) {
                    return ResolvedProject {
                        name: proj_name,
                        kind: ProjectKind::Workspace,
                        working_dir: Some(proj_dir),
                    };
                }
                if let Some(parent) = p.parent() {
                    if let Some(dir_name) = parent.file_name().and_then(|n| n.to_str()) {
                        if dir_name != "bin" && dir_name != "tmp" {
                            return ResolvedProject {
                                name: dir_name.to_string(),
                                kind: ProjectKind::Standalone,
                                working_dir: Some(parent.to_string_lossy().into_owned()),
                            };
                        }
                    }
                }
            }
        }
    }

    ResolvedProject {
        name: meta.display_name.clone(),
        kind: ProjectKind::Standalone,
        working_dir: meta.cwd.clone(),
    }
}

pub fn match_project_roots(path: &Path, config: &Config) -> Option<(String, String)> {
    let mut best: Option<(&PathBuf, usize)> = None;
    for root in &config.project_roots {
        if path.starts_with(root) {
            let len = root.as_os_str().len();
            if best.map(|(_, l)| len > l).unwrap_or(true) {
                best = Some((root, len));
            }
        }
    }
    let (root, _) = best?;
    let rel = path.strip_prefix(root).ok()?;
    let first = rel.components().next()?;
    let name = first.as_os_str().to_str()?.to_string();
    if name.is_empty() {
        return None;
    }
    let proj_dir = root.join(&name).to_string_lossy().into_owned();
    Some((name, proj_dir))
}

fn find_project_marker(start: &Path) -> Option<(String, String)> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut cur = Some(start);
    while let Some(dir) = cur {
        if let Some(ref h) = home {
            if dir == h.as_path() {
                break;
            }
        }
        if dir == Path::new("/") || dir == Path::new("/tmp") {
            break;
        }
        const MARKERS: &[&str] = &[
            ".git",
            "Cargo.toml",
            "package.json",
            "pyproject.toml",
            "docker-compose.yml",
            "compose.yaml",
            "go.mod",
        ];
        if MARKERS.iter().any(|m| dir.join(m).exists()) {
            let name = dir
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("project")
                .to_string();
            return Some((name, dir.to_string_lossy().into_owned()));
        }
        cur = dir.parent();
    }
    None
}

fn format_ip(ip: &IpAddr) -> String {
    match ip {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                v4.to_string()
            } else {
                v6.to_string()
            }
        }
    }
}

fn compute_summary(projects: &[ProjectGroup]) -> SnapshotSummary {
    let mut dev_projects = 0;
    let mut active_databases = 0;
    let mut active_containers = 0;
    let mut active_ports = 0;
    let mut system_ports = 0;
    let mut unhealthy_count = 0;

    for g in projects {
        if g.kind != ProjectKind::SystemIde {
            dev_projects += 1;
        }
        active_databases += g.databases.len();
        active_containers += g.containers.len();
        for p in &g.ports {
            if p.is_system {
                system_ports += 1;
            } else {
                active_ports += 1;
            }
        }
        unhealthy_count += g
            .containers
            .iter()
            .filter(|c| c.health == HealthState::Unhealthy)
            .count();
    }

    SnapshotSummary {
        total_projects: projects.len(),
        dev_projects,
        active_databases,
        active_containers,
        active_ports,
        system_ports,
        unhealthy_count,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collectors::procfs::RawSocket;
    use crate::model::ContainerPortMapping;
    use std::net::Ipv4Addr;

    #[test]
    fn groups_compose_container_and_cwd_process_under_same_project() {
        let cfg = Config::default();
        let mut proc_data = ProcfsData::default();
        // Root-owned docker-proxy port 54332 (no PID visible)
        proc_data.sockets.push(RawSocket {
            protocol: Protocol::Tcp,
            local_ip: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            port: 54332,
            uid: 0,
            inode: 111,
        });
        // Local Next.js server running in quirona workdir
        proc_data.sockets.push(RawSocket {
            protocol: Protocol::Tcp,
            local_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            port: 3100,
            uid: 1000,
            inode: 222,
        });
        proc_data.inode_to_pid.insert(222, 9999);
        proc_data.processes.insert(
            9999,
            ProcessMeta {
                pid: 9999,
                comm: "next-server (v1".to_string(),
                cmdline: Some("next-server (v15.5.29)".to_string()),
                cwd: Some("/tmp/test-quirona".to_string()),
                display_name: "next-server".to_string(),
            },
        );

        let containers = vec![ContainerInfo {
            id: "abc123456789".to_string(),
            short_id: "abc123456789".to_string(),
            name: "supabase_db_quirona".to_string(),
            image: "public.ecr.aws/supabase/postgres:17.12.0.000".to_string(),
            state: "running".to_string(),
            status: "Up 2 hours (healthy)".to_string(),
            health: HealthState::Healthy,
            compose_project: Some("quirona".to_string()),
            compose_service: Some("db".to_string()),
            working_dir: Some("/tmp/test-quirona".to_string()),
            networks: vec!["quirona_default".to_string()],
            mount_sources: vec![],
            ports: vec![ContainerPortMapping {
                protocol: Protocol::Tcp,
                host_ip: Some("0.0.0.0".to_string()),
                host_port: Some(54332),
                container_port: 5432,
            }],
            db_engine: Some(DbEngine::SupabasePostgres),
            created_ts: 0,
            stats: None,
        }];

        let snap = build_snapshot(&cfg, proc_data, containers, true, None, false, 5);
        assert_eq!(snap.projects.len(), 1);
        let q = &snap.projects[0];
        assert_eq!(q.name, "quirona");
        assert_eq!(q.databases.len(), 1);
        assert_eq!(q.containers.len(), 1);
        assert_eq!(q.ports.len(), 2);
        assert!(q.ports.iter().any(|p| p.port == 3100 && p.process_name == "next-server"));
        assert!(q
            .ports
            .iter()
            .any(|p| p.port == 54332 && p.container_name.as_deref() == Some("supabase_db_quirona")));
    }
}
