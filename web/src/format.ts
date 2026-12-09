export type Metric = 'tokens' | 'cost'

export function fmtTokens(n: number): string {
  const x = Number(n) || 0
  if (x >= 1_000_000_000) return (x / 1_000_000_000).toFixed(2) + 'B'
  if (x >= 1_000_000) return (x / 1_000_000).toFixed(2) + 'M'
  if (x >= 1_000) return (x / 1_000).toFixed(1) + 'K'
  return String(Math.round(x))
}

export function fmtInt(n: number): string {
  return Math.round(Number(n) || 0).toLocaleString('zh-CN')
}

export function fmtAxisTokens(n: number): string {
  const x = Number(n) || 0
  if (x >= 1_000_000_000) return (x / 1_000_000_000).toFixed(x >= 10_000_000_000 ? 0 : 1) + 'B'
  if (x >= 1_000_000) return (x / 1_000_000).toFixed(x >= 10_000_000 ? 0 : 1) + 'M'
  if (x >= 1000) return Math.round(x / 1000) + 'k'
  return String(Math.round(x))
}

export function fmtAxisUsd(n: number): string {
  const x = Number(n) || 0
  if (x <= 0) return '$0'
  if (x >= 1000) return '$' + (x / 1000).toFixed(1) + 'k'
  if (x >= 10) return '$' + Math.round(x)
  if (x >= 1) return '$' + x.toFixed(1)
  return '$' + x.toFixed(2)
}

export type DeltaInfo = {
  text: string
  dir: 'up' | 'down' | 'flat'
  ratio: number
}

/** Period-over-period delta formatted concisely (`+14%`, `-8%`, `持平`). */
export function fmtDeltaPct(cur: number, prev: number | null | undefined): DeltaInfo | null {
  if (prev == null || !Number.isFinite(prev)) return null
  if (prev <= 0) {
    if (cur <= 0) return null
    return { text: '新增', dir: 'up', ratio: Infinity }
  }
  const ratio = (cur - prev) / prev
  if (Math.abs(ratio) < 0.005) return { text: '0%', dir: 'flat', ratio: 0 }
  const pct = Math.abs(ratio) * 100
  const num = pct >= 100 ? Math.round(pct).toString() : pct >= 10 ? pct.toFixed(0) : pct.toFixed(1)
  return {
    text: `${ratio > 0 ? '+' : '-'}${num}%`,
    dir: ratio > 0 ? 'up' : 'down',
    ratio,
  }
}

export function fmtRelativeAge(iso: string, nowMs = Date.now()): string {
  const t = new Date(iso).getTime()
  if (!Number.isFinite(t)) return '—'
  const sec = Math.max(0, Math.floor((nowMs - t) / 1000))
  if (sec < 60) return '刚刚'
  if (sec < 3600) return `${Math.floor(sec / 60)}m 前`
  if (sec < 86400) return `${Math.floor(sec / 3600)}h 前`
  return `${Math.floor(sec / 86400)}d 前`
}

export function fmtUsd(n: number): string {
  const x = Number(n) || 0
  if (x >= 100) return '$' + x.toFixed(0)
  if (x >= 1) return '$' + x.toFixed(2)
  return '$' + x.toFixed(4)
}

export function fmtPct(n: number): string {
  return ((Number(n) || 0) * 100).toFixed(1) + '%'
}

export function fmtDur(s: number): string {
  const x = Math.max(0, Number(s) || 0)
  if (x < 60) return Math.round(x) + 's'
  const d = Math.floor(x / 86400)
  const h = Math.floor((x % 86400) / 3600)
  const m = Math.floor((x % 3600) / 60)
  if (d > 0) return h > 0 ? `${d}d ${h}h` : `${d}d`
  return h > 0 ? `${h}h ${m}m` : `${m}m`
}

export type DisplayTz = 'CST' | 'UTC'
export const DEFAULT_TZ: DisplayTz = 'CST'
export const TZ_KEY = 'ai-usage.displayTz'

export function normalizeDisplayTz(raw: unknown): DisplayTz {
  return raw === 'UTC' ? 'UTC' : 'CST'
}

export function fmtTime(iso: string, tz: string | null = DEFAULT_TZ): string {
  const w = wallTime(iso, tzOffsetMinutes(tz))
  if (!w) return ''
  return `${w.y}/${pad2(w.m)}/${pad2(w.d)} ${hms(w)}`
}

