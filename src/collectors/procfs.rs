use crate::config::Config;
use crate::model::Protocol;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::Path;

#[derive(Debug, Clone)]
pub struct RawSocket {
    pub protocol: Protocol,
    pub local_ip: IpAddr,
    pub port: u16,
    pub uid: u32,
    pub inode: u64,
}

#[derive(Debug, Clone)]
pub struct ProcessMeta {
    pub pid: u32,
    pub comm: String,
    pub cmdline: Option<String>,
    pub cwd: Option<String>,
    pub display_name: String,
}

#[derive(Debug, Clone)]
pub struct OpenDbFile {
    pub pid: u32,
    pub path: String,
    pub process_name: String,
    pub cwd: Option<String>,
}

#[derive(Debug, Default)]
pub struct ProcfsData {
    pub sockets: Vec<RawSocket>,
    pub inode_to_pid: HashMap<u64, u32>,
    pub processes: HashMap<u32, ProcessMeta>,
    pub open_db_files: Vec<OpenDbFile>,
}

pub fn collect_procfs(config: &Config) -> ProcfsData {
    let mut sockets = Vec::new();
    sockets.extend(parse_proc_net_file(Path::new("/proc/net/tcp"), Protocol::Tcp, false));
    sockets.extend(parse_proc_net_file(Path::new("/proc/net/tcp6"), Protocol::Tcp, true));
    sockets.extend(parse_proc_net_file(Path::new("/proc/net/udp"), Protocol::Udp, false));
    sockets.extend(parse_proc_net_file(Path::new("/proc/net/udp6"), Protocol::Udp, true));

    if !config.ignore_ports.is_empty() {
        let ignored: HashSet<u16> = config.ignore_ports.iter().copied().collect();
        sockets.retain(|s| !ignored.contains(&s.port));
    }

    let needed_inodes: HashSet<u64> = sockets
        .iter()
        .map(|s| s.inode)
        .filter(|&inode| inode > 0)
        .collect();

    let mut inode_to_pid = HashMap::new();
    let mut processes = HashMap::new();
    let mut open_db_files = Vec::new();
    let mut seen_db_paths = HashSet::new();

    if let Ok(entries) = fs::read_dir("/proc") {
        for entry in entries.flatten() {
            let file_name = entry.file_name();
            let Some(pid_str) = file_name.to_str() else {
                continue;
            };
            let Ok(pid) = pid_str.parse::<u32>() else {
                continue;
            };

            let proc_dir = entry.path();
            let fd_dir = proc_dir.join("fd");
            let Ok(fd_entries) = fs::read_dir(&fd_dir) else {
                continue;
            };

            let mut matched_socket = false;
            let mut candidate_db_paths: Vec<String> = Vec::new();

            for fd_entry in fd_entries.flatten() {
                let Ok(target) = fs::read_link(fd_entry.path()) else {
                    continue;
                };
                let target_str = target.to_string_lossy();
                if let Some(inode) = parse_socket_inode(&target_str) {
                    if needed_inodes.contains(&inode) {
                        inode_to_pid.insert(inode, pid);
                        matched_socket = true;
                    }
                } else if is_interesting_db_file(&target_str, config) {
                    candidate_db_paths.push(target_str.into_owned());
                }
            }

            if matched_socket || !candidate_db_paths.is_empty() {
                let meta = read_process_meta(&proc_dir, pid);
                for db_path in candidate_db_paths {
                    if seen_db_paths.insert((pid, db_path.clone())) {
                        open_db_files.push(OpenDbFile {
                            pid,
                            path: db_path,
                            process_name: meta.display_name.clone(),
                            cwd: meta.cwd.clone(),
                        });
                    }
                }
                processes.insert(pid, meta);
            }
        }
    }

    ProcfsData {
        sockets,
        inode_to_pid,
        processes,
        open_db_files,
    }
}

