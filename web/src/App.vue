<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from 'vue'
import {
  api,
  type ActivityCell,
  type BreakdownItem,
  type CalendarDay,
  type DashboardResponse,
  type Distributions,
  type HostRow,
  type SessionRow,
  type Summary,
  type UsageSeries,
} from './api'
import CalendarHeatmap from './components/CalendarHeatmap.vue'
import CursorAccountsPage from './components/CursorAccountsPage.vue'
import DonutCard from './components/DonutCard.vue'
import FilterPill from './components/FilterPill.vue'
import Heatmap from './components/Heatmap.vue'
import KpiRow from './components/KpiRow.vue'
import RankedBarCard from './components/RankedBarCard.vue'
import SessionList from './components/SessionList.vue'
import SettingsPage from './components/SettingsPage.vue'
import TimeRangeBar from './components/TimeRangeBar.vue'
import TrendChart from './components/TrendChart.vue'
import { exportDashboardJson, exportSeriesCsv, exportSessionsCsv } from './export'
import {
  TZ_KEY,
  fmtRelativeAge,
  normalizeDisplayTz,
  tzOffsetMinutes,
  type DisplayTz,
  type Metric,
} from './format'
import {
  defaultRange,
  liveRange,
  loadStoredRange,
  presetLabel,
  reanchorRange,
  resolveCustom,
  saveStoredRange,
  toYmd,
  type AppliedRange,
} from './timeRange'
import { buildUrlSearch, hasUrlDashboardParams, parseUrlState } from './urlState'

type Page = 'dash' | 'public' | 'cursor' | 'settings'
const POLL_MS = 30_000
const HIDE_KEY = 'ai-usage.hideProjects'
const METRIC_KEY = 'ai-usage.metric'

function pageFromPath(path = location.pathname): Page {
  const p = path.replace(/\/+$/, '')
  if (p === '/public' || p.endsWith('/public')) return 'public'
  if (p.endsWith('/settings')) return 'settings'
  if (p.endsWith('/cursor')) return 'cursor'
  return 'dash'
}

function readHide(): boolean {
  try {
    return localStorage.getItem(HIDE_KEY) === '1'
  } catch {
    return false
  }
}

function readTz(): DisplayTz {
  try {
    return normalizeDisplayTz(localStorage.getItem(TZ_KEY))
  } catch {
    return 'CST'
  }
}

function readMetric(): Metric {
  try {
    return localStorage.getItem(METRIC_KEY) === 'cost' ? 'cost' : 'tokens'
  } catch {
    return 'tokens'
  }
}

const page = ref<Page>(pageFromPath())
const isPublic = computed(() => page.value === 'public')
const isDashView = computed(() => page.value === 'dash' || page.value === 'public')
const hideProjects = ref(readHide())
const displayTz = ref<DisplayTz>(readTz())
const tzOffset = computed(() => tzOffsetMinutes(displayTz.value))

// Shared URLs with query params restore deterministically with canonical defaults
// (`7d` / `tokens`) rather than mixing in the recipient's localStorage preferences.
const initialIsPublic = page.value === 'public'
const initialHasUrl = hasUrlDashboardParams(location.search, { publicMode: initialIsPublic })
const initialUrl = parseUrlState(location.search, new Date(), tzOffset.value, {
  publicMode: initialIsPublic,
})
const applied = ref<AppliedRange>(
  initialHasUrl
    ? (initialUrl.range ?? defaultRange(new Date(), tzOffset.value))
    : loadStoredRange(new Date(), tzOffset.value),
)
const host = ref(initialIsPublic ? 'all' : (initialUrl.host ?? 'all'))
const source = ref(initialUrl.source ?? '')
const model = ref(initialUrl.model ?? '')
const project = ref(initialIsPublic || hideProjects.value ? '' : (initialUrl.project ?? ''))
const metric = ref<Metric>(initialHasUrl ? (initialUrl.metric ?? 'tokens') : readMetric())

const err = ref('')
const loading = ref(false)
const exportOpen = ref(false)
const healthOpen = ref(false)
const exportWrap = ref<HTMLElement | null>(null)
const healthWrap = ref<HTMLElement | null>(null)

