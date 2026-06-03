import React, { useState } from 'react'
import {
  AreaChart,
  BarChart,
  BarList,
  Card,
  DonutChart,
  Grid,
  Metric,
  Text,
  Title,
  Badge,
  Flex,
  Col,
} from '@tremor/react'
import { useObserverStream } from './useObserverStream'

const TABS = [
  { id: 'mainnet', label: 'Mainnet' },
  { id: 'multichain', label: 'Multi-Chain' },
]

export default function App() {
  const stream = useObserverStream()
  const [tab, setTab] = useState('mainnet')

  return (
    <div className="bg-green-50 min-h-screen text-gray-900 p-4 space-y-4 overflow-x-hidden">
      <TabBar tab={tab} setTab={setTab} connected={stream.connected} />
      {tab === 'mainnet'
        ? <MainnetView {...stream} timesyncHistory={stream.timesyncHistory} />
        : <MultiChainView {...stream} />}
    </div>
  )
}

function TabBar({ tab, setTab, connected }) {
  return (
    <Flex className="items-center gap-3">
      <div className="flex gap-1 bg-white border border-green-100 rounded-lg p-1">
        {TABS.map((t) => (
          <button
            key={t.id}
            onClick={() => setTab(t.id)}
            className={`px-3 py-1 text-sm rounded-md transition-colors ${
              tab === t.id ? 'bg-gray-100 text-gray-900 font-medium' : 'text-gray-500 hover:text-gray-700'
            }`}
          >
            {t.label}
          </button>
        ))}
      </div>
      <Badge color={connected ? 'emerald' : 'red'} size="sm">
        {connected ? 'Live' : 'Disconnected'}
      </Badge>
      <Text className="text-gray-500 text-xs ml-auto">DEX Observer Dashboard</Text>
    </Flex>
  )
}

function MainnetView({ snapshot, connected, priceHistory, spreadHistory, timesyncHistory }) {
  return (
    <div className="space-y-4">
      <Header snapshot={snapshot} connected={connected} />
      <KpiRow snapshot={snapshot} />
      <Grid numItemsMd={2} className="gap-4">
        <MempoolPanel snapshot={snapshot} />
        <LiquidityPanel snapshot={snapshot} priceHistory={priceHistory} spreadHistory={spreadHistory} />
      </Grid>
      <TimeSyncPanel snapshot={snapshot} timesyncHistory={timesyncHistory} />
      <Grid numItemsMd={3} className="gap-4">
        <ParallelismPanel snapshot={snapshot} />
        <NetworkPanel snapshot={snapshot} label="Chains" field="by_chain" />
        <NetworkPanel snapshot={snapshot} label="Clients" field="by_client" />
      </Grid>
    </div>
  )
}

function Header({ snapshot, connected }) {
  const head = snapshot?.liquidity?.head ?? 0
  const blocks = snapshot?.liquidity?.blocks_followed ?? 0
  return (
    <Flex className="items-center gap-3">
      <Badge color={connected ? 'emerald' : 'red'} size="sm">
        {connected ? 'Live' : 'Disconnected'}
      </Badge>
      <Text className="text-gray-600 text-sm">
        Chain head: <span className="text-gray-800 font-mono">{head.toLocaleString()}</span>
      </Text>
      <Text className="text-gray-600 text-sm">
        Blocks followed: <span className="text-gray-800 font-mono">{blocks.toLocaleString()}</span>
      </Text>
      <Text className="text-gray-500 text-xs ml-auto">Ethereum Observer Dashboard</Text>
    </Flex>
  )
}

function KpiRow({ snapshot }) {
  const d = snapshot?.discovery ?? {}
  const m = snapshot?.mempool ?? {}
  const kpis = [
    { label: 'Total Txs', value: (m.total ?? 0).toLocaleString() },
    { label: 'Total Value', value: `${(m.total_eth ?? 0).toFixed(2)} ETH` },
    { label: 'Active Sessions', value: String(d.active ?? 0) },
    { label: 'Queued Peers', value: String(d.queued ?? 0) },
    { label: 'Total Dialed', value: String(d.dialed ?? 0) },
  ]
  return (
    <Grid numItemsSm={2} numItemsMd={5} className="gap-4">
      {kpis.map(({ label, value }) => (
        <Card key={label} className="bg-white/80 border-green-100">
          <Text className="text-gray-500 text-xs">{label}</Text>
          <Metric className="text-gray-900 text-xl mt-1">{value}</Metric>
        </Card>
      ))}
    </Grid>
  )
}

function MempoolPanel({ snapshot }) {
  const m = snapshot?.mempool ?? {}

  const venues = (m.by_venue ?? []).slice(0, 10).map(([name, value]) => ({ name, value }))
  const types = (m.by_type ?? []).map(([name, value]) => ({ name, value }))
  const tips = (m.tips ?? []).map(({ label, count }) => ({
    name: `${label} gwei`,
    value: count,
  }))

  return (
    <Card className="bg-white border-gray-200 space-y-6">
      <Title className="text-gray-900">Mempool Heatmap</Title>

      <div>
        <Text className="text-gray-500 text-xs mb-2">Top Venues</Text>
        {venues.length > 0
          ? <BarList data={venues} className="text-xs" color="blue" />
          : <Empty />}
      </div>

      <Grid numItemsSm={2} className="gap-4">
        <div>
          <Text className="text-gray-500 text-xs mb-2">Transaction Types</Text>
          {types.length > 0
            ? <DonutChart data={types} category="value" index="name" showLabel={false} className="h-36" />
            : <Empty />}
        </div>
        <div>
          <Text className="text-gray-500 text-xs mb-2">Tip Buckets</Text>
          {tips.length > 0
            ? <BarChart data={tips} index="name" categories={['value']} showLegend={false} className="h-36" />
            : <Empty />}
        </div>
      </Grid>
    </Card>
  )
}

