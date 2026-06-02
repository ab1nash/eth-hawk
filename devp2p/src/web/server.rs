//! Minimal tokio HTTP/1.1 server exposing two endpoints:
//!   GET /events  — Server-Sent Events stream, one JSON snapshot per second.
//!   GET /snapshot — One-shot JSON snapshot (handy for curl).
//! All responses include CORS headers so the Vite dev server can read them cross-origin.
//! Bind failures are non-fatal: the observer keeps running without a dashboard.

use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::time::interval;

use super::{json, WebShared};

const SNAPSHOT_INTERVAL: Duration = Duration::from_secs(1);

pub async fn serve(shared: WebShared, mut shutdown: watch::Receiver<bool>) {
    let addr =
        std::env::var("OBSERVER_ADDR").unwrap_or_else(|_| "127.0.0.1:8080".to_string());
    let listener = match TcpListener::bind(&addr).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("dashboard: bind {addr} failed: {e} (observer continues without dashboard)");
            return;
        }
    };
    println!("dashboard stream : http://{addr}/events");
    println!("dashboard ui     : cd observer-ui && npm run dev\n");

    loop {
        tokio::select! {
            _ = shutdown.changed() => break,
            res = listener.accept() => {
                let Ok((stream, _)) = res else { continue };
                let shared = shared.clone();
                let shutdown = shutdown.clone();
                tokio::spawn(handle_conn(stream, shared, shutdown));
            }
        }
    }
}

async fn handle_conn(
    mut stream: TcpStream,
    shared: WebShared,
    shutdown: watch::Receiver<bool>,
) {
    let mut buf = [0u8; 1024];
    let n = match stream.read(&mut buf).await {
        Ok(n) if n > 0 => n,
        _ => return,
    };
    let req = std::str::from_utf8(&buf[..n]).unwrap_or("");
    let path = req.split_whitespace().nth(1).unwrap_or("/");

    match path {
        "/events" => sse_stream(stream, shared, shutdown).await,
        "/snapshot" => one_shot(stream, shared).await,
        _ => {
            let _ = stream
                .write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n")
                .await;
        }
    }
}

async fn sse_stream(
    mut stream: TcpStream,
    shared: WebShared,
    mut shutdown: watch::Receiver<bool>,
) {
    let headers = concat!(
        "HTTP/1.1 200 OK\r\n",
        "content-type: text/event-stream\r\n",
        "cache-control: no-cache\r\n",
        "access-control-allow-origin: *\r\n",
        "connection: keep-alive\r\n",
        "\r\n",
    );
    if stream.write_all(headers.as_bytes()).await.is_err() {
        return;
    }

    let mut tick = interval(SNAPSHOT_INTERVAL);
    loop {
        tokio::select! {
            _ = shutdown.changed() => break,
            _ = tick.tick() => {
                let body = build_snapshot_json(&shared);
                let event = format!("data: {body}\n\n");
                if stream.write_all(event.as_bytes()).await.is_err() {
                    break;
                }
            }
        }
    }
}

async fn one_shot(mut stream: TcpStream, shared: WebShared) {
    let body = build_snapshot_json(&shared);
    let response = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\naccess-control-allow-origin: *\r\ncontent-length: {}\r\n\r\n{}",
        body.len(),
        body,
    );
    let _ = stream.write_all(response.as_bytes()).await;
}

fn build_snapshot_json(shared: &WebShared) -> String {
    let mempool = shared.activity.lock().unwrap().snapshot();
    let timesync = shared.timesync.lock().unwrap().snapshot();
    let liquidity = shared.pools.lock().unwrap().snapshot();
    let chains: Vec<(&str, _)> = shared
        .chains
        .iter()
        .map(|c| (c.spec.name, c.state.lock().unwrap().snapshot()))
        .collect();
    json::write_snapshot(&mempool, &timesync, &liquidity, &shared.peers, &shared.discovery, &chains)
}
