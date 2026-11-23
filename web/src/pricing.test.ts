import assert from 'node:assert/strict'
import { gunzipSync } from 'node:zlib'
import { it } from 'node:test'
import { api } from './api.ts'

const raw = '{"test-model":{"input_cost_per_token":0.000001}}'
const result = { models: 10, updated_at: '2026-01-01T00:00:00Z', cached: true, updating: false, imported: 1 }
const primary = 'https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json'
const mirror = 'https://cdn.jsdelivr.net/gh/BerriAI/litellm@main/model_prices_and_context_window.json'
const upload = '/v1/pricing/import'

it('downloads without dashboard credentials, then imports the downloaded table on the dashboard', async (t) => {
  const calls: string[] = []
  t.mock.method(globalThis, 'fetch', async (url: string, init: RequestInit) => {
    calls.push(url)
    if (url === primary) {
      assert.equal(init.credentials, 'omit')
      assert.equal(init.referrerPolicy, 'no-referrer')
      return new Response(raw)
    }
    assert.equal(url, upload)
    assert.equal(init.method, 'POST')
    assert.equal(new Headers(init.headers).get('Content-Encoding'), 'gzip')
    const bytes = await new Response(init.body).arrayBuffer()
    assert.equal(gunzipSync(Buffer.from(bytes)).toString(), raw)
    return Response.json(result)
  })
  assert.deepEqual(await api.updatePricing(), result)
  assert.deepEqual(calls, [primary, upload])
})

it('falls back to the mirror on a non-JSON download', async (t) => {
  const calls: string[] = []
  t.mock.method(globalThis, 'fetch', async (url: string) => {
    calls.push(url)
    if (url === primary) return new Response('<html>portal</html>')
    if (url === mirror) return new Response(raw)
    return Response.json(result)
  })
  assert.deepEqual(await api.updatePricing(), result)
  assert.deepEqual(calls, [primary, mirror, upload])
})

it('does not contact the dashboard if neither source is reachable', async (t) => {
  const calls: string[] = []
  t.mock.method(globalThis, 'fetch', async (url: string) => {
    calls.push(url)
    if (url === primary) throw new TypeError('Failed to fetch')
    return new Response(null, { status: 503 })
  })
  await assert.rejects(api.updatePricing(), /当前浏览器未能下载价目表.*导入文件/)
  assert.deepEqual(calls, [primary, mirror])
})

it('surfaces import errors without retrying the download or upload', async (t) => {
  const calls: string[] = []
  t.mock.method(globalThis, 'fetch', async (url: string) => {
    calls.push(url)
    if (url === primary) return new Response(raw)
    return Response.json({ error: '价目表正在更新，请稍候' }, { status: 400 })
  })
  await assert.rejects(api.updatePricing(), /价目表正在更新/)
  assert.deepEqual(calls, [primary, upload])
})
