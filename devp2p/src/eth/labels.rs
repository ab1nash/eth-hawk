//! A small hand-curated map of well-known mainnet `to` addresses, so observed flow can be
//! tagged with a recognizable venue (DEX router / bridge) or token. Intentionally tiny — this
//! is for building intuition, not exhaustive coverage. Extend as we learn which venues matter.

/// Known contracts worth recognizing at a glance (DEX routers, aggregators, bridges).
const VENUES: &[([u8; 20], &str)] = &[
    // Uniswap routers
    (addr("3fC91A3afd70395Cd496C647d5a6CC9D4B2b7FAD"), "Uniswap UniversalRouter"),
    (addr("66a9893cC07D91D95644AEDD05D03f95e1dBA8Af"), "Uniswap UniversalRouter v2"),
    (addr("4C82D1fBFe28C977cBB58D8C7FF8FCF9F70a2cCA"), "Uniswap UniversalRouter v2.1"),
    (addr("Ef1c6E67703c7BD7107eed8303Fbe6EC2554BF6B"), "Uniswap UniversalRouter v1"),
    (addr("7a250d5630B4cF539739dF2C5dAcb4c659F2488D"), "Uniswap V2 Router"),
    (addr("E592427A0AEce92De3Edee1F18E0157C05861564"), "Uniswap V3 SwapRouter"),
    (addr("68b3465833fb72A70ecDF485E0e4C7bD8665Fc45"), "Uniswap V3 SwapRouter02"),
    // Aggregators / other DEX infra
    (addr("1111111254EEB25477B68fb85Ed929f73A960582"), "1inch v5 Router"),
    (addr("Def1C0ded9bec7F1a1670819833240f027b25EfF"), "0x Exchange Proxy"),
    (addr("9008D19f58AAbD9eD0D60971565AA8510560ab41"), "CoW Protocol Settlement"),
    (addr("881D40237659C251811CEC9c364ef91dC08D300C"), "MetaMask Swap Router"),
    // Bridges
    (addr("5c7BCd6E7De5423a257D81B442095A1a6ced35C5"), "Across SpokePool"),
    (addr("8731d54E9D02c286767d56ac03e8037C07e01e98"), "Stargate Router"),
    (addr("4Dbd4fc535Ac27206064B68FfCf827b0A60BAB3f"), "Arbitrum Bridge"),
    (addr("99C9fc46f92E8a1c0deC1b1747d010903E884bE1"), "Optimism Bridge"),
    (addr("3154Cf16ccdb4C6d922629664174b904d80F2C35"), "Base Bridge"),
    (addr("A0c68C638235ee32657e8f720a23ceC1bFc77C77"), "Polygon PoS Bridge"),
];

/// A handful of major ERC-20s, so token-targeted txs read nicely. (symbol, decimals).
const TOKENS: &[([u8; 20], &str, u8)] = &[
    (addr("C02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2"), "WETH", 18),
    (addr("A0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48"), "USDC", 6),
    (addr("dAC17F958D2ee523a2206206994597C13D831ec7"), "USDT", 6),
    (addr("6B175474E89094C44Da98b954EedeAC495271d0F"), "DAI", 18),
    (addr("2260FAC5E5542a773Aa44fBCfeDf7C193bc2C599"), "WBTC", 8),
];

