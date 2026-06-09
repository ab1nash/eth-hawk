//! Hand-rolled JSON writer for the observer snapshot. No external dependencies — the snapshot
//! structs map straightforwardly to JSON objects/arrays; no generic reflection is needed.
//! New graph/cycle types use `serde_json` since they are more complex.

use std::sync::atomic::Ordering;

use crate::eth::graph::Cycle;
use crate::eth::observer::{ActivitySnapshot, TIP_LABELS};
use crate::eth::spreads::Spread;
use crate::eth::pool::{CensusSummary, CensusView, DecayView, PoolSnapshot, PoolView, SpreadView};
use crate::eth::timesync::{TimeSyncSnapshot, GAP_LABELS};
use crate::eth::window::TokenGraph;
use crate::web::{DiscoveryStats, Peers};

pub fn write_snapshot(
    mempool: &ActivitySnapshot,
    timesync: &TimeSyncSnapshot,
    liquidity: &PoolSnapshot,
    peers: &Peers,
    discovery: &DiscoveryStats,
    chains: &[(&str, PoolSnapshot)],
) -> String {
    let mut s = String::with_capacity(4096);
    s.push('{');

    // --- mempool ---
    s.push_str("\"mempool\":{");
    kv_u64(&mut s, "total", mempool.total);
    s.push(',');
    kv_f64(&mut s, "total_eth", mempool.total_eth);
    s.push(',');
    kv_pairs_u64(&mut s, "by_venue", &mempool.by_venue);
    s.push(',');
    kv_pairs_u64(&mut s, "by_type", &mempool.by_type);
    s.push(',');
    // tips: array of [count, label] objects so the frontend can label bars
    s.push_str("\"tips\":[");
    for (i, count) in mempool.tips.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        s.push_str("{\"label\":");
        str_val(&mut s, TIP_LABELS[i]);
        s.push_str(",\"count\":");
        s.push_str(&count.to_string());
        s.push('}');
    }
    s.push_str("],");
    kv_pairs_u64(&mut s, "by_peer", &mempool.by_peer);
    s.push('}');

    s.push(',');

    // --- timesync (mempool first-seen latency gauge) ---
    s.push_str("\"timesync\":{");
    kv_u64(&mut s, "announcements", timesync.announcements);
    s.push(',');
    kv_u64(&mut s, "unique", timesync.unique);
    s.push(',');
    kv_u64(&mut s, "repeats", timesync.repeats);
    s.push(',');
    kv_u64(&mut s, "stale_repeats", timesync.stale_repeats);
    s.push(',');
    kv_f64(&mut s, "mean_ms", timesync.mean_ms);
    s.push(',');
    kv_f64(&mut s, "min_ms", timesync.min_ms);
    s.push(',');
    kv_f64(&mut s, "max_ms", timesync.max_ms);
    s.push(',');
    // gaps: array of [label, count] objects so the frontend can label the histogram bars
    s.push_str("\"gaps\":[");
    for (i, count) in timesync.buckets.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        s.push_str("{\"label\":");
        str_val(&mut s, GAP_LABELS[i]);
        s.push_str(",\"count\":");
        s.push_str(&count.to_string());
        s.push('}');
    }
    s.push_str("],");
    kv_pairs_u64(&mut s, "lead_by_peer", &timesync.lead_by_peer);
    s.push('}');

    s.push(',');

    // --- liquidity ---
    s.push_str("\"liquidity\":{");
    kv_u64(&mut s, "blocks_followed", liquidity.blocks_followed);
    s.push(',');
    kv_u64(&mut s, "head", liquidity.head);
    s.push(',');
    s.push_str("\"pools\":[");
    for (i, p) in liquidity.pools.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        pool_view(&mut s, p);
    }
    s.push_str("],\"spreads\":[");
    for (i, sp) in liquidity.spreads.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        spread_view(&mut s, sp);
    }
    s.push_str("],");
    census_obj(&mut s, &liquidity.census);
    s.push(',');
    decay_arr(&mut s, &liquidity.decay);
    s.push('}');

    s.push(',');

    // --- peers ---
    {
        let registry = peers.lock().unwrap();
        let mut by_chain: std::collections::HashMap<&str, u64> = std::collections::HashMap::new();
        let mut by_client: std::collections::HashMap<String, u64> = std::collections::HashMap::new();
        for info in registry.values() {
            *by_chain.entry(info.chain).or_default() += 1;
            *by_client.entry(client_family(&info.client).to_string()).or_default() += 1;
        }
        let mut chains: Vec<_> = by_chain.iter().map(|(k, v)| (k.to_string(), *v)).collect();
        chains.sort_by_key(|b| std::cmp::Reverse(b.1));
        let mut clients: Vec<_> = by_client.into_iter().collect();
        clients.sort_by_key(|b| std::cmp::Reverse(b.1));

        s.push_str("\"peers\":{");
        kv_pairs_u64(&mut s, "by_chain", &chains);
        s.push(',');
        kv_pairs_u64(&mut s, "by_client", &clients);
        s.push('}');
    }

    s.push(',');

    // --- discovery ---
    s.push_str("\"discovery\":{");
    kv_usize(&mut s, "active", discovery.active.load(Ordering::Relaxed));
    s.push(',');
    kv_usize(&mut s, "queued", discovery.queued.load(Ordering::Relaxed));
    s.push(',');
    kv_usize(&mut s, "dialed", discovery.dialed.load(Ordering::Relaxed));
    s.push('}');

    s.push(',');

    // --- chains (non-mainnet, WebSocket-ingested) ---
    s.push_str("\"chains\":[");
    for (i, (name, snap)) in chains.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        chain_snapshot(&mut s, name, snap);
    }
    s.push(']');

    s.push('}');
    s
}

