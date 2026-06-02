import { useState, useEffect, useRef } from 'react'

const OBSERVER_URL = import.meta.env.VITE_OBSERVER_URL ?? 'http://127.0.0.1:8080'
const HISTORY_LEN = 60

export function useObserverStream() {
  const [snapshot, setSnapshot] = useState(null)
  const [connected, setConnected] = useState(false)
  // priceHistory[pairKey] = [{time, ...venues}]  e.g. {"USDC/WETH": [{time:"14:00", "uni-v2": 3400}]}
  // spreadHistory[pairKey] = [{time, bps}]
  const [priceHistory, setPriceHistory] = useState({})
  const [spreadHistory, setSpreadHistory] = useState({})
  // crossSpreadHistory[pairKey] = [{time, bps}] — spread of the same pair across mainnet + chains.
  const [crossSpreadHistory, setCrossSpreadHistory] = useState({})
  // timesyncHistory[field] = [{time, value}] — rolling time-series for mean/min latency gap.
  const [timesyncHistory, setTimesyncHistory] = useState([])
  const esRef = useRef(null)

  useEffect(() => {
    function connect() {
      const es = new EventSource(`${OBSERVER_URL}/events`)
      esRef.current = es
      es.onopen = () => setConnected(true)
      es.onerror = () => {
        setConnected(false)
        es.close()
        setTimeout(connect, 3000)
      }
      es.onmessage = (e) => {
        try {
          const data = JSON.parse(e.data)
          setSnapshot(data)

          const time = new Date().toLocaleTimeString('en', { hour12: false })

          // Group pools by pair so we can plot multiple venues on one chart.
          const pairGroups = {}
          for (const pool of data.liquidity?.pools ?? []) {
            const key = `${pool.quote}/${pool.base}`
            if (!pairGroups[key]) pairGroups[key] = {}
            pairGroups[key][pool.label] = pool.price
          }
          setPriceHistory(prev => {
            const next = { ...prev }
            for (const [key, venues] of Object.entries(pairGroups)) {
              const arr = next[key] ?? []
              next[key] = [...arr, { time, ...venues }].slice(-HISTORY_LEN)
            }
            return next
          })

          const ts = data.timesync
          if (ts && ts.repeats > 0) {
            setTimesyncHistory(prev => [
              ...prev,
              { time, mean: ts.mean_ms, min: ts.min_ms },
            ].slice(-HISTORY_LEN))
          }

          const spreadsIn = data.liquidity?.spreads ?? []
          setSpreadHistory(prev => {
            const next = { ...prev }
            for (const sp of spreadsIn) {
              const key = `${sp.quote}/${sp.base}`
              const arr = next[key] ?? []
              next[key] = [...arr, { time, bps: sp.bps }].slice(-HISTORY_LEN)
            }
            return next
          })

          // Cross-chain spread: collect the same pair's price across mainnet + every WS chain,
          // and record the min/max gap for pairs that trade on 2+ chains.
          const crossPrices = {}
          for (const p of data.liquidity?.pools ?? []) {
            ;(crossPrices[`${p.quote}/${p.base}`] ??= []).push({ chain: 'Ethereum', price: p.price })
          }
          for (const c of data.chains ?? []) {
            for (const p of c.pools ?? []) {
              ;(crossPrices[`${p.quote}/${p.base}`] ??= []).push({ chain: c.name, price: p.price })
            }
          }
          setCrossSpreadHistory(prev => {
            const next = { ...prev }
            for (const [key, arr] of Object.entries(crossPrices)) {
              if (new Set(arr.map(a => a.chain)).size < 2) continue
              const prices = arr.map(a => a.price)
              const min = Math.min(...prices)
              const max = Math.max(...prices)
              const bps = min > 0 ? ((max - min) / min) * 10000 : 0
              const h = next[key] ?? []
              next[key] = [...h, { time, bps }].slice(-HISTORY_LEN)
            }
            return next
          })
        } catch (_) {}
      }
    }
    connect()
    return () => esRef.current?.close()
  }, [])

  return { snapshot, connected, priceHistory, spreadHistory, crossSpreadHistory, timesyncHistory }
}