const displayedSnapshot = ref<{ data: DashboardResponse; tag: string } | null>(null)
const summary = ref<Summary | null>(null)
const prevSummary = ref<Summary | null>(null)
const trend = ref<UsageSeries | null>(null)
const distributions = ref<Distributions>({ host: [], source: [], model: [], project: [] })
const activity = ref<ActivityCell[]>([])
const calendarDays = ref<CalendarDay[]>([])
const sessions = ref<SessionRow[]>([])
const hosts = ref<HostRow[]>([])
const options = ref<{ sources: string[]; models: string[]; projects: string[] }>({
  sources: [],
  models: [],
  projects: [],
})

const rangeLabel = computed(() =>
  presetLabel(applied.value.preset, applied.value.from, applied.value.to, tzOffset.value),
)

// Polling must not reset a zoomed chart; only explicit range/filter changes do.
const trendViewKey = computed(() =>
  JSON.stringify([
    isPublic.value ? 'pub' : 'priv',
    applied.value,
    isPublic.value ? 'all' : host.value,
    source.value,
    model.value,
    isPublic.value ? '' : project.value,
    isPublic.value ? true : hideProjects.value,
  ]),
)

const hasActiveFilters = computed(() =>
  isPublic.value
    ? !!source.value || !!model.value
    : host.value !== 'all' || !!source.value || !!model.value || (!hideProjects.value && !!project.value),
)

// Build a fresh query per request so silent 30s polling always advances `to` to real `now`.
function buildQuery(now = new Date()) {
  const range = liveRange(applied.value, now, tzOffset.value)
  return {
    from: range.from.toISOString(),
    to: range.to.toISOString(),
    host: host.value === 'all' ? undefined : host.value,
    source: source.value || undefined,
    model: model.value || undefined,
    project: hideProjects.value ? undefined : project.value || undefined,
    hide_projects: hideProjects.value,
    tz_offset: tzOffset.value,
  }
}

function buildPublicQuery(now = new Date()) {
  const range = liveRange(applied.value, now, tzOffset.value)
  return {
    from: range.from.toISOString(),
    to: range.to.toISOString(),
    source: source.value || undefined,
    model: model.value || undefined,
    tz_offset: tzOffset.value,
  }
}

function currentExportTag(): string {
  const r = applied.value
  return r.preset === 'custom'
    ? `${toYmd(r.from, tzOffset.value)}_${toYmd(r.to, tzOffset.value)}`
    : r.preset
}

// Calendar covers 365 days and depends only on timezone + filters, never on the selected range.
const calendarKey = computed(() =>
  isPublic.value
    ? ['pub', source.value, model.value, displayTz.value].join('|')
    : [
        'priv',
        host.value,
        source.value,
        model.value,
        hideProjects.value ? '' : project.value,
        hideProjects.value ? '1' : '0',
        displayTz.value,
      ].join('|'),
)

// Stable SWR cache key: sliding presets reuse cached results immediately on switch.
const cacheKey = computed(() => {
  const r = applied.value
  const rangePart =
    r.preset === 'custom'
      ? `custom:${toYmd(r.from, tzOffset.value)}..${toYmd(r.to, tzOffset.value)}`
      : r.preset
  return `${rangePart}|${calendarKey.value}`
})

const swrCache = new Map<string, { data: DashboardResponse; tag: string }>()
const calendarCache = new Map<string, { days: CalendarDay[]; fetchedAt: number }>()
const SWR_MAX_ENTRIES = 24
const CALENDAR_REFRESH_MS = 60_000

function putCache(key: string, entry: { data: DashboardResponse; tag: string }) {
  if (swrCache.has(key)) swrCache.delete(key)
  swrCache.set(key, entry)
  if (swrCache.size > SWR_MAX_ENTRIES) {
    const oldest = swrCache.keys().next().value
    if (oldest !== undefined) swrCache.delete(oldest)
  }
}

function putCalendarCache(key: string, days: CalendarDay[]) {
  if (calendarCache.has(key)) calendarCache.delete(key)
  calendarCache.set(key, { days, fetchedAt: Date.now() })
  if (calendarCache.size > SWR_MAX_ENTRIES) {
    const oldest = calendarCache.keys().next().value
    if (oldest !== undefined) calendarCache.delete(oldest)
  }
}

function asList(v: BreakdownItem[] | undefined): BreakdownItem[] {
  return Array.isArray(v) ? v : []
}