fn chain_snapshot(s: &mut String, name: &str, snap: &PoolSnapshot) {
    s.push('{');
    kv_str(s, "name", name);
    s.push(',');
    kv_u64(s, "blocks_followed", snap.blocks_followed);
    s.push(',');
    kv_u64(s, "head", snap.head);
    s.push(',');
    s.push_str("\"pools\":[");
    for (i, p) in snap.pools.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        pool_view(s, p);
    }
    s.push_str("],\"spreads\":[");
    for (i, sp) in snap.spreads.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        spread_view(s, sp);
    }
    s.push_str("],");
    census_obj(s, &snap.census);
    s.push(',');
    decay_arr(s, &snap.decay);
    s.push('}');
}

// --- helpers ---

fn census_obj(s: &mut String, c: &CensusSummary) {
    s.push_str("\"census\":{");
    kv_usize(s, "pools", c.pools);
    s.push(',');
    kv_usize(s, "v2", c.v2);
    s.push(',');
    kv_usize(s, "v3", c.v3);
    s.push(',');
    kv_u64(s, "events", c.events);
    s.push(',');
    kv_usize(s, "resolved", c.resolved);
    s.push(',');
    kv_usize(s, "unresolved", c.unresolved);
    s.push(',');
    kv_usize(s, "pending", c.pending);
    s.push(',');
    s.push_str("\"top\":[");
    for (i, t) in c.top.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        census_view(s, t);
    }
    s.push_str("]}");
}

fn census_view(s: &mut String, t: &CensusView) {
    s.push('{');
    kv_str(s, "address", &t.address);
    s.push(',');
    kv_str(s, "kind", t.kind);
    s.push(',');
    kv_f64(s, "raw_price", t.raw_price);
    s.push(',');
    kv_u64(s, "updates", t.updates);
    s.push(',');
    kv_u64(s, "blocks_active", t.blocks_active);
    s.push(',');
    kv_u64(s, "last_block", t.last_block);
    s.push(',');
    str_key(s, "pair");
    match &t.pair {
        Some(p) => str_val(s, p),
        None => s.push_str("null"),
    }
    s.push('}');
}

fn decay_arr(s: &mut String, views: &[DecayView]) {
    s.push_str("\"decay\":[");
    for (i, d) in views.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        decay_view(s, d);
    }
    s.push(']');
}

