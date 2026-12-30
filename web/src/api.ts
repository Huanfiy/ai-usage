export type TokenTotals = {
  input: number
  output: number
  cache_read: number
  cache_creation: number
  reasoning: number
  total: number
}

export type Summary = {
  from: string
  to: string
  tokens: TokenTotals
  cost_usd: number
  cache_savings_usd?: number
  cost_coverage: number
  cache_hit_rate: number
  sessions: number
  hosts?: number
  sources: number
  message_count: number
  user_message_count: number
  duration_seconds: number
  active_seconds: number
}

export type PublicSummary = Omit<Summary, 'hosts'>

export type SeriesPoint = {
  t: string
  tokens: number
  cost_usd: number
  input: number
  output: number
  cache_read: number
  cache_creation: number
}

export type UsageSeries = {
  from: string
  to: string
  interval_seconds: number
  points: SeriesPoint[]
}

export type ModelPrice = {
  input: number
  output: number
  cache_read?: number | null
  cache_write?: number | null
  reasoning?: number | null
}

export type BreakdownItem = {
  key: string
  tokens: number
  cost_usd: number
  share: number
  pricing?: ModelPrice | null
  input?: number | null
  output?: number | null
  cache_read?: number | null
  cache_creation?: number | null
  reasoning?: number | null
}

export type Distributions = {
  host: BreakdownItem[]
  source: BreakdownItem[]
  model: BreakdownItem[]
  project: BreakdownItem[]
}

export type PublicDistributions = {
  source: BreakdownItem[]
  model: BreakdownItem[]
}

export type ActivityCell = { dow: number; hour: number; tokens: number; cost_usd: number }
export type Activity = { cells: ActivityCell[] }

export type CalendarDay = { day: string; tokens: number; cost_usd: number }
export type Calendar = { days: CalendarDay[] }

export type FilterOptions = { sources: string[]; models: string[]; projects: string[] }
export type PublicFilterOptions = { sources: string[]; models: string[] }

export type DashboardResponse = {
  summary: Summary
  prev_summary?: Summary | null
  series: UsageSeries
  distributions: Distributions
  activity: Activity
  sessions: SessionRow[]
  hosts: HostRow[]
  filters: FilterOptions
  calendar?: Calendar | null
}

export type PublicDashboardResponse = {
  summary: PublicSummary
  prev_summary?: PublicSummary | null
  series: UsageSeries
  distributions: PublicDistributions
  activity: Activity
  filters: PublicFilterOptions
  calendar?: Calendar | null
}

export type HostRow = {
  host_id: string
  hostname: string
  last_seen: string
  agent_version?: string | null
  timezone?: string | null
}
export type CursorAccountRow = {
  account_hash: string
  account_label: string
  membership?: string | null
  /** 当前账期起点；旧采集端不上报，缺失时前端按月账期从 billing_cycle_end 反推 */
  billing_cycle_start?: string | null
  billing_cycle_end?: string | null
  api_percent?: number | null
  auto_percent?: number | null
  bot_percent?: number | null
  bot_period_start?: string | null
  bot_next_reset?: string | null
  bot_available?: boolean | null
  /** 本账期总消耗（美分）：plan.used + breakdown.bonus */
  total_used_cents?: number | null
  fetched_at: string
  updated_at: string
  archived_at?: string | null
  stale: boolean
}

export type SessionRow = {
  host_id: string
  source: string
  project: string
  session_hash: string
  first_message_at: string
  last_message_at: string
  duration_seconds: number
  active_seconds: number
  message_count: number
  user_message_count: number
  tokens?: TokenTotals
}

export type PricingStatus = {
  updated_at: string | null
  models: number
  cached: boolean
  updating: boolean
}

export type Query = {
  from: string
  to: string
  host?: string
  source?: string
  model?: string
  project?: string
  hide_projects?: boolean
  tz_offset?: number
}

export type PublicQuery = {
  from: string
  to: string
  source?: string
  model?: string
  tz_offset?: number
}

function qs(q: Query & Record<string, string | number | boolean | undefined>): string {
  const p = new URLSearchParams()
  for (const [k, v] of Object.entries(q)) {
    if (v === undefined || v === '' || v === false) continue
    p.set(k, String(v))
  }
  const s = p.toString()
  return s ? `?${s}` : ''
}

async function get<T>(path: string, signal?: AbortSignal): Promise<T> {
  const r = await fetch(path, signal ? { signal } : undefined)
  const ct = r.headers.get('content-type') || ''
  if (!r.ok) throw new Error(`${path} ${r.status}`)
  if (!ct.includes('json')) throw new Error(`${path} ${r.status} 响应不是 JSON`)
  return r.json() as Promise<T>
}

// 和构建快照使用相同的上游与镜像；只有用户点击更新时才访问它们。
const pricingSources = [
  'https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json',
  'https://cdn.jsdelivr.net/gh/BerriAI/litellm@main/model_prices_and_context_window.json',
]

async function downloadPricing(): Promise<string> {
  const errors: string[] = []
  for (const url of pricingSources) {
    try {
      const r = await fetch(url, {
        credentials: 'omit', referrerPolicy: 'no-referrer', cache: 'no-store',
        signal: AbortSignal.timeout(30_000),
      })
      if (!r.ok) throw new Error(`HTTP ${r.status}`)
      const text = await r.text()
      JSON.parse(text) // 网络门户有时会返回 HTTP 200 和 HTML；此时改试镜像。
      return text
    } catch (e) {
      errors.push(`${new URL(url).hostname}: ${e instanceof Error ? e.message : String(e)}`)
    }
  }
  throw new Error(`当前浏览器未能下载价目表，可用「导入文件」上传已下载的 JSON。${errors.join('；')}`)
}