function applyDashboard(
  data: DashboardResponse,
  tag: string,
  cKey: string,
): DashboardResponse {
  if (data.calendar?.days) {
    putCalendarCache(cKey, data.calendar.days)
  }
  const cal = data.calendar?.days
    ? data.calendar
    : calendarCache.has(cKey)
      ? { days: calendarCache.get(cKey)!.days }
      : null
  const merged: DashboardResponse = { ...data, calendar: cal }
  displayedSnapshot.value = { data: merged, tag }
  summary.value = merged.summary
  prevSummary.value = merged.prev_summary ?? null
  trend.value = merged.series
  distributions.value = {
    host: asList(merged.distributions?.host),
    source: asList(merged.distributions?.source),
    model: asList(merged.distributions?.model),
    project: asList(merged.distributions?.project),
  }
  activity.value = merged.activity?.cells ?? []
  calendarDays.value = cal?.days ?? []
  sessions.value = merged.sessions ?? []
  hosts.value = merged.hosts ?? []
  if (host.value !== 'all' && !hosts.value.some((h) => h.host_id === host.value)) {
    host.value = 'all'
  }
  options.value = merged.filters ?? { sources: [], models: [], projects: [] }
  return merged
}

const sourceOpts = computed(() => options.value.sources.map((s) => ({ value: s, label: s })))
const modelOpts = computed(() => options.value.models.map((m) => ({ value: m, label: m })))
const projectOpts = computed(() => options.value.projects.map((p) => ({ value: p, label: p })))
const hostOpts = computed(() =>
  hosts.value.map((h) => ({ value: h.host_id, label: hostLabel(h.host_id, h.hostname) })),
)

const hostLabels = computed(() => {
  const m: Record<string, string> = {}
  for (const h of hosts.value) m[h.host_id] = hostLabel(h.host_id, h.hostname)
  return m
})

function hostLabel(hostId: string, hostname: string): string {
  if (hostId.startsWith('acct:')) return `账号 · ${hostname}`
  return hostname
}

const machineHosts = computed(() => {
  const now = Date.now()
  return hosts.value
    .filter((h) => !h.host_id.startsWith('acct:'))
    .map((h) => ({
      ...h,
      age: fmtRelativeAge(h.last_seen, now),
    }))
})

const latestHostAge = computed(() => machineHosts.value[0]?.age ?? '')

let refreshSeq = 0
let inFlight = false
let activeController: AbortController | null = null

async function refresh(opts?: { silent?: boolean; bypassCache?: boolean }) {
  const silent = opts?.silent === true
  if (silent && inFlight) return

  const key = cacheKey.value
  const cKey = calendarKey.value
  const tag = currentExportTag()
  const cached = !opts?.bypassCache ? swrCache.get(key) : undefined
  if (cached && !silent) {
    // Instant stale-while-revalidate render before background revalidation.
    applyDashboard(cached.data, cached.tag, cKey)
  }

  if (activeController && !silent) {
    activeController.abort()
  }
  const controller = new AbortController()
  activeController = controller
  const my = ++refreshSeq
  inFlight = true
  if (!silent && !cached) {
    loading.value = true
    err.value = ''
  }

  const calCached = !opts?.bypassCache ? calendarCache.get(cKey) : undefined
  const needCalendar =
    !calCached ||
    opts?.bypassCache === true ||
    (silent && Date.now() - calCached.fetchedAt >= CALENDAR_REFRESH_MS)

  try {
    let data: DashboardResponse
    if (isPublic.value) {
      const pub = await api.publicDashboard(buildPublicQuery(new Date()), {
        signal: controller.signal,
        calendar: needCalendar,
      })
      data = {
        summary: pub.summary,
        prev_summary: pub.prev_summary,
        series: pub.series,
        distributions: {
          host: [],
          project: [],
          source: pub.distributions.source,
          model: pub.distributions.model,
        },
        activity: pub.activity,
        sessions: [],
        hosts: [],
        filters: {
          sources: pub.filters.sources,
          models: pub.filters.models,
          projects: [],
        },
        calendar: pub.calendar,
      }
    } else {
      data = await api.dashboard(buildQuery(new Date()), {
        signal: controller.signal,
        calendar: needCalendar,
        limit: 200,
      })
    }
    if (my !== refreshSeq) return
    const merged = applyDashboard(data, tag, cKey)
    putCache(key, { data: merged, tag })
    err.value = ''
  } catch (e) {
    if (e instanceof DOMException && e.name === 'AbortError') return
    if (my !== refreshSeq) return
    err.value = e instanceof Error ? e.message : String(e)
  } finally {
    if (my === refreshSeq) {
      inFlight = false
      loading.value = false
      if (activeController === controller) activeController = null
    }
  }
}

