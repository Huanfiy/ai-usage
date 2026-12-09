import type { DashboardResponse } from './api'

function csvEscape(v: unknown): string {
  const s = v == null ? '' : String(v)
  if (/[",\r\n]/.test(s)) return `"${s.replace(/"/g, '""')}"`
  return s
}

function triggerDownload(filename: string, mime: string, content: string) {
  const blob = new Blob([content], { type: mime })
  const url = URL.createObjectURL(blob)
  const a = document.createElement('a')
  a.href = url
  a.download = filename
  document.body.appendChild(a)
  a.click()
  a.remove()
  setTimeout(() => URL.revokeObjectURL(url), 1000)
}

export function exportSeriesCsv(data: DashboardResponse, label: string) {
  const header = ['time', 'tokens', 'input', 'output', 'cache_read', 'cache_creation', 'cost_usd']
  const rows = data.series.points.map((p) =>
    [p.t, p.tokens, p.input, p.output, p.cache_read, p.cache_creation, p.cost_usd.toFixed(6)]
      .map(csvEscape)
      .join(','),
  )
  const csv = '\uFEFF' + [header.join(','), ...rows].join('\r\n') + '\r\n'
  triggerDownload(`ai-usage-series-${label}.csv`, 'text/csv;charset=utf-8', csv)
}

export function exportSessionsCsv(
  data: DashboardResponse,
  hostLabels: Record<string, string>,
  label: string,
) {
  const header = [
    'host',
    'source',
    'project',
    'first_message_at',
    'last_message_at',
    'duration_seconds',
    'active_seconds',
    'user_message_count',
    'message_count',
    'total_tokens',
    'input_tokens',
    'output_tokens',
    'cache_read_tokens',
    'cache_creation_tokens',
    'reasoning_tokens',
  ]
  const rows = data.sessions.map((s) =>
    [
      hostLabels[s.host_id] || s.host_id,
      s.source,
      s.project,
      s.first_message_at,
      s.last_message_at,
      s.duration_seconds,
      s.active_seconds,
      s.user_message_count,
      s.message_count,
      s.tokens?.total ?? 0,
      s.tokens?.input ?? 0,
      s.tokens?.output ?? 0,
      s.tokens?.cache_read ?? 0,
      s.tokens?.cache_creation ?? 0,
      s.tokens?.reasoning ?? 0,
    ]
      .map(csvEscape)
      .join(','),
  )
  const csv = '\uFEFF' + [header.join(','), ...rows].join('\r\n') + '\r\n'
  triggerDownload(`ai-usage-sessions-${label}.csv`, 'text/csv;charset=utf-8', csv)
}

export function exportDashboardJson(data: DashboardResponse, label: string) {
  triggerDownload(
    `ai-usage-${label}.json`,
    'application/json;charset=utf-8',
    JSON.stringify(data, null, 2),
  )
}
