<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref } from 'vue'
import { api, type HostRow, type PricingStatus } from '../api'
import { fmtTime, type DisplayTz } from '../format'

const TZ_OPTS = [
  { id: 'CST', label: 'CST (UTC+8)' },
  { id: 'UTC', label: 'UTC' },
] as const

const props = defineProps<{
  hideProjects: boolean
  tz: DisplayTz
  hosts: HostRow[]
}>()

const emit = defineEmits<{
  'update:hideProjects': [boolean]
  'update:tz': [DisplayTz]
  changed: []
}>()

type TokenItem = {
  token_prefix: string
  host_id: string
  label: string | null
  created_at: string
  revoked_at: string | null
  hostname: string
}

type JoinItem = {
  join_id: string
  confirm_pin: string
  hostname: string
  agent_version: string | null
  created_at: string
  expires_at: string
}

const tokens = ref<TokenItem[]>([])
const joins = ref<JoinItem[]>([])
const pricing = ref<PricingStatus | null>(null)
const pricingMsg = ref('')
const pricingBusy = ref(false)
const err = ref('')

const priceBusy = computed(() => pricingBusy.value || pricing.value?.updating === true)

const hostSeen = computed(() => {
  const m: Record<string, string> = {}
  for (const h of props.hosts) m[h.host_id] = h.last_seen
  return m
})

async function load() {
  const [r, j, p] = await Promise.all([api.tokens(), api.joins(), api.pricing()])
  tokens.value = (r.items ?? []) as TokenItem[]
  joins.value = (j.items ?? []) as JoinItem[]
  pricing.value = p
}

async function updatePricing() {
  pricingBusy.value = true
  pricingMsg.value = ''
  err.value = ''
  try {
    const r = await api.updatePricing()
    pricing.value = r
    pricingMsg.value = `已从本机下载并导入 ${r.imported} 条模型报价，费用已按新价目重算`
    emit('changed')
  } catch (e) {
    err.value = e instanceof Error ? e.message : String(e)
  } finally {
    pricingBusy.value = false
  }
}

const fileInput = ref<HTMLInputElement | null>(null)

function pickPricingFile() {
  fileInput.value?.click()
}

async function importPricingFile(ev: Event) {
  const input = ev.target as HTMLInputElement
  const file = input.files?.[0]
  input.value = ''
  if (!file) return
  pricingBusy.value = true
  pricingMsg.value = ''
  err.value = ''
  try {
    const r = await api.importPricing(await file.text())
    pricing.value = r
    pricingMsg.value = `已从 ${file.name} 导入 ${r.imported} 条模型报价，费用已按新价目重算`
    emit('changed')
  } catch (e) {
    err.value = e instanceof Error ? e.message : String(e)
  } finally {
    pricingBusy.value = false
  }
}

onMounted(() => {
  void load()
})
const poll = setInterval(() => {
  void load()
}, 4000)
onUnmounted(() => clearInterval(poll))

async function approve(id: string) {
  err.value = ''
  try {
    await api.approveJoin(id)
    await load()
    emit('changed')
  } catch (e) {
    err.value = e instanceof Error ? e.message : String(e)
  }
}

async function deny(id: string) {
  err.value = ''
  try {
    await api.denyJoin(id)
    await load()
    emit('changed')
  } catch (e) {
    err.value = e instanceof Error ? e.message : String(e)
  }
}

async function revoke(hostId: string) {
  if (!confirm('吊销该 ingest token？对应主机将无法继续上报。')) return
  err.value = ''
  try {
    await api.revokeToken(hostId)
    await load()
    emit('changed')
  } catch (e) {
    err.value = e instanceof Error ? e.message : String(e)
  }
}

async function remove(hostId: string) {
  if (!confirm('删除该主机及其用量？此操作不可恢复。Cursor 账号用量会保留。')) return
  err.value = ''
  try {
    await api.deleteHost(hostId)
    await load()
    emit('changed')
  } catch (e) {
    err.value = e instanceof Error ? e.message : String(e)
  }
}
</script>

