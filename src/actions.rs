use crate::collectors::docker::{restart_container, stop_container};
use crate::model::{ProjectGroup, ProjectKind};
use std::collections::BTreeMap;

#[derive(Debug, Clone)]
pub struct ProjectActionTargets {
    pub project: String,
    pub containers: Vec<(String, String)>,
    pub processes: Vec<(u32, String)>,
}

pub fn collect_project_targets(group: &ProjectGroup) -> Result<ProjectActionTargets, String> {
    if group.kind == ProjectKind::SystemIde {
        return Err("Bulk stop/restart is disabled for System & IDE".to_string());
    }

    let mut containers_map: BTreeMap<String, String> = BTreeMap::new();
    for c in &group.containers {
        containers_map.insert(c.id.clone(), c.name.clone());
    }

    let mut procs_map: BTreeMap<u32, String> = BTreeMap::new();
    for p in &group.ports {
        if p.container_id.is_none() && !p.is_system {
            if let Some(pid) = p.pid {
                procs_map.insert(pid, p.process_name.clone());
            }
        }
    }
    for d in &group.databases {
        if d.container_id.is_none() {
            if let Some(pid) = d.pid {
                procs_map.entry(pid).or_insert_with(|| d.name.clone());
            }
        }
    }

    let containers: Vec<(String, String)> = containers_map.into_iter().collect();
    let processes: Vec<(u32, String)> = procs_map.into_iter().collect();

    if containers.is_empty() && processes.is_empty() {
        return Err(format!("No stoppable active targets in '{}'", group.name));
    }

    Ok(ProjectActionTargets {
        project: group.name.clone(),
        containers,
        processes,
    })
}

pub fn stop_project(socket_path: &str, targets: &ProjectActionTargets) -> (String, bool) {
    let ctr_results: Vec<(String, Result<(), String>)> = std::thread::scope(|scope| {
        let handles: Vec<_> = targets
            .containers
            .iter()
            .map(|(id, name)| {
                scope.spawn(move || (name.clone(), stop_container(socket_path, id)))
            })
            .collect();
        handles.into_iter().filter_map(|h| h.join().ok()).collect()
    });

    let mut ctr_ok = 0usize;
    let mut errors = Vec::new();
    for (name, res) in ctr_results {
        match res {
            Ok(()) => ctr_ok += 1,
            Err(e) => errors.push(format!("{name}: {e}")),
        }
    }

    let mut proc_ok = 0usize;
    for (pid, name) in &targets.processes {
        match kill_pid(*pid) {
            Ok(()) => proc_ok += 1,
            Err(e) => errors.push(format!("{name}({pid}): {e}")),
        }
    }

    if errors.is_empty() {
        (
            format!(
                "Stopped '{}': {} container(s), {} process(es)",
                targets.project, ctr_ok, proc_ok
            ),
            false,
        )
    } else {
        (
            format!(
                "Partial stop '{}' ({} ok): {}",
                targets.project,
                ctr_ok + proc_ok,
                errors.join("; ")
            ),
            true,
        )
    }
}

pub fn restart_project(socket_path: &str, targets: &ProjectActionTargets) -> (String, bool) {
    if targets.containers.is_empty() {
        return (
            format!(
                "'{}' has no Docker containers ({} local process(es) cannot be auto-restarted)",
                targets.project,
                targets.processes.len()
            ),
            true,
        );
    }

    let ctr_results: Vec<(String, Result<(), String>)> = std::thread::scope(|scope| {
        let handles: Vec<_> = targets
            .containers
            .iter()
            .map(|(id, name)| {
                scope.spawn(move || (name.clone(), restart_container(socket_path, id)))
            })
            .collect();
        handles.into_iter().filter_map(|h| h.join().ok()).collect()
    });

    let mut ctr_ok = 0usize;
    let mut errors = Vec::new();
    for (name, res) in ctr_results {
        match res {
            Ok(()) => ctr_ok += 1,
            Err(e) => errors.push(format!("{name}: {e}")),
        }
    }

    let skipped_note = if targets.processes.is_empty() {
        String::new()
    } else {
        format!(" ({} local process(es) skipped)", targets.processes.len())
    };

    if errors.is_empty() {
        (
            format!(
                "Restarted {} container(s) in '{}'{}",
                ctr_ok, targets.project, skipped_note
            ),
            false,
        )
    } else {
        (
            format!(
                "Partial restart '{}' ({} ok): {}",
                targets.project,
                ctr_ok,
                errors.join("; ")
            ),
            true,
        )
    }
}

