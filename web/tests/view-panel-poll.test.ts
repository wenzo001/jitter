/**
 * 看板刷新策略的回归测试（用户确认过的行为）：
 *
 * 1. 打开页面 / 选中任务：**立即执行一次查询**（runTask + 重读看板）；
 * 2. 页面可见且选中：按右侧间隔（默认 10 秒）**反复执行查询**；
 * 3. 页面切到后台：**一次都不执行**（定时器暂停）；
 * 4. 切回前台：**补查一次**。
 *
 * 注意：这里只管界面驱动的查询。任务自己的定时执行由 Rust 调度器按计划进行，
 * 与浏览器开不开无关。
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { i18n } from '@/i18n'
import type { TaskView } from '@/types/view'
import DataViewPanel from '@/components/view/DataViewPanel.vue'
import { useViewStore } from '@/stores/view'

const { getTaskView, runTask } = vi.hoisted(() => ({
  getTaskView: vi.fn(),
  runTask: vi.fn(),
}))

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

vi.mock('@/api/tasks', () => ({
  runTask: (...args: unknown[]) => runTask(...args),
  listTasks: vi.fn(),
  reorderTasks: vi.fn(),
  listLogs: vi.fn(),
  getLogDetail: vi.fn(),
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

function mountPanel(extraProps: Record<string, unknown> = {}) {
  return mount(DataViewPanel, {
    props: { taskId: 't1', taskName: '额度查询', ...extraProps },
    global: { plugins: [i18n, createPinia()] },
  })
}

describe('看板刷新策略', () => {
  beforeEach(() => {
    vi.useFakeTimers()
    localStorage.clear()
    setActivePinia(createPinia())
    getTaskView.mockReset()
    runTask.mockReset()
    getTaskView.mockResolvedValue(viewFixture())
    runTask.mockResolvedValue({ ok: true, matched: true, skipped: false, status: 200 })
    setVisibility('visible')
  })

  afterEach(() => {
    vi.useRealTimers()
  })

  it('打开页面/选中任务时立即执行一次查询', async () => {
    const wrapper = mountPanel()
    await flushPromises()
    expect(runTask).toHaveBeenCalledTimes(1)
    expect(runTask).toHaveBeenCalledWith('t1')
    // 查询完要重读看板（拿到新数字）。
    expect(getTaskView).toHaveBeenCalled()
    expect(wrapper.text()).toContain('1.81%')
    wrapper.unmount()
  })

  it('可见时按 10 秒间隔反复执行查询', async () => {
    const wrapper = mountPanel()
    await flushPromises()
    expect(runTask).toHaveBeenCalledTimes(1)

    await vi.advanceTimersByTimeAsync(10_000)
    await flushPromises()
    expect(runTask).toHaveBeenCalledTimes(2)

    await vi.advanceTimersByTimeAsync(20_000)
    await flushPromises()
    expect(runTask).toHaveBeenCalledTimes(4)
    wrapper.unmount()
  })

  it('查询未返回时切走任务，不会用旧任务的结果覆盖看板', async () => {
    // 第一个任务（t1）的查询先挂起，模拟"跑得慢"。
    let resolveFirst!: (value: unknown) => void
    const first = new Promise((resolve) => {
      resolveFirst = resolve
    })
    runTask.mockReturnValueOnce(first)

    const wrapper = mountPanel()
    await flushPromises()

    // 切到另一个展示任务：它会发起自己的查询并加载自己的看板。
    await wrapper.setProps({ taskId: 't2', taskName: '另一个任务' })
    await flushPromises()
    const store = useViewStore()
    expect(store.taskId).toBe('t2')

    // 旧任务的查询这时才返回：绝不能把 store 切回 t1。
    resolveFirst({ ok: true, matched: true, skipped: false, status: 200 })
    await flushPromises()
    expect(store.taskId).toBe('t2')
    expect(getTaskView.mock.calls.at(-1)?.[0]).toBe('t2')
    wrapper.unmount()
  })

  it('停用 / 暂停中的任务不自动查询，手动点「刷新」才查', async () => {
    const wrapper = mountPanel({ autoQuery: false })
    await flushPromises()
    expect(runTask).not.toHaveBeenCalled()

    const refreshButton = wrapper
      .findAll('button')
      .find((button) => /刷\s*新/.test(button.text()))
    expect(refreshButton).toBeTruthy()
    await refreshButton!.trigger('click')
    await flushPromises()
    expect(runTask).toHaveBeenCalledTimes(1)
    wrapper.unmount()
  })

  it('折叠后切任务/回到前台都不自动查询，手动刷新仍可查询', async () => {
    localStorage.setItem('jitter.view.collapsed', 'true')
    const wrapper = mountPanel()
    await flushPromises()
    expect(runTask).not.toHaveBeenCalled()

    await wrapper.setProps({ taskId: 't2', taskName: '另一个任务' })
    await flushPromises()
    await vi.advanceTimersByTimeAsync(60_000)
    expect(runTask).not.toHaveBeenCalled()

    setVisibility('hidden')
    setVisibility('visible')
    await flushPromises()
    expect(runTask).not.toHaveBeenCalled()

    const refreshButton = wrapper
      .findAll('button')
      .find((button) => /刷\s*新/.test(button.text()))
    expect(refreshButton).toBeTruthy()
    await refreshButton!.trigger('click')
    await flushPromises()
    expect(runTask).toHaveBeenCalledTimes(1)
    expect(runTask).toHaveBeenCalledWith('t2')
    wrapper.unmount()
  })

  it('切到后台后一次都不执行', async () => {
    const wrapper = mountPanel()
    await flushPromises()
    const before = runTask.mock.calls.length

    setVisibility('hidden')
    await flushPromises()
    // 后台停留 5 分钟：一轮都不该跑。
    await vi.advanceTimersByTimeAsync(5 * 60_000)
    await flushPromises()
    expect(runTask.mock.calls.length).toBe(before)
    wrapper.unmount()
  })

  it('切回前台补查一次，且不清空旧数据', async () => {
    const wrapper = mountPanel()
    await flushPromises()
    setVisibility('hidden')
    await vi.advanceTimersByTimeAsync(60_000)
    const before = runTask.mock.calls.length

    setVisibility('visible')
    await flushPromises()
    expect(runTask.mock.calls.length).toBe(before + 1)
    // 静默：没有进入 loading 态（否则会显示「读取中…」），旧数字一直在。
    expect(wrapper.text()).not.toContain('读取中')
    expect(wrapper.text()).toContain('1.81%')
    wrapper.unmount()
  })
})