fn is_interesting_db_file(path: &str, config: &Config) -> bool {
    let lower = path.to_ascii_lowercase();
    let has_db_ext = lower.ends_with(".db")
        || lower.ends_with(".sqlite")
        || lower.ends_with(".sqlite3")
        || lower.ends_with(".duckdb");
    if !has_db_ext {
        return false;
    }

    const NOISE_SEGMENTS: &[&str] = &[
        "/.mozilla/",
        "/.config/",
        "/.cache/",
        "/.local/share/",
        "/.orca/",
        "/.gemini/",
        "/usr/",
        "/var/lib/",
        "/snap/",
        "/proc/",
        "/tmp/.org.chromium",
        "node_modules/",
    ];
    if NOISE_SEGMENTS.iter().any(|s| lower.contains(s)) {
        return false;
    }

    config
        .project_roots
        .iter()
        .any(|root| path.starts_with(root.to_string_lossy().as_ref()))
}

fn read_process_meta(proc_dir: &Path, pid: u32) -> ProcessMeta {
    let comm = fs::read_to_string(proc_dir.join("comm"))
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| format!("pid-{pid}"));

    let cmdline = fs::read(proc_dir.join("cmdline"))
        .ok()
        .and_then(|bytes| {
            if bytes.is_empty() {
                return None;
            }
            let parts: Vec<String> = bytes
                .split(|&b| b == 0)
                .filter(|s| !s.is_empty())
                .map(|s| String::from_utf8_lossy(s).into_owned())
                .collect();
            if parts.is_empty() {
                None
            } else {
                Some(parts.join(" "))
            }
        });

    let cwd = fs::read_link(proc_dir.join("cwd"))
        .ok()
        .map(|p| p.to_string_lossy().into_owned());

    let display_name = derive_display_name(&comm, cmdline.as_deref());

    ProcessMeta {
        pid,
        comm,
        cmdline,
        cwd,
        display_name,
    }
}

pub fn derive_display_name(comm: &str, cmdline: Option<&str>) -> String {
    if comm.starts_with("next-server") {
        return "next-server".to_string();
    }

    let generic = matches!(
        comm,
        "MainThread" | "node" | "python" | "python3" | "ruby" | "java" | "deno" | "bun" | "beam.smp"
    ) || comm.starts_with("python3.");

    if !generic {
        return comm.to_string();
    }

    let Some(cmd) = cmdline else {
        return comm.to_string();
    };

    let tokens: Vec<&str> = cmd.split_whitespace().collect();
    if let Some(first) = tokens.first() {
        let bin = Path::new(first)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(first);
        if bin.starts_with("next-server") {
            return "next-server".to_string();
        }
        if let Some(arg) = tokens.iter().skip(1).find(|t| !t.starts_with('-')) {
            let arg_path = Path::new(arg);
            let file = arg_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(arg);
            if file == "server.js" || file == "server" || file == "index.js" || file == "main.py" || file == "app.py" {
                if let Some(parent) = arg_path.parent().and_then(|p| p.file_name()).and_then(|n| n.to_str()) {
                    return format!("{bin}:{parent}");
                }
            }
            return format!("{bin}:{file}");
        }
        return bin.to_string();
    }

    comm.to_string()
}

pub fn parse_socket_inode(link_target: &str) -> Option<u64> {
    let inner = link_target.strip_prefix("socket:[")?.strip_suffix(']')?;
    inner.parse::<u64>().ok()
}

pub fn parse_proc_net_file(path: &Path, protocol: Protocol, is_v6: bool) -> Vec<RawSocket> {
    let Ok(content) = fs::read_to_string(path) else {
        return Vec::new();
    };
    parse_proc_net_str(&content, protocol, is_v6)
}

pub fn parse_proc_net_str(content: &str, protocol: Protocol, is_v6: bool) -> Vec<RawSocket> {
    let mut out = Vec::new();
    for line in content.lines().skip(1) {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 10 {
            continue;
        }
        let local = fields[1];
        let remote = fields[2];
        let state = fields[3];

        let is_active_listener = match protocol {
            Protocol::Tcp => state == "0A",
            Protocol::Udp => {
                state == "07"
                    && (remote.ends_with(":0000") && remote.starts_with("00000000"))
            }
        };
        if !is_active_listener {
            continue;
        }

        let Some((local_ip, port)) = parse_hex_addr(local, is_v6) else {
            continue;
        };
        let uid = fields[7].parse::<u32>().unwrap_or(0);
        let inode = fields[9].parse::<u64>().unwrap_or(0);

        out.push(RawSocket {
            protocol,
            local_ip,
            port,
            uid,
            inode,
        });
    }
    out
}

