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
    <div className="bg-gray-950 min-h-screen text-gray-100 p-4 space-y-4">
      <TabBar tab={tab} setTab={setTab} connected={stream.connected} />
      {tab === 'mainnet'
        ? <MainnetView {...stream} />
        : <MultiChainView {...stream} />}
    </div>
  )
}

function TabBar({ tab, setTab, connected }) {
  return (
    <Flex className="items-center gap-3">
      <div className="flex gap-1 bg-gray-900 border border-gray-800 rounded-lg p-1">
        {TABS.map((t) => (
          <button
            key={t.id}
            onClick={() => setTab(t.id)}
            className={`px-3 py-1 text-sm rounded-md transition-colors ${
              tab === t.id ? 'bg-gray-700 text-white' : 'text-gray-400 hover:text-gray-200'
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

function MainnetView({ snapshot, connected, priceHistory, spreadHistory }) {
  return (
    <div className="space-y-4">
      <Header snapshot={snapshot} connected={connected} />
      <KpiRow snapshot={snapshot} />
      <Grid numItemsMd={2} className="gap-4">
        <MempoolPanel snapshot={snapshot} />
        <LiquidityPanel snapshot={snapshot} priceHistory={priceHistory} spreadHistory={spreadHistory} />
      </Grid>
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
      <Text className="text-gray-400 text-sm">
        Chain head: <span className="text-white font-mono">{head.toLocaleString()}</span>
      </Text>
      <Text className="text-gray-400 text-sm">
        Blocks followed: <span className="text-white font-mono">{blocks.toLocaleString()}</span>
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
        <Card key={label} className="bg-gray-900 border-gray-800">
          <Text className="text-gray-400 text-xs">{label}</Text>
          <Metric className="text-white text-xl mt-1">{value}</Metric>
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
    <Card className="bg-gray-900 border-gray-800 space-y-6">
      <Title className="text-white">Mempool Heatmap</Title>

      <div>
        <Text className="text-gray-400 text-xs mb-2">Top Venues</Text>
        {venues.length > 0
          ? <BarList data={venues} className="text-xs" color="blue" />
          : <Empty />}
      </div>

      <Grid numItemsSm={2} className="gap-4">
        <div>
          <Text className="text-gray-400 text-xs mb-2">Transaction Types</Text>
          {types.length > 0
            ? <DonutChart data={types} category="value" index="name" showLabel={false} className="h-36" />
            : <Empty />}
        </div>
        <div>
          <Text className="text-gray-400 text-xs mb-2">Tip Buckets</Text>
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

  return (
    <Card className="bg-gray-900 border-gray-800 space-y-4">
      <Title className="text-white">Liquidity & Spreads</Title>

      {/* Pool prices table */}
      {pools.length > 0 ? (
        <div className="overflow-x-auto">
          <table className="w-full text-xs text-gray-300">
            <thead>
              <tr className="text-gray-500 border-b border-gray-800">
                <th className="text-left pb-1">Pool</th>
                <th className="text-right pb-1">Price</th>
                <th className="text-right pb-1">Δ</th>
                <th className="text-right pb-1">Updates</th>
              </tr>
            </thead>
            <tbody>
              {pools.map((p) => (
                <tr key={p.label} className="border-b border-gray-800/50">
                  <td className="py-1 font-mono text-gray-200">{p.label}</td>
                  <td className="py-1 text-right font-mono">
                    {p.price.toFixed(4)} {p.quote}/{p.base}
                  </td>
                  <td className={`py-1 text-right font-mono ${p.delta >= 0 ? 'text-emerald-400' : 'text-red-400'}`}>
                    {p.delta >= 0 ? '+' : ''}{p.delta.toFixed(4)}
                  </td>
                  <td className="py-1 text-right text-gray-500">{p.updates}</td>
                </tr>
              ))}
            </tbody>
          </table>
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
            <Text className="text-gray-400 text-xs mb-1">{pair} price history</Text>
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
            <Text className="text-gray-400 text-xs">{pair} spread (bps)</Text>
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
          <Text className="text-gray-400 text-xs mb-2">Cross-venue spreads</Text>
          {spreads.map((sp) => (
            <Flex key={`${sp.quote}/${sp.base}`} className="text-xs py-1 border-b border-gray-800/50">
              <span className="text-gray-300">{sp.quote}/{sp.base}</span>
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

function shortAddr(a) {
  return a && a.length > 12 ? `${a.slice(0, 6)}…${a.slice(-4)}` : a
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

function MultiChainView({ snapshot, crossSpreadHistory }) {
  const venues = collectVenues(snapshot)
  const statuses = chainStatuses(snapshot)

  // Group venues by pair, then compute the spread across *all* chains/venues for that pair.
  const byPair = {}
  for (const v of venues) {
    const key = `${v.quote}/${v.base}`
    ;(byPair[key] ??= []).push(v)
  }
  const pairs = Object.entries(byPair).map(([key, vs]) => {
    const prices = vs.map((v) => v.price)
    const min = Math.min(...prices)
    const max = Math.max(...prices)
    const bps = min > 0 ? ((max - min) / min) * 10000 : 0
    const chains = new Set(vs.map((v) => v.chain)).size
    return { key, vs, min, max, bps, chains }
  })
  pairs.sort((a, b) => b.bps - a.bps)

  const bestSpread = pairs.reduce((m, p) => (p.chains > 1 ? Math.max(m, p.bps) : m), 0)

  const census = collectCensus(snapshot)
  const discovered = census.reduce((n, c) => n + (c.pools ?? 0), 0)

  const kpis = [
    { label: 'Chains Tracked', value: String(statuses.length) },
    { label: 'Pools Discovered', value: discovered.toLocaleString() },
    { label: 'Venues Priced', value: String(venues.length) },
    { label: 'Pairs', value: String(pairs.length) },
    { label: 'Best Cross-chain', value: `${bestSpread.toFixed(2)} bps` },
  ]

  return (
    <div className="space-y-4">
      <Grid numItemsSm={2} numItemsMd={5} className="gap-4">
        {kpis.map(({ label, value }) => (
          <Card key={label} className="bg-gray-900 border-gray-800">
            <Text className="text-gray-400 text-xs">{label}</Text>
            <Metric className="text-white text-xl mt-1">{value}</Metric>
          </Card>
        ))}
      </Grid>

      <CensusPanel census={census} />

      <Grid numItemsMd={statuses.length > 1 ? 2 : 1} className="gap-4">
        <ChainStatusPanel statuses={statuses} />
        <CrossChainSpreadPanel pairs={pairs} history={crossSpreadHistory ?? {}} />
      </Grid>

      <PriceMatrixPanel pairs={pairs} />
    </div>
  )
}

// "Scan everything first" — the discovered-pool census per chain, with the curated/priced subset
// shown for contrast, plus the most active pools we've seen (raw, pre-enrichment). These are the
// long-tail venues we'll later resolve tokens for and filter by our own criteria.
function CensusPanel({ census }) {
  const top = []
  for (const c of census) {
    for (const t of c.top ?? []) top.push({ chain: c.chain, ...t })
  }
  top.sort((a, b) => b.updates - a.updates)
  const topN = top.slice(0, 16)

  return (
    <Card className="bg-gray-900 border-gray-800 space-y-4">
      <div>
        <Title className="text-white text-sm">Pool Census — scan everything</Title>
        <Text className="text-gray-500 text-xs">
          Every pool emitting a Sync / V3-Swap, curated or not. We inventory the whole AMM surface
          first; the “priced” column is the labeled subset we already resolve.
        </Text>
      </div>

      <Grid numItemsMd={2} className="gap-4">
        <div>
          <Text className="text-gray-400 text-xs mb-2">Discovered per chain</Text>
          {census.length === 0 ? <Empty /> : (
            <table className="w-full text-xs text-gray-300">
              <thead>
                <tr className="text-gray-500 border-b border-gray-800">
                  <th className="text-left pb-1">Chain</th>
                  <th className="text-right pb-1">Pools</th>
                  <th className="text-right pb-1">V2</th>
                  <th className="text-right pb-1">V3</th>
                  <th className="text-right pb-1">Events</th>
                  <th className="text-right pb-1">Priced</th>
                </tr>
              </thead>
              <tbody>
                {census.map((c) => (
                  <tr key={c.chain} className="border-b border-gray-800/50">
                    <td className="py-1">
                      <Badge color={c.chain === 'Ethereum' ? 'violet' : 'cyan'} size="xs">{c.chain}</Badge>
                    </td>
                    <td className="py-1 text-right font-mono text-gray-100">{(c.pools ?? 0).toLocaleString()}</td>
                    <td className="py-1 text-right text-gray-500">{c.v2 ?? 0}</td>
                    <td className="py-1 text-right text-gray-500">{c.v3 ?? 0}</td>
                    <td className="py-1 text-right text-gray-500">{(c.events ?? 0).toLocaleString()}</td>
                    <td className="py-1 text-right text-emerald-400">{c.curated ?? 0}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </div>

        <div>
          <Text className="text-gray-400 text-xs mb-2">Most active discovered pools</Text>
          {topN.length === 0 ? <Empty /> : (
            <table className="w-full text-xs text-gray-300">
              <thead>
                <tr className="text-gray-500 border-b border-gray-800">
                  <th className="text-left pb-1">Chain</th>
                  <th className="text-left pb-1">Pool</th>
                  <th className="text-left pb-1">Kind</th>
                  <th className="text-right pb-1">Updates</th>
                  <th className="text-right pb-1">Active</th>
                </tr>
              </thead>
              <tbody>
                {topN.map((t) => (
                  <tr key={`${t.chain}-${t.address}`} className="border-b border-gray-800/50">
                    <td className="py-1">
                      <Badge color={t.chain === 'Ethereum' ? 'violet' : 'cyan'} size="xs">{t.chain}</Badge>
                    </td>
                    <td className="py-1 font-mono text-gray-400">{shortAddr(t.address)}</td>
                    <td className="py-1 uppercase text-gray-500">{t.kind}</td>
                    <td className="py-1 text-right font-mono text-gray-200">{t.updates}</td>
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

function ChainStatusPanel({ statuses }) {
  return (
    <Card className="bg-gray-900 border-gray-800">
      <Title className="text-white text-sm">Chains</Title>
      <Text className="text-gray-500 text-xs mb-3">Mainnet via devp2p; others via public WebSocket RPC</Text>
      <table className="w-full text-xs text-gray-300">
        <thead>
          <tr className="text-gray-500 border-b border-gray-800">
            <th className="text-left pb-1">Chain</th>
            <th className="text-left pb-1">Transport</th>
            <th className="text-right pb-1">Head</th>
            <th className="text-right pb-1">Blocks</th>
            <th className="text-right pb-1">Venues</th>
          </tr>
        </thead>
        <tbody>
          {statuses.map((s) => (
            <tr key={s.name} className="border-b border-gray-800/50">
              <td className="py-1 text-gray-200">{s.name}</td>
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
    <Card className="bg-gray-900 border-gray-800 space-y-3">
      <Title className="text-white text-sm">Cross-chain Price Truth</Title>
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
                  <Text className="text-gray-400 text-xs">{p.key} · {p.chains} chains</Text>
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

function PriceMatrixPanel({ pairs }) {
  return (
    <Card className="bg-gray-900 border-gray-800">
      <Title className="text-white text-sm">Cross-chain Price Matrix</Title>
      <Text className="text-gray-500 text-xs mb-3">Every tracked venue, grouped by pair, across all chains</Text>
      {pairs.length === 0 ? (
        <Empty label="Waiting for swaps across chains…" />
      ) : (
        <div className="space-y-4">
          {pairs.map((p) => (
            <div key={p.key}>
              <Flex className="mb-1">
                <Text className="text-gray-300 text-xs font-medium">{p.key}</Text>
                {p.chains > 1 && (
                  <span className="text-amber-400 text-xs font-mono">{p.bps.toFixed(2)} bps · {p.chains} chains</span>
                )}
              </Flex>
              <table className="w-full text-xs text-gray-300">
                <tbody>
                  {p.vs
                    .slice()
                    .sort((a, b) => a.chain.localeCompare(b.chain) || a.label.localeCompare(b.label))
                    .map((v) => (
                      <tr key={`${v.chain}-${v.label}`} className="border-b border-gray-800/50">
                        <td className="py-1 w-20">
                          <Badge color={v.chain === 'Ethereum' ? 'violet' : 'cyan'} size="xs">{v.chain}</Badge>
                        </td>
                        <td className="py-1 font-mono text-gray-200">{v.label}</td>
                        <td className="py-1 text-right font-mono">{v.price.toFixed(4)}</td>
                        <td className={`py-1 text-right font-mono ${v.delta >= 0 ? 'text-emerald-400' : 'text-red-400'}`}>
                          {v.delta >= 0 ? '+' : ''}{v.delta.toFixed(4)}
                        </td>
                        <td className="py-1 text-right text-gray-500">{v.fee_bps}bps</td>
                        <td className="py-1 text-right text-gray-600">{v.updates}</td>
                      </tr>
                    ))}
                </tbody>
              </table>
            </div>
          ))}
        </div>
      )}
    </Card>
  )
}

function ParallelismPanel({ snapshot }) {
  const peers = (snapshot?.mempool?.by_peer ?? [])
    .slice(0, 12)
    .map(([name, value]) => ({ name, value }))

  return (
    <Card className="bg-gray-900 border-gray-800">
      <Title className="text-white text-sm">Per-peer Tx Count</Title>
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
    <Card className="bg-gray-900 border-gray-800">
      <Title className="text-white text-sm">{label}</Title>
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
