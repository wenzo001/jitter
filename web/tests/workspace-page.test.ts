/**
 * 接口调试工作区 · 主页面挂载冒烟（真实挂载 ApiWorkspace + Pinia，mock API）：
 * 左栏历史 / 接口库、顶部环境与 URL、预览 → 发送 → 结果、testid 稳定性。
 * 只验证与真实页面一致的组合行为；细节竞态见 workspace-store.test.ts。
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount, type VueWrapper } from '@vue/test-utils'
import { nextTick } from 'vue'
import { createPinia, setActivePinia } from 'pinia'
import { i18n } from '@/i18n'
import ApiWorkspace from '@/components/workspace/ApiWorkspace.vue'
import type {
  HistorySummary,
  PreviewResponse,
  ResolvedRequest,
  RunDraftResponse,
} from '@/types/workspace'
import { createEmptyDraft } from '@/types/workspace'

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

const mockListTasks = vi.hoisted(() => vi.fn())
vi.mock('@/api/workspace', () => api)
vi.mock('@/api/tasks', () => ({
  listTasks: (...args: unknown[]) => mockListTasks(...args),
}))

const RESOLVED: ResolvedRequest = {
  method: 'POST',
  url: 'https://api.example.com/users/42',
  headers: [
    { name: 'Content-Type', value: 'application/json' },
    { name: 'Authorization', value: 'Bearer demo' },
  ],
  body: '{"name":"张三"}',
  options: {
    insecure: null,
    redirect: null,
    timeoutMs: null,
    proxy: null,
    proxyAuthorization: null,
  },
  headerPlan: [
    { rowId: 'h1', name: 'Content-Type', value: 'application/json', action: 'sent', reason: '显式请求头' },
  ],
  actualCurl: "curl -X POST 'https://api.example.com/users/42' -H 'Content-Type: application/json' --data-raw '{\"name\":\"张三\"}'",
  templateCurl: "curl -X POST 'https://api.example.com/users/{{userId}}' -H 'Content-Type: application/json'",
}

const PREVIEW: PreviewResponse = {
  ok: true,
  main: RESOLVED,
  precheck: null,
  notify: null,
  variables: [
    { scope: 'environment', scopeId: 'env1', name: 'userId', value: '42', type: 'string' },
  ],
  warnings: [],
  errors: [],
  variableSnapshot: {
    environmentId: 'env1',
    environmentName: '测试环境',
    entries: [
      { scope: 'environment', scopeId: 'env1', name: 'userId', value: '42', type: 'string' },
    ],
    takenAt: 1234,
  },
}

const HISTORY: HistorySummary = {
  id: 'hist-1',
  attemptId: 'att-1',
  createdAt: Date.now() - 60_000,
  finishedAt: Date.now() - 59_000,
  source: 'manual',
  taskId: null,
  savedRequestId: null,
  name: '查询用户',
  method: 'POST',
  url: 'https://api.example.com/users/42',
  status: 200,
  durationMs: 25,
  sent: true,
  matched: true,
  skipped: false,
  outcome: 'success',
  error: null,
  pinnedAt: null,
  truncated: false,
  bodyBytes: 12,
}

const RUN: RunDraftResponse = {
  result: {
    steps: [
      {
        key: 'main',
        title: '主请求',
        status: 'ok',
        detail: 'HTTP 200',
        durationMs: 25,
        request: {
          method: 'POST',
          url: 'https://api.example.com/users/42',
          headers: { 'Content-Type': 'application/json' },
          body: '{"name":"张三"}',
        },
        response: {
          status: 200,
          headers: { 'content-type': 'application/json' },
          body: '{"ok":true,"name":"张三"}',
          truncated: false,
          error: null,
          aborted: false,
          durationMs: 25,
        },
      },
    ],
    summary: {
      matched: true,
      skipped: false,
      status: 200,
      error: null,
      totalMs: 25,
      notifySent: false,
      notifyFailed: false,
    },
  },
  test_run_id: null,
  history_id: 'hist-2',
  history_saved: true,
  history_error: null,
  historyId: 'hist-2',
  historySaved: true,
  historyError: null,
  sent: true,
  duplicate: false,
}

let wrapper: VueWrapper | null = null

beforeEach(() => {
  setActivePinia(createPinia())
  document.body.innerHTML = ''
  for (const fn of Object.values(api)) fn.mockReset()
  mockListTasks.mockReset()
  mockListTasks.mockResolvedValue({ tasks: [] })

  api.listEnvironments.mockResolvedValue({
    environments: [
      {
        id: 'env1',
        name: '测试环境',
        version: 1,
        createdAt: 1,
        updatedAt: 1,
        variableCount: 1,
        savedRequestCount: 0,
      },
    ],
  })
  api.getVariables.mockResolvedValue({
    global: [],
    environment: [
      {
        id: 'gv1',
        scope: 'environment',
        environmentId: 'env1',
        name: 'userId',
        value: '42',
        type: 'string',
        sortOrder: 0,
      },
    ],
  })
  api.listHistory.mockResolvedValue({
    items: [HISTORY],
    total: 1,
    page: 1,
    pageSize: 20,
    hasMore: false,
  })
  api.listCollections.mockResolvedValue({
    collections: [
      { id: 'col1', name: '用户中心', sortOrder: 0, requestCount: 1, createdAt: 1, updatedAt: 1 },
    ],
  })
  api.listSavedRequests.mockResolvedValue({ items: [] })
  api.previewDraft.mockResolvedValue(PREVIEW)
  api.runDraft.mockResolvedValue(RUN)
  api.getHistoryDetail.mockResolvedValue({ item: {} })
})

afterEach(() => {
  wrapper?.unmount()
  wrapper = null
  document.body.innerHTML = ''
})

async function mountPage() {
  const pinia = createPinia()
  setActivePinia(pinia)
  wrapper = mount(ApiWorkspace, {
    props: { active: true },
    global: { plugins: [pinia, i18n] },
    attachTo: document.body,
  })
  await flushPromises()
  await nextTick()
  return wrapper
}

describe('ApiWorkspace · 主页面组合冒烟', () => {
  it('首次激活才加载数据；左栏出现历史 / 分组，主区主要操作与 testid 可达', async () => {
    const page = await mountPage()
    expect(api.listHistory).toHaveBeenCalled()
    expect(api.listEnvironments).toHaveBeenCalled()
    expect(api.listSavedRequests).toHaveBeenCalled()

    for (const id of [
      'ws-new',
      'ws-import-curl',
      'ws-import-task',
      'ws-search',
      'ws-env-select',
      'ws-env-manage',
      'ws-method',
      'ws-url',
      'ws-send',
      'ws-preview',
      'ws-save-request',
      'ws-to-task',
      'ws-sync-task',
      'ws-copy-raw-curl',
      'ws-copy-template-curl',
      'ws-copy-actual-curl',
      'ws-history-panel',
      'ws-history-list',
      'ws-result',
      'ws-result-viewer',
    ]) {
      expect(page.find(`[data-testid="${id}"]`).exists(), `missing ${id}`).toBe(true)
    }

    const historyItem = page.find('[data-testid="ws-history-item"]')
    expect(historyItem.exists()).toBe(true)
    expect(historyItem.attributes('data-id')).toBe('hist-1')
    expect(historyItem.text()).toContain('查询用户')
    // 置顶按钮在历史列表中可达。
    expect(historyItem.find('[data-testid="ws-history-pin"]').exists()).toBe(true)
  })

  it('输入 URL → 预览通过 → 发送，结果区展示状态 / 目标 / 响应体；只发送一次', async () => {
    const page = await mountPage()
    const url = page.find('[data-testid="ws-url"]')
    await url.setValue('https://api.example.com/users/42')
    await nextTick()

    await page.find('[data-testid="ws-preview"]').trigger('click')
    await flushPromises()
    await nextTick()
    expect(api.previewDraft).toHaveBeenCalledTimes(1)
    expect(api.previewDraft.mock.calls[0][0].draft.http.url).toBe('https://api.example.com/users/42')

    const previewStrip = page.find('[data-testid="ws-preview-panel"]')
    expect(previewStrip.text()).toContain('预览通过')
    const target = page.find('[data-testid="ws-preview-target"]')
    expect(target.text()).toContain('https://api.example.com/users/42')

    await page.find('[data-testid="ws-send"]').trigger('click')
    await flushPromises()
    await nextTick()
    await flushPromises()

    expect(api.runDraft).toHaveBeenCalledTimes(1)
    const sent = api.runDraft.mock.calls[0][0]
    expect(sent.mode).toBe('draft')
    expect(sent.attemptId).toBeTruthy()
    expect(sent.sendNotify).toBe(false)
    expect(sent.draft.http.url).toBe('https://api.example.com/users/42')

    const result = page.find('[data-testid="ws-result"]')
    expect(result.text()).toContain('成功')
    expect(result.text()).toContain('HTTP 200')
    expect(result.find('[data-testid="ws-result-target"]').text()).toContain(
      'https://api.example.com/users/42',
    )
    expect(result.find('[data-testid="ws-result-body"]').exists()).toBe(true)
    expect(result.find('[data-testid="ws-result-body"]').text()).toContain('"ok": true')
    expect(result.find('[data-testid="ws-result-outcome"]').text()).toBe('成功')

    // 结果页签：响应头 / 实际请求 / 步骤均可达。
    await page.find('[data-testid="ws-result-tab-headers"]').trigger('click')
    await nextTick()
    expect(page.find('[data-testid="ws-result-headers"]').text()).toContain('content-type')
    await page.find('[data-testid="ws-result-tab-request"]').trigger('click')
    await nextTick()
    expect(page.find('[data-testid="ws-resolved-main"]').exists()).toBe(true)
    await page.find('[data-testid="ws-result-tab-steps"]').trigger('click')
    await nextTick()
    expect(page.find('[data-testid="ws-result-steps"]').exists()).toBe(true)
  })

  it('编辑草稿使预览失效；发送前重新预览（不会复用旧预览）', async () => {
    const page = await mountPage()
    await page.find('[data-testid="ws-url"]').setValue('https://api.example.com/users/42')
    await page.find('[data-testid="ws-preview"]').trigger('click')
    await flushPromises()
    expect(api.previewDraft).toHaveBeenCalledTimes(1)

    // 修改 URL：预览条变为过期状态。
    await page.find('[data-testid="ws-url"]').setValue('https://api.example.com/users/43')
    await nextTick()
    expect(page.find('[data-testid="ws-preview-panel"]').text()).toContain('预览已过期')

    api.previewDraft.mockClear()
    await page.find('[data-testid="ws-send"]').trigger('click')
    await flushPromises()
    await nextTick()
    await flushPromises()
    expect(api.previewDraft).toHaveBeenCalledTimes(1)
    expect(api.previewDraft.mock.calls[0][0].draft.http.url).toBe('https://api.example.com/users/43')
    expect(api.runDraft.mock.calls[0][0].draft.http.url).toBe('https://api.example.com/users/43')
  })

  it('接口库页签：分组筛选可达；新建 / 导入入口仍在', async () => {
    api.listCollections.mockResolvedValue({
      collections: [
        { id: 'col1', name: '用户中心', sortOrder: 0, requestCount: 2, createdAt: 1, updatedAt: 1 },
      ],
    })
    api.listSavedRequests.mockResolvedValue({
      items: [
        {
          id: 'saved-1',
          collectionId: 'col1',
          name: '查询用户',
          notes: '备注',
          method: 'POST',
          url: 'https://api.example.com/users/42',
          version: 1,
          createdAt: 1,
          updatedAt: 2,
        },
      ],
    })
    const page = await mountPage()
    await page.find('[data-testid="ws-side-tab-saved"]').trigger('click')
    await flushPromises()
    await nextTick()
    expect(page.find('[data-testid="ws-saved-list"]').exists()).toBe(true)
    const item = page.find('[data-testid="ws-saved-item"]')
    expect(item.exists()).toBe(true)
    expect(item.attributes('data-id')).toBe('saved-1')
    expect(item.text()).toContain('查询用户')
    expect(page.find('[data-testid="ws-collection-add"]').exists()).toBe(true)
    expect(page.find('[data-testid="ws-collection-item"]').text()).toContain('用户中心')
  })

  it('cURL 视图：编辑原文 → 应用解析（由 store 接管）→ 草稿与工具栏同步并显示参数来源', async () => {
    const parsed = createEmptyDraft('curl')
    parsed.http.method = 'POST'
    parsed.http.url = 'https://api.example.com/curled'
    api.parseCurl.mockResolvedValue({
      draft: parsed,
      params: [{ flag: '-X', kind: 'applied', detail: 'POST' }],
      warnings: [],
      errors: [],
    })
    const page = await mountPage()
    await page.find('[data-testid="ws-editor-mode-curl"]').trigger('click')
    await nextTick()
    const input = page.find('[data-testid="ws-curl-input"]')
    expect(input.exists()).toBe(true)
    await input.setValue("curl -X POST 'https://api.example.com/curled'")
    await nextTick()
    await page.find('[data-testid="ws-curl-apply"]').trigger('click')
    await flushPromises()
    await nextTick()
    await flushPromises()

    expect(api.parseCurl).toHaveBeenCalledWith("curl -X POST 'https://api.example.com/curled'")
    expect((page.find('[data-testid="ws-url"]').element as HTMLInputElement).value).toBe(
      'https://api.example.com/curled',
    )
    expect(page.find('[data-testid="ws-curl-params"]').exists()).toBe(true)
    expect(page.find('[data-testid="ws-curl-params"]').text()).toContain('-X')
    expect(page.find('[data-testid="ws-curl-errors"]').exists()).toBe(false)
  })
})
