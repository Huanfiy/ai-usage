<script setup lang="ts">
import { computed } from 'vue'
import type { Summary } from '../api'
import { fmtDeltaPct, fmtDur, fmtPct, fmtTokens, fmtUsd } from '../format'

const props = defineProps<{
  summary: Summary
  prevSummary?: Summary | null
  loading: boolean
}>()

const spanDays = computed(() => {
  const from = new Date(props.summary.from).getTime()
  const to = new Date(props.summary.to).getTime()
  if (!Number.isFinite(from) || !Number.isFinite(to) || to <= from) return 0
  return (to - from) / 86_400_000
})

const costDelta = computed(() => fmtDeltaPct(props.summary.cost_usd, props.prevSummary?.cost_usd))
const tokenDelta = computed(() =>
  fmtDeltaPct(props.summary.tokens.total, props.prevSummary?.tokens.total),
)
const sessionDelta = computed(() => fmtDeltaPct(props.summary.sessions, props.prevSummary?.sessions))

const cacheHitDelta = computed(() => {
  if (!props.prevSummary) return null
  const prevTokens = props.prevSummary.tokens
  const prevDenom = prevTokens.input + prevTokens.cache_read + prevTokens.cache_creation
  const curTokens = props.summary.tokens
  const curDenom = curTokens.input + curTokens.cache_read + curTokens.cache_creation
  if (prevDenom <= 0 || curDenom <= 0) return null
  const diff = (props.summary.cache_hit_rate - props.prevSummary.cache_hit_rate) * 100
  if (Math.abs(diff) < 0.2) return null
  return {
    text: `${diff > 0 ? '+' : ''}${diff.toFixed(1)}pp`,
    good: diff > 0,
  }
})

const burnRate = computed(() => {
  const days = spanDays.value
  if (days < 0.5 || props.summary.cost_usd <= 0) return null
  const daily = props.summary.cost_usd / days
  const monthly = daily * 30
  return { daily, monthly }
})

const cacheSavings = computed(() => {
  const v = Number(props.summary.cache_savings_usd) || 0
  return v >= 0.01 ? v : 0
})

const tokenSegments = computed(() => {
  const t = props.summary.tokens
  const total = Math.max(1, t.total)
  const parts = [
    { key: 'input', name: '输入', val: t.input, color: '#3b82f6' },
    { key: 'output', name: '输出', val: t.output, color: '#22c55e' },
    { key: 'cache_read', name: '缓存读', val: t.cache_read, color: '#a855f7' },
    { key: 'cache_creation', name: '缓存写', val: t.cache_creation, color: '#f97316' },
    { key: 'reasoning', name: '推理', val: t.reasoning, color: '#e8b15a' },
  ]
  return parts
    .filter((p) => p.val > 0)
    .map((p) => ({
      ...p,
      pct: (p.val / total) * 100,
    }))
})
</script>

