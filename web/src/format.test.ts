import assert from 'node:assert/strict'
import { describe, it } from 'node:test'
import {
  DEFAULT_TZ,
  fmtSessionSpan,
  fmtTime,
  fmtTimeTick,
  normalizeDisplayTz,
  parseUtcOffsetMinutes,
  shiftActivityGrid,
  tzOffsetMinutes,
} from './format.ts'

describe('parseUtcOffsetMinutes', () => {
  it('parses east and west offsets', () => {
    assert.equal(parseUtcOffsetMinutes('+08:00'), 480)
    assert.equal(parseUtcOffsetMinutes('-05:30'), -330)
    assert.equal(parseUtcOffsetMinutes('UTC+8'), null)
  })
})

describe('display timezone', () => {
  it('defaults to CST (+08:00) and switches cleanly to UTC', () => {
    assert.equal(DEFAULT_TZ, 'CST')
    assert.equal(normalizeDisplayTz(undefined), 'CST')
    assert.equal(normalizeDisplayTz('UTC'), 'UTC')
    assert.equal(tzOffsetMinutes('CST'), 480)
    assert.equal(tzOffsetMinutes('UTC'), 0)
    assert.equal(fmtTime('2026-01-15T16:05:06Z'), '2026/01/16 00:05:06')
    assert.equal(fmtTime('2026-01-15T16:05:06Z', 'UTC'), '2026/01/15 16:05:06')
    assert.equal(fmtTimeTick('2026-01-15T16:05:06Z', true, 'CST'), '01/16 00:05')
    assert.equal(fmtTimeTick('2026-01-15T16:05:06Z', true, 'UTC'), '01/15 16:05')
  })

  it('shifts 7x24 activity cells across day boundaries', () => {
    const cells = [
      { dow: 0, hour: 20, tokens: 100 }, // 周日 20:00 UTC → 周一 04:00 CST
      { dow: 6, hour: 18, tokens: 250 }, // 周六 18:00 UTC → 周日 02:00 CST
    ]
    const utcGrid = shiftActivityGrid(cells, 'UTC')
    assert.equal(utcGrid[0][20], 100)
    assert.equal(utcGrid[6][18], 250)

    const cstGrid = shiftActivityGrid(cells, 'CST')
    assert.equal(cstGrid[1][4], 100)
    assert.equal(cstGrid[0][2], 250)
  })
})

describe('fmtSessionSpan', () => {
  it('same day omits the second date', () => {
    assert.equal(
      fmtSessionSpan('2026-08-23T17:20:33Z', '2026-08-23T17:20:58Z', 'CST'),
      '8/24 01:20:33-01:20:58',
    )
    assert.equal(
      fmtSessionSpan('2026-08-23T17:20:33Z', '2026-08-23T17:20:58Z', 'UTC'),
      '8/23 17:20:33-17:20:58',
    )
  })

  it('cross-day repeats both dates', () => {
    assert.equal(
      fmtSessionSpan('2026-08-23T15:20:33Z', '2026-08-23T17:20:58Z', '+08:00'),
      '8/23 23:20:33 ~ 8/24 01:20:58',
    )
  })
})

describe('24 小时制时间', () => {
  it('fmtTime 固定输出补零的 24 小时制', () => {
    for (const iso of [
      '2026-01-15T00:05:06Z',
      '2026-01-15T12:05:06Z',
      '2026-01-15T13:05:06Z',
      '2026-01-15T23:05:06Z',
    ]) {
      assert.match(fmtTime(iso), /^\d{4}\/\d{2}\/\d{2} ([01]\d|2[0-3]):[0-5]\d:[0-5]\d$/)
    }
  })

  it('趋势刻度在短窗口显示 24 小时制', () => {
    assert.match(fmtTimeTick('2026-01-15T13:05:06Z', true), /^\d{2}\/\d{2} ([01]\d|2[0-3]):[0-5]\d$/)
    assert.match(fmtTimeTick('2026-01-15T13:05:06Z', false), /^\d{2}\/\d{2}$/)
  })
})