/** Trend chart axis label. */
export function fmtTimeTick(iso: string, withTime: boolean, tz: string | null = DEFAULT_TZ): string {
  const w = wallTime(iso, tzOffsetMinutes(tz))
  if (!w) return ''
  const date = `${pad2(w.m)}/${pad2(w.d)}`
  return withTime ? `${date} ${pad2(w.h)}:${pad2(w.min)}` : date
}

/** `+08:00` / `-05:30` → minutes east of UTC. Invalid → null. */
export function parseUtcOffsetMinutes(raw?: string | null): number | null {
  if (!raw) return null
  const m = /^([+-])(\d{2}):(\d{2})$/.exec(raw.trim())
  if (!m) return null
  const h = Number(m[2])
  const min = Number(m[3])
  if (h > 14 || min > 59) return null
  const sign = m[1] === '-' ? -1 : 1
  return sign * (h * 60 + min)
}

export function tzOffsetMinutes(tz?: string | null): number {
  if (tz === 'CST') return 480
  if (tz === 'UTC') return 0
  return parseUtcOffsetMinutes(tz) ?? 480
}

type Wall = { y: number; m: number; d: number; h: number; min: number; s: number }

function pad2(n: number): string {
  return String(n).padStart(2, '0')
}

function wallTime(iso: string, offsetMin: number): Wall | null {
  const t = new Date(iso).getTime()
  if (!Number.isFinite(t)) return null
  const x = new Date(t + offsetMin * 60_000)
  return {
    y: x.getUTCFullYear(),
    m: x.getUTCMonth() + 1,
    d: x.getUTCDate(),
    h: x.getUTCHours(),
    min: x.getUTCMinutes(),
    s: x.getUTCSeconds(),
  }
}

function md(p: Wall): string {
  return `${p.m}/${p.d}`
}

function hms(p: Wall): string {
  return `${pad2(p.h)}:${pad2(p.min)}:${pad2(p.s)}`
}

/** Same calendar day: `8/24 01:20:33-01:20:58`. Cross-day: `8/24 01:20:33 ~ 8/25 01:20:58`. */
export function fmtSessionSpan(fromIso: string, toIso: string, tz: string | null = DEFAULT_TZ): string {
  const offset = tzOffsetMinutes(tz)
  const a = wallTime(fromIso, offset)
  const b = wallTime(toIso, offset)
  if (!a || !b) return ''
  if (a.y === b.y && a.m === b.m && a.d === b.d) return `${md(a)} ${hms(a)}-${hms(b)}`
  return `${md(a)} ${hms(a)} ~ ${md(b)} ${hms(b)}`
}

/** Shift 7×24 UTC activity cells into the configured display timezone (`dow` 0=Sun..6=Sat). */
export function shiftActivityGrid(
  cells: { dow: number; hour: number; tokens: number; cost_usd?: number }[],
  tz: string | null = DEFAULT_TZ,
  metric: Metric = 'tokens',
): number[][] {
  const g = Array.from({ length: 7 }, () => Array.from({ length: 24 }, () => 0))
  const off = Math.round(tzOffsetMinutes(tz) / 60)
  for (const c of cells) {
    const dow = ((Number(c.dow) % 7) + 7) % 7
    const hour = ((Number(c.hour) % 24) + 24) % 24
    let idx = dow * 24 + hour + off
    idx = ((idx % 168) + 168) % 168
    const val = metric === 'cost' ? Number(c.cost_usd) || 0 : Number(c.tokens) || 0
    g[Math.floor(idx / 24)][idx % 24] += val
  }
  return g
}

export function fmtMetric(metric: Metric, n: number): string {
  return metric === 'cost' ? fmtUsd(n) : fmtTokens(n)
}

/** Per-token USD → `$x.xx / 1M`. */
export function fmtPerMillion(perToken: number): string {
  const x = (Number(perToken) || 0) * 1_000_000
  if (x <= 0) return '$0 / 1M'
  if (x >= 100) return '$' + x.toFixed(0) + ' / 1M'
  if (x >= 1) return '$' + x.toFixed(2) + ' / 1M'
  const s = x.toFixed(4).replace(/0+$/, '').replace(/\.$/, '')
  return '$' + s + ' / 1M'
}