<template>
  <section class="kpis">
    <div class="kpis-row">
      <div class="kpi">
        <div class="kpi-top">
          <span class="label">估算费用</span>
          <span
            v-if="costDelta"
            class="delta"
            :class="costDelta.dir"
            title="对比上一等价时间窗口"
          >{{ costDelta.text }}</span>
        </div>
        <div class="value amber">{{ fmtUsd(summary.cost_usd) }}</div>
        <div class="hint">
          <template v-if="burnRate">
            <span title="按当前窗口日均消耗 × 30 天折算">
              日均 {{ fmtUsd(burnRate.daily) }} · 按月折算 {{ fmtUsd(burnRate.monthly) }}
            </span>
          </template>
          <template v-else>覆盖率 {{ fmtPct(summary.cost_coverage) }}</template>
          <span
            v-if="burnRate && summary.cost_coverage < 0.999"
            class="cov-note"
            :title="`已匹配报价的 Token 占比 ${fmtPct(summary.cost_coverage)}`"
          >· 覆盖 {{ fmtPct(summary.cost_coverage) }}</span>
        </div>
      </div>

      <div class="kpi">
        <div class="kpi-top">
          <span class="label">总 Token</span>
          <span
            v-if="tokenDelta"
            class="delta"
            :class="tokenDelta.dir"
            title="对比上一等价时间窗口"
          >{{ tokenDelta.text }}</span>
        </div>
        <div class="value mint">{{ fmtTokens(summary.tokens.total) }}</div>
        <div v-if="tokenSegments.length" class="mix-bar" aria-label="Token 构成比例">
          <span
            v-for="s in tokenSegments"
            :key="s.key"
            :style="{ width: s.pct + '%', background: s.color }"
            :title="`${s.name} ${fmtTokens(s.val)} (${s.pct.toFixed(1)}%)`"
          />
        </div>
        <div class="hint">
          入 {{ fmtTokens(summary.tokens.input) }} · 出 {{ fmtTokens(summary.tokens.output) }}
          <template v-if="summary.tokens.reasoning > 0">
            · 推 {{ fmtTokens(summary.tokens.reasoning) }}
          </template>
        </div>
      </div>

      <div class="kpi">
        <div class="kpi-top">
          <span class="label">缓存命中</span>
          <span
            v-if="cacheSavings > 0"
            class="savings-pill"
            title="对比无 Prompt 缓存按原输入价计费的净节省估算"
          >省 {{ fmtUsd(cacheSavings) }}</span>
          <span
            v-else-if="cacheHitDelta"
            class="delta"
            :class="cacheHitDelta.good ? 'good' : 'bad'"
            title="对比上一等价时间窗口"
          >{{ cacheHitDelta.text }}</span>
        </div>
        <div class="value">{{ fmtPct(summary.cache_hit_rate) }}</div>
        <div class="hint">
          读 {{ fmtTokens(summary.tokens.cache_read) }} · 创建 {{ fmtTokens(summary.tokens.cache_creation) }}
        </div>
      </div>

      <div class="kpi">
        <div class="kpi-top">
          <span class="label">会话活跃</span>
          <span v-if="loading" class="sync-pill">刷新中…</span>
          <span
            v-else-if="sessionDelta"
            class="delta neutral"
            title="会话数对比上一等价时间窗口"
          >{{ sessionDelta.text }}</span>
        </div>
        <div class="value-inline">
          <span class="value">{{ summary.sessions }}</span>
          <span class="value-sub" title="模型实际生成回复的累计时长">
            活跃 {{ fmtDur(summary.active_seconds ?? 0) }}
          </span>
        </div>
        <div class="hint">
          用户 {{ fmtTokens(summary.user_message_count ?? 0) }} / 总消息
          {{ fmtTokens(summary.message_count ?? 0) }} · 总时长
          {{ fmtDur(summary.duration_seconds ?? 0) }}
        </div>
      </div>
    </div>
  </section>
</template>

<style scoped>
.kpi-top {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}
.value-inline {
  display: flex;
  align-items: baseline;
  gap: 10px;
  margin-top: 6px;
}
.value-inline .value {
  margin-top: 0;
}
.value-sub {
  font-size: 12px;
  color: var(--muted);
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
}
.delta,
.savings-pill,
.sync-pill {
  font-size: 11px;
  font-variant-numeric: tabular-nums;
  padding: 1px 6px;
  border-radius: 999px;
  line-height: 1.4;
  white-space: nowrap;
}
.delta.up {
  color: var(--amber);
  background: rgba(232, 177, 90, 0.14);
}
.delta.down,
.delta.good {
  color: var(--mint);
  background: rgba(62, 224, 179, 0.14);
}
.delta.bad {
  color: var(--rose);
  background: rgba(224, 122, 122, 0.14);
}
.delta.flat,
.delta.neutral,
.sync-pill {
  color: var(--muted);
  background: rgba(139, 151, 168, 0.12);
}
.savings-pill {
  color: var(--mint);
  background: rgba(62, 224, 179, 0.14);
  font-weight: 500;
}
.mix-bar {
  display: flex;
  height: 4px;
  border-radius: 99px;
  overflow: hidden;
  background: #1c2430;
  margin-top: 8px;
  gap: 1px;
}
.mix-bar span {
  display: block;
  min-width: 2px;
  height: 100%;
}
.cov-note {
  margin-left: 4px;
  color: var(--amber);
}
</style>
