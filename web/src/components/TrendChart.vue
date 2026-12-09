<script setup lang="ts">
import { computed, ref, useId, watch } from 'vue'
import type { UsageSeries } from '../api'
import {
  fmtAxisTokens,
  fmtAxisUsd,
  fmtInt,
  fmtTime,
  fmtTimeTick,
  fmtTokens,
  fmtUsd,
  tzOffsetMinutes,
  type DisplayTz,
  type Metric,
} from '../format'
import { toYmd } from '../timeRange'
import {
  binWindow,
  fitTimeWindow,
  intervalLabel,
  panTimeWindow,
  smoothLine,
  tooltipPosition,
  timeX,
  visibleCurveMax,
  wheelZoomFactor,
  zoomTimeWindow,
  type ChartPoint,
  type TimeWindow,
} from '../trend'

type ChartMode = 'tokens' | 'cost' | 'stack'

const props = defineProps<{
  series: UsageSeries | null
  metric?: Metric
  rangeLabel?: string
  resetKey?: string
  tz?: DisplayTz
}>()

const emit = defineEmits<{ drillDay: [string] }>()

const COL = {
  tokens: '#3ee0b3',
  cost: '#e8b15a',
  input: '#3b82f6',
  output: '#22c55e',
  cache_read: '#a855f7',
  cache_creation: '#f97316',
  other: '#e8b15a',
}

const STACK_PARTS = [
  { key: 'cache_read', name: '缓存读', color: COL.cache_read },
  { key: 'input', name: '输入', color: COL.input },
  { key: 'cache_creation', name: '缓存写', color: COL.cache_creation },
  { key: 'output', name: '输出', color: COL.output },
  { key: 'other', name: '推理', color: COL.other },
] as const

const mode = ref<ChartMode>(props.metric === 'cost' ? 'cost' : 'tokens')
watch(
  () => props.metric,
  (m) => {
    if (!m) return
    if (mode.value !== 'stack') mode.value = m
  },
)

const chartId = `trend-${useId()}`
const svgRef = ref<SVGSVGElement | null>(null)
const bodyRef = ref<HTMLDivElement | null>(null)
const tooltipRef = ref<HTMLDivElement | null>(null)
const bodySize = ref({ width: 0, height: 0 })
const tooltipSize = ref({ width: 256, height: 112 })
const hoverTime = ref<number | null>(null)
const pointer = ref<ChartPoint | null>(null)
const zoomWindow = ref<TimeWindow | null>(null)
const drag = ref<{ pointerId: number; x: number; window: TimeWindow; moved: boolean } | null>(null)

const isDaily = computed(() => (props.series?.interval_seconds ?? 0) >= 86400)
const useBars = computed(() => isDaily.value || mode.value === 'stack')
const resolution = computed(() => (props.series ? intervalLabel(props.series.interval_seconds) : ''))

const W = computed(() => bodySize.value.width || 960)
const H = computed(() => bodySize.value.height || 240)
const padL = 52
const padR = 16
const padT = 16
const padB = 30
const innerW = computed(() => Math.max(1, W.value - padL - padR))
const innerH = computed(() => Math.max(1, H.value - padT - padB))
const yBase = computed(() => H.value - padB)

const fullRange = computed<TimeWindow | null>(() => {
  if (!props.series?.points.length) return null
  const from = new Date(props.series.from).getTime()
  const to = new Date(props.series.to).getTime()
  return Number.isFinite(from) && Number.isFinite(to) && to > from ? { from, to } : null
})

// Parse timestamps once per series update instead of on every zoom/pan frame.
const parsedPoints = computed(() => {
  const series = props.series
  if (!series) return []
  return series.points.map((p) => {
    const tokens = Number(p.tokens) || 0
    const input = Number(p.input) || 0
    const output = Number(p.output) || 0
    const cache_read = Number(p.cache_read) || 0
    const cache_creation = Number(p.cache_creation) || 0
    const other = Math.max(0, tokens - input - output - cache_read - cache_creation)
    return {
      t: p.t,
      time: new Date(p.t).getTime(),
      tokens,
      cost: Number(p.cost_usd) || 0,
      input,
      output,
      cache_read,
      cache_creation,
      other,
    }
  })
})