/// A tracked pool: `(pair_address, token0, token1, fee_bps, label)`. token0/token1 are in
/// on-chain order (sorted by address). `fee_bps` is the pool's swap fee in basis points, so a
/// cross-venue spread can be judged against the real round-trip fee floor (sum of both legs).
type Pool = ([u8; 20], [u8; 20], [u8; 20], u16, &'static str);

/// Well-known mainnet pools for the same handful of pairs, across venues *and* fee tiers, so
/// cross-venue price spreads are visible. V2/Sushi pairs (30 bps) are priced from `Sync`
/// reserves; Uniswap V3 pools are priced from the `sqrtPriceX96` in their `Swap` event. The V3
/// pools carry the real volume, so their prices stay fresh where the V2 relics go stale.
const POOLS: &[Pool] = &[
    // --- Uniswap V2 / Sushi (constant-product, 30 bps, priced from Sync) ---
    (
        addr("B4e16d0168e52d35CaCD2c6185b44281Ec28C9Dc"),
        addr("A0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48"), // USDC
        addr("C02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2"), // WETH
        30,
        "UniV2 USDC/WETH",
    ),
    (
        addr("397FF1542f962076d0BFE58eA045FfA2d347ACa0"),
        addr("A0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48"), // USDC
        addr("C02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2"), // WETH
        30,
        "Sushi USDC/WETH",
    ),
    (
        addr("0d4a11d5EEaaC28EC3F61d100daF4d40471f1852"),
        addr("C02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2"), // WETH
        addr("dAC17F958D2ee523a2206206994597C13D831ec7"), // USDT
        30,
        "UniV2 WETH/USDT",
    ),
    (
        addr("A478c2975Ab1Ea89e8196811F51A7B7Ade33eB11"),
        addr("6B175474E89094C44Da98b954EedeAC495271d0F"), // DAI
        addr("C02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2"), // WETH
        30,
        "UniV2 DAI/WETH",
    ),
    (
        addr("Bb2b8038a1640196FbE3e38816F3e67Cba72D940"),
        addr("2260FAC5E5542a773Aa44fBCfeDf7C193bc2C599"), // WBTC
        addr("C02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2"), // WETH
        30,
        "UniV2 WBTC/WETH",
    ),
    // --- Uniswap V3 (concentrated liquidity, priced from sqrtPriceX96 in Swap) ---
    (
        addr("88e6A0c2dDD26FEEb64F039a2c41296FcB3f5640"),
        addr("A0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48"), // USDC
        addr("C02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2"), // WETH
        5,
        "UniV3 USDC/WETH .05%",
    ),
    (
        addr("8ad599c3A0ff1De082011EFDDc58f1908eb6e6D8"),
        addr("A0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48"), // USDC
        addr("C02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2"), // WETH
        30,
        "UniV3 USDC/WETH .3%",
    ),
    (
        addr("11b815efB8f581194ae79006d24E0d814B7697F6"),
        addr("C02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2"), // WETH
        addr("dAC17F958D2ee523a2206206994597C13D831ec7"), // USDT
        5,
        "UniV3 WETH/USDT .05%",
    ),
    (
        addr("CBCdF9626bC03E24f779434178A73a0B4bad62eD"),
        addr("2260FAC5E5542a773Aa44fBCfeDf7C193bc2C599"), // WBTC
        addr("C02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2"), // WETH
        30,
        "UniV3 WBTC/WETH .3%",
    ),
];

/// Recognizable venue label for an address, if known.
pub fn venue(address: &[u8; 20]) -> Option<&'static str> {
    VENUES.iter().find(|(a, _)| a == address).map(|(_, name)| *name)
}

/// Pool metadata `(label, token0, token1, fee_bps)` for a known pair address, if tracked.
pub fn pool_info(address: &[u8; 20]) -> Option<(&'static str, [u8; 20], [u8; 20], u16)> {
    POOLS
        .iter()
        .find(|(a, ..)| a == address)
        .map(|(_, t0, t1, fee, label)| (*label, *t0, *t1, *fee))
}

/// Token (symbol, decimals) for an address, if known.
pub fn token(address: &[u8; 20]) -> Option<(&'static str, u8)> {
    TOKENS.iter().find(|(a, _, _)| a == address).map(|(_, s, d)| (*s, *d))
}

/// Best available short name for an address: venue, else token symbol, else short hex.
pub fn name(address: &[u8; 20]) -> String {
    if let Some(v) = venue(address) {
        return v.to_string();
    }
    if let Some((sym, _)) = token(address) {
        return sym.to_string();
    }
    short_hex(address)
}

fn short_hex(address: &[u8; 20]) -> String {
    let hex: String = address.iter().map(|b| format!("{b:02x}")).collect();
    format!("0x{}…{}", &hex[..4], &hex[hex.len() - 4..])
}

pub(crate) const fn addr(s: &str) -> [u8; 20] {
    let bytes = s.as_bytes();
    let mut out = [0u8; 20];
    let mut i = 0;
    while i < 20 {
        out[i] = nibble(bytes[i * 2]) << 4 | nibble(bytes[i * 2 + 1]);
        i += 1;
    }
    out
}

pub(crate) const fn nibble(c: u8) -> u8 {
    match c {
        b'0'..=b'9' => c - b'0',
        b'a'..=b'f' => c - b'a' + 10,
        b'A'..=b'F' => c - b'A' + 10,
        _ => 0,
    }
}
