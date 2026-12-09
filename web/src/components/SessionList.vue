<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import type { SessionRow, TokenTotals } from '../api'
import { fmtDur, fmtSessionSpan, fmtTokens, type DisplayTz } from '../format'

type SortKey = 'time' | 'duration' | 'active' | 'messages' | 'tokens'

const props = defineProps<{
  sessions: SessionRow[]
  tz?: DisplayTz
  hostLabels?: Record<string, string>
  showHost?: boolean
}>()

const PAGE_SIZES = [10, 20, 50]
const pageSize = ref(10)
const page = ref(1)
const search = ref('')
const sortKey = ref<SortKey>('time')
const sortDir = ref<'desc' | 'asc'>('desc')
const tokenTip = ref<string | null>(null)
const colTip = ref<string | null>(null)

const PARTS: { key: keyof TokenTotals; name: string; color: string }[] = [
  { key: 'input', name: '入', color: '#3b82f6' },
  { key: 'output', name: '出', color: '#22c55e' },
  { key: 'cache_read', name: '读', color: '#a855f7' },
  { key: 'cache_creation', name: '创建', color: '#f97316' },
  { key: 'reasoning', name: '推理', color: '#e8b15a' },
]

const COL_TIPS: {
  key: SortKey
  label: string
  title: string
  body: string
  end?: boolean
  parts?: boolean
}[] = [
  {
    key: 'duration',
    label: '时长',
    title: '时长',
    body: '首条到末条消息的墙钟跨度。中间空闲也算进去，所以通常长于活跃。',
  },
  {
    key: 'active',
    label: '活跃',
    title: '活跃',
    body: '各轮用户消息之后，模型实际在出回复的时间合计。等人下一条不算。',
  },
  {
    key: 'messages',
    label: '消息',
    title: '消息',
    body: '用户消息 / 全部消息。左边是用户轮次，右边含助手与其它角色事件。',
    end: true,
  },
  {
    key: 'tokens',
    label: 'Token',
    title: 'Token',
    body: '本会话五项合计。单元格可再悬停看数量。Codex / Grok 子会话、Pi / Agy 派生会话或排除来源的会话可能为 0。',
    end: true,
    parts: true,
  },
]

function hostName(id: string): string {
  return props.hostLabels?.[id] || id
}

const hasMultipleHosts = computed(() => {
  if (props.showHost) return true
  const ids = new Set(props.sessions.map((s) => s.host_id))
  return ids.size > 1
})

function toggleSort(key: SortKey) {
  if (sortKey.value === key) {
    sortDir.value = sortDir.value === 'desc' ? 'asc' : 'desc'
  } else {
    sortKey.value = key
    sortDir.value = 'desc'
  }
  page.value = 1
}

function sortArrow(key: SortKey): string {
  if (sortKey.value !== key) return ''
  return sortDir.value === 'desc' ? ' ↓' : ' ↑'
}

const filteredAndSorted = computed(() => {
  const q = search.value.trim().toLowerCase()
  let list = props.sessions
  if (q) {
    list = list.filter(
      (s) =>
        s.project.toLowerCase().includes(q) ||
        s.source.toLowerCase().includes(q) ||
        hostName(s.host_id).toLowerCase().includes(q),
    )
  }
  const key = sortKey.value
  const mul = sortDir.value === 'desc' ? -1 : 1
  return [...list].sort((a, b) => {
    let diff = 0
    if (key === 'time') {
      diff = a.last_message_at.localeCompare(b.last_message_at)
    } else if (key === 'duration') {
      diff = a.duration_seconds - b.duration_seconds
    } else if (key === 'active') {
      diff = a.active_seconds - b.active_seconds
    } else if (key === 'messages') {
      diff = a.message_count - b.message_count
    } else if (key === 'tokens') {
      diff = (a.tokens?.total ?? 0) - (b.tokens?.total ?? 0)
    }
    return diff * mul
  })
})

const total = computed(() => filteredAndSorted.value.length)
const totalPages = computed(() => Math.max(1, Math.ceil(total.value / pageSize.value)))