function poll() {
  if (!isDashView.value || document.hidden) return
  void refresh({ silent: true })
}

function onVisibility() {
  if (!document.hidden) poll()
}

function onRangeApply(r: AppliedRange) {
  applied.value = r
  saveStoredRange(r, tzOffset.value)
}

function drillToDay(ymd: string) {
  const r = resolveCustom(ymd, ymd, new Date(), tzOffset.value)
  onRangeApply({ ...r, preset: 'custom' })
}

function toggleFilter(kind: 'host' | 'source' | 'model' | 'project', value: string) {
  if (isPublic.value && (kind === 'host' || kind === 'project')) return
  if (kind === 'host') {
    host.value = host.value === value ? 'all' : value
  } else if (kind === 'source') {
    source.value = source.value === value ? '' : value
  } else if (kind === 'model') {
    model.value = model.value.toLowerCase() === value.toLowerCase() ? '' : value
  } else if (kind === 'project') {
    project.value = project.value === value ? '' : value
  }
}

function clearFilters() {
  host.value = 'all'
  source.value = ''
  model.value = ''
  project.value = ''
}

let restoringPop = false

function syncUrl(mode: 'push' | 'replace' = 'push') {
  if (!isDashView.value || restoringPop) return
  const pub = isPublic.value
  const search = buildUrlSearch(
    {
      applied: applied.value,
      host: pub ? 'all' : host.value,
      source: source.value,
      model: model.value,
      project: pub || hideProjects.value ? '' : project.value,
      metric: metric.value,
    },
    tzOffset.value,
  )
  const target = `${pub ? '/public' : '/'}${search}`
  if (location.pathname + location.search !== target) {
    if (mode === 'push') history.pushState({}, '', target)
    else history.replaceState({}, '', target)
  }
}

function go(next: Page) {
  const pub = next === 'public'
  const search =
    next === 'dash' || pub
      ? buildUrlSearch(
          {
            applied: applied.value,
            host: pub ? 'all' : host.value,
            source: source.value,
            model: model.value,
            project: pub || hideProjects.value ? '' : project.value,
            metric: metric.value,
          },
          tzOffset.value,
        )
      : ''
  const path =
    next === 'settings'
      ? '/settings'
      : next === 'cursor'
        ? '/cursor'
        : `${pub ? '/public' : '/'}${search}`
  if (location.pathname + location.search !== path) history.pushState({}, '', path)
  page.value = next
}

function onPop() {
  restoringPop = true
  try {
    page.value = pageFromPath()
    if (isDashView.value) {
      const pub = isPublic.value
      const parsed = parseUrlState(location.search, new Date(), tzOffset.value, {
        publicMode: pub,
      })
      applied.value = parsed.range ?? defaultRange(new Date(), tzOffset.value)
      saveStoredRange(applied.value, tzOffset.value)
      host.value = pub ? 'all' : (parsed.host ?? 'all')
      source.value = parsed.source ?? ''
      model.value = parsed.model ?? ''
      project.value = pub || hideProjects.value ? '' : (parsed.project ?? '')
      metric.value = parsed.metric ?? 'tokens'
    }
  } finally {
    // Release after synchronous watchers flush in microtask.
    queueMicrotask(() => {
      restoringPop = false
    })
  }
}

function doExport(kind: 'series' | 'sessions' | 'json') {
  exportOpen.value = false
  const snap = displayedSnapshot.value
  if (!snap) return
  if (kind === 'series') exportSeriesCsv(snap.data, snap.tag)
  else if (kind === 'sessions') exportSessionsCsv(snap.data, hostLabels.value, snap.tag)
  else exportDashboardJson(snap.data, snap.tag)
}

function onDocPointer(ev: PointerEvent) {
  const target = ev.target as Node
  if (exportOpen.value && exportWrap.value && !exportWrap.value.contains(target)) {
    exportOpen.value = false
  }
  if (healthOpen.value && healthWrap.value && !healthWrap.value.contains(target)) {
    healthOpen.value = false
  }
}

watch(displayTz, (next, prev) => {
  try {
    localStorage.setItem(TZ_KEY, next)
  } catch {
    /* ignore quota */
  }
  const reanchored = reanchorRange(applied.value, tzOffsetMinutes(prev), tzOffsetMinutes(next))
  applied.value = reanchored
  saveStoredRange(reanchored, tzOffsetMinutes(next))
})

watch(metric, (v) => {
  try {
    localStorage.setItem(METRIC_KEY, v)
  } catch {
    /* ignore quota */
  }
  syncUrl('push')
})

