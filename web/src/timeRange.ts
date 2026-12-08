export const PRESETS = [
  { id: 'today', label: '今天' },
  { id: '24h', label: '24H' },
  { id: '7d', label: '7D' },
  { id: '30d', label: '30D' },
  { id: '90d', label: '90D' },
  { id: 'custom', label: '自定义' },
] as const

export type PresetId = (typeof PRESETS)[number]['id']

export type AppliedRange = {
  from: Date
  to: Date
  preset: PresetId
}

const DEFAULT_OFFSET = () => -new Date().getTimezoneOffset()

function wallDate(d: Date, offsetMin: number): Date {
  return new Date(d.getTime() + offsetMin * 60_000)
}

function fromWallUtc(
  y: number,
  m: number,
  d: number,
  h: number,
  min: number,
  s: number,
  ms: number,
  offsetMin: number,
): Date {
  return new Date(Date.UTC(y, m, d, h, min, s, ms) - offsetMin * 60_000)
}

export function wallParts(
  d: Date,
  offsetMin = DEFAULT_OFFSET(),
): { y: number; m: number; d: number; ymd: string } {
  const w = wallDate(d, offsetMin)
  const y = w.getUTCFullYear()
  const m = w.getUTCMonth()
  const day = w.getUTCDate()
  return {
    y,
    m,
    d: day,
    ymd: `${y}-${String(m + 1).padStart(2, '0')}-${String(day).padStart(2, '0')}`,
  }
}

export function startOfLocalDay(d: Date, offsetMin = DEFAULT_OFFSET()): Date {
  const w = wallDate(d, offsetMin)
  return fromWallUtc(w.getUTCFullYear(), w.getUTCMonth(), w.getUTCDate(), 0, 0, 0, 0, offsetMin)
}

export function endOfLocalDay(d: Date, offsetMin = DEFAULT_OFFSET()): Date {
  const w = wallDate(d, offsetMin)
  return fromWallUtc(w.getUTCFullYear(), w.getUTCMonth(), w.getUTCDate(), 23, 59, 59, 999, offsetMin)
}

export function toYmd(d: Date, offsetMin = DEFAULT_OFFSET()): string {
  return wallParts(d, offsetMin).ymd
}

export function parseYmd(ymd: string, offsetMin = DEFAULT_OFFSET()): Date | null {
  const m = /^(\d{4})-(\d{2})-(\d{2})$/.exec(ymd)
  if (!m) return null
  const y = Number(m[1])
  const mo = Number(m[2]) - 1
  const day = Number(m[3])
  const check = new Date(Date.UTC(y, mo, day))
  if (check.getUTCFullYear() !== y || check.getUTCMonth() !== mo || check.getUTCDate() !== day) {
    return null
  }
  return fromWallUtc(y, mo, day, 0, 0, 0, 0, offsetMin)
}

export function fmtYmd(ymd: string): string {
  const m = /^(\d{4})-(\d{2})-(\d{2})$/.exec(ymd)
  if (!m) return ymd
  return `${Number(m[1])}年${Number(m[2])}月${Number(m[3])}日`
}

export function resolvePreset(
  id: Exclude<PresetId, 'custom'>,
  now = new Date(),
  offsetMin = DEFAULT_OFFSET(),
): { from: Date; to: Date } {
  const to = new Date(now)
  if (id === 'today') return { from: startOfLocalDay(to, offsetMin), to }
  const hours: Record<string, number> = { '24h': 24, '7d': 24 * 7, '30d': 24 * 30, '90d': 24 * 90 }
  const h = hours[id] ?? 24 * 7
  return { from: new Date(to.getTime() - h * 3600 * 1000), to }
}

/** Sliding query window: presets follow now; custom ending today extends `to`. */
export function liveRange(
  applied: AppliedRange,
  now = new Date(),
  offsetMin = DEFAULT_OFFSET(),
): { from: Date; to: Date } {
  if (applied.preset !== 'custom') return resolvePreset(applied.preset, now, offsetMin)
  const from = applied.from
  let to = applied.to
  if (toYmd(to, offsetMin) === toYmd(now, offsetMin) && to.getTime() < now.getTime()) {
    to = new Date(now)
  }
  return { from, to }
}

export function resolveCustom(
  fromYmd: string,
  toYmdStr: string,
  now = new Date(),
  offsetMin = DEFAULT_OFFSET(),
): { from: Date; to: Date } {
  let a = parseYmd(fromYmd, offsetMin) ?? startOfLocalDay(now, offsetMin)
  let b = parseYmd(toYmdStr, offsetMin) ?? startOfLocalDay(now, offsetMin)
  if (a > b) {
    const tmp = a
    a = b
    b = tmp
  }
  const from = startOfLocalDay(a, offsetMin)
  let to = endOfLocalDay(b, offsetMin)
  if (to > now) to = new Date(now)
  if (to < from) to = endOfLocalDay(a, offsetMin)
  return { from, to }
}

export function presetLabel(
  id: PresetId,
  from: Date,
  to: Date,
  offsetMin = DEFAULT_OFFSET(),
): string {
  if (id === 'custom') return `${fmtYmd(toYmd(from, offsetMin))} – ${fmtYmd(toYmd(to, offsetMin))}`
  return PRESETS.find((p) => p.id === id)?.label ?? id
}