const minSpan = computed(() => (props.series?.interval_seconds ?? 1800) * 1000 * 4)
const viewport = computed(() => fullRange.value && (zoomWindow.value ?? fullRange.value))
const isZoomed = computed(() => zoomWindow.value !== null)

type ViewRow = {
  t: string
  time: number
  tokens: number
  cost: number
  input: number
  output: number
  cache_read: number
  cache_creation: number
  other: number
  x: number
  y: number
  barX: number
  barW: number
  barH: number
  segments: Array<{ key: string; y: number; h: number; color: string }>
}

const view = computed(() => {
  const series = props.series
  const full = fullRange.value
  const win = viewport.value
  const rows0 = parsedPoints.value
  if (!series || !full || !win || !rows0.length) return null

  const m = mode.value
  const bars = useBars.value
  const stepMs = series.interval_seconds * 1000
  const valOf = (r: (typeof rows0)[number]) => (m === 'cost' ? r.cost : r.tokens)

  let yMaxRaw = 0
  if (bars) {
    for (const r of rows0) {
      const mid = r.time + stepMs / 2
      if (mid >= win.from && r.time <= win.to) {
        yMaxRaw = Math.max(yMaxRaw, valOf(r))
      }
    }
  } else {
    yMaxRaw = visibleCurveMax(
      rows0.map((r) => ({ x: Math.max(r.time, full.from), y: valOf(r) })),
      win.from,
      win.to,
    )
  }
  const yScale = Math.max(m === 'cost' ? 0.01 : 1, yMaxRaw) * 1.1

  const binPx = (stepMs / Math.max(1, win.to - win.from)) * innerW.value
  const barGap = binPx >= 10 ? Math.min(4, binPx * 0.22) : binPx >= 4 ? 1 : 0
  const barW = Math.max(1.5, Math.min(36, binPx - barGap))

  const rows: ViewRow[] = rows0.map((r) => {
    const anchorTime = bars ? r.time + stepMs / 2 : Math.max(r.time, full.from)
    const x = timeX(anchorTime, win.from, win.to, padL, innerW.value, false)
    const val = valOf(r)
    const barH = Math.max(0, (val / yScale) * innerH.value)
    const y = yBase.value - barH

    const segments: ViewRow['segments'] = []
    if (m === 'stack' && r.tokens > 0) {
      let curY = yBase.value
      for (const part of STACK_PARTS) {
        const pv = r[part.key]
        if (pv <= 0) continue
        const h = (pv / yScale) * innerH.value
        curY -= h
        segments.push({ key: part.key, y: curY, h, color: part.color })
      }
    }

    return {
      ...r,
      x,
      y,
      barX: x - barW / 2,
      barW,
      barH,
      segments,
    }
  })

  const grid = Array.from({ length: 5 }, (_, i) => ({
    y: yBase.value - (innerH.value * i) / 4,
    val: (yScale * i) / 4,
  }))

  const span = win.to - win.from
  const tickSpacing = span <= 36 * 3600 * 1000 ? 110 : 76
  const tickCount = Math.max(
    2,
    Math.min(7, Math.floor(innerW.value / tickSpacing) + 1, Math.ceil(span / stepMs) + 1),
  )
  const axisTicks = Array.from({ length: tickCount }, (_, i) => {
    const t = win.from + (i / (tickCount - 1)) * span
    return { t: new Date(t).toISOString(), x: timeX(t, win.from, win.to, padL, innerW.value) }
  })

  const linePath = !bars ? smoothLine(rows.map((r) => ({ x: r.x, y: r.y }))) : ''
  const areaPath =
    !bars && rows.length > 1
      ? `${linePath} L${rows[rows.length - 1].x},${yBase.value} L${rows[0].x},${yBase.value} Z`
      : ''

  return {
    rows,
    grid,
    axisTicks,
    span,
    visibleRows: rows.filter((r) => r.x >= padL - barW && r.x <= W.value - padR + barW),
    linePath,
    areaPath,
    stroke: m === 'cost' ? COL.cost : COL.tokens,
  }
})

