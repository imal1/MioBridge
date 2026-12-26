use anyhow::{Context, Result};
use axum::serve::ListenerExt;
use miobridge_agent::{
    config::{self, Command, Config},
    router,
};
use miobridge_protocol::VERSION;
use std::{env, net::SocketAddr, process::ExitCode};

async fn stop() {
    let mut terminate =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("SIGTERM");
    tokio::select! {_=terminate.recv()=>{},_=tokio::signal::ctrl_c()=>{}}
}

async fn run(command: Command) -> Result<()> {
    let path = match command {
        Command::Version => {
            println!("{VERSION}");
            return Ok(());
        }
        Command::Check(path) => {
            Config::read(&path)?;
            println!("Agent configuration is valid: {}", path.display());
            return Ok(());
        }
        Command::Serve(path) => path,
    };
    let cfg = Config::read(&path)?;
    let host = env::var("MIOBRIDGE_AGENT_HOST").unwrap_or_default();
    let host = if host.trim().is_empty() {
        "0.0.0.0"
    } else {
        host.trim()
    };
    let listener = tokio::net::TcpListener::bind((host, cfg.port))
        .await
        .context("Agent listen")?;
    println!("MioBridge Agent listening on port {}", cfg.port);
    axum::serve(
        listener.tap_io(|socket| {
            let _ = socket.set_nodelay(true);
        }),
        router(cfg).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(stop())
    .await?;
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let command = match config::command(env::args().skip(1)) {
        Ok(cmd) => cmd,
        Err(e) => {
            eprintln!("Agent failed to start: {e}");
            return ExitCode::from(2);
        }
    };
    match run(command).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("Agent failed to start: {e:#}");
            ExitCode::FAILURE
        }
    }
}
