pub mod database;
pub mod docker;
pub mod procfs;

use crate::config::Config;
use crate::grouping::build_snapshot;
use crate::model::Snapshot;
use std::time::Instant;

pub struct CollectOptions {
    pub probe_db_latency: bool,
    pub include_docker_stats: bool,
}

pub fn collect_snapshot(config: &Config, opts: &CollectOptions) -> Snapshot {
    let started = Instant::now();

    let proc_data = procfs::collect_procfs(config);

    let (containers, docker_available, docker_error) =
        match docker::fetch_active_containers(&config.docker_socket) {
            Ok(mut list) => {
                if opts.include_docker_stats {
                    docker::populate_stats(&config.docker_socket, &mut list);
                }
                (list, true, None)
            }
            Err(err) => (Vec::new(), false, Some(err)),
        };

    build_snapshot(
        config,
        proc_data,
        containers,
        docker_available,
        docker_error,
        opts.probe_db_latency,
        started.elapsed().as_millis() as u64,
    )
}
