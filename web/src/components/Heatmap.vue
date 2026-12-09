<script setup lang="ts">
import { computed, ref } from 'vue'
import type { ActivityCell } from '../api'
import {
  fmtMetric,
  fmtTokens,
  fmtUsd,
  shiftActivityGrid,
  type DisplayTz,
  type Metric,
} from '../format'

const props = withDefaults(
  defineProps<{ cells: ActivityCell[]; tz?: DisplayTz; metric?: Metric }>(),
  { metric: 'tokens' },
)

const DAYS = ['日', '一', '二', '三', '四', '五', '六']

const COL_EMPTY = { r: 24, g: 30, b: 39 }
const COL_MINT = { r: 62, g: 224, b: 179 }
const COL_AMBER = { r: 232, g: 177, b: 90 }

function hex(c: number): string {
  return Math.round(c).toString(16).padStart(2, '0')
}

function mix(
  from: { r: number; g: number; b: number },
  to: { r: number; g: number; b: number },
  t: number,
): string {
  const u = Math.min(1, Math.max(0, t))
  const r = from.r + (to.r - from.r) * u
  const g = from.g + (to.g - from.g) * u
  const b = from.b + (to.b - from.b) * u
  return `#${hex(r)}${hex(g)}${hex(b)}`
}

const layout = {
  padL: 22,
  padT: 16,
  padR: 8,
  padB: 8,
  cell: 14,
  gap: 3,
}

const step = layout.cell + layout.gap
const svgW = layout.padL + 24 * step - layout.gap + layout.padR
const svgH = layout.padT + 7 * step - layout.gap + layout.padB

const tokenGrid = computed(() => shiftActivityGrid(props.cells, props.tz, 'tokens'))
const costGrid = computed(() => shiftActivityGrid(props.cells, props.tz, 'cost'))
const activeGrid = computed(() => (props.metric === 'cost' ? costGrid.value : tokenGrid.value))

// Adaptive upper bound using P95 of non-zero cells so single spikes don't wash out normal hours.
const scaleMax = computed(() => {
  const vals: number[] = []
  for (const row of activeGrid.value) {
    for (const v of row) {
      if (v > 0) vals.push(v)
    }
  }
  if (!vals.length) return 0
  vals.sort((a, b) => a - b)
  const p95 = vals[Math.min(vals.length - 1, Math.floor(vals.length * 0.95))]
  return Math.max(p95, vals[vals.length - 1] * 0.65)
})

const peakColor = computed(() => (props.metric === 'cost' ? COL_AMBER : COL_MINT))

function cellFill(v: number): string {
  const hi = scaleMax.value
  if (v <= 0 || hi <= 0) return mix(COL_EMPTY, COL_EMPTY, 0)
  // Power curve (sqrt) gives much better visual differentiation across low/mid/high activity.
  const norm = Math.min(1, Math.sqrt(v / hi))
  const u = 0.2 + 0.8 * norm
  return mix(COL_EMPTY, peakColor.value, u)
}

const scaleTicks = computed(() => {
  const hi = scaleMax.value
  if (hi <= 0) return ['0', '—']
  return [
    '0',
    fmtMetric(props.metric, hi * 0.25),
    fmtMetric(props.metric, hi * 0.5),
    fmtMetric(props.metric, hi),
  ]
})

const scaleCss = computed(() => {
  const to = peakColor.value
  const stops = Array.from({ length: 12 }, (_, i) => {
    const t = i / 11
    const c = i === 0 ? mix(COL_EMPTY, COL_EMPTY, 0) : mix(COL_EMPTY, to, 0.2 + 0.8 * t)
    return `${c} ${(t * 100).toFixed(1)}%`
  })
  return `linear-gradient(90deg, ${stops.join(', ')})`
})

const hourLabels = [0, 6, 12, 18]
const footPad = {
  marginLeft: `${(layout.padL / svgW) * 100}%`,
  marginRight: `${(layout.padR / svgW) * 100}%`,
}

const hover = ref<{ di: number; hi: number; tokens: number; cost: number } | null>(null)
const tipPos = ref({ x: 0, y: 0 })

function hourLabel(h: number): string {
  return String(h).padStart(2, '0') + ':00'
}

function onMove(ev: MouseEvent) {
  const svg = ev.currentTarget as SVGSVGElement
  const rect = svg.getBoundingClientRect()
  const x = ((ev.clientX - rect.left) / rect.width) * svgW
  const y = ((ev.clientY - rect.top) / rect.height) * svgH
  const hi = Math.floor((x - layout.padL) / step)
  const di = Math.floor((y - layout.padT) / step)
  if (hi < 0 || hi > 23 || di < 0 || di > 6) {
    hover.value = null
    return
  }
  const localX = x - layout.padL - hi * step
  const localY = y - layout.padT - di * step
  if (localX > layout.cell || localY > layout.cell) {
    hover.value = null
    return
  }
  hover.value = {
    di,
    hi,
    tokens: tokenGrid.value[di][hi],
    cost: costGrid.value[di][hi],
  }
  const sx = rect.width / svgW
  const sy = rect.height / svgH
  tipPos.value = {
    x: (layout.padL + hi * step + layout.cell / 2) * sx,
    y: (layout.padT + di * step) * sy,
  }
}
</script>