async function importPricing(text: string): Promise<PricingStatus & { imported: number }> {
  const headers: Record<string, string> = { 'Content-Type': 'application/json' }
  let payload: BodyInit = text
  // 原始价目 JSON 较大；看板支持 gzip，压缩后更容易通过反向代理的上传限制。
  if (typeof CompressionStream !== 'undefined') {
    const stream = new Blob([text]).stream().pipeThrough(new CompressionStream('gzip'))
    payload = await new Response(stream).blob()
    headers['Content-Encoding'] = 'gzip'
  }
  const r = await fetch('/v1/pricing/import', { method: 'POST', headers, body: payload })
  const body = await r.json().catch(() => null)
  if (!r.ok) throw new Error(body?.error || `上传价目表失败（HTTP ${r.status}）`)
  if (typeof body?.imported !== 'number') throw new Error('看板未返回价目表导入结果')
  return body
}

export const api = {
  health: () => get<{ ok: boolean; version: string }>('/v1/health'),
  dashboard: (
    q: Query,
    opts?: { signal?: AbortSignal; calendar?: boolean; limit?: number; days?: number },
  ) =>
    get<DashboardResponse>(
      '/v1/dashboard' +
        qs({
          ...q,
          limit: opts?.limit ?? 200,
          calendar: opts?.calendar === false ? 'false' : undefined,
          days: opts?.days,
        }),
      opts?.signal,
    ),
  publicDashboard: (
    q: PublicQuery,
    opts?: { signal?: AbortSignal; calendar?: boolean; days?: number },
  ) =>
    get<PublicDashboardResponse>(
      '/v1/public/dashboard' +
        qs({
          ...q,
          calendar: opts?.calendar === false ? 'false' : undefined,
          days: opts?.days,
        }),
      opts?.signal,
    ),
  calendar: (q: Query, days = 365, signal?: AbortSignal) =>
    get<Calendar>('/v1/calendar' + qs({ ...q, days }), signal),
  summary: (q: Query, signal?: AbortSignal) => get<Summary>('/v1/summary' + qs(q), signal),
  series: (q: Query, signal?: AbortSignal) => get<UsageSeries>('/v1/series' + qs(q), signal),
  breakdown: (q: Query, by: string, signal?: AbortSignal) =>
    get<{ items: BreakdownItem[] }>('/v1/breakdown' + qs({ ...q, by }), signal),
  distributions: (q: Query, signal?: AbortSignal) =>
    get<Distributions>('/v1/distributions' + qs(q), signal),
  activity: (q: Query, signal?: AbortSignal) => get<Activity>('/v1/activity' + qs(q), signal),
  sessions: (q: Query, signal?: AbortSignal) =>
    get<{ items: SessionRow[] }>('/v1/sessions' + qs({ ...q, limit: 200 }), signal),
  hosts: (signal?: AbortSignal) => get<{ items: HostRow[] }>('/v1/hosts', signal),
  cursorAccounts: () =>
    get<{ items: CursorAccountRow[]; stale_days: number }>('/v1/cursor-accounts'),
  archiveCursorAccount: async (hash: string) => {
    const r = await fetch(`/v1/cursor-accounts/${encodeURIComponent(hash)}/archive`, {
      method: 'POST',
    })
    if (!r.ok) throw new Error(`/v1/cursor-accounts/${hash}/archive ${r.status}`)
  },
  restoreCursorAccount: async (hash: string) => {
    const r = await fetch(`/v1/cursor-accounts/${encodeURIComponent(hash)}/restore`, {
      method: 'POST',
    })
    if (!r.ok) throw new Error(`/v1/cursor-accounts/${hash}/restore ${r.status}`)
  },
  filters: (q: Query) => get<{ sources: string[]; models: string[]; projects: string[] }>('/v1/filters' + qs(q)),
  pricing: () => get<PricingStatus>('/v1/pricing'),
  updatePricing: async () => importPricing(await downloadPricing()),
  importPricing,
  tokens: () =>
    get<{
      items: Array<{
        token_prefix: string
        host_id: string
        label: string | null
        created_at: string
        revoked_at: string | null
        hostname: string
      }>
    }>('/v1/tokens'),
  joins: () =>
    get<{
      items: Array<{
        join_id: string
        confirm_pin: string
        hostname: string
        agent_version: string | null
        created_at: string
        expires_at: string
      }>
    }>('/v1/joins'),
  approveJoin: async (joinId: string) => {
    const r = await fetch(`/v1/joins/${encodeURIComponent(joinId)}/approve`, { method: 'POST' })
    if (!r.ok) throw new Error(`/v1/joins/${joinId}/approve ${r.status}`)
  },
  denyJoin: async (joinId: string) => {
    const r = await fetch(`/v1/joins/${encodeURIComponent(joinId)}/deny`, { method: 'POST' })
    if (!r.ok) throw new Error(`/v1/joins/${joinId}/deny ${r.status}`)
  },
  revokeToken: async (hostId: string) => {
    const r = await fetch(`/v1/tokens/${hostId}`, { method: 'DELETE' })
    if (!r.ok) throw new Error(`/v1/tokens/${hostId} ${r.status}`)
  },
  deleteHost: async (hostId: string) => {
    const r = await fetch(`/v1/hosts/${encodeURIComponent(hostId)}`, { method: 'DELETE' })
    if (!r.ok) throw new Error(`/v1/hosts/${hostId} ${r.status}`)
  },
}
