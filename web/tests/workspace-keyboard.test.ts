/**
 * Review F7 回归：历史 / 接口库行内按钮回车、空格不冒泡触发「打开详情 / 接口」与 dirty 守卫；
 * 环境管理行的键盘选择同样只响应行本身，行内按钮不误触发行选择。
 */
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount, type VueWrapper } from '@vue/test-utils'
import { nextTick } from 'vue'
import { createPinia, setActivePinia } from 'pinia'
import { i18n } from '@/i18n'
import HistoryPanel from '@/components/workspace/HistoryPanel.vue'
import SavedPanel from '@/components/workspace/SavedPanel.vue'
import EnvironmentDialog from '@/components/workspace/EnvironmentDialog.vue'
import { useWorkspaceStore } from '@/stores/workspace'
import {
  cloneDraft,
  createEmptyDraft,
  normalizeHistoryDetail,
  type HistoryDetail,
  type HistorySummary,
  type SavedRequestSummary,
} from '@/types/workspace'

const api = vi.hoisted(() => ({
  parseCurl: vi.fn(),
  previewDraft: vi.fn(),
  getTaskDraft: vi.fn(),
  runDraft: vi.fn(),
  listHistory: vi.fn(),
  listTaskHistory: vi.fn(),
  getHistoryDetail: vi.fn(),
  pinHistory: vi.fn(),
  deleteHistory: vi.fn(),
  previewHistoryCleanup: vi.fn(),
  cleanupHistory: vi.fn(),
  listCollections: vi.fn(),
  createCollection: vi.fn(),
  updateCollection: vi.fn(),
  deleteCollection: vi.fn(),
  listSavedRequests: vi.fn(),
  getSavedRequest: vi.fn(),
  createSavedRequest: vi.fn(),
  updateSavedRequest: vi.fn(),
  deleteSavedRequest: vi.fn(),
  listEnvironments: vi.fn(),
  createEnvironment: vi.fn(),
  updateEnvironment: vi.fn(),
  deleteEnvironment: vi.fn(),
  getVariables: vi.fn(),
  saveVariables: vi.fn(),
  getTaskForSync: vi.fn(),
  saveTaskSync: vi.fn(),
}))

vi.mock('@/api/workspace', () => api)
vi.mock('@/api/tasks', () => ({ listTasks: vi.fn().mockResolvedValue({ tasks: [] }) }))

let wrapper: VueWrapper | null = null

beforeEach(() => {
  setActivePinia(createPinia())
  for (const fn of Object.values(api)) fn.mockReset()
  api.getVariables.mockResolvedValue({ global: [], environment: [] })
  api.listEnvironments.mockResolvedValue({ environments: [] })
  api.pinHistory.mockResolvedValue({ item: historySummary('h1') })
  api.deleteHistory.mockResolvedValue({ ok: true })
  api.getHistoryDetail.mockResolvedValue({ item: historyDetail('h1') })
})

function press(element: Element, key: string): KeyboardEvent {
  const event = new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true })
  element.dispatchEvent(event)
  return event
}

function historySummary(id: string): HistorySummary {
  return {
    id,
    attemptId: `att-${id}`,
    createdAt: 2000,
    finishedAt: 2100,
    source: 'manual',
    taskId: null,
    savedRequestId: null,
    name: `记录 ${id}`,
    method: 'GET',
    url: `https://api.example.com/${id}`,
    status: 200,
    durationMs: 12,
    sent: true,
    matched: true,
    skipped: false,
    outcome: 'success',
    error: null,
    pinnedAt: null,
    truncated: false,
    bodyBytes: 2,
  }
}

function historyDetail(id: string): HistoryDetail {
  const detail = normalizeHistoryDetail({
    item: {
      ...historySummary(id),
      draft: null,
      variableSnapshot: null,
      resolved: null,
      summary: null,
      steps: '[]',
      responseBody: null,
      responseHeaders: null,
      requestHeaders: null,
      requestBody: null,
    },
  })
  if (!detail) throw new Error('bad history fixture')
  return detail
}

