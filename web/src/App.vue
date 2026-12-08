<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from 'vue'
import {
  api,
  type ActivityCell,
  type BreakdownItem,
  type Distributions,
  type HostRow,
  type UsageSeries,
  type SessionRow,
  type Summary,
} from './api'
import CursorAccountsPage from './components/CursorAccountsPage.vue'
import DonutCard from './components/DonutCard.vue'
import FilterPill from './components/FilterPill.vue'
import Heatmap from './components/Heatmap.vue'
import KpiRow from './components/KpiRow.vue'
import SessionList from './components/SessionList.vue'
import SettingsPage from './components/SettingsPage.vue'
import TimeRangeBar from './components/TimeRangeBar.vue'
import TrendChart from './components/TrendChart.vue'
import { TZ_KEY, normalizeDisplayTz, tzOffsetMinutes, type DisplayTz } from './format'
import {
  liveRange,
  loadStoredRange,
  presetLabel,
  reanchorRange,
  saveStoredRange,
  type AppliedRange,
} from './timeRange'

type Page = 'dash' | 'cursor' | 'settings'
const POLL_MS = 15_000

const HIDE_KEY = 'ai-usage.hideProjects'

function pageFromPath(path = location.pathname): Page {
  const p = path.replace(/\/+$/, '')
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

const page = ref<Page>(pageFromPath())
const host = ref('all')
const source = ref('')
const model = ref('')
const project = ref('')
const hideProjects = ref(readHide())
const displayTz = ref<DisplayTz>(readTz())
const tzOffset = computed(() => tzOffsetMinutes(displayTz.value))
const err = ref('')
const loading = ref(false)

const applied = ref<AppliedRange>(loadStoredRange(new Date(), tzOffset.value))

const summary = ref<Summary | null>(null)
const trend = ref<UsageSeries | null>(null)
const distributions = ref<Distributions>({ host: [], source: [], model: [], project: [] })
const activity = ref<ActivityCell[]>([])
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
const trendViewKey = computed(() => JSON.stringify([
  applied.value, host.value, source.value, model.value, project.value, hideProjects.value,
]))

const query = computed(() => {
  const range = liveRange(applied.value, new Date(), tzOffset.value)
  return {
    from: range.from.toISOString(),
    to: range.to.toISOString(),
    host: host.value === 'all' ? undefined : host.value,
    source: source.value || undefined,
    model: model.value || undefined,
    project: hideProjects.value ? undefined : project.value || undefined,
    hide_projects: hideProjects.value,
  }
})

const sourceOpts = computed(() => options.value.sources.map((s) => ({ value: s, label: s })))
const modelOpts = computed(() => options.value.models.map((m) => ({ value: m, label: m })))
const projectOpts = computed(() => options.value.projects.map((p) => ({ value: p, label: p })))
const hostOpts = computed(() =>
  hosts.value.map((h) => ({ value: h.host_id, label: hostLabel(h.host_id, h.hostname) })),
)

function asList(v: BreakdownItem[] | undefined): BreakdownItem[] {
  return Array.isArray(v) ? v : []
}

let refreshSeq = 0
let inFlight = false

async function refresh(opts?: { silent?: boolean }) {
  const silent = opts?.silent === true
  if (silent && inFlight) return
  const my = ++refreshSeq
  inFlight = true
  if (!silent) {
    loading.value = true
    err.value = ''
  }
  try {
    const q = query.value
    const [s, ser, dist, act, sess, hs, fo] = await Promise.all([
      api.summary(q),
      api.series(q),
      api.distributions(q),
      api.activity(q),
      api.sessions(q),
      api.hosts(),
      api.filters(q),
    ])
    if (my !== refreshSeq) return
    summary.value = s
    trend.value = ser
    distributions.value = {
      host: asList(dist.host),
      source: asList(dist.source),
      model: asList(dist.model),
      project: asList(dist.project),
    }
    activity.value = act.cells ?? []
    sessions.value = sess.items
    hosts.value = hs.items
    if (host.value !== 'all' && !hosts.value.some((h) => h.host_id === host.value)) {
      host.value = 'all'
    }
    options.value = fo
    err.value = ''
  } catch (e) {
    if (my !== refreshSeq) return
    err.value = e instanceof Error ? e.message : String(e)
  } finally {
    if (my === refreshSeq) {
      inFlight = false
      loading.value = false
    }
  }
}

function poll() {
  if (page.value !== 'dash' || document.hidden) return
  void refresh({ silent: true })
}

function onVisibility() {
  if (!document.hidden) poll()
}

function onRangeApply(r: AppliedRange) {
  applied.value = r
  saveStoredRange(r, tzOffset.value)
}

function go(next: Page) {
  const path = next === 'settings' ? '/settings' : next === 'cursor' ? '/cursor' : '/'
  if (location.pathname !== path) history.pushState({}, '', path)
  page.value = next
}

function onPop() {
  page.value = pageFromPath()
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

watch(hideProjects, (v) => {
  try {
    localStorage.setItem(HIDE_KEY, v ? '1' : '0')
  } catch {
    /* ignore quota */
  }
  if (v) project.value = ''
})

watch([applied, host, source, model, project, hideProjects], () => {
  void refresh()
})
watch(page, (p) => {
  if (p === 'dash') poll()
})

let pollTimer: ReturnType<typeof setInterval> | undefined

onMounted(() => {
  window.addEventListener('popstate', onPop)
  document.addEventListener('visibilitychange', onVisibility)
  pollTimer = setInterval(poll, POLL_MS)
  void refresh()
})
onUnmounted(() => {
  window.removeEventListener('popstate', onPop)
  document.removeEventListener('visibilitychange', onVisibility)
  if (pollTimer !== undefined) clearInterval(pollTimer)
})

const hostLabels = computed(() => {
  const m: Record<string, string> = {}
  for (const h of hosts.value) m[h.host_id] = hostLabel(h.host_id, h.hostname)
  return m
})

function hostLabel(hostId: string, hostname: string): string {
  if (hostId.startsWith('acct:')) return `账号 · ${hostname}`
  return hostname
}
</script>

<template>
  <div class="app">
    <header class="top">
      <div class="brand">
        <h1>AI <span>Usage</span></h1>
        <p>本地解析 · 多主机聚合 · 费用为估算非账单</p>
      </div>
      <nav class="nav" aria-label="页面">
        <a href="/" :class="{ active: page === 'dash' }" @click.prevent="go('dash')">看板</a>
        <a href="/cursor" :class="{ active: page === 'cursor' }" @click.prevent="go('cursor')">Cursor</a>
        <a href="/settings" :class="{ active: page === 'settings' }" @click.prevent="go('settings')">设置</a>
      </nav>
    </header>

    <p v-if="err" class="err">{{ err }}</p>

    <template v-if="page === 'dash'">
      <div class="toolbar">
        <TimeRangeBar :applied="applied" :offset-min="tzOffset" @apply="onRangeApply" />
        <div class="filter-pills">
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
          <FilterPill v-if="!hideProjects" v-model="project" label="项目" :options="projectOpts">
            <svg viewBox="0 0 16 16">
              <path d="M2.5 5.2V12a1.2 1.2 0 0 0 1.2 1.2h8.6A1.2 1.2 0 0 0 13.5 12V6.2A1.2 1.2 0 0 0 12.3 5H8L6.6 3.6H3.7A1.2 1.2 0 0 0 2.5 4.8V5.2z" />
            </svg>
          </FilterPill>
          <FilterPill v-model="host" label="终端" all-value="all" :options="hostOpts">
            <svg viewBox="0 0 16 16">
              <rect x="2.5" y="3" width="11" height="8" rx="1.2" />
              <path d="M6 13.2h4M8 11v2.2" />
            </svg>
          </FilterPill>
        </div>
      </div>

      <KpiRow v-if="summary" :summary="summary" :loading="loading" />
      <section class="grid">
        <TrendChart :series="trend" :range-label="rangeLabel" :reset-key="trendViewKey" :tz="displayTz" />
        <Heatmap :cells="activity" :tz="displayTz" />
      </section>
      <section class="donuts">
        <DonutCard title="终端分布" :items="distributions.host" :labels="hostLabels" />
        <DonutCard title="工具分布" :items="distributions.source" />
        <DonutCard title="模型分布" :items="distributions.model" show-pricing />
        <DonutCard title="项目分布" :items="distributions.project" />
      </section>
      <SessionList :sessions="sessions" :tz="displayTz" />
    </template>

    <CursorAccountsPage v-else-if="page === 'cursor'" :tz="displayTz" />

    <SettingsPage
      v-else
      :hide-projects="hideProjects"
      :tz="displayTz"
      :hosts="hosts"
      @update:hide-projects="hideProjects = $event"
      @update:tz="displayTz = $event"
      @changed="refresh"
    />
  </div>
</template>