fn decay_view(s: &mut String, d: &DecayView) {
    s.push('{');
    kv_str(s, "pair", &d.pair);
    s.push(',');
    kv_f64(s, "spread_bps", d.spread_bps);
    s.push(',');
    kv_u64(s, "fee_bps", d.fee_bps as u64);
    s.push(',');
    str_key(s, "edge_open");
    s.push_str(if d.edge_open { "true" } else { "false" });
    s.push(',');
    kv_f64(s, "edge_open_secs", d.edge_open_secs);
    s.push(',');
    kv_usize(s, "recent_edges", d.recent_edges);
    s.push(',');
    kv_f64(s, "median_dur_secs", d.median_dur_secs);
    s.push(',');
    kv_f64(s, "median_bps", d.median_bps);
    s.push(',');
    kv_u64(s, "samples", d.samples);
    s.push(',');
    kv_f64(s, "age_secs", d.age_secs);
    s.push(',');
    str_key(s, "history_bps");
    s.push('[');
    for (i, v) in d.history_bps.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        if v.is_finite() {
            s.push_str(&format!("{v:.2}"));
        } else {
            s.push('0');
        }
    }
    s.push(']');
    s.push('}');
}

fn pool_view(s: &mut String, p: &PoolView) {
    s.push('{');
    kv_str(s, "address", &p.address);
    s.push(',');
    kv_str(s, "label", &p.label);
    s.push(',');
    kv_str(s, "base", &p.base);
    s.push(',');
    kv_str(s, "quote", &p.quote);
    s.push(',');
    kv_str(s, "base_addr", &p.base_addr);
    s.push(',');
    kv_str(s, "quote_addr", &p.quote_addr);
    s.push(',');
    kv_f64(s, "price", p.price);
    s.push(',');
    kv_f64(s, "delta", p.delta);
    s.push(',');
    kv_u64(s, "fee_bps", p.fee_bps as u64);
    s.push(',');
    kv_u64(s, "updates", p.updates);
    s.push(',');
    kv_u64(s, "last_block", p.last_block);
    s.push(',');
    kv_f64(s, "reserve_base", p.reserve_base);
    s.push(',');
    kv_f64(s, "reserve_quote", p.reserve_quote);
    s.push('}');
}

fn spread_view(s: &mut String, sp: &SpreadView) {
    s.push('{');
    kv_str(s, "base", &sp.base);
    s.push(',');
    kv_str(s, "quote", &sp.quote);
    s.push(',');
    kv_f64(s, "abs", sp.abs_price);
    s.push(',');
    kv_f64(s, "bps", sp.bps);
    s.push(',');
    s.push_str("\"venues\":");
    s.push_str(&sp.venues.to_string());
    s.push('}');
}

fn kv_u64(s: &mut String, key: &str, val: u64) {
    str_key(s, key);
    s.push_str(&val.to_string());
}

fn kv_usize(s: &mut String, key: &str, val: usize) {
    str_key(s, key);
    s.push_str(&val.to_string());
}

fn kv_f64(s: &mut String, key: &str, val: f64) {
    str_key(s, key);
    // avoid NaN/Inf which are not valid JSON
    if val.is_finite() {
        s.push_str(&format!("{val:.6}"));
    } else {
        s.push('0');
    }
}

fn kv_str(s: &mut String, key: &str, val: &str) {
    str_key(s, key);
    str_val(s, val);
}

fn kv_pairs_u64(s: &mut String, key: &str, pairs: &[(String, u64)]) {
    str_key(s, key);
    s.push('[');
    for (i, (name, count)) in pairs.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        s.push('[');
        str_val(s, name);
        s.push(',');
        s.push_str(&count.to_string());
        s.push(']');
    }
    s.push(']');
}

fn str_key(s: &mut String, key: &str) {
    s.push('"');
    s.push_str(key);
    s.push_str("\":");
}

fn str_val(s: &mut String, val: &str) {
    s.push('"');
    for c in val.chars() {
        match c {
            '"' => s.push_str("\\\""),
            '\\' => s.push_str("\\\\"),
            '\n' => s.push_str("\\n"),
            '\r' => s.push_str("\\r"),
            c => s.push(c),
        }
    }
    s.push('"');
}

