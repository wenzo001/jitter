/**
 * 看板刷新策略的回归测试（用户明确要求确认的行为）：
 *
 * 1. 页面可见时：初始加载 1 次，之后按间隔轮询；
 * 2. 页面切到后台（hidden）：**一次请求都不发**（定时器暂停）；
 * 3. 切回前台（visible）：**只补一次**静默刷新；
 * 4. 静默刷新不置 loading（不出现骨架屏/不闪）。
 *
 * 注意：这里只管「界面请求」。定时任务本身由 Rust 进程里的调度器按计划执行，
 * 跟浏览器开不开无关。
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { i18n } from '@/i18n'
import type { TaskView } from '@/types/view'
import DataViewPanel from '@/components/view/DataViewPanel.vue'

const { getTaskView } = vi.hoisted(() => ({ getTaskView: vi.fn() }))

vi.mock('@/api/view', () => ({
  getTaskView: (...args: unknown[]) => getTaskView(...args),
  previewTaskView: vi.fn(),
  listViewTemplates: vi.fn().mockResolvedValue({ templates: [] }),
  createViewTemplate: vi.fn(),
  updateViewTemplate: vi.fn(),
  deleteViewTemplate: vi.fn(),
  duplicateViewTemplate: vi.fn(),
  resetViewTemplate: vi.fn(),
  inferViewTemplate: vi.fn(),
}))

function viewFixture(): TaskView {
  return {
    enabled: true,
    template: { id: null, name: '璇玑额度', builtin: false },
    sample: { logId: 1, executedAt: Date.now(), status: 200, durationMs: 3, ok: true },
    card: [{ label: 'flash', text: '1.81%' }],
    blocks: [],
    warnings: [],
    stale: false,
  }
}

function setVisibility(state: 'visible' | 'hidden'): void {
  Object.defineProperty(document, 'visibilityState', {
    configurable: true,
    get: () => state,
  })
  Object.defineProperty(document, 'hidden', {
    configurable: true,
    get: () => state === 'hidden',
  })
  document.dispatchEvent(new Event('visibilitychange'))
}

function mountPanel() {
  return mount(DataViewPanel, {
    props: { taskId: 't1', taskName: '额度查询' },
    global: { plugins: [i18n, createPinia()] },
  })
}

describe('看板刷新策略', () => {
  beforeEach(() => {
    vi.useFakeTimers()
    setActivePinia(createPinia())
    getTaskView.mockReset()
    getTaskView.mockResolvedValue(viewFixture())
    setVisibility('visible')
  })

  afterEach(() => {
    vi.useRealTimers()
  })

  it('可见时初始加载一次，之后按 10 秒轮询', async () => {
    const wrapper = mountPanel()
    await flushPromises()
    expect(getTaskView).toHaveBeenCalledTimes(1)

    await vi.advanceTimersByTimeAsync(10_000)
    expect(getTaskView).toHaveBeenCalledTimes(2)

    await vi.advanceTimersByTimeAsync(20_000)
    expect(getTaskView).toHaveBeenCalledTimes(4)
    wrapper.unmount()
  })

  it('切到后台后一次请求都不发', async () => {
    const wrapper = mountPanel()
    await flushPromises()
    const before = getTaskView.mock.calls.length

    setVisibility('hidden')
    await flushPromises()
    // 后台停留 5 分钟：一轮都不该发。
    await vi.advanceTimersByTimeAsync(5 * 60_000)
    expect(getTaskView.mock.calls.length).toBe(before)
    wrapper.unmount()
  })

  it('切回前台只补一次静默刷新，且不进入 loading', async () => {
    const wrapper = mountPanel()
    await flushPromises()
    setVisibility('hidden')
    await vi.advanceTimersByTimeAsync(60_000)
    const before = getTaskView.mock.calls.length

    setVisibility('visible')
    await flushPromises()
    expect(getTaskView.mock.calls.length).toBe(before + 1)
    // 静默刷新：没有骨架屏文案（loading 态才显示「读取中…」）。
    expect(wrapper.text()).not.toContain('读取中')
    expect(wrapper.text()).toContain('1.81%')
    wrapper.unmount()
  })
})
