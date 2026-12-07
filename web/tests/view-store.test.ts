/**
 * 数据看板 store：静默刷新语义。
 *
 * 定稿行为（见计划文档「刷新策略」）：
 * - silent 刷新不碰 `loading`（不出现骨架屏），旧数据不清空；
 * - 静默失败只记 error、保留旧数据；
 * - 切任务立即清空旧数据，避免把上一个任务的数字显示给新任务；
 * - 迟到的旧响应直接丢弃。
 */
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { createPinia, setActivePinia } from 'pinia'
import type { TaskView } from '@/types/view'
import { useViewStore } from '@/stores/view'

const { getTaskView } = vi.hoisted(() => ({ getTaskView: vi.fn() }))

vi.mock('@/api/view', () => ({
  getTaskView: (...args: unknown[]) => getTaskView(...args),
  previewTaskView: vi.fn(),
  listViewTemplates: vi.fn(),
  createViewTemplate: vi.fn(),
  updateViewTemplate: vi.fn(),
  deleteViewTemplate: vi.fn(),
  duplicateViewTemplate: vi.fn(),
  resetViewTemplate: vi.fn(),
  inferViewTemplate: vi.fn(),
}))

function viewFixture(label: string): TaskView {
  return {
    enabled: true,
    template: { id: 'builtin_quota', name: '璇玑额度', builtin: true },
    sample: { logId: 1, executedAt: Date.now(), status: 200, durationMs: 12, ok: true },
    card: [{ label, text: '1.81%' }],
    blocks: [],
    warnings: [],
    stale: false,
  }
}

function deferred<T>() {
  let resolve!: (value: T) => void
  let reject!: (error: unknown) => void
  const promise = new Promise<T>((res, rej) => {
    resolve = res
    reject = rej
  })
  return { promise, resolve, reject }
}

describe('view store 刷新语义', () => {
  beforeEach(() => {
    setActivePinia(createPinia())
    getTaskView.mockReset()
  })

  it('首次加载走 loading，之后静默刷新只置 refreshing', async () => {
    const store = useViewStore()
    getTaskView.mockResolvedValueOnce(viewFixture('flash'))
    await store.load('t1')
    expect(store.loading).toBe(false)
    expect(store.view?.card[0]?.label).toBe('flash')

    const pending = deferred<TaskView>()
    getTaskView.mockReturnValueOnce(pending.promise)
    const running = store.load('t1', { silent: true })
    expect(store.loading).toBe(false)
    expect(store.refreshing).toBe(true)
    // 旧数据还在屏幕上。
    expect(store.view?.card[0]?.label).toBe('flash')
    pending.resolve(viewFixture('pro'))
    await running
    expect(store.refreshing).toBe(false)
    expect(store.view?.card[0]?.label).toBe('pro')
  })

  it('静默刷新失败时保留旧数据，只记 error', async () => {
    const store = useViewStore()
    getTaskView.mockResolvedValueOnce(viewFixture('flash'))
    await store.load('t1')

    getTaskView.mockRejectedValueOnce(new Error('网络错误'))
    await store.load('t1', { silent: true })
    expect(store.error).toBe('网络错误')
    expect(store.view?.card[0]?.label).toBe('flash')
    expect(store.loading).toBe(false)
  })

  it('切任务立刻清空旧任务的数据', async () => {
    const store = useViewStore()
    getTaskView.mockResolvedValueOnce(viewFixture('flash'))
    await store.load('t1')

    const pending = deferred<TaskView>()
    getTaskView.mockReturnValueOnce(pending.promise)
    const running = store.load('t2')
    expect(store.view).toBeNull()
    expect(store.loading).toBe(true)
    pending.resolve(viewFixture('t2card'))
    await running
    expect(store.view?.card[0]?.label).toBe('t2card')
  })

  it('迟到的旧任务响应被丢弃', async () => {
    const store = useViewStore()
    const slow = deferred<TaskView>()
    getTaskView.mockReturnValueOnce(slow.promise)
    const slowLoad = store.load('t1')

    getTaskView.mockResolvedValueOnce(viewFixture('newest'))
    await store.load('t2')

    slow.resolve(viewFixture('stale'))
    await slowLoad
    expect(store.view?.card[0]?.label).toBe('newest')
  })

  it('clear 会清空状态', async () => {
    const store = useViewStore()
    getTaskView.mockResolvedValueOnce(viewFixture('flash'))
    await store.load('t1')
    store.clear()
    expect(store.view).toBeNull()
    expect(store.error).toBeNull()
    expect(store.taskId).toBeNull()
  })
})