const hovered = computed(
  () => view.value?.visibleRows.find((r) => r.time === hoverTime.value) ?? null,
)
const marker = computed(
  () => hovered.value ?? (view.value?.rows.length === 1 ? view.value.rows[0] : null),
)
const hoverWindow = computed(() => {
  const full = fullRange.value
  if (!hovered.value || !props.series || !full) return null
  if (isDaily.value) {
    const ymd = toYmd(new Date(hovered.value.time), tzOffsetMinutes(props.tz))
    return { label: ymd, ymd }
  }
  const win = binWindow(hovered.value.time, props.series.interval_seconds, full.from, full.to)
  return {
    label: `${fmtTime(new Date(win.from).toISOString(), props.tz)} – ${fmtTimeTick(new Date(win.to).toISOString(), true, props.tz)}`,
    ymd: null,
  }
})

watch(
  [bodyRef, tooltipRef],
  ([body, tip], _, onCleanup) => {
    if (!body) return
    const measure = () => {
      const { width, height } = body.getBoundingClientRect()
      if (width !== bodySize.value.width || height !== bodySize.value.height) {
        bodySize.value = { width, height }
        stopDrag()
        clearHover()
      }
      if (tip) tooltipSize.value = { width: tip.offsetWidth, height: tip.offsetHeight }
    }
    const observer = new ResizeObserver(measure)
    observer.observe(body)
    if (tip) observer.observe(tip)
    measure()
    onCleanup(() => observer.disconnect())
  },
  { flush: 'post' },
)

const tooltipOffset = computed(() => {
  const matrix = svgRef.value?.getScreenCTM()
  const body = bodyRef.value
  if (!pointer.value || !matrix || !body) return { x: 8, y: 8 }
  const p = new DOMPoint(pointer.value.x, pointer.value.y).matrixTransform(matrix)
  const rect = body.getBoundingClientRect()
  return tooltipPosition(
    { x: p.x - rect.left, y: p.y - rect.top },
    bodySize.value,
    tooltipSize.value,
  )
})

function clearHover() {
  hoverTime.value = null
  pointer.value = null
}

function applyWindow(window: TimeWindow) {
  const full = fullRange.value
  if (!full) return
  const next = fitTimeWindow(window, full, minSpan.value)
  zoomWindow.value =
    Math.abs(next.from - full.from) < 1 && Math.abs(next.to - full.to) < 1 ? null : next
  clearHover()
}

function stopDrag() {
  const id = drag.value?.pointerId
  drag.value = null
  if (id !== undefined && svgRef.value?.hasPointerCapture(id)) svgRef.value.releasePointerCapture(id)
}

function resetView() {
  stopDrag()
  zoomWindow.value = null
  clearHover()
}

watch(() => [props.resetKey, props.rangeLabel], resetView)
watch(
  () => props.series,
  () => {
    clearHover()
    if (!fullRange.value) resetView()
    else if (zoomWindow.value) applyWindow(zoomWindow.value)
  },
)

function plotPoint(ev: MouseEvent): ChartPoint | null {
  const matrix = svgRef.value?.getScreenCTM()
  return matrix ? new DOMPoint(ev.clientX, ev.clientY).matrixTransform(matrix.inverse()) : null
}

function inPlot(p: ChartPoint | null): p is ChartPoint {
  return !!p && p.x >= padL && p.x <= W.value - padR && p.y >= padT && p.y <= yBase.value
}

function pickHover(p: ChartPoint | null) {
  clearHover()
  if (!inPlot(p) || !view.value) return
  pointer.value = p
  let best = Infinity
  for (const row of view.value.visibleRows) {
    const distance = Math.abs(row.x - p.x)
    if (distance < best) {
      best = distance
      hoverTime.value = row.time
    }
  }
}

function onMove(ev: PointerEvent) {
  const p = plotPoint(ev)
  const full = fullRange.value
  if (drag.value && p && full && ev.pointerId === drag.value.pointerId) {
    const { x, window } = drag.value
    if (Math.abs(x - p.x) > 3) drag.value.moved = true
    applyWindow(panTimeWindow(window, full, ((x - p.x) / innerW.value) * (window.to - window.from)))
  } else if (!drag.value) {
    pickHover(p)
  }
}

function onWheel(ev: WheelEvent) {
  const p = plotPoint(ev)
  const full = fullRange.value
  const win = viewport.value
  if (
    !inPlot(p) ||
    !full ||
    !win ||
    drag.value ||
    ev.ctrlKey ||
    ev.metaKey ||
    !ev.deltaY ||
    !ev.cancelable
  ) {
    return
  }
  if (full.to - full.from <= minSpan.value) return
  ev.preventDefault()
  const height = svgRef.value?.getBoundingClientRect().height ?? H.value
  applyWindow(
    zoomTimeWindow(
      win,
      full,
      (p.x - padL) / innerW.value,
      wheelZoomFactor(ev.deltaY, ev.deltaMode, height),
      minSpan.value,
    ),
  )
  pickHover(p)
}

