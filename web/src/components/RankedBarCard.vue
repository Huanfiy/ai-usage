<script setup lang="ts">
import { computed, ref } from 'vue'
import type { BreakdownItem, ModelPrice } from '../api'
import { fmtPct, fmtPerMillion, fmtTokens, fmtUsd, type Metric } from '../format'

const props = withDefaults(
  defineProps<{
    title: string
    items: BreakdownItem[]
    metric: Metric
    activeKey?: string
    showEfficiency?: boolean
    labels?: Record<string, string>
  }>(),
  { activeKey: '', showEfficiency: false },
)

const emit = defineEmits<{ select: [string] }>()

const COLLAPSE_LIMIT = 8
const expanded = ref(false)
const hoveredKey = ref<string | null>(null)

const RATE_ROWS: Array<{
  key: 'input' | 'output' | 'cache_write' | 'cache_read' | 'reasoning'
  name: string
  color: string
}> = [
  { key: 'input', name: '输入', color: '#3b82f6' },
  { key: 'output', name: '输出', color: '#22c55e' },
  { key: 'cache_write', name: '缓存创建', color: '#f97316' },
  { key: 'cache_read', name: '缓存命中', color: '#a855f7' },
  { key: 'reasoning', name: '推理', color: '#e8b15a' },
]

function valueOf(it: BreakdownItem, m: Metric): number {
  return m === 'cost' ? Number(it.cost_usd) || 0 : Number(it.tokens) || 0
}

function labelOf(key: string): string {
  return props.labels?.[key] || key
}

function rateOf(p: ModelPrice, key: (typeof RATE_ROWS)[number]['key']): number | null {
  if (key === 'input') return p.input
  if (key === 'output') return p.output
  if (key === 'cache_read') return p.cache_read ?? p.input * 0.1
  if (key === 'cache_write') return p.cache_write ?? p.input * 1.25
  return p.reasoning ?? null
}

type RankedRow = {
  key: string
  label: string
  tokens: number
  cost: number
  value: number
  pct: number
  barPct: number
  effPerMillion: number | null
  cacheHitRate: number | null
  outputRatio: number | null
  pricing?: ModelPrice | null
}

const allRows = computed((): RankedRow[] => {
  const m = props.metric
  const sorted = [...props.items]
    .filter((i) => Number(i.tokens) > 0 || Number(i.cost_usd) > 0)
    .sort((a, b) => valueOf(b, m) - valueOf(a, m))
  const total = sorted.reduce((s, i) => s + valueOf(i, m), 0)
  const maxVal = sorted.length ? valueOf(sorted[0], m) : 0

  return sorted.map((it) => {
    const tokens = Number(it.tokens) || 0
    const cost = Number(it.cost_usd) || 0
    const value = valueOf(it, m)
    const input = Number(it.input) || 0
    const output = Number(it.output) || 0
    const cacheRead = Number(it.cache_read) || 0
    const cacheWrite = Number(it.cache_creation) || 0
    const denom = input + cacheRead + cacheWrite
    const effPerMillion = tokens > 0 && cost > 0 ? (cost / tokens) * 1_000_000 : null
    const cacheHitRate = it.cache_read != null && denom > 0 ? cacheRead / denom : null
    const outputRatio = it.output != null && tokens > 0 ? output / tokens : null
    return {
      key: it.key,
      label: labelOf(it.key),
      tokens,
      cost,
      value,
      pct: total > 0 ? value / total : 0,
      barPct: maxVal > 0 ? (value / maxVal) * 100 : 0,
      effPerMillion,
      cacheHitRate,
      outputRatio,
      pricing: it.pricing,
    }
  })
})

const visibleRows = computed(() =>
  expanded.value ? allRows.value : allRows.value.slice(0, COLLAPSE_LIMIT),
)

const hovered = computed(
  () => allRows.value.find((r) => r.key === hoveredKey.value) ?? null,
)

const hoveredRates = computed(() => {
  const p = hovered.value?.pricing
  if (!p) return []
  return RATE_ROWS.flatMap((row) => {
    const val = rateOf(p, row.key)
    return val == null ? [] : [{ ...row, value: val }]
  })
})

function fmtEffPrice(perM: number): string {
  if (perM >= 100) return `$${perM.toFixed(0)}/M`
  if (perM >= 1) return `$${perM.toFixed(2)}/M`
  return `$${perM.toFixed(3)}/M`
}

