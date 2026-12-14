use crate::model::{ContainerPortMapping, DbEngine};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

pub fn classify_container_db(
    image: &str,
    name: &str,
    compose_service: Option<&str>,
    ports: &[ContainerPortMapping],
) -> Option<DbEngine> {
    let img = image.to_ascii_lowercase();
    let cname = name.to_ascii_lowercase();
    let svc = compose_service.unwrap_or("").to_ascii_lowercase();

    // Exclude REST/admin/proxy sidecars whose names contain "pg" or "postgres"
    if img.contains("postgrest")
        || img.contains("postgres-meta")
        || img.contains("pgbouncer")
        || img.contains("pgadmin")
        || cname.contains("pg_meta")
        || svc == "rest"
    {
        return None;
    }

    if img.contains("supabase/postgres") {
        return Some(DbEngine::SupabasePostgres);
    }
    if img.contains("postgres")
        || img.contains("pgvector")
        || img.contains("postgis")
        || img.contains("timescale")
        || cname.contains("postgres")
        || svc.contains("postgres")
    {
        return Some(DbEngine::Postgres);
    }
    if img.contains("mariadb") || cname.contains("mariadb") || svc.contains("mariadb") {
        return Some(DbEngine::MariaDb);
    }
    if img.contains("mysql")
        || img.contains("percona")
        || cname.contains("mysql")
        || svc.contains("mysql")
    {
        return Some(DbEngine::MySql);
    }
    if img.contains("mongo") || cname.contains("mongo") || svc.contains("mongo") {
        return Some(DbEngine::MongoDb);
    }
    if img.contains("redis")
        || img.contains("valkey")
        || img.contains("keydb")
        || cname.contains("redis")
        || svc.contains("redis")
        || cname.contains("valkey")
    {
        return Some(DbEngine::Redis);
    }
    if img.contains("meilisearch") {
        return Some(DbEngine::Meilisearch);
    }
    if img.contains("qdrant") {
        return Some(DbEngine::Qdrant);
    }
    if img.contains("clickhouse") {
        return Some(DbEngine::ClickHouse);
    }
    if img.contains("elasticsearch") || img.contains("opensearch") {
        return Some(DbEngine::Elasticsearch);
    }
    if img.contains("influxdb") {
        return Some(DbEngine::InfluxDb);
    }

    // Fallback by well-known internal DB port if container name hints DB
    let is_db_named = cname.contains("db") || svc.contains("db");
    if is_db_named {
        for p in ports {
            match p.container_port {
                5432 => return Some(DbEngine::Postgres),
                3306 => return Some(DbEngine::MySql),
                6379 => return Some(DbEngine::Redis),
                27017 => return Some(DbEngine::MongoDb),
                _ => {}
            }
        }
    }

    None
}

pub fn classify_process_db(comm: &str, cmdline: Option<&str>, port: u16) -> Option<DbEngine> {
    let c = comm.to_ascii_lowercase();
    let cmd = cmdline.unwrap_or("").to_ascii_lowercase();

    if c == "postgres" || c == "postmaster" {
        return Some(DbEngine::Postgres);
    }
    if c == "mariadbd" || cmd.contains("mariadbd") {
        return Some(DbEngine::MariaDb);
    }
    if c == "mysqld" {
        return Some(DbEngine::MySql);
    }
    if c == "mongod" || c == "mongos" {
        return Some(DbEngine::MongoDb);
    }
    if c == "redis-server" || c == "valkey-server" || c == "keydb-server" {
        return Some(DbEngine::Redis);
    }
    if c == "meilisearch" {
        return Some(DbEngine::Meilisearch);
    }
    if c == "qdrant" {
        return Some(DbEngine::Qdrant);
    }
    if c.starts_with("clickhouse") {
        return Some(DbEngine::ClickHouse);
    }
    if c == "influxd" {
        return Some(DbEngine::InfluxDb);
    }
    if c == "sqlite3" || (port == 0 && cmd.contains("sqlite")) {
        return Some(DbEngine::Sqlite);
    }
    None
}

pub fn build_connection_hint(
    engine: &DbEngine,
    host_addr: Option<&str>,
    host_port: Option<u16>,
    internal_port: Option<u16>,
    networks: &[String],
    file_path: Option<&str>,
) -> String {
    if let Some(path) = file_path {
        return format!("sqlite://{path}");
    }

    let scheme = engine.scheme().unwrap_or("tcp");
    if let Some(port) = host_port {
        let host = match host_addr {
            Some("0.0.0.0") | Some("::") | Some("*") | None => "127.0.0.1",
            Some(other) => other,
        };
        return format!("{scheme}://{host}:{port}");
    }

    if let Some(port) = internal_port {
        let net = networks
            .first()
            .map(|n| n.as_str())
            .unwrap_or("docker-internal");
        return format!("internal :{port} ({net})");
    }

    "active".to_string()
}

pub fn probe_tcp_latency(host: &str, port: u16) -> Option<f64> {
    let connect_host = match host {
        "0.0.0.0" | "::" | "*" | "" => "127.0.0.1",
        other => other,
    };
    let addr: SocketAddr = format!("{connect_host}:{port}").parse().ok()?;
    let started = Instant::now();
    TcpStream::connect_timeout(&addr, Duration::from_millis(80)).ok()?;
    Some(started.elapsed().as_secs_f64() * 1000.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Protocol;

    #[test]
    fn classifies_databases_and_excludes_postgrest() {
        let empty = vec![];
        assert_eq!(
            classify_container_db(
                "public.ecr.aws/supabase/postgres:17.12.0.000",
                "supabase_db_quirona",
                Some("db"),
                &empty
            ),
            Some(DbEngine::SupabasePostgres)
        );
        assert_eq!(
            classify_container_db(
                "public.ecr.aws/supabase/postgrest:v16.5",
                "supabase_rest_quirona",
                Some("rest"),
                &empty
            ),
            None
        );
        assert_eq!(
            classify_container_db(
                "public.ecr.aws/supabase/postgres-meta:v0.100.0",
                "supabase_pg_meta_quirona",
                Some("meta"),
                &empty
            ),
            None
        );
        assert_eq!(
            classify_container_db(
                "sha256:55563f45704d",
                "lending-redis-cache",
                Some("redis-cache"),
                &[ContainerPortMapping {
                    protocol: Protocol::Tcp,
                    host_ip: None,
                    host_port: None,
                    container_port: 6379,
                }]
            ),
            Some(DbEngine::Redis)
        );
    }

    #[test]
    fn formats_connection_hints() {
        assert_eq!(
            build_connection_hint(
                &DbEngine::Postgres,
                Some("0.0.0.0"),
                Some(54332),
                Some(5432),
                &[],
                None
            ),
            "postgresql://127.0.0.1:54332"
        );
        assert_eq!(
            build_connection_hint(
                &DbEngine::MariaDb,
                None,
                None,
                Some(3306),
                &["frappe-lending-dev_default".to_string()],
                None
            ),
            "internal :3306 (frappe-lending-dev_default)"
        );
    }
}