function onDown(ev: PointerEvent) {
  const p = plotPoint(ev)
  if (ev.button !== 0 || !ev.isPrimary || !isZoomed.value || !inPlot(p) || !viewport.value) return
  ev.preventDefault()
  svgRef.value?.focus({ preventScroll: true })
  svgRef.value?.setPointerCapture(ev.pointerId)
  drag.value = { pointerId: ev.pointerId, x: p.x, window: { ...viewport.value }, moved: false }
  clearHover()
}

function onEnd(ev: PointerEvent) {
  const wasMoved = drag.value?.moved ?? false
  if (drag.value?.pointerId !== ev.pointerId) return
  stopDrag()
  if (ev.type === 'pointerup') {
    pickHover(plotPoint(ev))
    if (!wasMoved) maybeDrill()
  }
}

function onClick() {
  if (!isZoomed.value) maybeDrill()
}

function maybeDrill() {
  if (!isDaily.value || !hoverWindow.value?.ymd || !hovered.value) return
  emit('drillDay', hoverWindow.value.ymd)
}

function onDoubleClick(ev: MouseEvent) {
  if (inPlot(plotPoint(ev))) resetView()
}

function onKey(ev: KeyboardEvent) {
  const full = fullRange.value
  const win = viewport.value
  if (!full || !win || ev.ctrlKey || ev.metaKey || ev.altKey) return
  if (ev.key === '+' || ev.key === '=' || ev.key === '-') {
    ev.preventDefault()
    applyWindow(zoomTimeWindow(win, full, 0.5, ev.key === '-' ? 1.25 : 0.8, minSpan.value))
  } else if (isZoomed.value && (ev.key === 'ArrowLeft' || ev.key === 'ArrowRight')) {
    ev.preventDefault()
    applyWindow(
      panTimeWindow(win, full, (win.to - win.from) * (ev.key === 'ArrowLeft' ? -0.2 : 0.2)),
    )
  } else if (ev.key === 'Home' || ev.key === 'Escape') {
    ev.preventDefault()
    resetView()
  }
}

function fmtAxis(val: number): string {
  return mode.value === 'cost' ? fmtAxisUsd(val) : fmtAxisTokens(val)
}
</script>