function isActive(key: string): boolean {
  return !!props.activeKey && props.activeKey.toLowerCase() === key.toLowerCase()
}

function onSelect(key: string) {
  emit('select', key)
}
</script>

<template>
  <div class="card rank-card" :class="{ 'is-hover': hoveredKey != null }">
    <div class="card-head">
      <div class="head-left">
        <h2>{{ title }}</h2>
        <span v-if="allRows.length" class="count-tag">{{ allRows.length }} 项</span>
      </div>
      <span class="click-hint">点击筛选</span>
    </div>

    <div v-if="visibleRows.length" class="rank-list" @mouseleave="hoveredKey = null">
      <div
        v-for="(row, idx) in visibleRows"
        :key="row.key"
        class="rank-row"
        :class="{
          active: isActive(row.key),
          dim: hoveredKey != null && hoveredKey !== row.key,
          cost: metric === 'cost',
          'tip-up': idx >= visibleRows.length - 2 && visibleRows.length > 3,
        }"
        role="button"
        tabindex="0"
        :aria-pressed="isActive(row.key)"
        @mouseenter="hoveredKey = row.key"
        @click="onSelect(row.key)"
        @keydown.enter.prevent="onSelect(row.key)"
        @keydown.space.prevent="onSelect(row.key)"
      >
        <div class="bar-bg" :style="{ width: row.barPct.toFixed(1) + '%' }" />
        <div class="row-content">
          <span class="row-name" :title="row.label">
            <i v-if="isActive(row.key)" class="active-dot" aria-hidden="true" />
            {{ row.label }}
          </span>
          <span
            v-if="showEfficiency && row.effPerMillion != null"
            class="row-eff"
            title="实际均价（总估算费用 ÷ 总 Token，含缓存折算）"
          >{{ fmtEffPrice(row.effPerMillion) }}</span>
          <span class="row-num" :class="{ primary: metric === 'tokens' }">
            {{ fmtTokens(row.tokens) }}
          </span>
          <span class="row-num" :class="{ primary: metric === 'cost', amber: metric === 'cost' }">
            {{ fmtUsd(row.cost) }}
          </span>
          <span class="row-pct">{{ fmtPct(row.pct) }}</span>
        </div>

        <div v-if="showEfficiency && hoveredKey === row.key" class="tip">
          <p class="tip-h">{{ row.label }}</p>
          <div class="tip-sum">
            <span>{{ fmtTokens(row.tokens) }}</span>
            <b>{{ fmtUsd(row.cost) }}</b>
            <em>{{ fmtPct(row.pct) }}</em>
          </div>
          <div
            v-if="row.effPerMillion != null || row.cacheHitRate != null || row.outputRatio != null"
            class="tip-eff"
          >
            <div v-if="row.effPerMillion != null" class="tip-eff-item">
              <span>有效均价</span><b>{{ fmtEffPrice(row.effPerMillion) }}</b>
            </div>
            <div v-if="row.cacheHitRate != null" class="tip-eff-item">
              <span>缓存命中</span><b>{{ fmtPct(row.cacheHitRate) }}</b>
            </div>
            <div v-if="row.outputRatio != null" class="tip-eff-item">
              <span>输出占比</span><b>{{ fmtPct(row.outputRatio) }}</b>
            </div>
          </div>
          <template v-if="hoveredRates.length">
            <p class="tip-k">模型定价 · 每百万 Token</p>
            <div v-for="rate in hoveredRates" :key="rate.key" class="tip-row">
              <i :style="{ background: rate.color }" />
              <span>{{ rate.name }}</span>
              <b>{{ fmtPerMillion(rate.value) }}</b>
            </div>
          </template>
          <p v-else class="tip-muted">无报价 · 已计入 Token、未计入费用</p>
        </div>
      </div>

      <button
        v-if="allRows.length > COLLAPSE_LIMIT"
        type="button"
        class="expand-btn"
        @click="expanded = !expanded"
      >
        {{ expanded ? '收起' : `展开全部 (${allRows.length})` }}
      </button>
    </div>
    <div v-else class="empty">无分布数据</div>
  </div>
</template>

