import assert from 'node:assert/strict'
import { describe, it } from 'node:test'
import { buildUrlSearch, hasUrlDashboardParams, parseUrlState } from './urlState.ts'
import { resolveCustom, resolvePreset } from './timeRange.ts'

describe('urlState', () => {
  const now = new Date('2026-08-20T12:00:00Z')
  const cst = 480

  it('parses preset, filters, and metric from search', () => {
    const s = parseUrlState('?range=30d&source=claude-code&model=claude-opus-5&metric=cost', now, cst)
    assert.equal(s.range?.preset, '30d')
    assert.equal(s.source, 'claude-code')
    assert.equal(s.model, 'claude-opus-5')
    assert.equal(s.metric, 'cost')
  })

  it('parses custom range with from/to ymd', () => {
    const s = parseUrlState('?range=custom&from=2026-08-01&to=2026-08-10&project=ai-usage', now, cst)
    assert.equal(s.range?.preset, 'custom')
    assert.equal(s.project, 'ai-usage')
  })

  it('omits defaults when building search string', () => {
    const q = buildUrlSearch(
      {
        applied: { ...resolvePreset('7d', now, cst), preset: '7d' },
        host: 'all',
        source: '',
        model: '',
        project: '',
        metric: 'tokens',
      },
      cst,
    )
    assert.equal(q, '')
  })

  it('round-trips custom range and filters', () => {
    const applied = { ...resolveCustom('2026-08-05', '2026-08-12', now, cst), preset: 'custom' as const }
    const q = buildUrlSearch(
      {
        applied,
        host: 'host1',
        source: 'codex',
        model: 'gpt-5.4',
        project: 'demo',
        metric: 'cost',
      },
      cst,
    )
    const parsed = parseUrlState(q, now, cst)
    assert.equal(parsed.range?.preset, 'custom')
    assert.equal(parsed.host, 'host1')
    assert.equal(parsed.source, 'codex')
    assert.equal(parsed.model, 'gpt-5.4')
    assert.equal(parsed.project, 'demo')
    assert.equal(parsed.metric, 'cost')
  })

  it('detects whether URL search contains dashboard params', () => {
    assert.equal(hasUrlDashboardParams(''), false)
    assert.equal(hasUrlDashboardParams('?unrelated=1'), false)
    assert.equal(hasUrlDashboardParams('?source=codex'), true)
    assert.equal(hasUrlDashboardParams('?range=30d'), true)
  })

  it('ignores host and project params in public mode', () => {
    assert.equal(hasUrlDashboardParams('?host=workpc&project=secret', { publicMode: true }), false)
    assert.equal(hasUrlDashboardParams('?range=today&host=workpc', { publicMode: true }), true)
    const s = parseUrlState(
      '?range=today&host=workpc&project=secret&source=codex&model=gpt-5.4&metric=cost',
      now,
      cst,
      { publicMode: true },
    )
    assert.equal(s.range?.preset, 'today')
    assert.equal(s.host, undefined)
    assert.equal(s.project, undefined)
    assert.equal(s.source, 'codex')
    assert.equal(s.model, 'gpt-5.4')
    assert.equal(s.metric, 'cost')
  })
})