const pageItems = computed(() => {
  const start = (page.value - 1) * pageSize.value
  return filteredAndSorted.value.slice(start, start + pageSize.value)
})

const fromN = computed(() => (total.value === 0 ? 0 : (page.value - 1) * pageSize.value + 1))
const toN = computed(() => Math.min(total.value, page.value * pageSize.value))

const pageNums = computed(() => {
  const t = totalPages.value
  const cur = page.value
  if (t <= 7) return Array.from({ length: t }, (_, i) => i + 1)
  let start = Math.max(1, cur - 3)
  let end = Math.min(t, start + 6)
  start = Math.max(1, end - 6)
  return Array.from({ length: end - start + 1 }, (_, i) => start + i)
})

watch([pageSize, search], () => {
  page.value = 1
})

watch(
  () => props.sessions,
  () => {
    if (page.value > totalPages.value) page.value = totalPages.value
  },
)

function goto(p: number) {
  page.value = Math.min(totalPages.value, Math.max(1, p))
}

function sessionKey(s: SessionRow): string {
  return s.host_id + s.session_hash
}

function tokenParts(s: SessionRow) {
  const t = s.tokens
  if (!t) return []
  return PARTS.map((p) => ({ ...p, value: t[p.key] ?? 0 }))
}

function tipBelow(s: SessionRow): boolean {
  return pageItems.value.findIndex((x) => sessionKey(x) === sessionKey(s)) < 2
}
</script>

<template>
  <section class="card" :class="{ 'has-tip': tokenTip || colTip }">
    <div class="card-head">
      <div class="head-left">
        <h2>会话列表</h2>
        <span v-if="sessions.length >= 200" class="cap-note" title="为保证响应速度，最多返回最近 200 条会话">
          最近 200 条
        </span>
      </div>
      <div class="head-tools">
        <input
          v-model="search"
          type="text"
          class="search-input"
          placeholder="搜索项目 / 工具 / 终端…"
          aria-label="搜索会话"
        />
        <label class="page-size">
          每页
          <select v-model.number="pageSize">
            <option v-for="n in PAGE_SIZES" :key="n" :value="n">{{ n }}</option>
          </select>
        </label>
      </div>
    </div>

    <div class="table-wrap">
      <table v-if="pageItems.length">
        <thead>
          <tr>
            <th v-if="hasMultipleHosts">终端</th>
            <th>工具</th>
            <th>项目</th>
            <th>
              <button
                type="button"
                class="sort-btn"
                :class="{ active: sortKey === 'time' }"
                @click="toggleSort('time')"
              >时间{{ sortArrow('time') }}</button>
            </th>
            <th v-for="c in COL_TIPS" :key="c.key">
              <span
                class="col-label"
                @mouseenter="colTip = c.key"
                @mouseleave="colTip = null"
              >
                <button
                  type="button"
                  class="sort-btn"
                  :class="{ active: sortKey === c.key }"
                  @click="toggleSort(c.key)"
                >{{ c.label }}{{ sortArrow(c.key) }}</button>
                <div v-if="colTip === c.key" class="tip below col" :class="{ end: c.end }">
                  <p class="tip-h">{{ c.title }}</p>
                  <p class="tip-p">{{ c.body }}</p>
                  <template v-if="c.parts">
                    <div v-for="p in PARTS" :key="p.key" class="tip-row">
                      <i :style="{ background: p.color }" />
                      <span>{{ p.name }}</span>
                    </div>
                  </template>
                </div>
              </span>
            </th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="s in pageItems" :key="sessionKey(s)">
            <td v-if="hasMultipleHosts" class="host-col" :title="hostName(s.host_id)">
              {{ hostName(s.host_id) }}
            </td>
            <td class="mono">{{ s.source }}</td>
            <td>{{ s.project }}</td>
            <td class="mono time">{{ fmtSessionSpan(s.first_message_at, s.last_message_at, tz) }}</td>
            <td>{{ fmtDur(s.duration_seconds) }}</td>
            <td>{{ fmtDur(s.active_seconds) }}</td>
            <td>{{ s.user_message_count }} / {{ s.message_count }}</td>
            <td
              class="token-cell"
              @mouseenter="tokenTip = sessionKey(s)"
              @mouseleave="tokenTip = null"
            >
              {{ fmtTokens(s.tokens?.total ?? 0) }}
              <div v-if="tokenTip === sessionKey(s)" class="tip" :class="{ below: tipBelow(s) }">
                <p class="tip-h">Token {{ fmtTokens(s.tokens?.total ?? 0) }}</p>
                <div v-for="p in tokenParts(s)" :key="p.key" class="tip-row">
                  <i :style="{ background: p.color }" />
                  <span>{{ p.name }}</span>
                  <b>{{ fmtTokens(p.value) }}</b>
                </div>
              </div>
            </td>
          </tr>
        </tbody>
      </table>
      <div v-else class="empty">{{ search ? '没有匹配的会话' : '窗口内没有会话' }}</div>
    </div>

    <div v-if="total" class="pager">
      <span class="pager-meta">第 {{ fromN }}–{{ toN }} 条，共 {{ total }} 条</span>
      <div class="pager-btns">
        <button type="button" :disabled="page <= 1" @click="goto(page - 1)">上一页</button>
        <button
          v-for="n in pageNums"
          :key="n"
          type="button"
          :class="{ active: n === page }"
          @click="goto(n)"
        >
          {{ n }}
        </button>
        <button type="button" :disabled="page >= totalPages" @click="goto(page + 1)">下一页</button>
      </div>
    </div>
  </section>