<template>
  <div class="card heat-card" :class="{ 'is-hover': hover }">
    <div class="card-head">
      <h2>分时活跃</h2>
      <span class="heat-metric">
        {{ metric === 'cost' ? '费用' : 'Token' }} · {{ tz ?? 'CST' }} · 自适应色阶
      </span>
    </div>
    <div class="heat-body">
      <svg
        class="heat"
        :viewBox="`0 0 ${svgW} ${svgH}`"
        role="img"
        aria-label="7×24 分时热力图"
        @mousemove="onMove"
        @mouseleave="hover = null"
      >
        <text
          v-for="h in hourLabels"
          :key="'h' + h"
          class="axis"
          :x="layout.padL + h * step + layout.cell / 2"
          :y="12"
          text-anchor="middle"
        >
          {{ h }}
        </text>
        <text
          v-for="(d, di) in DAYS"
          :key="'d' + di"
          class="axis"
          :x="layout.padL - 6"
          :y="layout.padT + di * step + layout.cell * 0.78"
          text-anchor="end"
        >
          {{ d }}
        </text>
        <g v-for="(row, di) in activeGrid" :key="'r' + di">
          <rect
            v-for="(v, hi) in row"
            :key="di + '-' + hi"
            :x="layout.padL + hi * step"
            :y="layout.padT + di * step"
            :width="layout.cell"
            :height="layout.cell"
            rx="2"
            :fill="cellFill(v)"
            :class="{ on: hover?.di === di && hover?.hi === hi }"
          />
        </g>
      </svg>
      <div class="heat-foot" :style="footPad">
        <div class="heat-scale-col">
          <span class="heat-scale" :style="{ background: scaleCss }" aria-hidden="true" />
          <div class="heat-ticks">
            <span v-for="(tick, idx) in scaleTicks" :key="idx">{{ tick }}</span>
          </div>
        </div>
      </div>
      <div v-if="hover" class="tip" :style="{ left: tipPos.x + 'px', top: tipPos.y + 'px' }">
        <p class="tip-h">周{{ DAYS[hover.di] }} {{ hourLabel(hover.hi) }}</p>
        <div class="tip-row">Token <b>{{ fmtTokens(hover.tokens) }}</b></div>
        <div class="tip-row">费用 <b>{{ fmtUsd(hover.cost) }}</b></div>
      </div>
    </div>
  </div>
</template>

<style scoped>
.heat-card {
  min-width: 0;
  position: relative;
  z-index: 0;
  display: flex;
  flex-direction: column;
}
.heat-card.is-hover {
  z-index: 5;
}
.heat-body {
  position: relative;
  margin-top: auto;
  margin-bottom: auto;
}
.heat {
  width: 100%;
  height: auto;
  display: block;
}
.heat rect.on {
  stroke: rgba(231, 237, 245, 0.7);
  stroke-width: 1;
}
.axis {
  fill: var(--muted);
  font-size: 9px;
}
.heat-metric {
  font-size: 11px;
  color: var(--muted);
  letter-spacing: 0.02em;
}
.heat-foot {
  display: flex;
  align-items: flex-end;
  gap: 12px;
  margin-top: 8px;
  min-width: 0;
}
.heat-scale-col {
  flex: 1;
  min-width: 0;
}
.heat-scale {
  display: block;
  width: 100%;
  height: 7px;
  border-radius: 99px;
}
.heat-ticks {
  display: flex;
  justify-content: space-between;
  margin-top: 4px;
  font-size: 10px;
  color: var(--muted);
  font-variant-numeric: tabular-nums;
}
.tip {
  position: absolute;
  z-index: 6;
  transform: translate(-50%, calc(-100% - 8px));
  pointer-events: none;
  white-space: nowrap;
  background: rgba(11, 14, 18, 0.94);
  border: 1px solid var(--line);
  border-radius: 10px;
  padding: 8px 12px;
  box-shadow: var(--shadow);
  backdrop-filter: blur(8px);
  font-size: 12px;
}
.tip-h {
  margin: 0 0 4px;
  font-weight: 600;
  color: var(--text);
}
.tip-row {
  display: flex;
  justify-content: space-between;
  gap: 12px;
  color: var(--muted);
  font-variant-numeric: tabular-nums;
  margin-top: 2px;
}
.tip-row b {
  color: var(--text);
  font-weight: 600;
}
</style>
