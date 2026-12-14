# stackwatch

Monitor en Rust para **puertos activos**, **contenedores Docker activos** y **bases de datos activas**, agrupados automáticamente por **proyecto**.

## Características

- **Solo activos**: lee únicamente sockets en escucha (`TCP_LISTEN` / `UDP UNCONN`) desde `/proc/net/*` y contenedores con estado `running` desde `/var/run/docker.sock` (sin mostrar contenedores `exited` ni puertos cerrados).
- **Agrupación por proyecto**:
  - Usa etiquetas `com.docker.compose.project` / `com.supabase.cli.project` y `working_dir`.
  - Correlaciona procesos locales (`next-server`, `node`, `python`, `cargo`, etc.) vía `/proc/<pid>/cwd` con sus proyectos o stacks Compose.
  - Vincula puertos publicados por Docker (`docker-proxy`) directamente al contenedor y proyecto correspondiente.
  - Separa procesos del sistema e IDE (`System & IDE`) en un grupo aparte oculto por defecto (`-s` o tecla `s`).
- **Detección de bases de datos**: PostgreSQL / Supabase PG, MariaDB / MySQL, Redis / Valkey, MongoDB, Meilisearch, Qdrant, ClickHouse, Elasticsearch, InfluxDB y archivos SQLite/DuckDB abiertos por procesos de proyecto, con medición opcional de latencia TCP.
- **Modo TUI interactiva + CLI + JSON**:
  - `stackwatch` — TUI interactiva (`ratatui`) con auto-refresh, inspector, búsqueda (`/`), logs (`l`), stats (`t`), reinicio (`R`) y detención (`K`) tanto por **ítem individual** como por **proyecto entero** (con confirmación).
  - `stackwatch ls` — Resumen en árbol por proyecto.
  - `stackwatch dbs` / `containers` / `ports` — Vista filtrada por tipo.
  - `stackwatch stop <proyecto|contenedor|pid>` / `stackwatch restart <proyecto|contenedor>` — Detener o reiniciar desde CLI (acepta `-y`).
  - `stackwatch --json` — Salida JSON para scripts.
  - `stackwatch watch` — Refresco continuo en terminal.

## Configuración opcional

Archivo opcional en `~/.config/stackwatch/config.toml`:

```toml
refresh_ms = 2000
include_system_by_default = false
probe_db_latency = true

[aliases]
db-local = "my-web-app"
```