fn client_family(client: &str) -> &'static str {
    let c = client.to_ascii_lowercase();
    if c.contains("geth") {
        "Geth"
    } else if c.contains("nethermind") {
        "Nethermind"
    } else if c.contains("besu") {
        "Besu"
    } else if c.contains("erigon") {
        "Erigon"
    } else if c.contains("reth") {
        "Reth"
    } else {
        "other"
    }
}

// ── graph + cycles ────────────────────────────────────────────────────────────────────────────

/// Serialise a `TokenGraph` to JSON. Uses hand-rolled output to avoid pulling serde derives
/// onto the graph structs (keeping them dependency-free for the cycle-finder bench path).
pub fn write_graph(g: &TokenGraph) -> String {
    let mut s = String::with_capacity(4096);
    s.push_str("{\"schema_version\":1");
    push_kv_u64(&mut s, "generated_at_ms", g.generated_at_ms);
    push_kv_u64(&mut s, "window_ms", g.window_ms);
    push_kv_u64(&mut s, "live_pools", g.live_pools as u64);
    push_kv_u64(&mut s, "node_count", g.nodes.len() as u64);
    push_kv_u64(&mut s, "edge_count", g.edges.len() as u64);

    // Nodes
    s.push_str(",\"nodes\":[");
    let mut first = true;
    for node in g.nodes.values() {
        if !first { s.push(','); }
        first = false;
        s.push_str("{\"addr\":");
        push_str_val(&mut s, &node.addr);
        s.push_str(",\"symbol\":");
        push_str_val(&mut s, &node.symbol);
        s.push_str(",\"chain\":");
        push_str_val(&mut s, node.chain);
        s.push('}');
    }
    s.push(']');

    // Edges
    s.push_str(",\"edges\":[");
    let mut first = true;
    for e in &g.edges {
        if !first { s.push(','); }
        first = false;
        s.push_str("{\"from\":");
        push_str_val(&mut s, &e.from_sym);
        s.push_str(",\"to\":");
        push_str_val(&mut s, &e.to_sym);
        s.push_str(",\"pool\":");
        push_str_val(&mut s, &e.pool_addr_hex);
        s.push_str(",\"chain\":");
        push_str_val(&mut s, e.chain);
        s.push_str(",\"kind\":");
        push_str_val(&mut s, e.pool_kind);
        s.push_str(",\"fee_bps\":");
        s.push_str(&e.fee_bps.to_string());
        s.push_str(",\"rate\":");
        push_f64(&mut s, e.effective_rate);
        s.push_str(",\"weight\":");
        push_f64(&mut s, e.neg_log_weight);
        s.push('}');
    }
    s.push(']');

    s.push('}');
    s
}

/// Serialise detected cycles to JSON.
pub fn write_cycles(cycles: &[Cycle], generated_at_ms: u64, live_pools: usize) -> String {
    let mut s = String::with_capacity(2048);
    s.push_str("{\"schema_version\":1");
    push_kv_u64(&mut s, "generated_at_ms", generated_at_ms);
    push_kv_u64(&mut s, "live_pools", live_pools as u64);
    push_kv_u64(&mut s, "count", cycles.len() as u64);

    s.push_str(",\"cycles\":[");
    let mut first_cycle = true;
    for c in cycles {
        if !first_cycle { s.push(','); }
        first_cycle = false;
        s.push_str("{\"gross_profit_bps\":");
        push_f64(&mut s, c.gross_profit_bps);
        s.push_str(",\"min_depth\":");
        push_f64(&mut s, c.min_depth);
        s.push_str(",\"hops\":");
        s.push_str(&c.hops.to_string());
        s.push_str(",\"cross_chain\":");
        s.push_str(if c.cross_chain { "true" } else { "false" });
        s.push_str(",\"path\":");
        push_str_val(&mut s, &c.path_str);
        s.push_str(",\"stalest_leg_ms\":");
        s.push_str(&c.stalest_leg_ms.to_string());

        s.push_str(",\"legs\":[");
        let mut first_leg = true;
        for l in &c.legs {
            if !first_leg { s.push(','); }
            first_leg = false;
            s.push_str("{\"from\":");
            push_str_val(&mut s, &l.from_sym);
            s.push_str(",\"to\":");
            push_str_val(&mut s, &l.to_sym);
            s.push_str(",\"pool\":");
            push_str_val(&mut s, &l.pool_addr);
            s.push_str(",\"chain\":");
            push_str_val(&mut s, l.chain);
            s.push_str(",\"kind\":");
            push_str_val(&mut s, l.pool_kind);
            s.push_str(",\"fee_bps\":");
            s.push_str(&l.fee_bps.to_string());
            s.push_str(",\"rate\":");
            push_f64(&mut s, l.rate);
            s.push_str(",\"depth_from\":");
            push_f64(&mut s, l.depth_from);
            s.push('}');
        }
        s.push_str("]}");
    }
    s.push_str("]}");
    s
}

