use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    Tcp,
    Udp,
}

impl std::fmt::Display for Protocol {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Protocol::Tcp => write!(f, "TCP"),
            Protocol::Udp => write!(f, "UDP"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum DbEngine {
    Postgres,
    SupabasePostgres,
    MariaDb,
    MySql,
    MongoDb,
    Redis,
    Meilisearch,
    Qdrant,
    ClickHouse,
    Sqlite,
    Elasticsearch,
    InfluxDb,
    Other(String),
}

impl DbEngine {
    pub fn label(&self) -> &str {
        match self {
            DbEngine::Postgres => "PostgreSQL",
            DbEngine::SupabasePostgres => "Supabase PG",
            DbEngine::MariaDb => "MariaDB",
            DbEngine::MySql => "MySQL",
            DbEngine::MongoDb => "MongoDB",
            DbEngine::Redis => "Redis",
            DbEngine::Meilisearch => "Meilisearch",
            DbEngine::Qdrant => "Qdrant",
            DbEngine::ClickHouse => "ClickHouse",
            DbEngine::Sqlite => "SQLite",
            DbEngine::Elasticsearch => "Elasticsearch",
            DbEngine::InfluxDb => "InfluxDB",
            DbEngine::Other(s) => s.as_str(),
        }
    }

    pub fn scheme(&self) -> Option<&str> {
        match self {
            DbEngine::Postgres | DbEngine::SupabasePostgres => Some("postgresql"),
            DbEngine::MariaDb | DbEngine::MySql => Some("mysql"),
            DbEngine::MongoDb => Some("mongodb"),
            DbEngine::Redis => Some("redis"),
            DbEngine::Meilisearch | DbEngine::Qdrant | DbEngine::Elasticsearch | DbEngine::InfluxDb => {
                Some("http")
            }
            DbEngine::ClickHouse => Some("clickhouse"),
            DbEngine::Sqlite => Some("sqlite"),
            DbEngine::Other(_) => None,
        }
    }

    pub fn default_port(&self) -> Option<u16> {
        match self {
            DbEngine::Postgres | DbEngine::SupabasePostgres => Some(5432),
            DbEngine::MariaDb | DbEngine::MySql => Some(3306),
            DbEngine::MongoDb => Some(27017),
            DbEngine::Redis => Some(6379),
            DbEngine::Meilisearch => Some(7700),
            DbEngine::Qdrant => Some(6333),
            DbEngine::ClickHouse => Some(8123),
            DbEngine::Elasticsearch => Some(9200),
            DbEngine::InfluxDb => Some(8086),
            DbEngine::Sqlite | DbEngine::Other(_) => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HealthState {
    Healthy,
    Unhealthy,
    Starting,
    Running,
    Unknown,
}

impl HealthState {
    pub fn badge(&self) -> &'static str {
        match self {
            HealthState::Healthy => "healthy",
            HealthState::Unhealthy => "unhealthy",
            HealthState::Starting => "starting",
            HealthState::Running => "running",
            HealthState::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerPortMapping {
    pub protocol: Protocol,
    pub host_ip: Option<String>,
    pub host_port: Option<u16>,
    pub container_port: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContainerStats {
    pub cpu_percent: f64,
    pub mem_used_bytes: u64,
    pub mem_limit_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContainerInfo {
    pub id: String,
    pub short_id: String,
    pub name: String,
    pub image: String,
    pub state: String,
    pub status: String,
    pub health: HealthState,
    pub compose_project: Option<String>,
    pub compose_service: Option<String>,
    pub working_dir: Option<String>,
    pub networks: Vec<String>,
    pub mount_sources: Vec<String>,
    pub ports: Vec<ContainerPortMapping>,
    pub db_engine: Option<DbEngine>,
    pub created_ts: i64,
    pub stats: Option<ContainerStats>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PortEntry {
    pub protocol: Protocol,
    pub port: u16,
    pub bind_addrs: Vec<String>,
    pub pid: Option<u32>,
    pub uid: u32,
    pub process_name: String,
    pub cmdline: Option<String>,
    pub cwd: Option<String>,
    pub container_id: Option<String>,
    pub container_name: Option<String>,
    pub container_port: Option<u16>,
    pub is_system: bool,
    pub project: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DbSource {
    Container,
    LocalProcess,
    OpenFile,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DatabaseInstance {
    pub id: String,
    pub name: String,
    pub engine: DbEngine,
    pub source: DbSource,
    pub project: String,
    pub host_addr: Option<String>,
    pub host_port: Option<u16>,
    pub internal_port: Option<u16>,
    pub status: String,
    pub health: HealthState,
    pub latency_ms: Option<f64>,
    pub connection_hint: String,
    pub container_id: Option<String>,
    pub pid: Option<u32>,
    pub image_or_path: String,
    pub networks: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectKind {
    Compose,
    Workspace,
    Standalone,
    SystemIde,
}

impl ProjectKind {
    pub fn label(&self) -> &'static str {
        match self {
            ProjectKind::Compose => "compose",
            ProjectKind::Workspace => "project",
            ProjectKind::Standalone => "standalone",
            ProjectKind::SystemIde => "system/ide",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectGroup {
    pub name: String,
    pub kind: ProjectKind,
    pub working_dir: Option<String>,
    pub databases: Vec<DatabaseInstance>,
    pub containers: Vec<ContainerInfo>,
    pub ports: Vec<PortEntry>,
}

impl ProjectGroup {
    pub fn total_items(&self) -> usize {
        self.databases.len() + self.containers.len() + self.ports.len()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotSummary {
    pub total_projects: usize,
    pub dev_projects: usize,
    pub active_databases: usize,
    pub active_containers: usize,
    pub active_ports: usize,
    pub system_ports: usize,
    pub unhealthy_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snapshot {
    pub collected_at: String,
    pub collection_ms: u64,
    pub docker_available: bool,
    pub docker_error: Option<String>,
    pub projects: Vec<ProjectGroup>,
    pub summary: SnapshotSummary,
    pub raw_container_labels: BTreeMap<String, String>,
}
