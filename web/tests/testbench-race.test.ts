import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import { nextTick } from 'vue'
import { createPinia, setActivePinia } from 'pinia'
import { i18n } from '@/i18n'
import { emptyCondition } from '@/types/form'
import { createEmptyDraft } from '@/types/workspace'
import TestBenchDialog from '@/components/dialogs/TestBenchDialog.vue'

const api = vi.hoisted(() => ({
  parseCurl: vi.fn(),
  previewDraft: vi.fn(),
  runDraft: vi.fn(),
  getTaskDraft: vi.fn(),
  listHistory: vi.fn(),
  listTaskHistory: vi.fn(),
  getHistoryDetail: vi.fn(),
}))
vi.mock('@/api/workspace', () => api)
vi.mock('@/api/testbench', () => ({
  runTestBench: vi.fn(),
  listTestRuns: vi.fn().mockResolvedValue({ runs: [] }),
  getTestRun: vi.fn(),
}))

function draft(url = 'http://127.0.0.1:18081/old') {
  const d = createEmptyDraft('debug')
  d.http.url = url
  return d
}
function preview(url = 'http://127.0.0.1:18081/old') {
  return {
    ok: true,
    main: {
      method: 'GET',
      url,
      headers: [],
      body: null,
      options: { insecure: null, redirect: null, timeoutMs: null, proxy: null, proxyAuthorization: null },
      headerPlan: [],
      actualCurl: `curl '${url}'`,
      templateCurl: `curl '${url}'`,
    },
    precheck: null,
    notify: null,
    variables: [],
    warnings: [],
    errors: [],
    variableSnapshot: { environmentId: null, environmentName: null, entries: [], takenAt: 1 },
  }
}
function runResult() {
  return {
    result: {
      steps: [{ key: 'main', title: '主请求', status: 'ok', detail: '', durationMs: 1, request: null, response: null }],
      summary: { matched: true, skipped: false, status: 200, error: null, totalMs: 1, notifySent: false, notifyFailed: false },
    },
    test_run_id: null,
    history_id: 'h-new',
    history_saved: true,
    history_error: null,
    duplicate: false,
    sent: true,
    historyId: 'h-new',
    historySaved: true,
    historyError: null,
  }
}

beforeAll(() => {
  HTMLElement.prototype.scrollIntoView = vi.fn()
})
afterEach(() => {
  document.body.replaceChildren()
  vi.clearAllMocks()
})

function mountDialog() {
  const pinia = createPinia()
  setActivePinia(pinia)
  return mount(TestBenchDialog, {
    attachTo: document.body,
    props: { open: true },
    global: { plugins: [i18n, pinia] },
  })
}

describe('TestBenchDialog 发送快照与并发', () => {
  it('预览未返回期间历史按钮被禁用，重新打开后旧发送结果不覆盖新会话', async () => {
    let resolvePreview!: (value: unknown) => void
    let resolveRun!: (value: unknown) => void
    api.previewDraft.mockReturnValue(new Promise((resolve) => (resolvePreview = resolve)))
    api.runDraft.mockReturnValue(new Promise((resolve) => (resolveRun = resolve)))
    api.listHistory.mockResolvedValue({
      items: [
        {
          id: 'h1',
          attemptId: 'a1',
          createdAt: 1,
          finishedAt: 2,
          source: 'debug',
          taskId: null,
          savedRequestId: null,
          name: 'old',
          method: 'GET',
          url: 'http://127.0.0.1:18081/old',
          status: 200,
          durationMs: 1,
          sent: true,
          matched: true,
          skipped: false,
          outcome: 'success',
          error: null,
          pinnedAt: null,
          truncated: false,
          bodyBytes: 2,
        },
      ],
      total: 1,
      page: 1,
      pageSize: 10,
      hasMore: false,
    })

    const wrapper = mountDialog()
    const vm = wrapper.vm as any
    await vm.openWith({
      draft: draft('http://127.0.0.1:18081/old'),
      precheckEnabled: false,
      conditions: emptyCondition(),
      expectStatus: '',
      expectBody: '',
      expectExpr: '',
      notifyEnabled: false,
      notifyCurl: '',
      taskId: null,
    })
    await flushPromises()
    await nextTick()

    const runButton = document.querySelector<HTMLButtonElement>('[data-testid="testbench-run"]')!
    runButton.click()
    await flushPromises()
    expect(api.previewDraft).toHaveBeenCalledTimes(1)
    expect(api.previewDraft.mock.calls[0][0].draft.http.url).toContain('/old')
    expect(api.runDraft).not.toHaveBeenCalled()
    const historyButton = document.querySelector<HTMLButtonElement>('[data-testid="testbench-history-item"]')!
    expect(historyButton.disabled).toBe(true)

    // 预览还没回来，用户重新打开另一个草稿：旧发送流程必须作废。
    await vm.openWith({
      draft: draft('http://127.0.0.1:18081/new'),
      precheckEnabled: false,
      conditions: emptyCondition(),
      expectStatus: '',
      expectBody: '',
      expectExpr: '',
      notifyEnabled: false,
      notifyCurl: '',
      taskId: null,
    })
    await flushPromises()
    resolvePreview(preview('http://127.0.0.1:18081/old'))
    await flushPromises()
    // 旧会话已作废，不应该继续调用 runDraft。
    expect(api.runDraft).not.toHaveBeenCalled()
    // 即便 runDraft 的旧 Promise 迟到，也不能覆盖当前空结果。
    if (resolveRun) resolveRun(runResult())
    await flushPromises()
    expect(document.querySelector('[data-testid="testbench-history-item"]')).not.toBeNull()
    expect(document.querySelector('[data-testid="ws-result-outcome"]')).toBeNull()
    wrapper.unmount()
  })

  it('旧 cURL 解析有 error（如文件引用）时禁止发送，不把残缺草稿当真', async () => {
    api.parseCurl.mockResolvedValue({
      draft: draft('http://127.0.0.1:18081/broken'),
      params: [],
      warnings: [],
      errors: [{ code: 'CURL_FILE_REFERENCE', field: 'curl', message: '不支持读取本地文件' }],
    })
    api.listHistory.mockResolvedValue({ items: [], total: 0, page: 1, pageSize: 10, hasMore: false })
    const wrapper = mountDialog()
    const vm = wrapper.vm as any
    await vm.openWith({
      curl: "curl -d @C:/secret.txt 'http://127.0.0.1:18081/broken'",
      precheckEnabled: false,
      conditions: emptyCondition(),
      expectStatus: '',
      expectBody: '',
      expectExpr: '',
      notifyEnabled: false,
      notifyCurl: '',
      taskId: null,
    })
    await flushPromises()
    await nextTick()
    const runButton = document.querySelector<HTMLButtonElement>('[data-testid="testbench-run"]')!
    expect(runButton.disabled).toBe(true)
    expect(document.body.textContent ?? '').toContain('不支持读取本地文件')
    expect(api.runDraft).not.toHaveBeenCalled()
    wrapper.unmount()
  })
})