watch(hideProjects, (v) => {
  try {
    localStorage.setItem(HIDE_KEY, v ? '1' : '0')
  } catch {
    /* ignore quota */
  }
  if (v) project.value = ''
})

watch([applied, host, source, model, project, hideProjects], () => {
  syncUrl('push')
  void refresh()
})

watch(
  page,
  (p) => {
    document.title = p === 'public' ? 'AI Usage · 公开概览' : 'AI Usage'
    if (p === 'dash' || p === 'public') {
      syncUrl('replace')
      void refresh()
    }
  },
)

let pollTimer: ReturnType<typeof setInterval> | undefined

onMounted(() => {
  document.title = isPublic.value ? 'AI Usage · 公开概览' : 'AI Usage'
  window.addEventListener('popstate', onPop)
  document.addEventListener('visibilitychange', onVisibility)
  document.addEventListener('pointerdown', onDocPointer)
  pollTimer = setInterval(poll, POLL_MS)
  syncUrl('replace')
  void refresh()
})
onUnmounted(() => {
  window.removeEventListener('popstate', onPop)
  document.removeEventListener('visibilitychange', onVisibility)
  document.removeEventListener('pointerdown', onDocPointer)
  if (pollTimer !== undefined) clearInterval(pollTimer)
  activeController?.abort()
})
</script>

