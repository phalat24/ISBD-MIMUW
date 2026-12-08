use std::net::SocketAddr;
use std::path::PathBuf;

use isbd::api::{self, AppState};
use isbd::metastore::Metastore;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let data_dir = PathBuf::from(std::env::var("ISBD_DATA_DIR").unwrap_or_else(|_| "data".into()));
    let port: u16 = std::env::var("ISBD_PORT")
        .ok()
        .map(|p| p.parse())
        .transpose()?
        .unwrap_or(8080);
    let compaction_factor: u64 = std::env::var("ISBD_COMPACTION_FACTOR")
        .ok()
        .map(|k| k.parse())
        .transpose()?
        .unwrap_or(4);

    let metastore = Metastore::open(&data_dir)?;
    eprintln!(
        "metastore at {} ({} tables)",
        data_dir.display(),
        metastore.tables().count()
    );

    eprintln!("compaction factor {compaction_factor}");
    let app = api::router(AppState::new(metastore, compaction_factor)?);
    let addr = SocketAddr::from(([0, 0, 0, 0], port));
    let listener = tokio::net::TcpListener::bind(addr).await?;
    eprintln!("listening on {addr}");
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
}

async fn shutdown_signal() {
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .expect("cannot install SIGTERM handler");
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
    }
}