/// Serialise two-venue inventory spreads to JSON.
pub fn write_spreads(spreads: &[Spread], generated_at_ms: u64, live_pools: usize, bridge_fee_bps: u16) -> String {
    let mut s = String::with_capacity(2048);
    s.push_str("{\"schema_version\":1");
    push_kv_u64(&mut s, "generated_at_ms", generated_at_ms);
    push_kv_u64(&mut s, "live_pools", live_pools as u64);
    push_kv_u64(&mut s, "bridge_fee_bps", bridge_fee_bps as u64);
    push_kv_u64(&mut s, "count", spreads.len() as u64);

    s.push_str(",\"spreads\":[");
    let mut first = true;
    for sp in spreads {
        if !first { s.push(','); }
        first = false;
        s.push_str("{\"pair\":");
        push_str_val(&mut s, &sp.pair);
        s.push_str(",\"gross_bps\":");
        push_f64(&mut s, sp.gross_bps);
        s.push_str(",\"net_bps\":");
        push_f64(&mut s, sp.net_bps);
        s.push_str(",\"cross_chain\":");
        s.push_str(if sp.cross_chain { "true" } else { "false" });
        s.push_str(",\"min_depth\":");
        push_f64(&mut s, sp.min_depth);
        s.push_str(",\"stalest_ms\":");
        s.push_str(&sp.stalest_ms.to_string());
        for (name, l) in [("leg_sell", &sp.leg_sell), ("leg_buy", &sp.leg_buy)] {
            s.push_str(",\"");
            s.push_str(name);
            s.push_str("\":{\"sell\":");
            push_str_val(&mut s, &l.sell_sym);
            s.push_str(",\"buy\":");
            push_str_val(&mut s, &l.buy_sym);
            s.push_str(",\"chain\":");
            push_str_val(&mut s, l.chain);
            s.push_str(",\"pool\":");
            push_str_val(&mut s, &l.pool_addr);
            s.push_str(",\"kind\":");
            push_str_val(&mut s, l.pool_kind);
            s.push_str(",\"fee_bps\":");
            s.push_str(&l.fee_bps.to_string());
            s.push_str(",\"rate\":");
            push_f64(&mut s, l.rate);
            s.push_str(",\"depth_sell\":");
            push_f64(&mut s, l.depth_sell);
            s.push('}');
        }
        s.push('}');
    }
    s.push_str("]}");
    s
}

fn push_kv_u64(s: &mut String, key: &str, val: u64) {
    s.push_str(",\"");
    s.push_str(key);
    s.push_str("\":");
    s.push_str(&val.to_string());
}

fn push_str_val(s: &mut String, val: &str) {
    s.push('"');
    for ch in val.chars() {
        match ch {
            '"'  => s.push_str("\\\""),
            '\\' => s.push_str("\\\\"),
            '\n' => s.push_str("\\n"),
            '\r' => s.push_str("\\r"),
            c    => s.push(c),
        }
    }
    s.push('"');
}

fn push_f64(s: &mut String, v: f64) {
    if v.is_finite() {
        s.push_str(&format!("{v:.8}"));
    } else {
        s.push_str("null");
    }
}
