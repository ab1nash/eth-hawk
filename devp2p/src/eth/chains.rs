//! Per-chain configuration for the multi-chain (non-mainnet) observer. Mainnet is fed by the
//! devp2p chain-follower and priced through `labels`; every other chain has no p2p mempool, so
//! we observe its confirmed price signal over public WebSocket RPC (`eth_subscribe`) instead.
//!
//! Each `ChainSpec` carries the chain's WebSocket endpoint plus the hand-curated token and pool
//! tables for that chain. A spec doubles as a `Catalog`, so the existing V2/V3 price math in
//! `PoolState` works unchanged — only the metadata lookup is swapped per chain.
//!
//! Pool/token addresses are seeded from public analytics and must be re-verified against live
//! logs before being trusted (see `analysis/plan.md`). Because the ingester filters its log
//! subscription to exactly these addresses, a stale address simply yields no updates — it can
//! never corrupt another chain's prices or the mainnet path.

use std::sync::{Arc, Mutex};

use crate::eth::labels::addr;
use crate::eth::pool::{Catalog, PoolState};
use crate::eth::window::{self, PriceWindow, WINDOW_MS_DEFAULT};

/// One tracked ERC-20 on a chain: `(address, symbol, decimals)`.
pub struct TokenRow {
    pub address: [u8; 20],
    pub symbol: &'static str,
    pub decimals: u8,
}

/// One tracked pool on a chain. `token0`/`token1` are in on-chain (address-sorted) order;
/// `fee_bps` is the swap fee in basis points, used for the round-trip fee floor.
pub struct PoolRow {
    pub address: [u8; 20],
    pub token0: [u8; 20],
    pub token1: [u8; 20],
    pub fee_bps: u16,
    pub label: &'static str,
}

/// A non-mainnet chain we observe over WebSocket RPC.
pub struct ChainSpec {
    /// EIP-155 chain id (e.g. Base = 8453). Informational; not used for filtering.
    pub id: u64,
    /// Short display name, surfaced in the dashboard snapshot.
    pub name: &'static str,
    /// Env var that overrides the WebSocket endpoint list (comma-separated).
    pub ws_env: &'static str,
    /// Default public WebSocket endpoints, tried in order. The first is the primary; failures
    /// roll the connection over to the next, then cycle back. See `eth/endpoint.rs`.
    pub default_ws_list: &'static [&'static str],
    pub tokens: &'static [TokenRow],
    pub pools: &'static [PoolRow],
}

impl ChainSpec {
    /// All endpoints to try for this chain, in priority order. Honors a comma-separated
    /// `OBSERVER_WS_<CHAIN>` env override; falls back to `default_ws_list`.
    pub fn ws_urls(&self) -> Vec<String> {
        if let Ok(raw) = std::env::var(self.ws_env) {
            let urls: Vec<String> = raw
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            if !urls.is_empty() {
                return urls;
            }
        }
        self.default_ws_list.iter().map(|s| (*s).to_string()).collect()
    }

    /// Convenience for the startup banner; "<primary> (+N more)" when the list is longer than one.
    pub fn ws_url_summary(&self) -> String {
        let urls = self.ws_urls();
        match urls.len() {
            0 => "(no endpoints configured)".into(),
            1 => urls.into_iter().next().unwrap(),
            n => format!("{} (+{} fallback)", urls[0], n - 1),
        }
    }
}

/// A `&'static ChainSpec` is the chain's `Catalog`: pool/token lookups read its static tables.
impl Catalog for &'static ChainSpec {
    fn pool_info(&self, address: &[u8; 20]) -> Option<(&'static str, [u8; 20], [u8; 20], u16)> {
        self.pools
            .iter()
            .find(|p| &p.address == address)
            .map(|p| (p.label, p.token0, p.token1, p.fee_bps))
    }
    fn token(&self, address: &[u8; 20]) -> Option<(&'static str, u8)> {
        self.tokens.iter().find(|t| &t.address == address).map(|t| (t.symbol, t.decimals))
    }
}