pub fn kill_pid(pid: u32) -> Result<(), String> {
    if let Some(unit) = systemd_user_service_for_pid(pid) {
        let st = std::process::Command::new("systemctl")
            .args(["--user", "stop", &unit])
            .status()
            .map_err(|e| format!("failed to invoke systemctl: {e}"))?;
        if st.success() {
            return Ok(());
        }
        return Err(format!("systemctl --user stop {unit} exited with {st}"));
    }

    let st = std::process::Command::new("kill")
        .arg("-TERM")
        .arg(pid.to_string())
        .status()
        .map_err(|e| format!("failed to invoke kill: {e}"))?;
    if st.success() {
        Ok(())
    } else {
        Err(format!("kill exited with {st}"))
    }
}

pub fn systemd_user_service_for_pid(pid: u32) -> Option<String> {
    let raw = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    parse_systemd_user_service(&raw)
}

pub fn parse_systemd_user_service(cgroup: &str) -> Option<String> {
    for line in cgroup.lines() {
        let path = line.split(':').next_back()?;
        if !path.contains("/user@") {
            continue;
        }
        let unit = path.rsplit('/').next()?;
        if unit.ends_with(".service") && !unit.starts_with("user@") {
            return Some(unit.to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ContainerInfo, HealthState, PortEntry, Protocol};

    #[test]
    fn collects_unique_targets_and_blocks_system_group() {
        let sys = ProjectGroup {
            name: "System & IDE".to_string(),
            kind: ProjectKind::SystemIde,
            working_dir: None,
            databases: vec![],
            containers: vec![],
            ports: vec![PortEntry {
                protocol: Protocol::Tcp,
                port: 6768,
                bind_addrs: vec!["0.0.0.0".to_string()],
                pid: Some(1234),
                uid: 1000,
                process_name: "orca-ide".to_string(),
                cmdline: None,
                cwd: None,
                container_id: None,
                container_name: None,
                container_port: None,
                is_system: true,
                project: "System & IDE".to_string(),
            }],
        };
        assert!(collect_project_targets(&sys).is_err());

        let proj = ProjectGroup {
            name: "quirona".to_string(),
            kind: ProjectKind::Compose,
            working_dir: Some("/tmp/quirona".to_string()),
            databases: vec![],
            containers: vec![ContainerInfo {
                id: "c1".to_string(),
                short_id: "c1".to_string(),
                name: "supabase_db_quirona".to_string(),
                image: "postgres:17".to_string(),
                state: "running".to_string(),
                status: "Up".to_string(),
                health: HealthState::Healthy,
                compose_project: Some("quirona".to_string()),
                compose_service: Some("db".to_string()),
                working_dir: Some("/tmp/quirona".to_string()),
                networks: vec![],
                mount_sources: vec![],
                ports: vec![],
                db_engine: None,
                created_ts: 0,
                stats: None,
            }],
            ports: vec![
                PortEntry {
                    protocol: Protocol::Tcp,
                    port: 3100,
                    bind_addrs: vec!["::".to_string()],
                    pid: Some(9001),
                    uid: 1000,
                    process_name: "next-server".to_string(),
                    cmdline: None,
                    cwd: None,
                    container_id: None,
                    container_name: None,
                    container_port: None,
                    is_system: false,
                    project: "quirona".to_string(),
                },
                // Duplicate PID on second port should be deduplicated
                PortEntry {
                    protocol: Protocol::Tcp,
                    port: 3101,
                    bind_addrs: vec!["::".to_string()],
                    pid: Some(9001),
                    uid: 1000,
                    process_name: "next-server".to_string(),
                    cmdline: None,
                    cwd: None,
                    container_id: None,
                    container_name: None,
                    container_port: None,
                    is_system: false,
                    project: "quirona".to_string(),
                },
            ],
        };

        let targets = collect_project_targets(&proj).unwrap();
        assert_eq!(targets.containers.len(), 1);
        assert_eq!(targets.processes.len(), 1);
        assert_eq!(targets.processes[0], (9001, "next-server".to_string()));
    }

    #[test]
    fn detects_systemd_user_service_from_cgroup() {
        let cg = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/n8n-notify-bridge.service\n";
        assert_eq!(
            parse_systemd_user_service(cg).as_deref(),
            Some("n8n-notify-bridge.service")
        );
        let root_cg = "0::/user.slice/user-1000.slice/user@1000.service/session-2.scope\n";
        assert_eq!(parse_systemd_user_service(root_cg), None);
    }
}