function savedSummary(id: string): SavedRequestSummary {
  return {
    id,
    collectionId: null,
    name: `接口 ${id}`,
    notes: '',
    method: 'GET',
    url: `https://api.example.com/${id}`,
    version: 1,
    createdAt: 1,
    updatedAt: 1,
  }
}

describe('Review F7 · HistoryPanel 行内按钮键盘不冒泡', () => {
  it('行本身 Enter / Space 打开详情；置顶、删除按钮的 Enter / Space 不打开且不阻止按钮默认行为', async () => {
    const pinia = createPinia()
    setActivePinia(pinia)
    const store = useWorkspaceStore()
    store.historyItems = [historySummary('h1'), historySummary('h2')]
    store.historyTotal = 2
    store.historyLoaded = true

    wrapper = mount(HistoryPanel, {
      global: { plugins: [pinia, i18n], stubs: { teleport: true } },
    })
    await nextTick()

    const row = wrapper.find('[data-testid="ws-history-item"][data-id="h1"]')
    expect(row.exists()).toBe(true)
    // 行本身 Enter：打开详情。
    const rowEvent = press(row.element, 'Enter')
    expect(rowEvent.defaultPrevented).toBe(true)
    await flushPromises()
    expect(api.getHistoryDetail).toHaveBeenCalledTimes(1)
    expect(api.getHistoryDetail).toHaveBeenCalledWith('h1')
    expect(store.historyDetailId).toBe('h1')

    // 重置状态，验证行内按钮。
    store.closeHistoryDetail()
    api.getHistoryDetail.mockClear()

    const pin = wrapper.find('[data-testid="ws-history-pin"][data-id="h1"]')
    expect(pin.exists()).toBe(true)
    for (const key of ['Enter', ' ']) {
      const event = press(pin.element, key)
      // 没有被行处理器 preventDefault，浏览器原生按钮激活仍可工作。
      expect(event.defaultPrevented).toBe(false)
      await nextTick()
      await flushPromises()
    }
    expect(api.getHistoryDetail).not.toHaveBeenCalled()
    expect(store.historyDetailId).toBeNull()

    const del = wrapper.find('[data-testid="ws-history-item-delete"][data-id="h1"]')
    expect(del.exists()).toBe(true)
    for (const key of ['Enter', ' ']) {
      const event = press(del.element, key)
      expect(event.defaultPrevented).toBe(false)
      await nextTick()
      await flushPromises()
    }
    expect(api.getHistoryDetail).not.toHaveBeenCalled()
    expect(store.historyDetailId).toBeNull()
    // 未触发删除调用。
    expect(api.deleteHistory).not.toHaveBeenCalled()

    // 行本身 Space 仍能打开。
    const spaceRow = press(wrapper.find('[data-testid="ws-history-item"][data-id="h2"]').element, ' ')
    expect(spaceRow.defaultPrevented).toBe(true)
    await flushPromises()
    expect(api.getHistoryDetail).toHaveBeenLastCalledWith('h2')
    expect(store.historyDetailId).toBe('h2')
  })
})