<template>
  <div class="card trend-card">
    <div class="trend-head">
      <div class="trend-heading">
        <h2>用量趋势</h2>
        <div class="tabs mode-tabs" role="tablist" aria-label="趋势指标">
          <button
            type="button"
            role="tab"
            :aria-selected="mode === 'tokens'"
            :class="{ active: mode === 'tokens' }"
            @click="mode = 'tokens'"
          >Token</button>
          <button
            type="button"
            role="tab"
            :aria-selected="mode === 'cost'"
            :class="{ active: mode === 'cost' }"
            @click="mode = 'cost'"
          >费用</button>
          <button
            type="button"
            role="tab"
            :aria-selected="mode === 'stack'"
            :class="{ active: mode === 'stack' }"
            @click="mode = 'stack'"
          >构成</button>
        </div>
        <div v-if="view && mode === 'stack'" class="trend-legend">
          <span v-for="p in STACK_PARTS" :key="p.key">
            <b class="dot" :style="{ background: p.color }" />{{ p.name }}
          </span>
        </div>
      </div>
      <div class="trend-actions">
        <p class="range-label">
          {{ [rangeLabel, resolution, tz ?? 'CST'].filter(Boolean).join(' · ') }}
        </p>
        <button
          v-if="isZoomed"
          class="reset-zoom"
          type="button"
          @click="resetView"
        >重置缩放</button>
      </div>
    </div>

    <div v-if="view" ref="bodyRef" class="trend-body">
      <svg
        ref="svgRef"
        class="chart"
        :class="{ zoomed: isZoomed, dragging: drag !== null, clickable: isDaily && !isZoomed }"
        :viewBox="`0 0 ${W} ${H}`"
        role="img"
        aria-label="用量趋势；滚轮缩放，放大后拖动平移；日柱状图支持点击下钻当日"
        tabindex="0"
        @pointermove="onMove"
        @pointerleave="!drag && clearHover()"
        @pointerdown="onDown"
        @pointerup="onEnd"
        @pointercancel="onEnd"
        @lostpointercapture="drag = null"
        @click="onClick"
        @wheel="onWheel"
        @dblclick="onDoubleClick"
        @keydown="onKey"
      >
        <defs>
          <clipPath :id="`${chartId}-plot`">
            <rect :x="padL" :y="padT" :width="innerW" :height="innerH" />
          </clipPath>
          <linearGradient :id="`${chartId}-area`" x1="0" y1="0" x2="0" y2="1">
            <stop offset="0%" :stop-color="view.stroke" stop-opacity="0.24" />
            <stop offset="100%" :stop-color="view.stroke" stop-opacity="0.01" />
          </linearGradient>
        </defs>

        <line
          v-for="(g, i) in view.grid"
          :key="'g' + i"
          :x1="padL"
          :x2="W - padR"
          :y1="g.y"
          :y2="g.y"
          class="grid-line"
        />
        <text
          v-for="(g, i) in view.grid"
          :key="'yt' + i"
          class="axis"
          :x="padL - 8"
          :y="g.y + 4"
          text-anchor="end"
        >
          {{ fmtAxis(g.val) }}
        </text>

        <g :clip-path="`url(#${chartId}-plot)`">
          <template v-if="useBars">
            <template v-if="mode === 'stack'">
              <g
                v-for="r in view.visibleRows"
                :key="r.time"
                :class="{ 'bar-dim': hovered && hovered.time !== r.time }"
              >
                <rect
                  v-for="seg in r.segments"
                  :key="seg.key"
                  :x="r.barX"
                  :y="seg.y"
                  :width="r.barW"
                  :height="Math.max(0.5, seg.h)"
                  :fill="seg.color"
                />
              </g>
            </template>
            <template v-else>
              <rect
                v-for="r in view.visibleRows"
                :key="r.time"
                :x="r.barX"
                :y="r.y"
                :width="r.barW"
                :height="r.barH"
                rx="2.5"
                :fill="view.stroke"
                class="bar-rect"
                :class="{ 'bar-dim': hovered && hovered.time !== r.time }"
              />
            </template>
            <line
              v-if="hovered"
              :x1="hovered.x"
              :x2="hovered.x"
              :y1="padT"
              :y2="yBase"
              class="hover-line"
            />
          </template>
          <template v-else>
            <path v-if="view.areaPath" :d="view.areaPath" :fill="`url(#${chartId}-area)`" />
            <path :d="view.linePath" fill="none" :stroke="view.stroke" stroke-width="2" />
            <line
              v-if="hovered"
              :x1="hovered.x"
              :x2="hovered.x"
              :y1="padT"
              :y2="yBase"
              class="hover-line"
            />
            <circle
              v-if="marker"
              :cx="marker.x"
              :cy="marker.y"
              r="3.5"
              :fill="view.stroke"
            />
          </template>
        </g>

        <text
          v-for="(tick, i) in view.axisTicks"
          :key="'t' + i"
          class="axis time-tick"
          :x="tick.x"
          :y="H - 10"
          :text-anchor="i === 0 ? 'start' : i === view.axisTicks.length - 1 ? 'end' : 'middle'"
        >
          {{ fmtTimeTick(tick.t, view.span <= 36 * 3600 * 1000, tz) }}
        </text>
      </svg>

      <div
        v-if="hovered"
        ref="tooltipRef"
        class="trend-tooltip"
        role="tooltip"
        :style="{ left: tooltipOffset.x + 'px', top: tooltipOffset.y + 'px' }"
      >
        <p class="tooltip-time"><time :datetime="hovered.t">{{ hoverWindow?.label }}</time></p>
        <div class="tooltip-row" :style="{ color: COL.tokens }">
          <span>Tokens</span><strong>{{ fmtInt(hovered.tokens) }}</strong>
        </div>
        <div class="tooltip-row" :style="{ color: COL.cost }">
          <span>估算费用</span><strong>{{ fmtUsd(hovered.cost) }}</strong>
        </div>
        <div v-if="hovered.tokens > 0" class="tooltip-mix">
          <span>入 {{ fmtTokens(hovered.input) }}</span>
          <span>出 {{ fmtTokens(hovered.output) }}</span>
          <span>读 {{ fmtTokens(hovered.cache_read) }}</span>
          <span v-if="hovered.cache_creation > 0">写 {{ fmtTokens(hovered.cache_creation) }}</span>
        </div>
        <p v-if="isDaily" class="tooltip-drill">点击查看当日明细</p>
      </div>
    </div>
    <div v-else class="empty trend-empty">窗口内没有趋势数据</div>
  </div>
