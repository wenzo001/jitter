/**
 * 防休眠状态回归（阶段 7）：
 * - UI 必须区分「已开启但未生效（Desired）」「已生效（Active）」「降级（Degraded）」「不支持」；
 * - 不得把 desired 当 active；设置 GET 失败（无状态读数）时不得伪装成已生效；
 * - 中英文案成对存在。
 */
import { describe, expect, it } from 'vitest'
import zhCN from '@/locales/zh-CN'
import enUS from '@/locales/en-US'
import { preventSleepStatusKey } from '@/components/dialogs/SettingsDialog.vue'
import type { PreventSleepStatus } from '@/components/dialogs/SettingsDialog.vue'

function statusOf(overrides: Partial<PreventSleepStatus> = {}): PreventSleepStatus {
  return {
    desired: true,
    active: true,
    state: 'active',
    onAcPower: true,
    reason: null,
    ...overrides,
  }
}

describe('防休眠状态映射', () => {
  it('真实生效映射到 active 文案', () => {
    expect(preventSleepStatusKey(statusOf())).toBe('settings.sleepStateActive')
  })

  it('已开启未生效（电池 / 未轮询）映射到 pending 文案，而不是 active', () => {
    const key = preventSleepStatusKey(
      statusOf({ active: false, state: 'desired', onAcPower: false }),
    )
    expect(key).toBe('settings.sleepStatePending')
    expect(key).not.toBe('settings.sleepStateActive')
  })

  it('降级与不支持各有独立文案', () => {
    expect(preventSleepStatusKey(statusOf({ state: 'degraded', active: false }))).toBe(
      'settings.sleepStateDegraded',
    )
    expect(preventSleepStatusKey(statusOf({ state: 'unsupported', active: false }))).toBe(
      'settings.sleepStateUnsupported',
    )
  })

  it('期望为关（desired=false）时不显示生效文案', () => {
    expect(preventSleepStatusKey(statusOf({ desired: false, active: false, state: 'desired' })))
      .toBe('')
  })

  it('设置 GET 失败（无状态读数）不得伪装成已生效', () => {
    expect(preventSleepStatusKey(undefined)).toBe('')
    expect(preventSleepStatusKey(null)).toBe('')
  })
})

describe('防休眠状态文案（中英文成对）', () => {
  const keys = [
    'sleepStateActive',
    'sleepStatePending',
    'sleepStateDegraded',
    'sleepStateUnsupported',
  ] as const

  it('中英文均提供四个状态文案', () => {
    for (const key of keys) {
      expect(zhCN.settings[key], `zh settings.${key}`).toBeTruthy()
      expect(enUS.settings[key], `en settings.${key}`).toBeTruthy()
    }
  })

  it('中文区分「已生效」和「未生效」', () => {
    expect(zhCN.settings.sleepStateActive).toContain('已生效')
    expect(zhCN.settings.sleepStatePending).toContain('未生效')
    expect(zhCN.settings.sleepStateActive).not.toBe(zhCN.settings.sleepStatePending)
  })

  it('英文区分 active 与 not in effect', () => {
    expect(enUS.settings.sleepStateActive.toLowerCase()).toContain('active')
    expect(enUS.settings.sleepStatePending.toLowerCase()).toContain('not')
  })
})