function LiquidityPanel({ snapshot, priceHistory, spreadHistory }) {
  const liq = snapshot?.liquidity ?? {}
  const pools = liq.pools ?? []
  const spreads = liq.spreads ?? []

  // Default to depth-desc: the new column is the headline signal — sizing a trade lives or dies
  // on pool depth, so showing the deepest pools first is the most useful out-of-box ordering.
  const [sort, setSort] = useState({ key: 'reserve_quote', dir: 'desc' })
  const [query, setQuery] = useState('')
  const [minDepth, setMinDepth] = useState(0) // quote-unit floor; 0 = show all

  const filtered = pools.filter((p) => {
    if (minDepth > 0 && !(p.reserve_quote >= minDepth)) return false
    if (query) {
      const hay = `${p.label} ${p.base} ${p.quote}`.toLowerCase()
      if (!hay.includes(query.toLowerCase())) return false
    }
    return true
  })
  // Tie-break by depth desc (most actionable secondary) so columns like `updates` — where many
  // pools share the same count — don't collapse into an effectively random alphabetical order.
  const sorted = [...filtered].sort((a, b) => {
    const primary = compareBy(sort.key, sort.dir)(a, b)
    if (primary !== 0) return primary
    if (sort.key !== 'reserve_quote') {
      const byDepth = (b.reserve_quote ?? 0) - (a.reserve_quote ?? 0)
      if (byDepth !== 0) return byDepth
    }
    return (a.label ?? '').localeCompare(b.label ?? '')
  })

  return (
    <Card className="bg-white border-gray-200 space-y-4">
      <Title className="text-gray-900">Liquidity & Spreads</Title>

      {/* Pool prices table */}
      {pools.length > 0 ? (
        <div className="space-y-2">
          <Flex className="items-center gap-3 flex-wrap text-xs">
            <input
              type="text"
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              placeholder="filter pair / token…"
              className="px-2 py-1 border border-green-100 rounded bg-white text-gray-700 placeholder-gray-400 w-40"
            />
            <label className="flex items-center gap-1 text-gray-500">
              <span>Min depth</span>
              <input
                type="number"
                min="0"
                step="any"
                value={minDepth || ''}
                onChange={(e) => setMinDepth(parseFloat(e.target.value) || 0)}
                placeholder="0"
                className="px-2 py-1 border border-green-100 rounded bg-white text-gray-700 placeholder-gray-400 w-20"
              />
              <span className="text-gray-400">quote units</span>
            </label>
            <span className="ml-auto text-gray-500">{sorted.length} / {pools.length} pools</span>
          </Flex>
          <div className="overflow-x-auto">
            <table className="w-full text-xs text-gray-700">
              <thead>
                <tr className="text-gray-500 border-b border-green-100">
                  <SortableTh sort={sort} setSort={setSort} sortKey="label" tip="A smart contract holding two token reserves. Its exchange rate is set purely by the ratio of those reserves — no order book, no market maker.">Pool</SortableTh>
                  <SortableTh sort={sort} setSort={setSort} sortKey="price" right tip="Instantaneous marginal rate from on-chain reserve state. V2: reserve₁÷reserve₀. V3: sqrtPriceX96² scaled by 2⁻¹⁹². Not a VWAP — reflects the last confirmed block.">Price</SortableTh>
                  <SortableTh sort={sort} setSort={setSort} sortKey="delta" right tip="Price change since this pool's previous on-chain event. Each event is a confirmed state transition in a mined block — positive means the quote token strengthened.">Δ</SortableTh>
                  <SortableTh sort={sort} setSort={setSort} sortKey="reserve_quote" right tip="Pool depth in quote / base units. V2: raw Sync reserves (decimal-adjusted). V3: virtual reserves at the current tick (L·2⁹⁶/√P and L·√P/2⁹⁶) — represents depth tradeable inside the active range, not pool-wide TVL. Sort key is quote-side depth.">Depth (Q / B)</SortableTh>
                  <SortableTh sort={sort} setSort={setSort} sortKey="updates" right tip="Decoded on-chain events (Sync for V2, Swap for V3) since we started following the chain. One swap = one event; proportional to trading volume.">Updates</SortableTh>
                </tr>
              </thead>
              <tbody>
                {sorted.map((p) => (
                  <tr key={p.label} className="border-b border-green-100">
                    <td className="py-1 font-mono text-gray-700">{p.label}</td>
                    <td className="py-1 text-right font-mono">
                      {p.price.toFixed(4)} {p.quote}/{p.base}
                    </td>
                    <td className={`py-1 text-right font-mono ${p.delta >= 0 ? 'text-emerald-400' : 'text-red-400'}`}>
                      {p.delta >= 0 ? '+' : ''}{p.delta.toFixed(4)}
                    </td>
                    <td className="py-1 text-right font-mono text-gray-600" title={`${(p.reserve_quote ?? 0).toLocaleString(undefined, { maximumFractionDigits: 2 })} ${p.quote} / ${(p.reserve_base ?? 0).toLocaleString(undefined, { maximumFractionDigits: 4 })} ${p.base}`}>
                      {fmtDepth(p.reserve_quote)} {p.quote} <span className="text-gray-400">/</span> {fmtDepth(p.reserve_base)} {p.base}
                    </td>
                    <td className="py-1 text-right text-gray-500">{p.updates}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
          {sorted.length === 0 && (
            <Text className="text-gray-500 text-xs italic">No pools match the current filters.</Text>
          )}
        </div>
      ) : <Empty label="Waiting for chain-follower to sync…" />}

      {/* Price sparklines per pair */}
      {Object.entries(priceHistory).map(([pair, data]) => {
        const categories = data.length > 0
          ? Object.keys(data[0]).filter((k) => k !== 'time')
          : []
        if (categories.length === 0) return null
        return (
          <div key={pair}>
            <Text className="text-gray-500 text-xs mb-1">{pair} price history</Text>
            <AreaChart
              data={data}
              index="time"
              categories={categories}
              showLegend={categories.length > 1}
              showXAxis={false}
              className="h-28"
              colors={['blue', 'violet', 'cyan', 'fuchsia']}
            />
          </div>
        )
      })}

      {/* Spread sparklines — the arb signal */}
      {Object.entries(spreadHistory).map(([pair, data]) => (
        <div key={pair}>
          <Flex>
            <Text className="text-gray-500 text-xs">{pair} spread (bps)</Text>
            {data.length > 0 && (
              <Badge color={data[data.length - 1].bps > 5 ? 'amber' : 'gray'} size="sm">
                {data[data.length - 1].bps.toFixed(2)} bps
              </Badge>
            )}
          </Flex>
          <AreaChart
            data={data}
            index="time"
            categories={['bps']}
            showLegend={false}
            showXAxis={false}
            className="h-24"
            colors={['amber']}
          />
        </div>
      ))}

      {/* Spread summary rows */}
      {spreads.length > 0 && (
        <div>
          <Text className="text-gray-500 text-xs mb-2">Cross-venue spreads</Text>
          {spreads.map((sp) => (
            <Flex key={`${sp.quote}/${sp.base}`} className="text-xs py-1 border-b border-green-100">
              <span className="text-gray-700">{sp.quote}/{sp.base}</span>
              <span className="text-amber-400 font-mono">{sp.bps.toFixed(2)} bps across {sp.venues} venues</span>
            </Flex>
          ))}
        </div>
      )}
    </Card>
  )
}

// Fold mainnet (`liquidity`) and every WebSocket-ingested chain into one venue list so the
// multi-chain tab can render a unified, cross-chain price matrix. Mainnet is treated as a chain.
function collectVenues(snapshot) {
  const venues = []
  const liq = snapshot?.liquidity
  for (const p of liq?.pools ?? []) venues.push({ chain: 'Ethereum', ...p })
  for (const c of snapshot?.chains ?? []) {
    for (const p of c.pools ?? []) venues.push({ chain: c.name, ...p })
  }
  return venues
}

// The catalog-free census: every pool seen emitting a Sync/V3-Swap, curated or not. Mainnet's
// lives under `liquidity.census`; each WS chain carries its own. This is the "scan everything"
// inventory the curated venues sit on top of.
function collectCensus(snapshot) {
  const out = []
  const liq = snapshot?.liquidity
  if (liq?.census) out.push({ chain: 'Ethereum', curated: (liq.pools ?? []).length, ...liq.census })
  for (const c of snapshot?.chains ?? []) {
    if (c.census) out.push({ chain: c.name, curated: (c.pools ?? []).length, ...c.census })
  }
  return out
}


function collectDecay(snapshot) {
  const out = []
  for (const d of snapshot?.liquidity?.decay ?? []) {
    out.push({ chain: 'Ethereum', ...d })
  }
  for (const c of snapshot?.chains ?? []) {
    for (const d of c.decay ?? []) {
      out.push({ chain: c.name, ...d })
    }
  }
  return out.filter((d) => d.spread_bps > 0 || d.recent_edges > 0)
}

function chainStatuses(snapshot) {
  const out = []
  const liq = snapshot?.liquidity
  if (liq) {
    out.push({
      name: 'Ethereum',
      head: liq.head ?? 0,
      blocks: liq.blocks_followed ?? 0,
      pools: (liq.pools ?? []).length,
      transport: 'devp2p',
    })
  }
  for (const c of snapshot?.chains ?? []) {
    out.push({
      name: c.name,
      head: c.head ?? 0,
      blocks: c.blocks_followed ?? 0,
      pools: (c.pools ?? []).length,
      transport: 'ws',
    })
  }
  return out
}

// Default filter state: all chains selected, both kinds, no search, no spread floor. Cheap to
// reset to via the "Clear" button in the toolbar.
const DEFAULT_FILTERS = {
  chains: null,           // null = "all known chains"; otherwise Set<string>
  kind: 'all',            // 'all' | 'v2' | 'v3'
  query: '',              // free-text substring (pair / address / chain / symbol)
  minSpread: 0,           // bps floor on the price matrix
  crossChainOnly: false,  // matrix: drop pairs that only live on one chain
  resolvedOnly: false,    // census: hide pools the resolver hasn't named yet
}

// Lowercase substring match across the fields that actually identify a pool/venue to a human.
// Returns true on empty query so callers can use it uniformly.
function matchesQuery(item, query) {
  if (!query) return true
  const q = query.toLowerCase()
  const fields = [item.label, item.pair, item.address, item.chain, item.base, item.quote, item.key]
  return fields.some((v) => typeof v === 'string' && v.toLowerCase().includes(q))
}

function MultiChainView({ snapshot, crossSpreadHistory }) {
  const venues = collectVenues(snapshot)
  const statuses = chainStatuses(snapshot)
  const census = collectCensus(snapshot)
  const decay = collectDecay(snapshot)

  const [filters, setFilters] = useState(DEFAULT_FILTERS)
  const knownChains = statuses.map((s) => s.name)
  const activeChains = filters.chains ?? new Set(knownChains)

  // --- pairs (price matrix) — filter venues, regroup, recompute spread, then apply pair filters.
  const filteredVenues = venues.filter((v) =>
    activeChains.has(v.chain) &&
    (filters.kind === 'all' || (filters.kind === 'v3' ? v.fee_bps !== 30 : v.fee_bps === 30)) &&
    matchesQuery(v, filters.query),
  )
  const byPair = {}
  for (const v of filteredVenues) {
    const key = `${v.quote}/${v.base}`
    ;(byPair[key] ??= []).push(v)
  }
  let pairs = Object.entries(byPair).map(([key, vs]) => {
    const prices = vs.map((v) => v.price)
    const min = Math.min(...prices)
    const max = Math.max(...prices)
    const bps = min > 0 ? ((max - min) / min) * 10000 : 0
    const chains = new Set(vs.map((v) => v.chain)).size
    return { key, vs, min, max, bps, chains }
  })
  pairs = pairs
    .filter((p) => p.bps >= filters.minSpread && (!filters.crossChainOnly || p.chains > 1))
    .sort((a, b) => b.bps - a.bps)

  // Best spread is computed over the unfiltered set so the KPI doesn't "improve" just because you
  // narrowed the view — it reflects the live ground truth.
  const allPairs = Object.entries(
    venues.reduce((acc, v) => { (acc[`${v.quote}/${v.base}`] ??= []).push(v); return acc }, {}),
  ).map(([key, vs]) => {
    const prices = vs.map((v) => v.price)
    const min = Math.min(...prices), max = Math.max(...prices)
    return { key, bps: min > 0 ? ((max - min) / min) * 10000 : 0, chains: new Set(vs.map((v) => v.chain)).size }
  })
  const bestSpread = allPairs.reduce((m, p) => (p.chains > 1 ? Math.max(m, p.bps) : m), 0)

  // --- census top — same filters, recomputed per panel since the data is independent of venues.
  const censusTop = []
  for (const c of census) {
    if (!activeChains.has(c.chain)) continue
    for (const t of c.top ?? []) {
      if (filters.kind !== 'all' && t.kind?.toLowerCase() !== filters.kind) continue
      if (filters.resolvedOnly && !t.pair) continue
      if (!matchesQuery({ ...t, chain: c.chain }, filters.query)) continue
      censusTop.push({ chain: c.chain, ...t })
    }
  }
  const filteredCensus = census.filter((c) => activeChains.has(c.chain))

  const discovered = census.reduce((n, c) => n + (c.pools ?? 0), 0)
  const heads = Object.fromEntries(statuses.map((s) => [s.name, s.head]))

  const kpis = [
    { label: 'Chains Tracked', value: String(statuses.length) },
    { label: 'Pools Discovered', value: discovered.toLocaleString() },
    { label: 'Venues Priced', value: String(venues.length) },
    { label: 'Pairs (matched)', value: `${pairs.length} / ${allPairs.length}` },
    { label: 'Best Cross-chain', value: `${bestSpread.toFixed(2)} bps` },
  ]

  return (
    <div className="space-y-4">
      <Grid numItemsSm={2} numItemsMd={5} className="gap-4">
        {kpis.map(({ label, value }) => (
          <Card key={label} className="bg-white/80 border-green-100">
            <Text className="text-gray-500 text-xs">{label}</Text>
            <Metric className="text-gray-900 text-xl mt-1">{value}</Metric>
          </Card>
        ))}
      </Grid>

      <FiltersBar
        filters={filters}
        setFilters={setFilters}
        knownChains={knownChains}
        matchedCensus={censusTop.length}
        matchedPairs={pairs.length}
      />

      <CensusPanel census={filteredCensus} top={censusTop} />

      <EdgeGeometryPanel decay={decay.filter((d) => activeChains.has(d.chain))} />

      <DecayPanel decay={decay.filter((d) => activeChains.has(d.chain))} />

      <Grid numItemsMd={statuses.length > 1 ? 2 : 1} className="gap-4">
        <ChainStatusPanel statuses={statuses} />
        <CrossChainSpreadPanel pairs={pairs} history={crossSpreadHistory ?? {}} />
      </Grid>

      <PriceMatrixPanel pairs={pairs} heads={heads} />
    </div>
  )
}

// Compact filter toolbar — chain chips, kind toggle, search, min-spread, two "narrow this" flags.
// Lives at the top of the Multi-Chain tab and drives the two dense panels below it (Census top
// table + Price Matrix). Designed to be reset-able in one click.
function FiltersBar({ filters, setFilters, knownChains, matchedCensus, matchedPairs }) {
  const activeChains = filters.chains ?? new Set(knownChains)
  const allOn = filters.chains === null
  const toggleChain = (name) => {
    const next = new Set(activeChains)
    if (next.has(name)) next.delete(name)
    else next.add(name)
    // Collapse back to "null = all" when every known chain is on, so the toolbar visually says
    // "no filter" rather than "filtering to all chains".
    setFilters({ ...filters, chains: next.size === knownChains.length ? null : next })
  }
  const clearAll = () => setFilters(DEFAULT_FILTERS)
  const isDirty =
    !allOn || filters.kind !== 'all' || filters.query !== '' ||
    filters.minSpread !== 0 || filters.crossChainOnly || filters.resolvedOnly

  return (
    <Card className="bg-white/80 border-green-100 py-2">
      <div className="space-y-1.5">
        {/* Row 1: chain chips + kind toggle */}
        <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
          <Text className="text-gray-500 text-xs">Filters</Text>
          <div className="flex gap-1 flex-wrap">
            {knownChains.map((name) => {
              const on = activeChains.has(name)
              return (
                <button
                  key={name}
                  onClick={() => toggleChain(name)}
                  className={`px-2 py-0.5 text-xs rounded-md border transition-colors ${
                    on
                      ? (name === 'Ethereum' ? 'bg-violet-100 text-violet-700 border-violet-200' : 'bg-cyan-100 text-cyan-700 border-cyan-200')
                      : 'bg-white text-gray-400 border-gray-200 hover:text-gray-700'
                  }`}
                >
                  {name}
                </button>
              )
            })}
          </div>
          <SegmentedControl
            value={filters.kind}
            onChange={(v) => setFilters({ ...filters, kind: v })}
            options={[{ id: 'all', label: 'All' }, { id: 'v2', label: 'V2' }, { id: 'v3', label: 'V3' }]}
          />
        </div>

        {/* Row 2: search + spread + toggles + count/clear */}
        <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
          <input
            value={filters.query}
            onChange={(e) => setFilters({ ...filters, query: e.target.value })}
            placeholder="search pair, symbol, address…"
            className="text-xs px-2 py-1 rounded-md border border-gray-200 bg-white text-gray-700 placeholder-gray-400 w-48 focus:outline-none focus:border-emerald-300"
          />
          <label className="flex items-center gap-1.5 text-xs text-gray-600">
            min spread
            <input
              type="number"
              min="0"
              step="1"
              value={filters.minSpread}
              onChange={(e) => setFilters({ ...filters, minSpread: Number(e.target.value) || 0 })}
              className="text-xs px-1.5 py-1 rounded-md border border-gray-200 bg-white text-gray-700 w-14 focus:outline-none focus:border-emerald-300"
            />
            bps
          </label>
          <label className="flex items-center gap-1 text-xs text-gray-600 cursor-pointer">
            <input
              type="checkbox"
              checked={filters.crossChainOnly}
              onChange={(e) => setFilters({ ...filters, crossChainOnly: e.target.checked })}
              className="accent-emerald-500"
            />
            cross-chain only
          </label>
          <label className="flex items-center gap-1 text-xs text-gray-600 cursor-pointer">
            <input
              type="checkbox"
              checked={filters.resolvedOnly}
              onChange={(e) => setFilters({ ...filters, resolvedOnly: e.target.checked })}
              className="accent-emerald-500"
            />
            resolved only
          </label>
          <span className="text-xs text-gray-400">
            {matchedCensus} pools · {matchedPairs} pairs
          </span>
          {isDirty && (
            <button onClick={clearAll} className="text-xs text-gray-500 hover:text-gray-800 underline">
              clear
            </button>
          )}
        </div>
      </div>
    </Card>
  )
}

function SegmentedControl({ value, onChange, options }) {
  return (
    <div className="flex gap-0.5 bg-white border border-gray-200 rounded-md p-0.5">
      {options.map((o) => (
        <button
          key={o.id}
          onClick={() => onChange(o.id)}
          className={`px-2 py-0.5 text-xs rounded transition-colors ${
            value === o.id ? 'bg-gray-100 text-gray-800 font-medium' : 'text-gray-500 hover:text-gray-700'
          }`}
        >
          {o.label}
        </button>
      ))}
    </div>
  )
}

// "Scan everything first" — the discovered-pool census per chain, with the curated/priced subset
// shown for contrast, plus the most active pools we've seen (raw, pre-enrichment). These are the
// long-tail venues we'll later resolve tokens for and filter by our own criteria.
//
// `census` is per-chain (already chain-filtered); `top` is the flat pool list (already filtered
// by all global filters — chain/kind/query/resolvedOnly). Sort + page-size are local to this panel.
const TOP_PAGE_SIZES = [16, 50, 200, Infinity]

function CensusPanel({ census, top }) {
  const [sort, setSort] = useState({ key: 'updates', dir: 'desc' })
  const [limit, setLimit] = useState(TOP_PAGE_SIZES[0])

  const sorted = [...top].sort(compareBy(sort.key, sort.dir))
  const visible = limit === Infinity ? sorted : sorted.slice(0, limit)

  const cycleLimit = () => {
    const i = TOP_PAGE_SIZES.indexOf(limit)
    setLimit(TOP_PAGE_SIZES[(i + 1) % TOP_PAGE_SIZES.length])
  }
  const limitLabel = limit === Infinity ? 'all' : String(limit)

  return (
    <Card className="bg-white border-gray-200 space-y-4">
      <div>
        <Title className="text-gray-900 text-sm">Pool Census — scan everything</Title>
        <Text className="text-gray-500 text-xs">
          Every pool emitting a Sync / V3-Swap, curated or not. We inventory the whole AMM surface
          first; the “Resolved” column is the runtime-enriched subset the resolver has named.
        </Text>
      </div>

      <Grid numItemsMd={2} className="gap-4">
        <div>
          <Text className="text-gray-500 text-xs mb-2">Discovered per chain</Text>
          {census.length === 0 ? <Empty /> : (
            <table className="w-full text-xs text-gray-700">
              <thead>
                <tr className="text-gray-500 border-b border-green-100">
                  <Th tip="The blockchain network. Ethereum mainnet is followed via direct devp2p TCP — no API key, no intermediary. Other chains use a public WebSocket RPC subscription.">Chain</Th>
                  <Th right tip="Unique contract addresses that emitted at least one Sync or Swap event. The full discovered AMM surface — curated labels or not.">Pools</Th>
                  <Th right tip="Pools identified by a Sync(uint112 reserve0, uint112 reserve1) log. This signature is shared by Uniswap V2 and every fork that copied its ABI — no factory lookup needed." href="https://github.com/Uniswap/v2-core">V2</Th>
                  <Th right tip="Pools identified by a Swap event containing sqrtPriceX96 — the Uniswap V3 concentrated-liquidity signature. Includes PancakeSwap V3 and other forks sharing this ABI." href="https://github.com/Uniswap/v3-core">V3</Th>
                  <Th right tip="Total Sync/Swap log entries decoded across all pools on this chain. One pool can fire many events per block; a high count with few pools signals concentrated activity.">Events</Th>
                  <Th right tip="Pools where both token identities (symbol + decimals) are known — from the static catalog or filled in at runtime by the resolver (Multicall3 eth_call on token0/token1/fee/decimals/symbol).">Resolved</Th>
                  <Th right tip="Discovered pools the resolver has queued for an eth_call but hasn't answered yet. Should hover near zero in steady state; a growing pending count means the resolver is rate-limited or behind." href="https://github.com/mds1/multicall3">Pending</Th>
                </tr>
              </thead>
              <tbody>
                {census.map((c) => {
                  const resolved = c.resolved ?? 0
                  const pct = c.pools > 0 ? Math.round((resolved / c.pools) * 100) : 0
                  return (
                    <tr key={c.chain} className="border-b border-green-100">
                      <td className="py-1">
                        <Badge color={c.chain === 'Ethereum' ? 'violet' : 'cyan'} size="xs">{c.chain}</Badge>
                      </td>
                      <td className="py-1 text-right font-mono text-gray-700">{(c.pools ?? 0).toLocaleString()}</td>
                      <td className="py-1 text-right text-gray-500">{c.v2 ?? 0}</td>
                      <td className="py-1 text-right text-gray-500">{c.v3 ?? 0}</td>
                      <td className="py-1 text-right text-gray-500">{(c.events ?? 0).toLocaleString()}</td>
                      <td className="py-1 text-right text-emerald-400">
                        {resolved}<span className="text-gray-400"> ({pct}%)</span>
                      </td>
                      <td className="py-1 text-right text-gray-500">{c.pending ?? 0}</td>
                    </tr>
                  )
                })}
              </tbody>
            </table>
          )}
        </div>

        <div>
          <Flex className="items-baseline mb-2">
            <Text className="text-gray-500 text-xs">Most active discovered pools</Text>
            <button
              onClick={cycleLimit}
              className="text-xs text-gray-500 hover:text-gray-800 underline"
              title="Cycle through 16 → 50 → 200 → all"
            >
              showing {Math.min(visible.length, sorted.length)} of {sorted.length} · {limitLabel}
            </button>
          </Flex>
          {visible.length === 0 ? <Empty /> : (
            <table className="w-full text-xs text-gray-700">
              <thead>
                <tr className="text-gray-500 border-b border-green-100">
                  <SortableTh sort={sort} setSort={setSort} sortKey="chain" tip="The blockchain network this pool contract is deployed on.">Chain</SortableTh>
                  <Th tip="The pool's on-chain contract address. All AMM state — reserves, current tick, accumulated fees — lives in this single contract. Hover for full address.">Pool</Th>
                  <SortableTh sort={sort} setSort={setSort} sortKey="kind" tip="Detected by event signature only, no factory lookup. v2 = constant-product AMM (x·y=k). v3 = concentrated liquidity with tick-bounded positions.">Kind</SortableTh>
                  <SortableTh sort={sort} setSort={setSort} sortKey="pair" tip="The token pair this pool trades, as filled in by the runtime resolver (or the static catalog). A dash means the resolver hasn't gotten to this pool yet, or its token0/token1 calls failed (non-standard contract).">Pair</SortableTh>
                  <SortableTh sort={sort} setSort={setSort} sortKey="updates" right tip="Sync/Swap events fired by this specific pool. A direct proxy for swap count — not dollar volume, but a useful activity rank before token prices are resolved.">Updates</SortableTh>
                  <SortableTh sort={sort} setSort={setSort} sortKey="blocks_active" right tip="Distinct block numbers in which this pool fired at least one event. Sustained presence across many blocks signals a real market, not a one-off arbitrage.">Active</SortableTh>
                </tr>
              </thead>
              <tbody>
                {visible.map((t) => (
                  <tr key={`${t.chain}-${t.address}`} className="border-b border-green-100">
                    <td className="py-1">
                      <Badge color={t.chain === 'Ethereum' ? 'violet' : 'cyan'} size="xs">{t.chain}</Badge>
                    </td>
                    <td className="py-1 font-mono text-gray-600 max-w-[10rem]">
                      <span title={t.address} className="block truncate cursor-help">{t.address}</span>
                    </td>
                    <td className="py-1 uppercase text-gray-500">{t.kind}</td>
                    <td className="py-1 text-gray-700 max-w-[12rem]">
                      {t.pair
                        ? <span className="truncate block" title={t.pair}>{t.pair}</span>
                        : <span className="text-gray-300">—</span>}
                    </td>
                    <td className="py-1 text-right font-mono text-gray-700">{t.updates}</td>
                    <td className="py-1 text-right text-gray-600">{t.blocks_active}blk</td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </div>
      </Grid>
    </Card>
  )
}

// Generic ascending/descending comparator over a field path. Numeric fields sort numerically;
// missing/empty pair labels sink to the bottom regardless of direction so an empty cell never
// crowds the visible page when the user sorts by pair.
function compareBy(key, dir) {
  const sign = dir === 'asc' ? 1 : -1
  return (a, b) => {
    const av = a?.[key], bv = b?.[key]
    if (key === 'pair') {
      // empty pair labels are demoted, regardless of direction
      if (!av && !bv) return 0
      if (!av) return 1
      if (!bv) return -1
    }
    if (typeof av === 'number' && typeof bv === 'number') return sign * (av - bv)
    return sign * String(av ?? '').localeCompare(String(bv ?? ''))
  }
}

function SparkLine({ data, width = 56, height = 18 }) {
  if (!data || data.length < 2) return <span className="text-gray-200 text-xs">—</span>
  const max = Math.max(...data)
  const min = Math.min(...data)
  const range = max - min || 1
  const pts = data.map((v, i) => {
    const x = (i / (data.length - 1)) * width
    const y = height - ((v - min) / range) * (height - 2) - 1
    return `${x.toFixed(1)},${y.toFixed(1)}`
  }).join(' ')
  return (
    <svg width={width} height={height} viewBox={`0 0 ${width} ${height}`} className="inline-block">
      <polyline points={pts} fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinejoin="round" />
    </svg>
  )
}

// Per-chain palette for the scatter; muted enough to overlap legibly.
const CHAIN_DOT = {
  Ethereum: '#6366f1',  // indigo
  Base:     '#0ea5e9',  // sky
  Arbitrum: '#14b8a6',  // teal
  Optimism: '#ef4444',  // red
}

// Edge-geometry scatter: median spread × median half-life × edge count.
// X is median peak bps (closed-edge magnitude); Y is median half-life in seconds;
// dot radius scales with edge count. Both axes are log10 because spread spans 0.1 → 10,000+ bps
// and durations span 1 → 1,000+ seconds in the observed data.
// "Long-tail wins" land in the upper-right quadrant (big edge + long persistence).
function EdgeGeometryPanel({ decay }) {
  // Two layers of points, sharing the same log-log axes:
  //   • CLOSED — pairs with ≥ 2 closed edges → (median_bps, median_dur_secs), filled circle.
  //   • OPEN   — pairs whose edge is currently open ≥ T seconds → (spread_bps, edge_open_secs),
  //              rendered as a hollow ring so it can't be confused with the closed-history marker.
  // A pair may appear in both layers: the closed dot is "how this pair *typically* behaves" and
  // the open ring is "this is happening *right now*". When a single open ring sits much higher
  // than its closed counterpart, that's an outlier worth looking at.
  const [hovered, setHovered] = useState(null)
  const [selected, setSelected] = useState(null)
  const [openMinSecs, setOpenMinSecs] = useState(20)

  const NOISE_CEIL = 5000 // bps; above this is symbol-collision artefact

  const closedRows = decay.filter((d) =>
    d.recent_edges >= 2 && d.median_bps > 0 && d.median_dur_secs > 0 && d.median_bps < NOISE_CEIL
  )
  const openRows = decay.filter((d) =>
    d.edge_open
    && d.edge_open_secs >= openMinSecs
    && d.spread_bps > 0
    && d.spread_bps < NOISE_CEIL
  )

  if (!closedRows.length && !openRows.length) {
    return (
      <Card className="bg-white/80 border-green-100">
        <Title className="text-gray-900 text-sm">Edge Geometry</Title>
        <Text className="text-gray-400 text-xs">
          Nothing to plot yet. Closed-edge points need ≥ 2 observed edges per pair; live points need an open edge of ≥ {openMinSecs}s.
        </Text>
      </Card>
    )
  }

  // Plot box (viewBox units; SVG scales responsively).
  const W = 800, H = 360, P = 44
  const x0 = P, x1 = W - 16, y0 = 16, y1 = H - 28

  // Log scales pinned to the realistic ranges; clamp keeps stragglers in-frame.
  const xMin = Math.log10(0.1)
  const xMax = Math.log10(NOISE_CEIL)
  const yMin = Math.log10(0.5)
  const yMax = Math.log10(NOISE_CEIL)
  const sx = (bps) => x0 + ((Math.log10(Math.max(bps, 0.1)) - xMin) / (xMax - xMin)) * (x1 - x0)
  const sy = (s)   => y1 - ((Math.log10(Math.max(s, 0.5)) - yMin) / (yMax - yMin)) * (y1 - y0)
  const sr = (n)   => Math.min(14, 3 + Math.sqrt(n) * 1.8)

  const xTicks = [0.1, 1, 10, 100, 1000]
  const yTicks = [1, 10, 60, 600, 3600]

  // Closed points: x = median peak bps, y = median half-life, radius = edge count.
  const closed = closedRows
    .sort((a, b) => (b.median_bps * b.median_dur_secs) - (a.median_bps * a.median_dur_secs))
    .map((d) => ({
      kind: 'closed',
      key: `${d.chain}|${d.pair}|closed`,
      d,
      cx: sx(d.median_bps),
      cy: sy(d.median_dur_secs),
      r:  sr(d.recent_edges),
    }))

  // Open points: x = current spread, y = how long the edge has been open so far.
  // No edge-count to size by, so we use a fixed radius — what matters is *that it's open*.
  const open = openRows
    .sort((a, b) => (b.spread_bps * b.edge_open_secs) - (a.spread_bps * a.edge_open_secs))
    .map((d) => ({
      kind: 'open',
      key: `${d.chain}|${d.pair}|open`,
      d,
      cx: sx(d.spread_bps),
      cy: sy(d.edge_open_secs),
      r:  6,
    }))

  // Combined ranking for label-priority. Closed standouts and big-loud open edges both deserve
  // labels; we sort by area-under-edge for closed and live-area for open, then interleave.
  const all = [...closed, ...open]
  const ranked = [...all].sort((a, b) => {
    const score = (p) => p.kind === 'closed'
      ? p.d.median_bps * p.d.median_dur_secs
      : p.d.spread_bps * p.d.edge_open_secs
    return score(b) - score(a)
  })

  // Greedy label placement, collision-aware.
  const MIN_DIST = 28
  const LABEL_CANDIDATES = 8
  const labelled = new Set()
  const labelAnchors = []
  for (const p of ranked.slice(0, LABEL_CANDIDATES)) {
    const ax = p.cx + p.r + 3
    const ay = p.cy + 3
    const tooClose = labelAnchors.some(([x, y]) => Math.hypot(x - ax, y - ay) < MIN_DIST)
    if (!tooClose) {
      labelled.add(p.key)
      labelAnchors.push([ax, ay])
    }
  }

  const activeKey = hovered?.key ?? selected
  const activePoint = activeKey ? all.find((p) => p.key === activeKey) : null

  return (
    <Card className="bg-white/80 border-green-100">
      <div className="flex items-start justify-between gap-3 mb-2">
        <div>
          <Title className="text-gray-900 text-sm">Edge Geometry — spread × duration</Title>
          <Text className="text-gray-400 text-xs">
            Filled circles = closed-edge medians (size = edge count). Hollow rings = edges open <em>right now</em>.
            Upper-right = wide spread that persists. Hover for stats, click to pin.
          </Text>
        </div>
        <label className="text-xs text-gray-600 shrink-0 inline-flex items-center gap-2 whitespace-nowrap">
          show open ≥
          <input
            type="number"
            min={0}
            step={5}
            value={openMinSecs}
            onChange={(e) => setOpenMinSecs(Math.max(0, Number(e.target.value) || 0))}
            className="w-14 rounded border border-gray-200 px-1 py-0.5 text-right text-xs font-mono focus:outline-none focus:ring-1 focus:ring-emerald-400"
          />
          s
        </label>
      </div>
      <div className="relative">
        <svg
          viewBox={`0 0 ${W} ${H}`}
          className="w-full h-auto"
          onClick={(e) => {
            if (e.target.tagName !== 'circle') setSelected(null)
          }}
        >
          <rect x={x0} y={y0} width={x1 - x0} height={y1 - y0} fill="none" stroke="#e5e7eb" />

          {xTicks.map((t) => (
            <g key={`x${t}`}>
              <line x1={sx(t)} y1={y0} x2={sx(t)} y2={y1} stroke="#f3f4f6" />
              <text x={sx(t)} y={y1 + 14} fontSize="10" fill="#9ca3af" textAnchor="middle">{t} bps</text>
            </g>
          ))}
          {yTicks.map((t) => (
            <g key={`y${t}`}>
              <line x1={x0} y1={sy(t)} x2={x1} y2={sy(t)} stroke="#f3f4f6" />
              <text x={x0 - 6} y={sy(t) + 3} fontSize="10" fill="#9ca3af" textAnchor="end">
                {t >= 60 ? `${(t / 60) | 0}m` : `${t}s`}
              </text>
            </g>
          ))}
          <text x={(x0 + x1) / 2} y={H - 6} fontSize="10" fill="#6b7280" textAnchor="middle">
            peak bps (closed) / live bps (open) — log
          </text>
          <text x={12} y={(y0 + y1) / 2} fontSize="10" fill="#6b7280" textAnchor="middle"
            transform={`rotate(-90 12 ${(y0 + y1) / 2})`}>
            half-life (closed) / open duration (open) — log
          </text>

          {/* Closed points first (background) — smallest-on-top inside the layer. */}
          {[...closed].sort((a, b) => b.r - a.r).map((p) => {
            const color = CHAIN_DOT[p.d.chain] ?? '#9ca3af'
            const isActive = p.key === activeKey
            const isPinned = p.key === selected
            return (
              <circle
                key={p.key}
                cx={p.cx} cy={p.cy}
                r={isActive ? p.r + 2 : p.r}
                fill={color}
                fillOpacity={isActive ? 0.75 : 0.4}
                stroke={isPinned ? '#111827' : color}
                strokeWidth={isPinned ? 2 : 1}
                strokeOpacity={isActive ? 1 : 0.85}
                style={{ cursor: 'pointer', transition: 'r 80ms ease, fill-opacity 80ms ease' }}
                onMouseEnter={(e) => setHovered({ key: p.key, point: p, screen: { x: e.clientX, y: e.clientY } })}
                onMouseMove ={(e) => setHovered({ key: p.key, point: p, screen: { x: e.clientX, y: e.clientY } })}
                onMouseLeave={() => setHovered(null)}
                onClick={(e) => { e.stopPropagation(); setSelected(p.key === selected ? null : p.key) }}
              />
            )
          })}

          {/* Open points on top — hollow rings so they read clearly even over a filled circle. */}
          {open.map((p) => {
            const color = CHAIN_DOT[p.d.chain] ?? '#9ca3af'
            const isActive = p.key === activeKey
            const isPinned = p.key === selected
            return (
              <circle
                key={p.key}
                cx={p.cx} cy={p.cy}
                r={isActive ? p.r + 2 : p.r}
                fill="none"
                stroke={isPinned ? '#111827' : color}
                strokeWidth={isActive ? 3 : 2}
                strokeOpacity={isActive ? 1 : 0.95}
                style={{ cursor: 'pointer', transition: 'r 80ms ease' }}
                onMouseEnter={(e) => setHovered({ key: p.key, point: p, screen: { x: e.clientX, y: e.clientY } })}
                onMouseMove ={(e) => setHovered({ key: p.key, point: p, screen: { x: e.clientX, y: e.clientY } })}
                onMouseLeave={() => setHovered(null)}
                onClick={(e) => { e.stopPropagation(); setSelected(p.key === selected ? null : p.key) }}
              />
            )
          })}

          {ranked
            .filter((p) => labelled.has(p.key) || p.key === activeKey)
            .map((p) => (
              <text
                key={`lbl-${p.key}`}
                x={p.cx + p.r + 3}
                y={p.cy + 3}
                fontSize="9"
                fill={p.key === activeKey ? '#111827' : '#374151'}
                fontWeight={p.key === activeKey ? 600 : 400}
                pointerEvents="none"
              >
                {p.d.pair}{p.kind === 'open' ? ' ●live' : ''}
              </text>
            ))}
        </svg>

        {hovered && (() => {
          const p = hovered.point
          const color = CHAIN_DOT[p.d.chain] ?? '#9ca3af'
          return (
            <div
              className="fixed pointer-events-none z-50 rounded-md border border-gray-200 bg-white/95 shadow-lg px-3 py-2 text-xs text-gray-700"
              style={{ left: hovered.screen.x + 14, top: hovered.screen.y + 14, maxWidth: 260 }}
            >
              <div className="flex items-center gap-2 mb-0.5">
                <span className="inline-block w-2.5 h-2.5 rounded-full" style={{ background: color }} />
                <span className="font-semibold text-gray-900">{p.d.chain}</span>
                <span className="text-gray-500">{p.d.pair}</span>
                <span className={`ml-auto text-[10px] uppercase tracking-wide px-1.5 rounded ${p.kind === 'open' ? 'bg-emerald-100 text-emerald-700' : 'bg-gray-100 text-gray-600'}`}>
                  {p.kind === 'open' ? 'live' : 'historic'}
                </span>
              </div>
              <div className="grid grid-cols-2 gap-x-3 gap-y-0.5 mt-1">
                {p.kind === 'open' ? (
                  <>
                    <span className="text-gray-400">live spread</span><span className="text-right">{p.d.spread_bps.toFixed(2)} bps</span>
                    <span className="text-gray-400">open for</span><span className="text-right">{fmtDur(p.d.edge_open_secs)}</span>
                    <span className="text-gray-400">fee floor</span><span className="text-right">{p.d.fee_bps} bps</span>
                    <span className="text-gray-400">hist. edges</span><span className="text-right">{p.d.recent_edges}</span>
                    {p.d.recent_edges >= 2 && (
                      <>
                        <span className="text-gray-400">hist. median</span><span className="text-right">{p.d.median_bps.toFixed(1)} bps · {fmtDur(p.d.median_dur_secs)}</span>
                      </>
                    )}
                  </>
                ) : (
                  <>
                    <span className="text-gray-400">median bps</span><span className="text-right">{p.d.median_bps.toFixed(1)}</span>
                    <span className="text-gray-400">half-life</span><span className="text-right">{fmtDur(p.d.median_dur_secs)}</span>
                    <span className="text-gray-400">edges</span><span className="text-right">{p.d.recent_edges}</span>
                    <span className="text-gray-400">fee floor</span><span className="text-right">{p.d.fee_bps} bps</span>
                    <span className="text-gray-400">live spread</span><span className="text-right">{(p.d.spread_bps ?? 0).toFixed(2)} bps</span>
                    {p.d.edge_open && (
                      <>
                        <span className="text-gray-400">open for</span><span className="text-right text-emerald-600">{fmtDur(p.d.edge_open_secs)}</span>
                      </>
                    )}
                  </>
                )}
              </div>
              <div className="text-[10px] text-gray-400 mt-1">Click to pin details</div>
            </div>
          )
        })()}
      </div>

      {selected && activePoint && (
        <div className="mt-3 rounded-md border border-gray-200 bg-gray-50 p-3 text-xs">
          <div className="flex items-center justify-between mb-2">
            <div className="flex items-center gap-2">
              <span className="inline-block w-2.5 h-2.5 rounded-full" style={{ background: CHAIN_DOT[activePoint.d.chain] ?? '#9ca3af' }} />
              <span className="font-semibold text-gray-900">{activePoint.d.chain}</span>
              <span className="text-gray-700">{activePoint.d.pair}</span>
              <span className={`text-[10px] uppercase tracking-wide px-1.5 rounded ${activePoint.kind === 'open' ? 'bg-emerald-100 text-emerald-700' : 'bg-gray-100 text-gray-600'}`}>
                {activePoint.kind === 'open' ? 'live edge' : 'closed history'}
              </span>
            </div>
            <button
              className="text-gray-400 hover:text-gray-700 text-[11px] cursor-pointer"
              onClick={() => setSelected(null)}
            >
              clear pin ✕
            </button>
          </div>
          <div className="grid grid-cols-2 md:grid-cols-4 gap-x-4 gap-y-2 text-gray-700">
            {activePoint.kind === 'open' ? (
              <>
                <Stat label="Live spread" value={`${activePoint.d.spread_bps.toFixed(2)} bps`} hint={`vs ${activePoint.d.fee_bps} bps fee floor`} />
                <Stat label="Open for" value={fmtDur(activePoint.d.edge_open_secs)} hint="ongoing — could extend further" />
                <Stat label="Hist. edges" value={activePoint.d.recent_edges} hint="closed in observation window" />
                <Stat
                  label="Hist. median"
                  value={activePoint.d.recent_edges >= 2 ? `${activePoint.d.median_bps.toFixed(1)} bps` : '—'}
                  hint={activePoint.d.recent_edges >= 2 ? `typically ${fmtDur(activePoint.d.median_dur_secs)}` : 'need ≥ 2 closed edges'} />
              </>
            ) : (
              <>
                <Stat label="Median spread" value={`${activePoint.d.median_bps.toFixed(1)} bps`} hint={`vs ${activePoint.d.fee_bps} bps fee floor`} />
                <Stat label="Median half-life" value={fmtDur(activePoint.d.median_dur_secs)} hint="time spent above floor" />
                <Stat label="Recent edges" value={activePoint.d.recent_edges} hint="closed in observation window" />
                <Stat
                  label="Live spread"
                  value={`${(activePoint.d.spread_bps ?? 0).toFixed(2)} bps`}
                  hint={activePoint.d.edge_open ? `open ${fmtDur(activePoint.d.edge_open_secs)}` : 'below floor'} />
              </>
            )}
          </div>
        </div>
      )}

      <div className="flex flex-wrap gap-3 mt-2 text-xs text-gray-500 items-center">
        {Object.entries(CHAIN_DOT).filter(([name]) => all.some((p) => p.d.chain === name)).map(([name, color]) => (
          <span key={name} className="inline-flex items-center gap-1">
            <span className="inline-block w-2.5 h-2.5 rounded-full" style={{ background: color, opacity: 0.7 }} />
            {name}
          </span>
        ))}
        <span className="text-gray-300">|</span>
        <span className="inline-flex items-center gap-1">
          <svg width="12" height="12" viewBox="0 0 12 12"><circle cx="6" cy="6" r="4" fill="#9ca3af" fillOpacity="0.4" stroke="#9ca3af" /></svg>
          closed ({closed.length})
        </span>
        <span className="inline-flex items-center gap-1">
          <svg width="12" height="12" viewBox="0 0 12 12"><circle cx="6" cy="6" r="4" fill="none" stroke="#9ca3af" strokeWidth="2" /></svg>
          open ≥ {openMinSecs}s ({open.length})
        </span>
      </div>
    </Card>
  )
}

function fmtDur(secs) {
  if (secs >= 3600) return `${(secs / 3600).toFixed(1)}h`
  if (secs >= 60)   return `${(secs / 60).toFixed(1)}m`
  return `${secs.toFixed(1)}s`
}

// Compact human depth: 245.3k, 12.1M, 870, 0.0034. The unit follows in the caller's column so
// we don't suffix it here. Returns '—' for non-positive / non-finite inputs (e.g. V3 pools that
// haven't yet emitted a Swap so virtual reserves are zero).
function fmtDepth(amount) {
  if (!Number.isFinite(amount) || amount <= 0) return '—'
  if (amount >= 1e9)   return `${(amount / 1e9).toFixed(1)}B`
  if (amount >= 1e6)   return `${(amount / 1e6).toFixed(1)}M`
  if (amount >= 1e3)   return `${(amount / 1e3).toFixed(1)}k`
  if (amount >= 1)     return amount.toFixed(2)
  return amount.toPrecision(2)
}

function Stat({ label, value, hint }) {
  return (
    <div>
      <div className="text-gray-400 text-[10px] uppercase tracking-wide">{label}</div>
      <div className="text-gray-900 font-semibold text-sm">{value}</div>
      {hint && <div className="text-gray-400 text-[10px] mt-0.5">{hint}</div>}
    </div>
  )
}

function DecayPanel({ decay }) {
  const [sort, setSort] = useState({ key: 'spread', dir: 'desc' })
  if (!decay.length) return null

  // Sorters keyed by SortableTh sortKey. Tier-2 columns (median bps / half-life) hide a 0 when
  // recent_edges < 2 in the UI, but for sort we treat 0 as 0 — keeps the ordering deterministic.
  const cmp = (a, b) => {
    const num = (x) => (typeof x === 'number' && isFinite(x) ? x : 0)
    let av, bv
    switch (sort.key) {
      case 'chain':     av = a.chain;            bv = b.chain;            break
      case 'pair':      av = a.pair;             bv = b.pair;             break
      case 'spread':    av = num(a.spread_bps);  bv = num(b.spread_bps);  break
      case 'fee':       av = num(a.fee_bps);     bv = num(b.fee_bps);     break
      case 'edges':     av = num(a.recent_edges);bv = num(b.recent_edges);break
      case 'halflife':  av = num(a.median_dur_secs); bv = num(b.median_dur_secs); break
      case 'peak':      av = num(a.median_bps);  bv = num(b.median_bps);  break
      case 'samples':   av = num(a.samples);     bv = num(b.samples);     break
      case 'age':       av = num(a.age_secs);    bv = num(b.age_secs);    break
      default:          av = num(a.spread_bps);  bv = num(b.spread_bps)
    }
    const order = typeof av === 'string' ? av.localeCompare(bv) : av - bv
    return sort.dir === 'asc' ? order : -order
  }
  const rows = [...decay].sort(cmp)

  return (
    <Card className="bg-white/80 border-green-100">
      <Title className="text-gray-900 text-sm">Spread Decay</Title>
      <Text className="text-gray-400 text-xs mb-2">
        Live cross-venue spread per pair, edge frequency, and median half-life.
        An edge is a run of seconds where spread &gt; fee floor.
      </Text>
      <div className="overflow-x-auto">
        <table className="w-full text-xs">
          <thead>
            <tr className="text-left text-gray-400 border-b border-gray-100">
              <SortableTh sort={sort} setSort={setSort} sortKey="chain"    tip="Network the pair is observed on.">Chain</SortableTh>
              <SortableTh sort={sort} setSort={setSort} sortKey="pair"     tip="Token pair (base/quote), tagged with short hex when two ERC-20s collide on ticker.">Pair</SortableTh>
              <SortableTh sort={sort} setSort={setSort} sortKey="spread"   right tip="Current high-low spread across venues for this pair, in basis points. Green when above fee floor (edge is open).">Spread</SortableTh>
              <SortableTh sort={sort} setSort={setSort} sortKey="fee"      right tip="Round-trip swap fee for the cheapest contributing venue, in bps. Lower bound on the spread that would clear a notional arb.">Fee floor</SortableTh>
              <SortableTh sort={sort} setSort={setSort} sortKey="edges"    right tip="Count of *closed* edge events (spread crossed above then back below floor) in the rolling buffer.">Edges</SortableTh>
              <SortableTh sort={sort} setSort={setSort} sortKey="halflife" right tip="Median duration of closed edges in seconds. Long half-life = profitable window for a long-tail trader.">Half-life</SortableTh>
              <SortableTh sort={sort} setSort={setSort} sortKey="peak"     right tip="Median peak magnitude of closed edges, in bps. How wide the spread typically gets while open.">Peak bps</SortableTh>
              <SortableTh sort={sort} setSort={setSort} sortKey="samples"  right tip="Total per-second sampling ticks backing this row. ~1 per second of live tracking — high obs = high evidence behind the medians.">Obs</SortableTh>
              <SortableTh sort={sort} setSort={setSort} sortKey="age"      right tip="Seconds since the spread last changed value. Low = freshly moving; high = pair is technically tracked but neither venue has emitted a new event recently.">Age</SortableTh>
              <th className="pb-1">History</th>
            </tr>
          </thead>
          <tbody>
            {rows.map((d) => {
              const live = d.edge_open
              const aboveFloor = d.spread_bps > d.fee_bps
              const age = d.age_secs ?? 0
              // Three-tier freshness colouring: fresh under 5 s, mild over 30 s, stale over 2 min.
              const ageClass = age > 120 ? 'text-red-500' : age > 30 ? 'text-amber-500' : 'text-emerald-500'
              return (
                <tr key={`${d.chain}-${d.pair}`} className="border-b border-gray-50 hover:bg-gray-50/50">
                  <td className="py-1 pr-3 text-gray-500">{d.chain}</td>
                  <td className="py-1 pr-3 font-medium text-gray-800">{d.pair}</td>
                  <td className={`py-1 pr-3 text-right font-mono ${aboveFloor ? 'text-emerald-600 font-semibold' : 'text-gray-600'}`}>
                    {d.spread_bps.toFixed(1)} bps
                    {live && <span className="ml-1 text-emerald-500 text-[10px]">● {d.edge_open_secs.toFixed(0)}s</span>}
                  </td>
                  <td className="py-1 pr-3 text-right text-gray-400">{d.fee_bps} bps</td>
                  <td className="py-1 pr-3 text-right text-gray-700">{d.recent_edges}</td>
                  <td className="py-1 pr-3 text-right text-gray-700">
                    {d.recent_edges >= 2 ? fmtDur(d.median_dur_secs) : '—'}
                  </td>
                  <td className="py-1 pr-3 text-right text-gray-700">
                    {d.recent_edges >= 2 ? `${d.median_bps.toFixed(1)}` : '—'}
                  </td>
                  <td className="py-1 pr-3 text-right text-gray-600 font-mono">{d.samples ?? 0}</td>
                  <td className={`py-1 pr-3 text-right font-mono ${ageClass}`}>{fmtDur(age)}</td>
                  <td className="py-1 text-gray-400">
                    <SparkLine data={d.history_bps} />
                  </td>
                </tr>
              )
            })}
          </tbody>
        </table>
      </div>
    </Card>
  )
}

function SortableTh({ children, sort, setSort, sortKey, right = false, tip }) {
  const active = sort.key === sortKey
  const arrow = active ? (sort.dir === 'asc' ? '▲' : '▼') : ''
  const onClick = () => {
    setSort(active
      ? { key: sortKey, dir: sort.dir === 'asc' ? 'desc' : 'asc' }
      : { key: sortKey, dir: 'desc' })
  }
  return (
    <th className={`pb-1 ${right ? 'text-right' : 'text-left'}`}>
      <span className="group relative inline-flex items-center gap-1 pb-3">
        <button
          onClick={onClick}
          className={`inline-flex items-center gap-1 hover:text-gray-800 ${active ? 'text-gray-800' : ''}`}
          title="Click to sort"
        >
          {children}
          <span className={`text-[9px] ${active ? 'text-emerald-500' : 'text-gray-300'}`}>{arrow || '↕'}</span>
        </button>
        {tip && (
          <span className="cursor-help text-gray-400 text-[10px] leading-none select-none">ⓘ
            <span className={`
              pointer-events-none group-hover:pointer-events-auto
              absolute z-50 top-full pt-3 w-60 ${right ? 'right-0' : 'left-0'}
              opacity-0 group-hover:opacity-100 transition-opacity duration-150
            `}><span className="
                block bg-gray-800 text-white text-xs font-normal normal-case leading-relaxed
                rounded-lg px-3 py-2 shadow-xl whitespace-normal
              ">{tip}</span></span>
          </span>
        )}
      </span>
    </th>
  )
}

function ChainStatusPanel({ statuses }) {
  return (
    <Card className="bg-white/80 border-green-100">
      <Title className="text-gray-900 text-sm">Chains</Title>
      <Text className="text-gray-500 text-xs mb-3">Mainnet via devp2p; others via public WebSocket RPC</Text>
      <table className="w-full text-xs text-gray-700">
        <thead>
          <tr className="text-gray-500 border-b border-green-100">
            <Th tip="The blockchain network. Ethereum mainnet is followed via devp2p; others via a public WebSocket RPC endpoint.">Chain</Th>
            <Th tip="How we ingest this chain. devp2p: direct encrypted TCP to a full-node peer — no API key, no rate limit. ws: WebSocket subscription to a public JSON-RPC node." href="https://github.com/ethereum/devp2p">Transport</Th>
            <Th right tip="Latest block number for which we have fully decoded receipts. Compare to etherscan.io to see how close to the live chain tip we are." href="https://etherscan.io">Head</Th>
            <Th right tip="Blocks processed since startup. Each required two round trips to the peer: GetBlockHeaders (for the block hash) then GetReceipts (for Sync/Swap logs).">Blocks</Th>
            <Th right tip="Curated pools on this chain where both token identities are known. A subset of all discovered pools — the ones we actively compute prices for.">Venues</Th>
          </tr>
        </thead>
        <tbody>
          {statuses.map((s) => (
            <tr key={s.name} className="border-b border-green-100">
              <td className="py-1 text-gray-700">{s.name}</td>
              <td className="py-1">
                <Badge color={s.transport === 'devp2p' ? 'violet' : 'cyan'} size="xs">{s.transport}</Badge>
              </td>
              <td className="py-1 text-right font-mono">{s.head.toLocaleString()}</td>
              <td className="py-1 text-right text-gray-500">{s.blocks}</td>
              <td className="py-1 text-right text-gray-500">{s.pools}</td>
            </tr>
          ))}
        </tbody>
      </table>
    </Card>
  )
}

function CrossChainSpreadPanel({ pairs, history }) {
  const multi = pairs.filter((p) => p.chains > 1)

  return (
    <Card className="bg-white border-gray-200 space-y-3">
      <Title className="text-gray-900 text-sm">Cross-chain Price Truth</Title>
      <Text className="text-gray-500 text-xs">
        Same asset priced on ≥2 chains — the cross-chain dislocation we measure (observe-only).
      </Text>
      {multi.length === 0
        ? <Empty label="Need the same pair live on 2+ chains…" />
        : multi.map((p) => {
            const data = history[p.key] ?? []
            return (
              <div key={p.key}>
                <Flex>
                  <Text className="text-gray-500 text-xs">{p.key} · {p.chains} chains</Text>
                  <Badge color={p.bps > 10 ? 'amber' : 'gray'} size="sm">{p.bps.toFixed(2)} bps</Badge>
                </Flex>
                {data.length > 1 && (
                  <AreaChart
                    data={data}
                    index="time"
                    categories={['bps']}
                    showLegend={false}
                    showXAxis={false}
                    showYAxis={false}
                    className="h-20"
                    colors={['amber']}
                  />
                )}
              </div>
            )
          })}
    </Card>
  )
}

function PriceMatrixPanel({ pairs, heads }) {
  return (
    <Card className="bg-white/80 border-green-100">
      <Flex className="items-baseline mb-3">
        <Title className="text-gray-900 text-sm">Cross-chain Price Matrix</Title>
        <Text className="text-gray-500 text-xs">Every matched venue, grouped by pair</Text>
      </Flex>
      {pairs.length === 0 ? (
        <Empty label="No pair matches the current filters." />
      ) : (
        <div className="space-y-4">
          {pairs.map((p) => (
            <PairVenuesTable key={p.key} pair={p} heads={heads} />
          ))}
        </div>
      )}
    </Card>
  )
}

// One pair's venue list. Owns its own sort state so each group sorts independently —
// the panel-level shared sort was confusing (clicking one table moved the others).
function PairVenuesTable({ pair, heads }) {
  const [sort, setSort] = useState({ key: 'reserve_quote', dir: 'desc' })
  // Strong tie-break chain: depth desc (the most actionable secondary signal), then
  // chain+label asc for final stability. Without this, low-cardinality columns like
  // `fee_bps` (lots of 5- or 30-bps rows) tie on the primary key and the visible order
  // collapses to plain alphabetical — looks like the sort isn't working at all.
  const rows = pair.vs.slice().sort((a, b) => {
    const primary = compareBy(sort.key, sort.dir)(a, b)
    if (primary !== 0) return primary
    if (sort.key !== 'reserve_quote') {
      const byDepth = (b.reserve_quote ?? 0) - (a.reserve_quote ?? 0)
      if (byDepth !== 0) return byDepth
    }
    return a.chain.localeCompare(b.chain) || a.label.localeCompare(b.label)
  })
  return (
    <div>
      <Flex className="mb-1">
        <Text className="text-gray-700 text-xs font-medium">{pair.key}</Text>
        {pair.chains > 1 && (
          <span className="text-amber-400 text-xs font-mono">{pair.bps.toFixed(2)} bps · {pair.chains} chains</span>
        )}
      </Flex>
      <table className="w-full text-xs text-gray-700">
        <thead>
          <tr className="text-gray-500 border-b border-green-100">
            <SortableTh sort={sort} setSort={setSort} sortKey="chain"         tip="Blockchain the venue lives on.">Chain</SortableTh>
            <th className="pb-1 w-4" title="Freshness: how many blocks behind the chain head this venue's last update is." />
            <SortableTh sort={sort} setSort={setSort} sortKey="label"         tip="Pool address / label as resolved by the catalog or runtime resolver.">Pool</SortableTh>
            <SortableTh sort={sort} setSort={setSort} sortKey="price"   right tip="Marginal rate from the venue's last on-chain event, oriented quote/base.">Price</SortableTh>
            <SortableTh sort={sort} setSort={setSort} sortKey="delta"   right tip="Price change since this venue's previous event.">Δ</SortableTh>
            <SortableTh sort={sort} setSort={setSort} sortKey="reserve_quote" right tip="Pool depth, quote-side. V2: Sync reserves (decimal-adjusted). V3: virtual reserves at the current tick — depth inside the active range, not pool-wide TVL.">Depth</SortableTh>
            <SortableTh sort={sort} setSort={setSort} sortKey="fee_bps" right tip="Per-swap fee in basis points (round-trip ≈ 2× this for pairwise arb).">Fee</SortableTh>
            <SortableTh sort={sort} setSort={setSort} sortKey="updates" right tip="Decoded Sync/Swap events on this venue since the observer started.">Upd</SortableTh>
          </tr>
        </thead>
        <tbody>
          {rows.map((v) => {
            const lag = Math.max(0, (heads?.[v.chain] ?? v.last_block) - (v.last_block ?? 0))
            return (
              <tr key={`${v.chain}-${v.label}`} className="border-b border-green-100">
                <td className="py-1 w-20">
                  <Badge color={v.chain === 'Ethereum' ? 'violet' : 'cyan'} size="xs">{v.chain}</Badge>
                </td>
                <td className="py-1 w-4"><FreshnessDot lag={lag} /></td>
                <td className="py-1 font-mono text-gray-700">{v.label}</td>
                <td className="py-1 text-right font-mono">{v.price.toFixed(4)}</td>
                <td className={`py-1 text-right font-mono ${v.delta >= 0 ? 'text-emerald-400' : 'text-red-400'}`}>
                  {v.delta >= 0 ? '+' : ''}{v.delta.toFixed(4)}
                </td>
                <td className="py-1 text-right font-mono text-gray-600" title={`${(v.reserve_quote ?? 0).toLocaleString(undefined, { maximumFractionDigits: 2 })} ${v.quote} / ${(v.reserve_base ?? 0).toLocaleString(undefined, { maximumFractionDigits: 4 })} ${v.base}`}>
                  {fmtDepth(v.reserve_quote)} {v.quote}
                </td>
                <td className="py-1 text-right text-gray-500">{v.fee_bps}bps</td>
                <td className="py-1 text-right text-gray-600">{v.updates}</td>
              </tr>
            )
          })}
        </tbody>
      </table>
    </div>
  )
}

// Freshness dot for a priced venue: how many blocks ago was its last update vs the current chain
// head? In active pools this is 0–2 (green). 3–10 = yellow (recent but quiet). >10 = red (stale —
// the price you're seeing isn't representative of the current state). Block times vary per chain
// (~12s mainnet, ~2s Base/OP, ~0.25s Arbitrum), so 10 blocks behind means very different things
// in wall-clock time; the dot is a relative signal, not an SLA.
function FreshnessDot({ lag }) {
  const tone = lag <= 2 ? 'bg-emerald-400' : lag <= 10 ? 'bg-amber-400' : 'bg-red-400'
  const label = lag <= 2 ? 'live (≤2 blocks)' : lag <= 10 ? `recent (${lag} blocks behind)` : `stale (${lag} blocks behind)`
  return <span className={`inline-block w-2 h-2 rounded-full ${tone}`} title={label} />
}

function TimeSyncPanel({ snapshot, timesyncHistory }) {
  const ts = snapshot?.timesync ?? {}
  const gaps = ts.gaps ?? []
  const leads = (ts.lead_by_peer ?? []).slice(0, 6).map(([name, value]) => ({ name, value }))

  const mean = ts.mean_ms ?? 0
  const min = ts.min_ms ?? 0
  const hasData = (ts.repeats ?? 0) > 0

  return (
    <Card className="bg-white border-gray-200 space-y-4">
      <div>
        <Flex>
          <Title className="text-gray-900 text-sm">Mempool Time-Sync</Title>
          <Text className="text-gray-500 text-xs">
            Cross-peer first-seen gap — how far behind the second announcer is
          </Text>
        </Flex>
      </div>

      <Grid numItemsMd={5} className="gap-4">
        <Card className="bg-green-50 border-green-100 p-3">
          <Text className="text-gray-500 text-xs">Announcements</Text>
          <Metric className="text-gray-900 text-lg mt-1">{(ts.announcements ?? 0).toLocaleString()}</Metric>
        </Card>
        <Card className="bg-green-50 border-green-100 p-3">
          <Text className="text-gray-500 text-xs">Unique Hashes</Text>
          <Metric className="text-gray-900 text-lg mt-1">{(ts.unique ?? 0).toLocaleString()}</Metric>
        </Card>
        <Card className="bg-green-50 border-green-100 p-3">
          <Text className="text-gray-500 text-xs">Stale (filtered)</Text>
          <Metric className="text-amber-500 text-lg mt-1">{(ts.stale_repeats ?? 0).toLocaleString()}</Metric>
        </Card>
        <Card className="bg-green-50 border-green-100 p-3">
          <Text className="text-gray-500 text-xs">Mean Gap</Text>
          <Metric className={`text-lg mt-1 ${mean < 150 ? 'text-emerald-400' : mean < 500 ? 'text-amber-400' : 'text-red-400'}`}>
            {hasData ? `${mean.toFixed(0)} ms` : '—'}
          </Metric>
        </Card>
        <Card className="bg-green-50 border-green-100 p-3">
          <Text className="text-gray-500 text-xs">Min Gap</Text>
          <Metric className="text-emerald-400 text-lg mt-1">
            {hasData ? `${min.toFixed(0)} ms` : '—'}
          </Metric>
        </Card>
      </Grid>

      <Grid numItemsMd={3} className="gap-4">
        <div>
          <Text className="text-gray-500 text-xs mb-2">Gap histogram (ms)</Text>
          {gaps.length > 0
            ? <BarChart
                data={gaps.map(({ label, count }) => ({ label: `${label}ms`, count }))}
                index="label"
                categories={['count']}
                showLegend={false}
                className="h-28"
                colors={['violet']}
              />
            : <Empty />}
        </div>
        <div>
          <Text className="text-gray-500 text-xs mb-2">Mean gap over time (ms)</Text>
          {timesyncHistory.length > 1
            ? <AreaChart
                data={timesyncHistory}
                index="time"
                categories={['mean', 'min']}
                showLegend={true}
                showXAxis={false}
                className="h-28"
                colors={['violet', 'emerald']}
              />
            : <Empty label="Accumulating…" />}
        </div>
        <div>
          <Text className="text-gray-500 text-xs mb-2">First-to-announce</Text>
          {leads.length > 0
            ? <BarList data={leads} className="text-xs" color="cyan" />
            : <Empty />}
        </div>
      </Grid>
    </Card>
  )
}

function ParallelismPanel({ snapshot }) {
  const peers = (snapshot?.mempool?.by_peer ?? [])
    .slice(0, 12)
    .map(([name, value]) => ({ name, value }))

  return (
    <Card className="bg-white/80 border-green-100">
      <Title className="text-gray-900 text-sm">Per-peer Tx Count</Title>
      <Text className="text-gray-500 text-xs mb-3">Each bar = one connected peer contributing</Text>
      {peers.length > 0
        ? <BarList data={peers} className="text-xs" color="violet" />
        : <Empty label="Waiting for transactions…" />}
    </Card>
  )
}

function NetworkPanel({ snapshot, label, field }) {
  const items = (snapshot?.peers?.[field] ?? [])
    .map(([name, value]) => ({ name, value }))

  return (
    <Card className="bg-white/80 border-green-100">
      <Title className="text-gray-900 text-sm">{label}</Title>
      <Text className="text-gray-500 text-xs mb-3">Peer distribution</Text>
      {items.length > 0
        ? <BarList data={items} className="text-xs" color="cyan" />
        : <Empty />}
    </Card>
  )
}

function Empty({ label = 'No data yet…' }) {
  return <Text className="text-gray-600 text-xs italic">{label}</Text>
}

// Column header with an inline ⓘ that opens a tooltip bubble on hover.
// tip: 1-2 sentence explanation. href: optional further-reading link.
function Th({ children, tip, href, right = false }) {
  return (
    <th className={`pb-1 ${right ? 'text-right' : 'text-left'}`}>
      <span className="group relative inline-flex items-center gap-0.5 pb-3">
        {children}
        {tip && (
          <span className="cursor-help text-gray-400 text-[10px] leading-none select-none">ⓘ
            <span className={`
              pointer-events-none group-hover:pointer-events-auto
              absolute z-50 top-full pt-3 w-60 ${right ? 'right-0' : 'left-0'}
              opacity-0 group-hover:opacity-100 transition-opacity duration-150
            `}><span className="
                block bg-gray-800 text-white text-xs font-normal normal-case leading-relaxed
                rounded-lg px-3 py-2 shadow-xl whitespace-normal
              ">
              {tip}
              {href && (
                <a href={href} target="_blank" rel="noreferrer"
                  className="block mt-1.5 text-blue-300 hover:underline pointer-events-auto">
                  Learn more ↗
                </a>
              )}
              </span>
            </span>
          </span>
        )}
      </span>
    </th>
  )
}