// --- Base (chain id 8453) ---------------------------------------------------------------------
//
// Start chain (per the plan): cheap, ~2s blocks, and Aerodrome vs Uniswap gives a genuine
// cross-venue WETH/USDC pair. Both pools below are concentrated-liquidity (Uniswap V3 / Aerodrome
// Slipstream), which emit the same V3-style `Swap(...sqrtPriceX96...)` event we already decode.

const BASE_TOKENS: &[TokenRow] = &[
    TokenRow { address: addr("4200000000000000000000000000000000000006"), symbol: "WETH", decimals: 18 },
    TokenRow { address: addr("833589fCD6eDb6E08f4c7C32D4f71b54bdA02913"), symbol: "USDC", decimals: 6 },
    TokenRow { address: addr("cbB7C0000aB88B473b1f5aFd9ef808440eed33Bf"), symbol: "cbBTC", decimals: 8 },
];

const BASE_POOLS: &[PoolRow] = &[
    PoolRow {
        address: addr("d0b53D9277642d899DF5C87A3966A349A798F224"),
        token0: addr("4200000000000000000000000000000000000006"), // WETH
        token1: addr("833589fCD6eDb6E08f4c7C32D4f71b54bdA02913"), // USDC
        fee_bps: 5,
        label: "UniV3 WETH/USDC .05%",
    },
    PoolRow {
        address: addr("3fe04a59ebd38cf06080a6f60a98d124eb59392a"),
        token0: addr("4200000000000000000000000000000000000006"), // WETH
        token1: addr("833589fCD6eDb6E08f4c7C32D4f71b54bdA02913"), // USDC
        fee_bps: 5,
        label: "Aerodrome WETH/USDC CL",
    },
];

// --- Arbitrum One (chain id 42161) -----------------------------------------------------------
//
// Deepest L2 liquidity. The Uniswap V3 native-USDC WETH/USDC 0.05% pool is high-volume and emits
// the standard V3 `Swap`, so it reuses our decoder and prices WETH/USDC for the cross-chain view.

const ARBITRUM_TOKENS: &[TokenRow] = &[
    TokenRow { address: addr("82aF49447D8a07e3bd95BD0d56f35241523fBab1"), symbol: "WETH", decimals: 18 },
    TokenRow { address: addr("af88d065e77c8cC2239327C5EDb3A432268e5831"), symbol: "USDC", decimals: 6 },
];

const ARBITRUM_POOLS: &[PoolRow] = &[PoolRow {
    address: addr("C6962004f452bE9203591991D15f6b388e09E8D0"),
    token0: addr("82aF49447D8a07e3bd95BD0d56f35241523fBab1"), // WETH
    token1: addr("af88d065e77c8cC2239327C5EDb3A432268e5831"), // USDC
    fee_bps: 5,
    label: "UniV3 WETH/USDC .05%",
}];

// --- Optimism (chain id 10) ------------------------------------------------------------------
//
// Superchain sibling of Base. Note the on-chain token order is reversed vs Base/Arbitrum here
// (USDC sorts before WETH), so token0 = USDC; the price math handles orientation by decimals.

const OPTIMISM_TOKENS: &[TokenRow] = &[
    TokenRow { address: addr("4200000000000000000000000000000000000006"), symbol: "WETH", decimals: 18 },
    TokenRow { address: addr("0b2C639c533813f4Aa9D7837CAf62653d097Ff85"), symbol: "USDC", decimals: 6 },
];

const OPTIMISM_POOLS: &[PoolRow] = &[PoolRow {
    address: addr("1fb3cf6e48F1E7B10213E7b6d87D4c073C7Fdb7b"),
    token0: addr("0b2C639c533813f4Aa9D7837CAf62653d097Ff85"), // USDC
    token1: addr("4200000000000000000000000000000000000006"), // WETH
    fee_bps: 5,
    label: "UniV3 WETH/USDC .05%",
}];

// --- Ethereum mainnet (chain id 1) -----------------------------------------------------------
//
// We don't ingest mainnet over WebSocket (the devp2p chain-follower already feeds receipts), but
// the *resolver* needs a place to send its eth_calls — Multicall3 is at the same address on every
// chain, including mainnet. `MAINNET_SPEC` exists for that: it's used by `mainnet_spec()` only
// (resolver task), never wired into the ingester registry. `tokens`/`pools` stay empty because
// mainnet's static catalog lives in `labels.rs` (see `MainnetCatalog`).

