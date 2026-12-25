mod governor;
mod ipc;
mod mesh;
mod runner;
mod state;

use anyhow::Result;
use bifrost_core::config::Config;
use bifrost_core::env;
use bifrost_core::shm::ShmWriter;
use clap::Parser;
use state::AppState;
use std::path::PathBuf;
use std::sync::Arc;
use tracing::{error, info};

#[derive(Parser, Debug)]
#[command(name = "bifrostd", about = "Bifrost GPU preemption governor & P2P mesh daemon")]
struct Args {
    #[arg(long, env = "BIFROST_CONFIG")]
    config: Option<PathBuf>,

    #[arg(long, env = "BIFROST_SHM")]
    shm: Option<PathBuf>,

    #[arg(long, env = "BIFROST_SOCKET")]
    socket: Option<PathBuf>,

    #[arg(long, help = "Disable peer HTTP server (local preemption only)")]
    local_only: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let args = Args::parse();
    let cfg_path = args.config.unwrap_or_else(Config::default_path);
    let cfg = Config::load_or_create(&cfg_path)?;
    let shm_path = args.shm.unwrap_or_else(env::shm_path);
    let sock_path = args.socket.unwrap_or_else(env::socket_path);

    let shm = ShmWriter::open_or_create(&shm_path, cfg.governor.force_low_priority)?;
    let shm_dir = shm_path
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(env::shm_dir);
    let listen_addr = cfg.listen_addr.clone();
    let state = AppState::new(cfg, shm_dir, shm);

    info!(
        shm = %shm_path.display(),
        socket = %sock_path.display(),
        atomic_fedora = env::is_atomic_fedora(),
        "bifrostd starting"
    );

    let gov_state = Arc::clone(&state);
    tokio::spawn(async move {
        governor::run_governor(gov_state).await;
    });

    if !args.local_only {
        let mesh_state = Arc::clone(&state);
        tokio::spawn(async move {
            if let Err(e) = mesh::serve_mesh_http(mesh_state, listen_addr).await {
                error!(error = %e, "mesh HTTP server exited");
            }
        });
    }

    ipc::serve_ipc(state, &sock_path).await
}
