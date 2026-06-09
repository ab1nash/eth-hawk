//! Minimal tokio HTTP/1.1 server.
//!
//! Routes:
//!   GET /events            — SSE stream, one JSON snapshot per second.
//!   GET /snapshot          — One-shot JSON snapshot.
//!   GET /graph             — Cross-chain token graph (all chains merged + bridge edges).
//!   GET /cycles            — Cycles on the merged graph, incl. cross-chain ones.
//!   GET /spreads           — Two-venue inventory spreads (gross + bridge-netted bps).
//!   GET /chains/<n>/graph  — Per-chain token exchange graph.
//!   GET /chains/<n>/cycles — Per-chain (in-chain only) cycles.
//!
//! All responses include CORS headers. Bind failures are non-fatal.

use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::time::interval;

use crate::eth::graph::find_cycles;
use crate::eth::spreads::find_spreads;
use crate::eth::window::{merge_graphs, TokenGraph};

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

    // Strip query string for routing.
    let route = path.split('?').next().unwrap_or(path);

    match route {
        "/events"   => sse_stream(stream, shared, shutdown).await,
        "/snapshot" => one_shot(stream, shared).await,
        "/graph"    => json_response(stream, build_merged_graph_json(&shared)).await,
        "/cycles"   => json_response(stream, build_merged_cycles_json(&shared)).await,
        "/spreads"  => json_response(stream, build_spreads_json(&shared)).await,
        _ if route.starts_with("/chains/") => handle_chain_route(stream, &shared, route).await,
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

async fn json_response(mut stream: TcpStream, body: String) {
    let response = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\naccess-control-allow-origin: *\r\ncontent-length: {}\r\n\r\n{}",
        body.len(),
        body,
    );
    let _ = stream.write_all(response.as_bytes()).await;
}

/// Per-chain graphs from every live window (mainnet + WS chains), merged with bridge edges.
fn merged_graph(shared: &WebShared) -> TokenGraph {
    let mut graphs: Vec<TokenGraph> = Vec::with_capacity(shared.chains.len() + 1);
    graphs.push(shared.mainnet_window.lock().unwrap().to_graph());
    for c in shared.chains.iter() {
        graphs.push(c.window.lock().unwrap().to_graph());
    }
    merge_graphs(graphs, shared.bridge_fee_bps)
}

fn build_merged_graph_json(shared: &WebShared) -> String {
    json::write_graph(&merged_graph(shared))
}

fn build_merged_cycles_json(shared: &WebShared) -> String {
    let graph = merged_graph(shared);
    let cycles = find_cycles(&graph, 0);
    json::write_cycles(&cycles, graph.generated_at_ms, graph.live_pools)
}

fn build_spreads_json(shared: &WebShared) -> String {
    let graph = merged_graph(shared);
    let spreads = find_spreads(&graph, shared.bridge_fee_bps);
    json::write_spreads(&spreads, graph.generated_at_ms, graph.live_pools, shared.bridge_fee_bps)
}

async fn handle_chain_route(mut stream: TcpStream, shared: &WebShared, route: &str) {
    // /chains/<name>/graph  or  /chains/<name>/cycles
    let rest = &route["/chains/".len()..];
    let (chain_name, endpoint) = match rest.split_once('/') {
        Some(pair) => pair,
        None => {
            let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n").await;
            return;
        }
    };

    let cp = shared.chains.iter().find(|c| c.spec.name.eq_ignore_ascii_case(chain_name));
    let win = match cp {
        Some(c) => c.window.clone(),
        None => {
            // Fall back to mainnet window if name matches "mainnet" / "eth"
            if chain_name.eq_ignore_ascii_case("mainnet") || chain_name.eq_ignore_ascii_case("eth") {
                shared.mainnet_window.clone()
            } else {
                let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n").await;
                return;
            }
        }
    };

    let body = match endpoint {
        "graph" => {
            let g = win.lock().unwrap().to_graph();
            json::write_graph(&g)
        }
        "cycles" => {
            let g = win.lock().unwrap().to_graph();
            let cycles = find_cycles(&g, 0);
            json::write_cycles(&cycles, g.generated_at_ms, g.live_pools)
        }
        _ => {
            let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n").await;
            return;
        }
    };

    json_response(stream, body).await;
}