const MAINNET_TOKENS: &[TokenRow] = &[];
const MAINNET_POOLS: &[PoolRow] = &[];

static MAINNET_SPEC: ChainSpec = ChainSpec {
    id: 1,
    name: "Ethereum",
    ws_env: "OBSERVER_WS_ETHEREUM",
    default_ws_list: &[
        "wss://ethereum-rpc.publicnode.com",
        "wss://eth.drpc.org",
    ],
    tokens: MAINNET_TOKENS,
    pools: MAINNET_POOLS,
};

/// Mainnet's ChainSpec — used by the resolver task only (Multicall3 endpoint + cache filename).
pub fn mainnet_spec() -> &'static ChainSpec {
    &MAINNET_SPEC
}

/// All non-mainnet chains the observer can run. Selection is narrowed at runtime via
/// `OBSERVER_CHAINS` (comma-separated names); empty/unset means "all of these".
pub static CHAINS: &[ChainSpec] = &[
    // Default endpoints stream `logs` reliably. We avoid publicnode here: it serves `newHeads`
    // but throttles/withholds `logs` subscriptions on the free tier — fatal for a log-driven
    // observer. drpc/tenderly deliver the full firehose; `ws_env` overrides per chain (e.g. a
    // self-hosted node) without a rebuild.
    ChainSpec {
        id: 8453,
        name: "Base",
        ws_env: "OBSERVER_WS_BASE",
        default_ws_list: &[
            "wss://base.drpc.org",
            "wss://base-rpc.publicnode.com",
            "wss://mainnet.base.org",
        ],
        tokens: BASE_TOKENS,
        pools: BASE_POOLS,
    },
    ChainSpec {
        id: 42161,
        name: "Arbitrum",
        ws_env: "OBSERVER_WS_ARBITRUM",
        default_ws_list: &[
            "wss://arbitrum.gateway.tenderly.co",
            "wss://arbitrum-one-rpc.publicnode.com",
        ],
        tokens: ARBITRUM_TOKENS,
        pools: ARBITRUM_POOLS,
    },
    ChainSpec {
        id: 10,
        name: "Optimism",
        ws_env: "OBSERVER_WS_OPTIMISM",
        default_ws_list: &[
            "wss://optimism.drpc.org",
            "wss://optimism-rpc.publicnode.com",
        ],
        tokens: OPTIMISM_TOKENS,
        pools: OPTIMISM_POOLS,
    },
];

/// A chain's live price state plus its spec, shared between its ingester task and the dashboard.
pub struct ChainPools {
    pub spec:   &'static ChainSpec,
    pub state:  Arc<Mutex<PoolState>>,
    /// Rolling 45-min price window for this chain, fed by `PoolState::apply()`.
    pub window: Arc<Mutex<PriceWindow>>,
}

/// The set of chains to run, after applying the `OBSERVER_CHAINS` filter.
pub type Registry = Arc<Vec<ChainPools>>;

/// Build the registry from `CHAINS`, honoring an optional `OBSERVER_CHAINS` allow-list.
pub fn init() -> Registry {
    let selected = std::env::var("OBSERVER_CHAINS").ok();
    let allow: Option<Vec<String>> = selected
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.split(',').map(|n| n.trim().to_ascii_lowercase()).collect());

    let window_ms: u64 = std::env::var("OBSERVER_WINDOW_MS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(WINDOW_MS_DEFAULT);

    let chains = CHAINS
        .iter()
        .filter(|spec| match &allow {
            Some(names) => names.iter().any(|n| n == &spec.name.to_ascii_lowercase()),
            None => true,
        })
        .map(|spec| {
            let (win_tx, win_arc) = window::spawn(window_ms);
            let mut state = PoolState::with_catalog(Box::new(spec));
            state.install_window(win_tx);
            ChainPools {
                spec,
                state:  Arc::new(Mutex::new(state)),
                window: win_arc,
            }
        })
        .collect();
    Arc::new(chains)
}
