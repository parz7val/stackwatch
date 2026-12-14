use crate::collectors::database::classify_container_db;
use crate::model::{ContainerInfo, ContainerPortMapping, ContainerStats, HealthState, Protocol};
use serde::Deserialize;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

#[derive(Debug, Deserialize)]
struct DockerContainerJson {
    #[serde(rename = "Id")]
    id: String,
    #[serde(rename = "Names", default)]
    names: Vec<String>,
    #[serde(rename = "Image", default)]
    image: String,
    #[serde(rename = "State", default)]
    state: String,
    #[serde(rename = "Status", default)]
    status: String,
    #[serde(rename = "Created", default)]
    created: i64,
    #[serde(rename = "Labels", default)]
    labels: HashMap<String, String>,
    #[serde(rename = "Ports", default)]
    ports: Vec<DockerPortJson>,
    #[serde(rename = "Mounts", default)]
    mounts: Vec<DockerMountJson>,
    #[serde(rename = "HostConfig")]
    host_config: Option<DockerHostConfigJson>,
    #[serde(rename = "NetworkSettings")]
    network_settings: Option<DockerNetworkSettingsJson>,
}

#[derive(Debug, Deserialize)]
struct DockerHostConfigJson {
    #[serde(rename = "NetworkMode", default)]
    network_mode: String,
}

#[derive(Debug, Deserialize)]
struct DockerPortJson {
    #[serde(rename = "IP")]
    ip: Option<String>,
    #[serde(rename = "PrivatePort")]
    private_port: u16,
    #[serde(rename = "PublicPort")]
    public_port: Option<u16>,
    #[serde(rename = "Type", default)]
    kind: String,
}

#[derive(Debug, Deserialize)]
struct DockerMountJson {
    #[serde(rename = "Type", default)]
    kind: String,
    #[serde(rename = "Source", default)]
    source: String,
}