<template>
  <div class="app">
    <header class="top">
      <div class="brand">
        <h1>AI <span>Usage</span></h1>
        <p v-if="isPublic">AI 用量公开概览 · 费用为估算非账单</p>
        <p v-else>本地解析 · 多主机聚合 · 费用为估算非账单</p>
      </div>
      <div class="top-right">
        <template v-if="isPublic">
          <span class="public-badge"><i class="status-dot" />公开视图</span>
          <div class="metric-seg" role="radiogroup" aria-label="显示时区">
            <button
              type="button"
              role="radio"
              :aria-checked="displayTz === 'CST'"
              :class="{ active: displayTz === 'CST' }"
              @click="displayTz = 'CST'"
            >CST</button>
            <button
              type="button"
              role="radio"
              :aria-checked="displayTz === 'UTC'"
              :class="{ active: displayTz === 'UTC' }"
              @click="displayTz = 'UTC'"
            >UTC</button>
          </div>
        </template>
        <template v-else>
          <div v-if="machineHosts.length > 0" ref="healthWrap" class="health-wrap">
            <button
              type="button"
              class="health-pill"
              :aria-expanded="healthOpen"
              @click="healthOpen = !healthOpen"
            >
              <i class="status-dot" />
              <span>{{ machineHosts.length }} 台终端 · 最近上报 {{ latestHostAge }}</span>
            </button>
            <div v-if="healthOpen" class="health-pop" role="dialog" aria-label="终端最近上报">
              <p class="health-title">终端最近上报（无新用量时不发请求）</p>
              <div v-for="h in machineHosts" :key="h.host_id" class="health-row">
                <i class="status-dot" />
                <span class="health-name" :title="h.hostname">{{ h.hostname }}</span>
                <span v-if="h.agent_version" class="health-ver">v{{ h.agent_version }}</span>
                <span class="health-age">{{ h.age }}</span>
              </div>
            </div>
          </div>
          <nav class="nav" aria-label="页面">
            <a href="/" :class="{ active: page === 'dash' }" @click.prevent="go('dash')">看板</a>
            <a href="/cursor" :class="{ active: page === 'cursor' }" @click.prevent="go('cursor')">Cursor</a>
            <a href="/settings" :class="{ active: page === 'settings' }" @click.prevent="go('settings')">设置</a>
          </nav>
        </template>
      </div>
    </header>

    <p v-if="err" class="err">{{ err }}</p>

    <template v-if="isDashView">
      <div class="toolbar">
        <TimeRangeBar :applied="applied" :offset-min="tzOffset" @apply="onRangeApply" />
        <div class="filter-pills">
          <div class="metric-seg" role="radiogroup" aria-label="全局指标">
            <button
              type="button"
              role="radio"
              :aria-checked="metric === 'tokens'"
              :class="{ active: metric === 'tokens' }"
              @click="metric = 'tokens'"
            >Token</button>
            <button
              type="button"
              role="radio"
              :aria-checked="metric === 'cost'"
              :class="{ active: metric === 'cost', amber: metric === 'cost' }"
              @click="metric = 'cost'"
            >费用</button>
          </div>
          <FilterPill v-model="source" label="工具" :options="sourceOpts">
            <svg viewBox="0 0 16 16">
              <path d="M4 5l3 3-3 3" />
              <path d="M8.5 11.5H12" />
            </svg>
          </FilterPill>
          <FilterPill v-model="model" label="模型" :options="modelOpts">
            <svg viewBox="0 0 16 16">
              <rect x="4" y="4" width="8" height="8" rx="1.4" />
              <path d="M8 2.5v1.5M8 12v1.5M2.5 8h1.5M12 8h1.5" />
            </svg>
          </FilterPill>
          <FilterPill v-if="!isPublic && !hideProjects" v-model="project" label="项目" :options="projectOpts">
            <svg viewBox="0 0 16 16">
              <path d="M2.5 5.2V12a1.2 1.2 0 0 0 1.2 1.2h8.6A1.2 1.2 0 0 0 13.5 12V6.2A1.2 1.2 0 0 0 12.3 5H8L6.6 3.6H3.7A1.2 1.2 0 0 0 2.5 4.8V5.2z" />
            </svg>
          </FilterPill>
          <FilterPill v-if="!isPublic" v-model="host" label="终端" all-value="all" :options="hostOpts">
            <svg viewBox="0 0 16 16">
              <rect x="2.5" y="3" width="11" height="8" rx="1.2" />
              <path d="M6 13.2h4M8 11v2.2" />
            </svg>
          </FilterPill>
          <button
            v-if="hasActiveFilters"
            type="button"
            class="chip clear-btn"
            title="清除所有筛选条件"
            @click="clearFilters"
          >清除</button>
          <div v-if="!isPublic" ref="exportWrap" class="export-wrap">
            <button
              type="button"
              class="chip export-btn"
              :disabled="!displayedSnapshot"
              aria-haspopup="menu"
              :aria-expanded="exportOpen"
              @click="exportOpen = !exportOpen"
            >导出</button>
            <div v-if="exportOpen" class="export-menu" role="menu">
              <button type="button" role="menuitem" @click="doExport('series')">趋势明细 CSV</button>
              <button type="button" role="menuitem" @click="doExport('sessions')">会话列表 CSV</button>
              <button type="button" role="menuitem" @click="doExport('json')">完整快照 JSON</button>
            </div>
          </div>
        </div>
      </div>

      <KpiRow v-if="summary" :summary="summary" :prev-summary="prevSummary" :loading="loading" />

      <TrendChart
        :series="trend"
        :metric="metric"
        :range-label="rangeLabel"
        :reset-key="trendViewKey"
        :tz="displayTz"
        @drill-day="drillToDay"
      />

      <section class="grid">
        <Heatmap :cells="activity" :metric="metric" :tz="displayTz" />
        <CalendarHeatmap
          :days="calendarDays"
          :metric="metric"
          :tz="displayTz"
          @select-day="drillToDay"
        />
      </section>

      <section class="donuts">
        <RankedBarCard
          title="模型分布"
          :items="distributions.model"
          :metric="metric"
          :active-key="model"
          show-efficiency
          @select="toggleFilter('model', $event)"
        />
        <RankedBarCard
          v-if="!isPublic && !hideProjects"
          title="项目分布"
          :items="distributions.project"
          :metric="metric"
          :active-key="project"
          @select="toggleFilter('project', $event)"
        />
        <DonutCard
          title="工具分布"
          :items="distributions.source"
          :metric="metric"
          :active-key="source"
          @select="toggleFilter('source', $event)"
        />
        <DonutCard
          v-if="!isPublic"
          title="终端分布"
          :items="distributions.host"
          :metric="metric"
          :labels="hostLabels"
          :active-key="host === 'all' ? '' : host"
          @select="toggleFilter('host', $event)"
        />
      </section>

      <SessionList
        v-if="!isPublic"
        :sessions="sessions"
        :tz="displayTz"
        :host-labels="hostLabels"
        :show-host="host === 'all' && hosts.length > 1"
      />
    </template>

    <CursorAccountsPage v-else-if="page === 'cursor'" :tz="displayTz" />

    <SettingsPage
      v-else
      :hide-projects="hideProjects"
      :tz="displayTz"
      :hosts="hosts"
      @update:hide-projects="hideProjects = $event"
      @update:tz="displayTz = $event"
      @changed="refresh({ bypassCache: true })"
    />
  </div>
</template>