</template>

<style scoped>
.trend-card {
  padding: 14px 16px;
  min-width: 0;
  display: flex;
  flex-direction: column;
  margin-bottom: 12px;
}
.trend-head {
  display: flex;
  flex-shrink: 0;
  align-items: center;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 8px 12px;
  margin-bottom: 10px;
}
.trend-head h2 {
  margin: 0;
  font-size: 14px;
  color: var(--text);
  letter-spacing: 0.02em;
  text-transform: none;
  font-weight: 600;
}
.trend-heading {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 10px 14px;
}
.mode-tabs {
  margin-bottom: 0;
}
.mode-tabs button {
  padding: 3px 9px;
  font-size: 11px;
}
.trend-legend {
  display: flex;
  align-items: center;
  gap: 10px;
  color: var(--muted);
  font-size: 11px;
}
.trend-legend span {
  display: inline-flex;
  align-items: center;
  gap: 4px;
}
.trend-legend .dot {
  width: 7px;
  height: 7px;
  border-radius: 2px;
}
.trend-actions {
  display: flex;
  align-items: center;
  gap: 8px;
  margin-left: auto;
}
.range-label {
  margin: 0;
  font-size: 12px;
  color: var(--muted);
}
.reset-zoom {
  border: 1px solid var(--line);
  border-radius: 6px;
  background: var(--bg-elev-2);
  padding: 3px 8px;
  font-size: 11px;
  color: var(--mint);
}
.reset-zoom:hover {
  border-color: var(--mint);
}
.chart {
  position: absolute;
  inset: 0;
  width: 100%;
  height: 100%;
  display: block;
  touch-action: pan-y pinch-zoom;
  user-select: none;
}
.chart.clickable {
  cursor: pointer;
}
.chart.zoomed {
  cursor: grab;
}
.chart.dragging {
  cursor: grabbing;
}
.chart:focus-visible {
  outline: 1px solid var(--mint);
  border-radius: 6px;
}
.bar-rect {
  transition: opacity 80ms ease-out;
}
.bar-dim {
  opacity: 0.35;
}
.axis {
  fill: var(--muted);
  font-size: 11px;
}
.grid-line {
  stroke: var(--line);
  stroke-width: 1;
  stroke-dasharray: 3 3;
  opacity: 0.5;
}
.hover-line {
  stroke: var(--text);
  stroke-width: 1;
  opacity: 0.22;
}
.trend-body {
  position: relative;
  flex: 1;
  min-height: 235px;
}
.trend-tooltip {
  position: absolute;
  z-index: 4;
  width: 256px;
  max-width: calc(100% - 16px);
  padding: 9px 11px;
  border: 1px solid rgba(139, 151, 168, 0.3);
  border-radius: 8px;
  background: rgba(11, 14, 18, 0.9);
  backdrop-filter: blur(8px);
  box-shadow: 0 6px 20px rgba(0, 0, 0, 0.3);
  pointer-events: none;
  font-size: 12px;
}
.tooltip-time {
  margin: 0 0 6px;
  font-size: 11px;
  color: var(--muted);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.tooltip-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  margin-top: 3px;
  font-variant-numeric: tabular-nums;
}
.tooltip-row strong {
  font-weight: 600;
}
.tooltip-mix {
  display: flex;
  flex-wrap: wrap;
  gap: 4px 10px;
  margin-top: 6px;
  padding-top: 6px;
  border-top: 1px solid rgba(139, 151, 168, 0.18);
  font-size: 11px;
  color: var(--muted);
  font-variant-numeric: tabular-nums;
}
.tooltip-drill {
  margin: 6px 0 0;
  font-size: 10px;
  color: var(--mint);
}
.trend-empty {
  min-height: 160px;
  display: flex;
  align-items: center;
  justify-content: center;
}
</style>