#[derive(Debug, Deserialize)]
struct DockerNetworkSettingsJson {
    #[serde(rename = "Networks", default)]
    networks: HashMap<String, serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct DockerStatsJson {
    cpu_stats: Option<DockerCpuStats>,
    precpu_stats: Option<DockerCpuStats>,
    memory_stats: Option<DockerMemoryStats>,
}

#[derive(Debug, Deserialize)]
struct DockerCpuStats {
    cpu_usage: Option<DockerCpuUsage>,
    system_cpu_usage: Option<u64>,
    online_cpus: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct DockerCpuUsage {
    total_usage: Option<u64>,
    percpu_usage: Option<Vec<u64>>,
}

#[derive(Debug, Deserialize)]
struct DockerMemoryStats {
    usage: Option<u64>,
    limit: Option<u64>,
    stats: Option<HashMap<String, u64>>,
}

pub fn fetch_active_containers(socket_path: &str) -> Result<Vec<ContainerInfo>, String> {
    if !Path::new(socket_path).exists() {
        return Err(format!("Docker socket not found: {socket_path}"));
    }

    let body = unix_http_request(socket_path, "GET", "/containers/json", Duration::from_secs(3))?;
    let raw: Vec<DockerContainerJson> =
        serde_json::from_slice(&body).map_err(|e| format!("Docker JSON parse error: {e}"))?;

    let mut containers = Vec::new();
    for item in raw {
        if !item.state.eq_ignore_ascii_case("running") {
            continue;
        }

        let name = item
            .names
            .first()
            .map(|n| n.trim_start_matches('/').to_string())
            .unwrap_or_else(|| item.id.chars().take(12).collect());

        let compose_project = item
            .labels
            .get("com.docker.compose.project")
            .or_else(|| item.labels.get("com.supabase.cli.project"))
            .cloned();

        let compose_service = item.labels.get("com.docker.compose.service").cloned();

        let working_dir = item
            .labels
            .get("com.docker.compose.project.working_dir")
            .or_else(|| item.labels.get("com.supabase.cli.workdir"))
            .cloned();

        let mut networks: Vec<String> = item
            .network_settings
            .map(|ns| ns.networks.into_keys().collect())
            .unwrap_or_default();
        if networks.is_empty() {
            if let Some(hc) = item.host_config {
                if !hc.network_mode.is_empty() && hc.network_mode != "default" {
                    networks.push(hc.network_mode);
                }
            }
        }
        networks.sort();

        let mount_sources: Vec<String> = item
            .mounts
            .into_iter()
            .filter(|m| m.kind == "bind" && !m.source.is_empty())
            .map(|m| m.source)
            .collect();

        let mut ports: Vec<ContainerPortMapping> = item
            .ports
            .into_iter()
            .map(|p| ContainerPortMapping {
                protocol: if p.kind.eq_ignore_ascii_case("udp") {
                    Protocol::Udp
                } else {
                    Protocol::Tcp
                },
                host_ip: p.ip,
                host_port: p.public_port,
                container_port: p.private_port,
            })
            .collect();

        // Deduplicate IPv4 0.0.0.0 and IPv6 :: mappings for identical host_port->container_port
        ports = dedup_container_ports(ports);

        let health = parse_health(&item.status);
        let db_engine = classify_container_db(
            &item.image,
            &name,
            compose_service.as_deref(),
            &ports,
        );

        let short_id = item.id.chars().take(12).collect();

        containers.push(ContainerInfo {
            id: item.id,
            short_id,
            name,
            image: item.image,
            state: item.state,
            status: item.status,
            health,
            compose_project,
            compose_service,
            working_dir,
            networks,
            mount_sources,
            ports,
            db_engine,
            created_ts: item.created,
            stats: None,
        });
    }

    Ok(containers)
}

fn dedup_container_ports(ports: Vec<ContainerPortMapping>) -> Vec<ContainerPortMapping> {
    let mut seen: Vec<ContainerPortMapping> = Vec::new();
    for p in ports {
        if let Some(existing) = seen.iter_mut().find(|e| {
            e.protocol == p.protocol
                && e.host_port == p.host_port
                && e.container_port == p.container_port
        }) {
            if existing.host_ip.as_deref() == Some("::") && p.host_ip.as_deref() == Some("0.0.0.0") {
                existing.host_ip = Some("0.0.0.0".to_string());
            }
        } else {
            seen.push(p);
        }
    }
    seen.sort_by_key(|p| (p.host_port.unwrap_or(u16::MAX), p.container_port));
    seen
}

fn parse_health(status: &str) -> HealthState {
    let lower = status.to_ascii_lowercase();
    if lower.contains("(unhealthy)") {
        HealthState::Unhealthy
    } else if lower.contains("(healthy)") {
        HealthState::Healthy
    } else if lower.contains("starting") {
        HealthState::Starting
    } else if lower.starts_with("up") {
        HealthState::Running
    } else {
        HealthState::Unknown
    }
}

pub fn populate_stats(socket_path: &str, containers: &mut [ContainerInfo]) {
    let ids: Vec<String> = containers.iter().map(|c| c.id.clone()).collect();
    let results: Vec<Option<ContainerStats>> = std::thread::scope(|scope| {
        let handles: Vec<_> = ids
            .iter()
            .map(|id| scope.spawn(|| fetch_single_stats(socket_path, id)))
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().ok().flatten())
            .collect()
    });