export const RANGE_STORAGE_KEY = 'ai-usage.timeRange'

export type StoredRange = {
  preset: PresetId
  from?: string
  to?: string
}

export function isPresetId(v: unknown): v is PresetId {
  return typeof v === 'string' && PRESETS.some((p) => p.id === v)
}

export function defaultRange(now = new Date(), offsetMin = DEFAULT_OFFSET()): AppliedRange {
  return { ...resolvePreset('7d', now, offsetMin), preset: '7d' }
}

/** Inclusive calendar days spanned by `[from, to]` in `offsetMin`. */
export function coveredDays(from: Date, to: Date, offsetMin = DEFAULT_OFFSET()): number {
  const a = startOfLocalDay(from, offsetMin).getTime()
  const b = startOfLocalDay(to, offsetMin).getTime()
  return Math.round(Math.abs(b - a) / 86_400_000) + 1
}

export function customTabLabel(from: Date, to: Date, offsetMin = DEFAULT_OFFSET()): string {
  return `${coveredDays(from, to, offsetMin)}D`
}

export function firstOfMonthYmd(
  year: number,
  monthIndex: number,
  today = new Date(),
  offsetMin = DEFAULT_OFFSET(),
): string {
  const d = new Date(Date.UTC(year, monthIndex, 1))
  const ymd = `${d.getUTCFullYear()}-${String(d.getUTCMonth() + 1).padStart(2, '0')}-01`
  const limit = toYmd(today, offsetMin)
  return ymd > limit ? limit : ymd
}

export function serializeRange(r: AppliedRange, offsetMin = DEFAULT_OFFSET()): StoredRange {
  if (r.preset === 'custom') {
    return { preset: 'custom', from: toYmd(r.from, offsetMin), to: toYmd(r.to, offsetMin) }
  }
  return { preset: r.preset }
}

export function parseStoredRange(
  raw: unknown,
  now = new Date(),
  offsetMin = DEFAULT_OFFSET(),
): AppliedRange | null {
  if (!raw || typeof raw !== 'object') return null
  const v = raw as Record<string, unknown>
  if (!isPresetId(v.preset)) return null
  if (v.preset !== 'custom') return { ...resolvePreset(v.preset, now, offsetMin), preset: v.preset }
  if (typeof v.from !== 'string' || typeof v.to !== 'string') return null
  if (!parseYmd(v.from, offsetMin) || !parseYmd(v.to, offsetMin)) return null
  return { ...resolveCustom(v.from, v.to, now, offsetMin), preset: 'custom' }
}

export function loadStoredRange(now = new Date(), offsetMin = DEFAULT_OFFSET()): AppliedRange {
  try {
    const raw = localStorage.getItem(RANGE_STORAGE_KEY)
    if (!raw) return defaultRange(now, offsetMin)
    return parseStoredRange(JSON.parse(raw), now, offsetMin) ?? defaultRange(now, offsetMin)
  } catch {
    return defaultRange(now, offsetMin)
  }
}

export function saveStoredRange(r: AppliedRange, offsetMin = DEFAULT_OFFSET()): void {
  try {
    localStorage.setItem(RANGE_STORAGE_KEY, JSON.stringify(serializeRange(r, offsetMin)))
  } catch {
    /* ignore quota */
  }
}

export function reanchorRange(
  applied: AppliedRange,
  oldOffsetMin: number,
  newOffsetMin: number,
  now = new Date(),
): AppliedRange {
  if (applied.preset === 'custom') {
    const fromYmd = toYmd(applied.from, oldOffsetMin)
    const toYmdStr = toYmd(applied.to, oldOffsetMin)
    return { ...resolveCustom(fromYmd, toYmdStr, now, newOffsetMin), preset: 'custom' }
  }
  return { ...resolvePreset(applied.preset, now, newOffsetMin), preset: applied.preset }
}

/** 上一个月的同一时刻（UTC 计）；日期超出上月天数时钳到上月最后一天（3/31 → 2/28）。 */
export function monthBefore(d: Date): Date {
  const x = new Date(d)
  const day = x.getUTCDate()
  x.setUTCDate(1)
  x.setUTCMonth(x.getUTCMonth() - 1)
  const last = new Date(Date.UTC(x.getUTCFullYear(), x.getUTCMonth() + 1, 0)).getUTCDate()
  x.setUTCDate(Math.min(day, last))
  return x
}

export type CycleWindow = {
  from: Date
  to: Date
  /** true = 没有 start，按月账期从 end 反推 */
  derived: boolean
}

/**
 * Cursor 当前账期的统计窗口：`start → now`。
 * 优先服务端 `billing_cycle_start`；旧采集端只上报 `billing_cycle_end` 时按月账期反推起点；
 * 两者都无效返回 null。
 */
export function billingCycleWindow(
  start: string | null | undefined,
  end: string | null | undefined,
  now: Date = new Date(),
): CycleWindow | null {
  const s = start ? new Date(start) : null
  if (s && Number.isFinite(s.getTime())) return { from: s, to: now, derived: false }
  const e = end ? new Date(end) : null
  if (!e || !Number.isFinite(e.getTime())) return null
  return { from: monthBefore(e), to: now, derived: true }
}