</template>

<style scoped>
.card {
  position: relative;
  z-index: 0;
}
.card.has-tip {
  z-index: 5;
}
.head-left {
  display: flex;
  align-items: baseline;
  gap: 8px;
}
.cap-note {
  font-size: 11px;
  color: var(--muted);
}
.head-tools {
  display: flex;
  align-items: center;
  gap: 10px;
  flex-wrap: wrap;
}
.search-input {
  width: 190px;
  padding: 5px 10px;
  font-size: 12px;
  border-radius: 8px;
}
.table-wrap {
  overflow-x: auto;
}
.host-col {
  max-width: 130px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--muted);
}
.time {
  white-space: nowrap;
}
.token-cell {
  position: relative;
  cursor: default;
}
.sort-btn {
  background: transparent;
  border: none;
  padding: 0;
  color: inherit;
  font-weight: inherit;
  font-size: inherit;
  white-space: nowrap;
}
.sort-btn:hover {
  color: var(--text);
}
.sort-btn.active {
  color: var(--mint);
}
.col-label {
  position: relative;
  display: inline-block;
  border-bottom: 1px dashed color-mix(in srgb, var(--muted) 50%, transparent);
}
.tip.below {
  bottom: auto;
  top: calc(100% + 6px);
}
.tip.col {
  min-width: 196px;
  max-width: 240px;
}
.tip.col:not(.end) {
  left: 0;
  right: auto;
}
.tip {
  position: absolute;
  right: 0;
  bottom: calc(100% + 6px);
  z-index: 4;
  min-width: 148px;
  pointer-events: none;
  background: rgba(11, 14, 18, 0.94);
  border: 1px solid var(--line);
  border-radius: 10px;
  padding: 10px 12px;
  box-shadow: var(--shadow);
  backdrop-filter: blur(8px);
  font-size: 12px;
}
.tip-h {
  margin: 0 0 6px;
  font-weight: 600;
  color: var(--text);
}
.tip-p {
  margin: 0;
  color: var(--muted);
  line-height: 1.5;
  font-weight: 400;
}
.tip-p + .tip-row {
  margin-top: 8px;
}
.tip-row {
  display: grid;
  grid-template-columns: 8px 1fr auto;
  gap: 6px;
  align-items: center;
  margin-top: 3px;
  font-variant-numeric: tabular-nums;
  color: var(--muted);
}
.tip-row i {
  width: 8px;
  height: 8px;
  border-radius: 99px;
}
.tip-row b {
  font-weight: 600;
  color: var(--text);
}
</style>
