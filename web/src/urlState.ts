import type { Metric } from './format.ts'
import {
  isPresetId,
  parseYmd,
  resolveCustom,
  resolvePreset,
  toYmd,
  type AppliedRange,
} from './timeRange.ts'

export type DashboardUrlState = {
  range?: AppliedRange
  host?: string
  source?: string
  model?: string
  project?: string
  metric?: Metric
}

const URL_KEYS = ['range', 'from', 'to', 'host', 'source', 'model', 'project', 'metric'] as const
const PUBLIC_URL_KEYS = ['range', 'from', 'to', 'source', 'model', 'metric'] as const

export function hasUrlDashboardParams(search: string, opts?: { publicMode?: boolean }): boolean {
  const p = new URLSearchParams(search.startsWith('?') ? search.slice(1) : search)
  const keys = opts?.publicMode ? PUBLIC_URL_KEYS : URL_KEYS
  return keys.some((k) => p.has(k))
}

export function parseUrlState(
  search: string,
  now = new Date(),
  offsetMin?: number,
  opts?: { publicMode?: boolean },
): DashboardUrlState {
  const p = new URLSearchParams(search.startsWith('?') ? search.slice(1) : search)
  const out: DashboardUrlState = {}

  const rangeParam = p.get('range')
  if (rangeParam && isPresetId(rangeParam)) {
    if (rangeParam === 'custom') {
      const from = p.get('from')
      const to = p.get('to')
      if (from && to && parseYmd(from, offsetMin) && parseYmd(to, offsetMin)) {
        out.range = { ...resolveCustom(from, to, now, offsetMin), preset: 'custom' }
      }
    } else {
      out.range = { ...resolvePreset(rangeParam, now, offsetMin), preset: rangeParam }
    }
  } else {
    const from = p.get('from')
    const to = p.get('to')
    if (from && to && parseYmd(from, offsetMin) && parseYmd(to, offsetMin)) {
      out.range = { ...resolveCustom(from, to, now, offsetMin), preset: 'custom' }
    }
  }

  if (!opts?.publicMode) {
    const host = p.get('host')?.trim()
    if (host) out.host = host
    const project = p.get('project')?.trim()
    if (project) out.project = project
  }
  const source = p.get('source')?.trim()
  if (source) out.source = source
  const model = p.get('model')?.trim()
  if (model) out.model = model

  const metric = p.get('metric')
  if (metric === 'cost' || metric === 'tokens') out.metric = metric

  return out
}

export function buildUrlSearch(
  state: {
    applied: AppliedRange
    host: string
    source: string
    model: string
    project: string
    metric: Metric
  },
  offsetMin?: number,
): string {
  const p = new URLSearchParams()
  if (state.applied.preset === 'custom') {
    p.set('range', 'custom')
    p.set('from', toYmd(state.applied.from, offsetMin))
    p.set('to', toYmd(state.applied.to, offsetMin))
  } else if (state.applied.preset !== '7d') {
    p.set('range', state.applied.preset)
  }
  if (state.host && state.host !== 'all') p.set('host', state.host)
  if (state.source) p.set('source', state.source)
  if (state.model) p.set('model', state.model)
  if (state.project) p.set('project', state.project)
  if (state.metric === 'cost') p.set('metric', 'cost')
  const s = p.toString()
  return s ? `?${s}` : ''
}
