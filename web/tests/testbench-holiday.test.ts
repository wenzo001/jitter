/**
 * 试跑对话框的执行条件：节假日数据就绪时必须能选「仅工作日 / 仅休息日」。
 *
 * 回归背景：`ConditionFields` 少传 `holidayReady` 时会把选项全部禁用并提示
 * 「节假日数据未就绪」，而用户其实已经有当年数据 —— 试跑面板和任务表单
 * 必须用同一份判断。
 */
import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import { nextTick } from 'vue'
import { createPinia, setActivePinia } from 'pinia'
import { i18n } from '@/i18n'
import { useAppStore } from '@/stores/app'
import TestBenchDialog from '@/components/dialogs/TestBenchDialog.vue'
import type { HolidayStatus } from '@/types/system'

vi.mock('@/api/testbench', () => ({
  runTestBench: vi.fn(),
  listTestRuns: vi.fn().mockResolvedValue({ runs: [] }),
  getTestRun: vi.fn(),
}))

vi.mock('@/api/system', () => ({
  getSystemInfo: vi.fn(),
  getSystemEnvironment: vi.fn().mockResolvedValue({}),
  getHolidayStatus: vi.fn(),
  refreshHolidayStatus: vi.fn(),
}))

const NOT_READY = '节假日数据未就绪'

function holidayStatus(hasCurrentYear: boolean): HolidayStatus {
  return { years: [], hasCurrentYear }
}

async function mountWithHoliday(hasCurrentYear: boolean) {
  const pinia = createPinia()
  setActivePinia(pinia)
  const app = useAppStore()
  app.holiday = holidayStatus(hasCurrentYear)
  const wrapper = mount(TestBenchDialog, {
    attachTo: document.body,
    props: { open: true },
    global: { plugins: [i18n, pinia] },
  })
  await flushPromises()
  await nextTick()
  // 打开「模拟执行条件」，条件字段才会渲染。
  // 弹窗内容是 teleport 到 body 的，必须从 document 上找。
  const toggle = document.querySelector<HTMLElement>('[data-testid="testbench-precheck-switch"]')
  expect(toggle).not.toBeNull()
  toggle!.click()
  await flushPromises()
  await nextTick()
  return wrapper
}

afterEach(() => {
  document.body.replaceChildren()
})

describe('试跑对话框的节假日条件', () => {
  it('数据就绪时不再提示「未就绪」，工作日 / 休息日可选', async () => {
    const wrapper = await mountWithHoliday(true)
    expect(document.body.textContent ?? '').not.toContain(NOT_READY)
    const radios = Array.from(document.querySelectorAll('input[type="radio"]')) as HTMLInputElement[]
    expect(radios.length).toBeGreaterThan(0)
    expect(radios.every((radio) => !radio.disabled)).toBe(true)
    wrapper.unmount()
  }, 20_000)

  it('数据缺失时才禁用并提示', async () => {
    const wrapper = await mountWithHoliday(false)
    expect(document.body.textContent ?? '').toContain(NOT_READY)
    const radios = Array.from(document.querySelectorAll('input[type="radio"]')) as HTMLInputElement[]
    expect(radios.some((radio) => radio.disabled)).toBe(true)
    wrapper.unmount()
  }, 20_000)
})