    for (c, st) in containers.iter_mut().zip(results) {
        c.stats = st;
    }
}

pub fn fetch_single_stats(socket_path: &str, id: &str) -> Option<ContainerStats> {
    let path = format!("/containers/{id}/stats?stream=false&one-shot=true");
    let body = unix_http_request(socket_path, "GET", &path, Duration::from_secs(3)).ok()?;
    let parsed: DockerStatsJson = serde_json::from_slice(&body).ok()?;

    let cpu_percent = compute_cpu_percent(&parsed);
    let mem = parsed.memory_stats?;
    let usage = mem.usage.unwrap_or(0);
    let cache = mem
        .stats
        .as_ref()
        .and_then(|s| s.get("inactive_file").or_else(|| s.get("cache")).copied())
        .unwrap_or(0);
    let mem_used_bytes = usage.saturating_sub(cache);
    let mem_limit_bytes = mem.limit.unwrap_or(0);

    Some(ContainerStats {
        cpu_percent,
        mem_used_bytes,
        mem_limit_bytes,
    })
}

fn compute_cpu_percent(parsed: &DockerStatsJson) -> f64 {
    let (Some(cur), Some(pre)) = (&parsed.cpu_stats, &parsed.precpu_stats) else {
        return 0.0;
    };
    let cur_total = cur.cpu_usage.as_ref().and_then(|u| u.total_usage).unwrap_or(0);
    let pre_total = pre.cpu_usage.as_ref().and_then(|u| u.total_usage).unwrap_or(0);
    let cur_sys = cur.system_cpu_usage.unwrap_or(0);
    let pre_sys = pre.system_cpu_usage.unwrap_or(0);

    let cpu_delta = cur_total.saturating_sub(pre_total) as f64;
    let sys_delta = cur_sys.saturating_sub(pre_sys) as f64;
    if sys_delta <= 0.0 || cpu_delta <= 0.0 {
        return 0.0;
    }
    let online_cpus = cur
        .online_cpus
        .or_else(|| {
            cur.cpu_usage
                .as_ref()
                .and_then(|u| u.percpu_usage.as_ref().map(|v| v.len() as u64))
        })
        .unwrap_or(1)
        .max(1) as f64;
    (cpu_delta / sys_delta) * online_cpus * 100.0
}

pub fn fetch_container_logs(socket_path: &str, id: &str, tail: usize) -> Result<Vec<String>, String> {
    let path = format!("/containers/{id}/logs?stdout=1&stderr=1&tail={tail}");
    let raw = unix_http_request(socket_path, "GET", &path, Duration::from_secs(3))?;
    Ok(decode_docker_log_stream(&raw))
}

pub fn restart_container(socket_path: &str, id: &str) -> Result<(), String> {
    let path = format!("/containers/{id}/restart?t=5");
    unix_http_request(socket_path, "POST", &path, Duration::from_secs(15))?;
    Ok(())
}

pub fn stop_container(socket_path: &str, id: &str) -> Result<(), String> {
    let path = format!("/containers/{id}/stop?t=5");
    unix_http_request(socket_path, "POST", &path, Duration::from_secs(15))?;
    Ok(())
}

pub fn decode_docker_log_stream(raw: &[u8]) -> Vec<String> {
    let mut pos = 0;
    let mut lines = Vec::new();
    let mut looks_multiplexed = raw.len() >= 8 && matches!(raw[0], 0 | 1 | 2) && raw[1] == 0 && raw[2] == 0 && raw[3] == 0;

    if looks_multiplexed {
        let mut text_buf = Vec::new();
        while pos + 8 <= raw.len() {
            let stream_type = raw[pos];
            if !matches!(stream_type, 0 | 1 | 2) || raw[pos + 1] != 0 || raw[pos + 2] != 0 || raw[pos + 3] != 0 {
                looks_multiplexed = false;
                break;
            }
            let size = u32::from_be_bytes([raw[pos + 4], raw[pos + 5], raw[pos + 6], raw[pos + 7]]) as usize;
            pos += 8;
            if pos + size > raw.len() {
                text_buf.extend_from_slice(&raw[pos..]);
                break;
            }
            text_buf.extend_from_slice(&raw[pos..pos + size]);
            pos += size;
        }
        if looks_multiplexed {
            let s = String::from_utf8_lossy(&text_buf);
            return s.lines().map(|l| l.to_string()).collect();
        }
    }

    let s = String::from_utf8_lossy(raw);
    for l in s.lines() {
        lines.push(l.to_string());
    }
    lines
}

fn unix_http_request(
    socket_path: &str,
    method: &str,
    path: &str,
    timeout: Duration,
) -> Result<Vec<u8>, String> {
    let mut stream =
        UnixStream::connect(socket_path).map_err(|e| format!("Cannot connect to {socket_path}: {e}"))?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|e| format!("Socket timeout error: {e}"))?;
    stream
        .set_write_timeout(Some(Duration::from_secs(2)))
        .map_err(|e| format!("Socket write timeout error: {e}"))?;

    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nUser-Agent: stackwatch/0.1\r\nConnection: close\r\n\r\n"
    );
    stream
        .write_all(req.as_bytes())
        .map_err(|e| format!("Socket write error: {e}"))?;

    let mut response = Vec::new();
    stream
        .read_to_end(&mut response)
        .map_err(|e| format!("Socket read error: {e}"))?;

    parse_http_response(&response)
}