<style scoped>
.rank-card {
  position: relative;
  z-index: 0;
  display: flex;
  flex-direction: column;
}
.rank-card.is-hover {
  z-index: 6;
}
.head-left {
  display: flex;
  align-items: baseline;
  gap: 8px;
}
.count-tag,
.click-hint {
  font-size: 11px;
  color: var(--muted);
}
.rank-list {
  display: flex;
  flex-direction: column;
  gap: 5px;
}
.rank-row {
  position: relative;
  border-radius: 8px;
  border: 1px solid transparent;
  background: rgba(24, 30, 39, 0.55);
  cursor: pointer;
  transition: opacity 0.12s ease, border-color 0.12s ease, background 0.12s ease;
}
.rank-row:hover {
  border-color: #364558;
  background: rgba(28, 36, 48, 0.9);
  z-index: 2;
}
.rank-row.dim {
  opacity: 0.45;
}
.rank-row.active {
  border-color: var(--mint);
  background: rgba(26, 79, 66, 0.25);
  opacity: 1;
}
.rank-row.active.cost {
  border-color: var(--amber);
  background: rgba(232, 177, 90, 0.12);
}
.bar-bg {
  position: absolute;
  inset: 0 auto 0 0;
  border-radius: 7px;
  background: rgba(62, 224, 179, 0.13);
  pointer-events: none;
  transition: width 0.2s ease-out;
}
.rank-row.cost .bar-bg {
  background: rgba(232, 177, 90, 0.14);
}
.row-content {
  position: relative;
  z-index: 1;
  display: grid;
  grid-template-columns: minmax(0, 1fr) auto auto auto auto;
  align-items: center;
  gap: 8px;
  padding: 6px 10px;
  font-size: 12px;
}
.row-name {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--text);
}
.active-dot {
  width: 6px;
  height: 6px;
  flex: 0 0 6px;
  border-radius: 99px;
  background: var(--mint);
}
.rank-row.cost .active-dot {
  background: var(--amber);
}
.row-eff {
  font-size: 10px;
  color: var(--muted);
  background: rgba(11, 14, 18, 0.55);
  border: 1px solid rgba(139, 151, 168, 0.18);
  border-radius: 999px;
  padding: 1px 6px;
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
}
.row-num {
  font-variant-numeric: tabular-nums;
  color: var(--muted);
  text-align: right;
  white-space: nowrap;
  min-width: 52px;
}
.row-num.primary {
  color: var(--text);
  font-weight: 600;
}
.row-num.primary.amber {
  color: var(--amber);
}
.row-pct {
  font-variant-numeric: tabular-nums;
  color: var(--muted);
  text-align: right;
  min-width: 40px;
  font-size: 11px;
}
.expand-btn {
  margin-top: 4px;
  align-self: center;
  border: 1px solid var(--line);
  background: transparent;
  color: var(--muted);
  font-size: 11px;
  padding: 3px 12px;
  border-radius: 999px;
}
.expand-btn:hover {
  color: var(--text);
  border-color: #3d4b5e;
  background: #1c2430;
}
.tip {
  position: absolute;
  left: 10px;
  top: calc(100% + 6px);
  z-index: 8;
  min-width: 224px;
  max-width: 290px;
  pointer-events: none;
  background: rgba(11, 14, 18, 0.96);
  border: 1px solid var(--line);
  border-radius: 10px;
  padding: 10px 12px;
  box-shadow: var(--shadow);
  backdrop-filter: blur(8px);
  font-size: 12px;
}
.rank-row.tip-up .tip {
  top: auto;
  bottom: calc(100% + 6px);
}
.tip-h {
  margin: 0;
  font-weight: 600;
  color: var(--text);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.tip-sum {
  display: flex;
  align-items: baseline;
  gap: 8px;
  margin-top: 4px;
  font-variant-numeric: tabular-nums;
  color: var(--text);
}
.tip-sum b {
  color: var(--amber);
  font-weight: 600;
}
.tip-sum em {
  font-style: normal;
  color: var(--muted);
  margin-left: auto;
}
.tip-eff {
  display: grid;
  grid-template-columns: repeat(3, 1fr);
  gap: 6px;
  margin-top: 8px;
  padding-top: 8px;
  border-top: 1px solid var(--line);
}
.tip-eff-item {
  display: flex;
  flex-direction: column;
  gap: 2px;
}
.tip-eff-item span {
  font-size: 10px;
  color: var(--muted);
}
.tip-eff-item b {
  font-size: 11px;
  font-weight: 600;
  color: var(--text);
  font-variant-numeric: tabular-nums;
}
.tip-k {
  margin: 8px 0 4px;
  font-size: 10px;
  letter-spacing: 0.04em;
  color: var(--muted);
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
.tip-muted {
  margin: 8px 0 0;
  color: var(--muted);
  font-size: 11px;
}
</style>
