use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub docker_socket: String,
    pub refresh_ms: u64,
    pub include_system_by_default: bool,
    pub probe_db_latency: bool,
    pub project_roots: Vec<PathBuf>,
    pub ignore_ports: Vec<u16>,
    pub aliases: HashMap<String, String>,
    pub extra_system_processes: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/home"));

        Self {
            docker_socket: "/var/run/docker.sock".to_string(),
            refresh_ms: 2000,
            include_system_by_default: false,
            probe_db_latency: true,
            project_roots: vec![
                home.join("Documents/01_Proyectos_y_Codigo"),
                home.join("Documents/01_Proyectos_y_Codigo/Desarrollo_Web_y_Apps"),
                home.join("orca/workspaces"),
                home.join("projects"),
                home.join("code"),
            ],
            ignore_ports: Vec::new(),
            aliases: HashMap::new(),
            extra_system_processes: Vec::new(),
        }
    }
}

impl Config {
    pub fn config_path() -> Option<PathBuf> {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
        Some(base.join("stackwatch").join("config.toml"))
    }

    pub fn load() -> Self {
        let Some(path) = Self::config_path() else {
            return Self::default();
        };
        Self::load_from(&path)
    }

    pub fn load_from(path: &Path) -> Self {
        match fs::read_to_string(path) {
            Ok(raw) => toml::from_str::<Config>(&raw).unwrap_or_default(),
            Err(_) => Self::default(),
        }
    }

    pub fn is_system_process(&self, name: &str) -> bool {
        let lower = name.to_ascii_lowercase();
        let after_colon = lower.split(':').next_back().unwrap_or(lower.as_str());
        const BUILTIN_SYSTEM: &[&str] = &[
            "systemd-resolve",
            "systemd-resolved",
            "systemd-timesyn",
            "dnsmasq",
            "avahi-daemon",
            "cupsd",
            "cups-browsed",
            "sshd",
            "tailscaled",
            "networkmanager",
            "wpa_supplicant",
            "rpcbind",
            "bluetoothd",
            "pipewire",
            "wireplumber",
            "agy",
            "orca-ide",
            "antigravity",
            "code",
            "cursor",
            "electron",
            "chrome",
            "chromium",
            "firefox",
            "strix-mcp",
            "n8n-notify-bridge",
            "terminal-host-bridge",
            "kdeconnectd",
            "syncthing",
        ];
        if BUILTIN_SYSTEM.iter().any(|p| {
            lower == *p
                || lower.starts_with(p)
                || after_colon == *p
                || after_colon.starts_with(p)
        }) {
            return true;
        }
        self.extra_system_processes.iter().any(|p| {
            let pl = p.to_ascii_lowercase();
            lower == pl || after_colon == pl
        })
    }
}