pub fn parse_http_response(raw: &[u8]) -> Result<Vec<u8>, String> {
    let Some(header_end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Err("Invalid HTTP response from Docker socket".to_string());
    };
    let header_bytes = &raw[..header_end];
    let body_bytes = &raw[header_end + 4..];

    let header_str = String::from_utf8_lossy(header_bytes);
    let mut lines = header_str.lines();
    let status_line = lines.next().unwrap_or("");
    let status_code: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);

    let mut is_chunked = false;
    let mut content_length: Option<usize> = None;

    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().to_ascii_lowercase();
            if key == "transfer-encoding" && val.contains("chunked") {
                is_chunked = true;
            } else if key == "content-length" {
                content_length = val.parse().ok();
            }
        }
    }

    let decoded = if is_chunked {
        decode_chunked_body(body_bytes)?
    } else if let Some(len) = content_length {
        body_bytes[..len.min(body_bytes.len())].to_vec()
    } else {
        body_bytes.to_vec()
    };

    if status_code >= 400 {
        let msg = String::from_utf8_lossy(&decoded);
        return Err(format!("Docker API HTTP {status_code}: {}", msg.trim()));
    }

    Ok(decoded)
}

pub fn decode_chunked_body(mut data: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let Some(crlf) = data.windows(2).position(|w| w == b"\r\n") else {
            break;
        };
        let size_line = std::str::from_utf8(&data[..crlf])
            .map_err(|e| format!("Invalid chunk header: {e}"))?;
        let hex_part = size_line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(hex_part, 16)
            .map_err(|e| format!("Invalid chunk size '{hex_part}': {e}"))?;
        data = &data[crlf + 2..];
        if size == 0 {
            break;
        }
        if data.len() < size {
            out.extend_from_slice(data);
            break;
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size..];
        if data.starts_with(b"\r\n") {
            data = &data[2..];
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_chunked_http_response() {
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n";
        let body = parse_http_response(raw).expect("chunked decode");
        assert_eq!(body, b"hello world");
    }

    #[test]
    fn parses_content_length_and_errors() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n[]";
        assert_eq!(parse_http_response(raw).unwrap(), b"[]");

        let err_raw = b"HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\n\r\nnot found";
        let err = parse_http_response(err_raw).unwrap_err();
        assert!(err.contains("404"));
    }

    #[test]
    fn decodes_multiplexed_docker_logs() {
        let mut frame = Vec::new();
        // stdout frame: "line1\n" (len 6)
        frame.extend_from_slice(&[1, 0, 0, 0, 0, 0, 0, 6]);
        frame.extend_from_slice(b"line1\n");
        // stderr frame: "err2\n" (len 5)
        frame.extend_from_slice(&[2, 0, 0, 0, 0, 0, 0, 5]);
        frame.extend_from_slice(b"err2\n");

        let lines = decode_docker_log_stream(&frame);
        assert_eq!(lines, vec!["line1", "err2"]);
    }
}
