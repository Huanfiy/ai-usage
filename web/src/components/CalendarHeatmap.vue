<script setup lang="ts">
import { computed, ref } from 'vue'
import type { CalendarDay } from '../api'
import { fmtTokens, fmtUsd, tzOffsetMinutes, type DisplayTz, type Metric } from '../format'
import { wallParts } from '../timeRange'

const props = withDefaults(
  defineProps<{
    days: CalendarDay[]
    metric?: Metric
    tz?: DisplayTz
  }>(),
  { metric: 'tokens' },
)

const emit = defineEmits<{ selectDay: [string] }>()

const spanWeeks = ref<26 | 52>(26)

const LEVELS_MINT = ['#181e27', '#144439', '#1e735d', '#2aad8a', '#3ee0b3']
const LEVELS_AMBER = ['#181e27', '#44331a', '#755423', '#b38036', '#e8b15a']

const palette = computed(() => (props.metric === 'cost' ? LEVELS_AMBER : LEVELS_MINT))

const dayMap = computed(() => {
  const m = new Map<string, CalendarDay>()
  for (const d of props.days) m.set(d.day, d)
  return m
})

type CalCell = {
  ymd: string
  week: number
  dow: number // 0=Mon .. 6=Sun
  tokens: number
  cost: number
  val: number
  future: boolean
}

const grid = computed(() => {
  const weeks = spanWeeks.value
  const nowParts = wallParts(new Date(), tzOffsetMinutes(props.tz))
  const todayUtc = new Date(Date.UTC(nowParts.y, nowParts.m, nowParts.d))
  const todayDowMon = (todayUtc.getUTCDay() + 6) % 7 // 0=Mon..6=Sun
  // End of current week (Sunday)
  const endSun = new Date(todayUtc.getTime() + (6 - todayDowMon) * 86_400_000)
  const startMon = new Date(endSun.getTime() - (weeks * 7 - 1) * 86_400_000)

  const cells: CalCell[] = []
  const months: Array<{ week: number; label: string }> = []
  let lastMonth = -1
  let activeDays = 0
  const vals: number[] = []

  for (let w = 0; w < weeks; w++) {
    for (let dow = 0; dow < 7; dow++) {
      const d = new Date(startMon.getTime() + (w * 7 + dow) * 86_400_000)
      const ymd = `${d.getUTCFullYear()}-${String(d.getUTCMonth() + 1).padStart(2, '0')}-${String(d.getUTCDate()).padStart(2, '0')}`
      const future = d.getTime() > todayUtc.getTime()
      const hit = !future ? dayMap.value.get(ymd) : undefined
      const tokens = hit?.tokens ?? 0
      const cost = hit?.cost_usd ?? 0
      const val = props.metric === 'cost' ? cost : tokens
      if (val > 0) {
        activeDays++
        vals.push(val)
      }
      if (dow === 0) {
        const mo = d.getUTCMonth()
        if (mo !== lastMonth && (w === 0 || w - (months[months.length - 1]?.week ?? -99) >= 3)) {
          months.push({ week: w, label: `${mo + 1}月` })
          lastMonth = mo
        }
      }
      cells.push({ ymd, week: w, dow, tokens, cost, val, future })
    }
  }

  vals.sort((a, b) => a - b)
  const p95 = vals.length ? vals[Math.min(vals.length - 1, Math.floor(vals.length * 0.95))] : 0

  // Compute current streak ending today or yesterday
  let streak = 0
  for (let i = 0; i < 366; i++) {
    const d = new Date(todayUtc.getTime() - i * 86_400_000)
    const ymd = `${d.getUTCFullYear()}-${String(d.getUTCMonth() + 1).padStart(2, '0')}-${String(d.getUTCDate()).padStart(2, '0')}`
    const hit = dayMap.value.get(ymd)
    if (hit && hit.tokens > 0) {
      streak++
    } else if (i === 0) {
      // Allow today not started yet
      continue
    } else {
      break
    }
  }

  return { cells, months, activeDays, p95, streak, weeks }
})

function levelColor(cell: CalCell): string {
  const pal = palette.value
  if (cell.future) return 'transparent'
  if (cell.val <= 0 || grid.value.p95 <= 0) return pal[0]
  const ratio = cell.val / grid.value.p95
  if (ratio >= 0.85) return pal[4]
  if (ratio >= 0.45) return pal[3]
  if (ratio >= 0.18) return pal[2]
  return pal[1]
}

const layout = computed(() => {
  const weeks = spanWeeks.value
  const cell = weeks === 52 ? 10 : 13
  const gap = weeks === 52 ? 2.5 : 3
  const step = cell + gap
  const padL = 22
  const padT = 16
  const padR = 4
  const padB = 4
  return {
    cell,
    gap,
    step,
    padL,
    padT,
    svgW: padL + weeks * step - gap + padR,
    svgH: padT + 7 * step - gap + padB,
  }
})