describe('Review F7 · SavedPanel 行内按钮键盘不触发打开 / dirty 守卫', () => {
  it('编辑 / 复制 / 删除按钮的 Enter / Space 不打开接口；行本身 Enter 才触发 dirty 守卫', async () => {
    const pinia = createPinia()
    setActivePinia(pinia)
    const store = useWorkspaceStore()
    store.savedRequests = [savedSummary('s1')]
    store.savedLoaded = true
    store.collections = []
    store.savedFilter = { q: '', collectionId: null }

    // 制造 dirty 草稿，并注册替换守卫（ApiWorkspace 里的真实守卫行为）。
    const draft = createEmptyDraft('manual')
    draft.http.url = 'https://draft.example.com/before'
    store.loadDraft(draft)
    store.draft = cloneDraft({
      ...store.draft,
      http: { ...store.draft.http, url: 'https://draft.example.com/unsaved' },
    })
    expect(store.dirty).toBe(true)
    const guard = vi.fn(async (_action: () => void | Promise<void>) => false)
    store.setReplaceGuard(guard)

    wrapper = mount(SavedPanel, {
      global: { plugins: [pinia, i18n], stubs: { teleport: true } },
    })
    await nextTick()

    for (const [testId, key] of [
      ['ws-saved-edit', 'Enter'],
      ['ws-saved-edit', ' '],
      ['ws-saved-duplicate', 'Enter'],
      ['ws-saved-duplicate', ' '],
      ['ws-saved-delete', 'Enter'],
      ['ws-saved-delete', ' '],
    ] as const) {
      const button = wrapper.find(`[data-testid="${testId}"]`)
      expect(button.exists(), `missing ${testId}`).toBe(true)
      const event = press(button.element, key)
      // 行内按钮的按键不能冒泡为「打开接口」，也不能阻止浏览器原生按钮激活。
      expect(event.defaultPrevented).toBe(false)
      await nextTick()
      await flushPromises()
    }
    expect(guard).not.toHaveBeenCalled()
    expect(api.getSavedRequest).not.toHaveBeenCalled()
    expect(store.dirty).toBe(true)
    // 没有误打开编辑 / 删除弹窗（编辑弹窗内容不出现）。
    expect(wrapper.find('[data-testid="ws-saved-edit-dialog"]').exists()).toBe(false)

    // 行本身 Enter：走守卫（dirty），守卫拒绝时不加载接口。
    const row = wrapper.find('[data-testid="ws-saved-item"][data-id="s1"]')
    const rowEvent = press(row.element, 'Enter')
    expect(rowEvent.defaultPrevented).toBe(true)
    await flushPromises()
    expect(guard).toHaveBeenCalledTimes(1)
    expect(api.getSavedRequest).not.toHaveBeenCalled()
    // 没有越过守卫改动草稿。
    expect(store.draft.http.url).toBe('https://draft.example.com/unsaved')
  })
})

describe('Review F7 · EnvironmentDialog 环境行键盘选择', () => {
  it('行内改名 / 删除按钮的 Enter / Space 不切换环境；行本身 Enter / Space 才选择', async () => {
    const pinia = createPinia()
    setActivePinia(pinia)
    const store = useWorkspaceStore()
    store.environmentSelection = 'env1'
    api.listEnvironments.mockResolvedValue({
      environments: [
        { id: 'env1', name: '测试环境', version: 1, createdAt: 1, updatedAt: 1, variableCount: 0, savedRequestCount: 0 },
        { id: 'env2', name: '预发环境', version: 1, createdAt: 2, updatedAt: 2, variableCount: 0, savedRequestCount: 0 },
      ],
    })

    wrapper = mount(EnvironmentDialog, {
      props: { open: true },
      global: { plugins: [pinia, i18n], stubs: { teleport: true } },
    })
    await flushPromises()
    await nextTick()
    await flushPromises()

    const env2 = () => wrapper!.find('[data-testid="ws-env-item"][data-id="env2"]')
    expect(env2().exists()).toBe(true)
    expect(env2().classes('is-active')).toBe(false)

    // 行内按钮：不选中 env2，也不阻止按钮默认行为。
    const rename = env2().find('[data-testid="ws-env-rename"]')
    for (const key of ['Enter', ' ']) {
      const event = press(rename.element, key)
      expect(event.defaultPrevented).toBe(false)
      await nextTick()
      await flushPromises()
    }
    expect(env2().classes('is-active')).toBe(false)

    const del = env2().find('[data-testid="ws-env-delete"]')
    for (const key of ['Enter', ' ']) {
      const event = press(del.element, key)
      expect(event.defaultPrevented).toBe(false)
      await nextTick()
      await flushPromises()
    }
    expect(env2().classes('is-active')).toBe(false)
    // 没有误触发删除（未出现二次确认）。
    expect(wrapper.find('[data-testid="ws-env-dialog"]').exists()).toBe(true)
    expect(api.deleteEnvironment).not.toHaveBeenCalled()

    // 行本身 Enter：选中 env2。
    const rowEvent = press(env2().element, 'Enter')
    expect(rowEvent.defaultPrevented).toBe(true)
    await nextTick()
    await flushPromises()
    expect(env2().classes('is-active')).toBe(true)
  })
})