<template>
  <div class="settings-page">
    <p v-if="err" class="err">{{ err }}</p>

    <section class="card" style="margin-bottom: 12px">
      <h2>显示</h2>
      <div class="switch-row">
        <div>
          <div class="switch-title">显示时区</div>
          <p class="switch-hint">统一看板趋势图、分时活跃图、会话列表与时间范围的显示基准（默认 CST · UTC+8）。</p>
        </div>
        <div class="tz-pills" role="radiogroup" aria-label="显示时区">
          <button
            v-for="opt in TZ_OPTS"
            :key="opt.id"
            type="button"
            class="chip"
            role="radio"
            :aria-checked="tz === opt.id"
            :class="{ active: tz === opt.id }"
            @click="emit('update:tz', opt.id)"
          >{{ opt.label }}</button>
        </div>
      </div>
    </section>

    <section class="card" style="margin-bottom: 12px">
      <h2>隐私</h2>
      <div class="switch-row">
        <div>
          <div class="switch-title">隐藏项目名</div>
          <p class="switch-hint">看板筛选、分布图与会话列表不再展示项目路径。</p>
        </div>
        <button
          type="button"
          class="switch"
          :class="{ on: hideProjects }"
          role="switch"
          :aria-checked="hideProjects"
          aria-label="隐藏项目名"
          @click="emit('update:hideProjects', !hideProjects)"
        >
          <i />
        </button>
      </div>
    </section>

    <section class="card" style="margin-bottom: 12px">
      <h2>价目表</h2>
      <div class="switch-row">
        <div>
          <div class="switch-title">
            {{ pricing?.cached ? '已刷新的上游价目表' : '内置价目快照' }}
          </div>
          <p class="switch-hint">
            <template v-if="pricing">
              {{ pricing.models }} 个模型 ·
              {{ pricing.updated_at ? `更新于 ${fmtTime(pricing.updated_at, tz)}` : '无更新时间' }}
            </template>
            <template v-else>读取中…</template>
            <br />
            更新时由当前浏览器下载 LiteLLM 价目表并上传，看板主机无需访问外网。也可用「导入文件」上传已有的价目 JSON。
            历史费用按新价目重算。
          </p>
        </div>
        <div style="display: flex; gap: 6px; flex-shrink: 0">
          <button type="button" class="chip" :disabled="priceBusy" @click="updatePricing">
            {{ priceBusy ? '更新中…' : '更新价目表' }}
          </button>
          <button
            type="button"
            class="chip"
            :disabled="priceBusy"
            title="上传 LiteLLM 原始价目 JSON，或 scripts/update-pricing-snapshot.py 生成的精简快照"
            @click="pickPricingFile"
          >导入文件…</button>
          <input ref="fileInput" type="file" accept=".json,application/json" hidden @change="importPricingFile" />
        </div>
      </div>
      <p v-if="pricingMsg" class="switch-hint" style="margin-bottom: 0">{{ pricingMsg }}</p>
    </section>

    <section class="card" style="margin-bottom: 12px">
      <h2>待审批接入</h2>
      <p class="switch-hint" style="margin-top: 0">对照采集端面板上的确认码后批准。本机也需要点一次。</p>
      <table v-if="joins.length">
        <thead>
          <tr>
            <th>主机名</th>
            <th>确认码</th>
            <th>申请时间</th>
            <th></th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="j in joins" :key="j.join_id">
            <td>{{ j.hostname }}</td>
            <td class="mono">{{ j.confirm_pin }}</td>
            <td>{{ fmtTime(j.created_at, tz) }}</td>
            <td>
              <button type="button" class="chip" @click="approve(j.join_id)">批准</button>
              <button type="button" class="chip" @click="deny(j.join_id)">拒绝</button>
            </td>
          </tr>
        </tbody>
      </table>
      <div v-else class="empty">没有等待批准的申请</div>
    </section>

    <section class="card">
      <h2>主机接入</h2>
      <table v-if="tokens.length">
        <thead>
          <tr>
            <th>显示名</th>
            <th>前缀</th>
            <th>上次同步</th>
            <th>状态</th>
            <th></th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="t in tokens" :key="t.host_id + t.token_prefix">
            <td>{{ t.hostname }}</td>
            <td class="mono">{{ t.token_prefix }}</td>
            <td>{{ hostSeen[t.host_id] ? fmtTime(hostSeen[t.host_id], tz) : '—' }}</td>
            <td>{{ t.revoked_at ? '已吊销' : '有效' }}</td>
            <td>
              <button v-if="!t.revoked_at" type="button" class="chip" @click="revoke(t.host_id)">吊销</button>
              <button v-else type="button" class="chip" @click="remove(t.host_id)">删除</button>
            </td>
          </tr>
        </tbody>
      </table>
      <div v-else class="empty">还没有已接入的主机</div>
    </section>
  </div>
</template>

<style scoped>
.tz-pills {
  display: flex;
  gap: 6px;
  flex-shrink: 0;
}
</style>