const WEEK_LABELS = [
  { dow: 0, label: '一' },
  { dow: 2, label: '三' },
  { dow: 4, label: '五' },
]

const hover = ref<CalCell | null>(null)
const tipPos = ref({ x: 0, y: 0 })

function onEnter(c: CalCell, ev: MouseEvent) {
  if (c.future) return
  hover.value = c
  const svg = (ev.currentTarget as Element).closest('svg')
  if (!svg) return
  const rect = svg.getBoundingClientRect()
  const l = layout.value
  const sx = rect.width / l.svgW
  const sy = rect.height / l.svgH
  tipPos.value = {
    x: (l.padL + c.week * l.step + l.cell / 2) * sx,
    y: (l.padT + c.dow * l.step) * sy,
  }
}

function onClick(c: CalCell) {
  if (c.future) return
  emit('selectDay', c.ymd)
}
</script>

<template>
  <div class="card cal-card" :class="{ 'is-hover': hover }">
    <div class="card-head">
      <div class="cal-title-wrap">
        <h2>日历活跃</h2>
        <span class="cal-stat">
          活跃 {{ grid.activeDays }} 天
          <template v-if="grid.streak > 1"> · 连续 {{ grid.streak }} 天</template>
        </span>
      </div>
      <div class="tabs cal-tabs">
        <button type="button" :class="{ active: spanWeeks === 26 }" @click="spanWeeks = 26">半年</button>
        <button type="button" :class="{ active: spanWeeks === 52 }" @click="spanWeeks = 52">一年</button>
      </div>
    </div>

    <div class="cal-body" @mouseleave="hover = null">
      <svg
        class="cal-svg"
        :viewBox="`0 0 ${layout.svgW} ${layout.svgH}`"
        role="img"
        aria-label="每日用量日历热力图，点击日期可查看当日详情"
      >
        <text
          v-for="m in grid.months"
          :key="m.week"
          class="axis"
          :x="layout.padL + m.week * layout.step"
          :y="11"
        >
          {{ m.label }}
        </text>
        <text
          v-for="w in WEEK_LABELS"
          :key="w.dow"
          class="axis"
          :x="layout.padL - 6"
          :y="layout.padT + w.dow * layout.step + layout.cell * 0.78"
          text-anchor="end"
        >
          {{ w.label }}
        </text>
        <rect
          v-for="c in grid.cells"
          :key="c.ymd"
          :x="layout.padL + c.week * layout.step"
          :y="layout.padT + c.dow * layout.step"
          :width="layout.cell"
          :height="layout.cell"
          rx="2"
          :fill="levelColor(c)"
          :class="{
            clickable: !c.future,
            on: hover?.ymd === c.ymd,
          }"
          @mouseenter="onEnter(c, $event)"
          @click="onClick(c)"
        />
      </svg>

      <div class="cal-foot">
        <span class="cal-hint">点击任意日期下钻查看当日</span>
        <div class="cal-legend">
          <span>少</span>
          <i v-for="(c, i) in palette" :key="i" :style="{ background: c }" />
          <span>多</span>
        </div>
      </div>

      <div v-if="hover" class="tip" :style="{ left: tipPos.x + 'px', top: tipPos.y + 'px' }">
        <p class="tip-h">{{ hover.ymd }}</p>
        <div class="tip-row">Token <b>{{ fmtTokens(hover.tokens) }}</b></div>
        <div class="tip-row">费用 <b>{{ fmtUsd(hover.cost) }}</b></div>
      </div>
    </div>
  </div>
</template>

<style scoped>
.cal-card {
  min-width: 0;
  position: relative;
  z-index: 0;
  display: flex;
  flex-direction: column;
}
.cal-card.is-hover {
  z-index: 5;
}
.cal-title-wrap {
  display: flex;
  align-items: baseline;
  gap: 10px;
  min-width: 0;
}
.cal-stat {
  font-size: 11px;
  color: var(--muted);
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
}
.cal-tabs button {
  padding: 2px 8px;
  font-size: 11px;
}
.cal-body {
  position: relative;
  margin-top: auto;
  margin-bottom: auto;
}
.cal-svg {
  width: 100%;
  height: auto;
  display: block;
}
.cal-svg rect.clickable {
  cursor: pointer;
}
.cal-svg rect.on {
  stroke: rgba(231, 237, 245, 0.8);
  stroke-width: 1;
}
.axis {
  fill: var(--muted);
  font-size: 9px;
}
.cal-foot {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  margin-top: 8px;
  font-size: 10px;
  color: var(--muted);
}
.cal-legend {
  display: inline-flex;
  align-items: center;
  gap: 3px;
}
.cal-legend i {
  width: 9px;
  height: 9px;
  border-radius: 2px;
  display: inline-block;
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
  font-variant-numeric: tabular-nums;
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