pub fn parse_hex_addr(token: &str, is_v6: bool) -> Option<(IpAddr, u16)> {
    let (ip_hex, port_hex) = token.split_once(':')?;
    let port = u16::from_str_radix(port_hex, 16).ok()?;

    if !is_v6 {
        if ip_hex.len() != 8 {
            return None;
        }
        let raw = u32::from_str_radix(ip_hex, 16).ok()?;
        let ip = IpAddr::V4(Ipv4Addr::from(raw.to_ne_bytes()));
        Some((ip, port))
    } else {
        if ip_hex.len() != 32 {
            return None;
        }
        let mut octets = [0u8; 16];
        for i in 0..4 {
            let chunk = &ip_hex[i * 8..(i + 1) * 8];
            let word = u32::from_str_radix(chunk, 16).ok()?;
            let bytes = word.to_ne_bytes();
            octets[i * 4..i * 4 + 4].copy_from_slice(&bytes);
        }
        Some((IpAddr::V6(Ipv6Addr::from(octets)), port))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    #[test]
    fn parses_ipv4_and_ipv6_proc_hex_addresses() {
        assert_eq!(
            parse_hex_addr("0100007F:85EF", false),
            Some((IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)), 34287))
        );
        assert_eq!(
            parse_hex_addr("00000000:0C08", false),
            Some((IpAddr::V4(Ipv4Addr::UNSPECIFIED), 3080))
        );
        assert_eq!(
            parse_hex_addr("01002A0A:0035", false),
            Some((IpAddr::V4(Ipv4Addr::new(10, 42, 0, 1)), 53))
        );
        assert_eq!(
            parse_hex_addr("00000000000000000000000000000000:0C1C", true),
            Some((IpAddr::V6(Ipv6Addr::UNSPECIFIED), 3100))
        );
        assert_eq!(
            parse_hex_addr("0000000000000000FFFF00000100007F:153A", true),
            Some((
                IpAddr::V6("::ffff:127.0.0.1".parse::<Ipv6Addr>().unwrap()),
                5434
            ))
        );
    }

    #[test]
    fn filters_only_active_listeners_from_proc_net() {
        let tcp = "\
  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 0100007F:153A 00000000:0000 0A 00000000:0000 00:00000000 00000000  1000        0 1001 1 0
   1: 0100007F:153A 0100007F:A1B2 01 00000000:0000 00:00000000 00000000  1000        0 1002 1 0
   2: 0100007F:0BB8 0100007F:B1C2 06 00000000:0000 00:00000000 00000000  1000        0 1003 1 0
";
        let sockets = parse_proc_net_str(tcp, Protocol::Tcp, false);
        assert_eq!(sockets.len(), 1);
        assert_eq!(sockets[0].port, 5434);
        assert_eq!(sockets[0].inode, 1001);

        let udp = "\
  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 00000000:14E9 00000000:0000 07 00000000:0000 00:00000000 00000000   110        0 7827 2 0
   1: 3C00A8C0:0044 0100A8C0:0043 01 00000000:0000 00:00000000 00000000     0        0 22583 2 0
";
        let udp_sockets = parse_proc_net_str(udp, Protocol::Udp, false);
        assert_eq!(udp_sockets.len(), 1);
        assert_eq!(udp_sockets[0].port, 5353);
    }

    #[test]
    fn parses_socket_inode_and_display_name() {
        assert_eq!(parse_socket_inode("socket:[14382985]"), Some(14382985));
        assert_eq!(parse_socket_inode("/tmp/foo.db"), None);
        assert_eq!(derive_display_name("next-server (v1", None), "next-server");
        assert_eq!(
            derive_display_name("MainThread", Some("node /tmp/imglyref/server.mjs")),
            "node:server.mjs"
        );
    }
}
