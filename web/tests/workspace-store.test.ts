/**
 * 接口调试工作区 · store 行为测试（mock API）：
 * 发送防连点 / 冻结快照 / 竞态序号、重跑新 attemptId、预览失效与发送前重算、
 * 历史恢复不发请求、按当时值 / 当前环境重跑、通知开关、置顶删除确认、版本冲突、提取变量。
 */
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { createPinia, setActivePinia } from 'pinia'
import { ApiError } from '@/api/client'
import { useWorkspaceStore } from '@/stores/workspace'
import {
  cloneDraft,
  createEmptyDraft,
  createEmptyHttpDraft,
  normalizeHistoryDetail,
  type HistoryDetail,
  type HistorySummary,
  type PreviewResponse,
  type RequestDraft,
  type ResolvedRequest,
  type RunDraftResponse,
  type SavedRequest,
  type TestSummary,
  type VariableSnapshot,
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

const mockListTasks = vi.hoisted(() => vi.fn())

vi.mock('@/api/workspace', () => api)
vi.mock('@/api/tasks', () => ({
  listTasks: (...args: unknown[]) => mockListTasks(...args),
}))

/* ---------------- fixtures ---------------- */

function resolvedFixture(overrides: Partial<ResolvedRequest> = {}): ResolvedRequest {
  return {
    method: 'GET',
    url: 'https://api.example.com/users/42',
    headers: [{ name: 'Accept', value: 'application/json' }],
    body: null,
    options: {
      insecure: null,
      redirect: null,
      timeoutMs: null,
      proxy: null,
      proxyAuthorization: null,
    },
    headerPlan: [],
    actualCurl: "curl 'https://api.example.com/users/42'",
    templateCurl: "curl 'https://api.example.com/users/42'",
    ...overrides,
  }
}

function previewFixture(overrides: Partial<PreviewResponse> = {}): PreviewResponse {
  const main = resolvedFixture()
  return {
    ok: true,
    main,
    precheck: null,
    notify: null,
    variables: [],
    warnings: [],
    errors: [],
    variableSnapshot: { environmentId: null, environmentName: null, entries: [], takenAt: 1 },
    ...overrides,
  }
}

function runResponse(overrides: Partial<RunDraftResponse> = {}): RunDraftResponse {
  const summary: TestSummary = {
    matched: true,
    skipped: false,
    status: 200,
    error: null,
    totalMs: 12,
    notifySent: false,
    notifyFailed: false,
  }
  return {
    result: { steps: [], summary },
    test_run_id: null,
    history_id: 'hist-new',
    history_saved: true,
    history_error: null,
    sent: true,
    historyId: 'hist-new',
    historySaved: true,
    historyError: null,
    ...overrides,
  }
}

function sampleDraft(): RequestDraft {
  const draft = createEmptyDraft('manual')
  draft.http.url = 'https://api.example.com/users/42'
  draft.http.query = [
    { id: 'q1', name: 'tag', value: 'a', enabled: true, raw: null, hasEquals: true },
    { id: 'q2', name: 'uid', value: '42', enabled: true, raw: 'uid=42', hasEquals: true },
  ]
  return draft
}

function historyDraft(): RequestDraft {
  const draft = createEmptyDraft('history')
  draft.http.url = 'https://api.example.com/users/{{userId}}'
  draft.http.environmentId = 'env-old'
  draft.notifyEnabled = true
  const notify = createEmptyHttpDraft({ source: 'history' })
  notify.url = 'https://hooks.example.com/notify'
  notify.method = 'POST'
  draft.notify = notify
  return draft
}

const OLD_SNAPSHOT: VariableSnapshot = {
  environmentId: 'env-old',
  environmentName: '旧环境',
  entries: [
    { scope: 'environment', scopeId: 'env-old', name: 'userId', value: '42', type: 'string' },
  ],
  takenAt: 111,
}

function makeHistory(overrides: Record<string, unknown> = {}): HistoryDetail {
  const raw: Record<string, unknown> = {
    id: 'h-old',
    attemptId: 'att-old',
    createdAt: 1000,
    finishedAt: 1100,
    source: 'history',
    taskId: null,
    savedRequestId: null,
    name: '旧请求',
    method: 'GET',
    url: 'https://api.example.com/users/42',
    status: 200,
    durationMs: 100,
    sent: true,
    matched: true,
    skipped: false,
    outcome: 'success',
    error: null,
    pinnedAt: null,
    truncated: false,
    bodyBytes: 2,
    draft: JSON.stringify(historyDraft()),
    variableSnapshot: JSON.stringify(OLD_SNAPSHOT),
    resolved: JSON.stringify({
      main: resolvedFixture(),
      precheck: null,
      notify: null,
      warnings: [],
      errors: [],
      variables: [],
    }),
    summary: JSON.stringify({
      matched: true,
      skipped: false,
      status: 200,
      error: null,
      totalMs: 100,
      notifySent: false,
      notifyFailed: false,
    }),
    steps: '[]',
    responseBody: 'ok',
    responseHeaders: null,
    requestHeaders: null,
    requestBody: null,
    ...overrides,
  }
  const detail = normalizeHistoryDetail({ item: raw })
  if (!detail) throw new Error('bad history fixture')
  return detail
}

function summaryFixture(id: string, overrides: Partial<HistorySummary> = {}): HistorySummary {
  return {
    id,
    attemptId: `att-${id}`,
    createdAt: 2000,
    finishedAt: 2100,
    source: 'manual',
    taskId: null,
    savedRequestId: null,
    name: id,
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
    ...overrides,
  }
}

function envRow(id: string, name: string) {
  return { id, name, version: 1, createdAt: 1, updatedAt: 1, variableCount: 0, savedRequestCount: 0 }
}

let store: ReturnType<typeof useWorkspaceStore>

beforeEach(() => {
  setActivePinia(createPinia())
  localStorage.clear()
  for (const fn of Object.values(api)) fn.mockReset()
  mockListTasks.mockReset()

  api.previewDraft.mockResolvedValue(previewFixture())
  api.runDraft.mockResolvedValue(runResponse())
  api.parseCurl.mockResolvedValue({
    draft: createEmptyDraft('curl'),
    params: [],
    warnings: [],
    errors: [],
  })
  api.listHistory.mockResolvedValue({ items: [], total: 0, page: 1, pageSize: 20, hasMore: false })
  api.listTaskHistory.mockResolvedValue({ items: [], total: 0, page: 1, pageSize: 20, hasMore: false })
  api.getHistoryDetail.mockResolvedValue({ item: makeHistory() })
  api.pinHistory.mockResolvedValue({ item: summaryFixture('h1') })
  api.deleteHistory.mockResolvedValue({ ok: true })
  api.previewHistoryCleanup.mockResolvedValue({
    count: 0,
    bytes: 0,
    pinnedExcluded: 0,
    oldestCreatedAt: null,
    newestCreatedAt: null,
    scope: null,
  })
  api.cleanupHistory.mockResolvedValue({ deleted: 0, bytes: 0, pinnedExcluded: 0 })
  api.listCollections.mockResolvedValue({ collections: [] })
  api.createCollection.mockResolvedValue({
    collection: { id: 'c1', name: '分组', sortOrder: 0, requestCount: 0, createdAt: 1, updatedAt: 1 },
  })
  api.updateCollection.mockResolvedValue({
    collection: { id: 'c1', name: '分组', sortOrder: 1, requestCount: 0, createdAt: 1, updatedAt: 1 },
  })
  api.deleteCollection.mockResolvedValue({ ok: true, movedRequests: 0 })
  api.listSavedRequests.mockResolvedValue({ items: [] })
  api.getSavedRequest.mockResolvedValue({ item: savedFixture() })
  api.createSavedRequest.mockResolvedValue({ item: savedFixture() })
  api.updateSavedRequest.mockResolvedValue({ item: savedFixture({ version: 2 }) })
  api.deleteSavedRequest.mockResolvedValue({ ok: true })
  api.listEnvironments.mockResolvedValue({ environments: [] })
  api.createEnvironment.mockResolvedValue({ environment: envRow('env-new', '新环境') })
  api.updateEnvironment.mockResolvedValue({ environment: envRow('env1', '改名') })
  api.deleteEnvironment.mockResolvedValue({ ok: true, affectedRequests: 0 })
  api.getVariables.mockResolvedValue({ global: [], environment: [] })
  api.saveVariables.mockResolvedValue({ variables: [] })
  api.getTaskForSync.mockResolvedValue({ task: {} })
  api.saveTaskSync.mockResolvedValue({ task: {} })
  mockListTasks.mockResolvedValue({ tasks: [] })

  store = useWorkspaceStore()
})

function savedFixture(overrides: Partial<SavedRequest> = {}): SavedRequest {
  return {
    id: 's1',
    collectionId: null,
    name: '查询用户',
    notes: '备注',
    method: 'GET',
    url: 'https://api.example.com/users/42',
    version: 1,
    createdAt: 1,
    updatedAt: 1,
    draft: sampleDraft(),
    ...overrides,
  }
}

/* ============================================================
 * 发送：防连点 / 冻结快照 / 竞态 / 重跑
 * ============================================================ */

describe('workspace store · 发送', () => {
  it('发送中再次 send 不重复发送；冻结点击时的草稿快照；成功后写结果并刷新历史', async () => {
    let resolveRun: ((value: RunDraftResponse) => void) | null = null
    api.runDraft.mockReturnValue(
      new Promise<RunDraftResponse>((resolve) => {
        resolveRun = resolve
      }),
    )
    store.loadDraft(sampleDraft())

    const first = store.send()
    // 等 preview 完成、runDraft 发出（仍在途）。
    await vi.waitFor(() => expect(api.runDraft).toHaveBeenCalledTimes(1))
    expect(store.sending).toBe(true)
    const attempt = store.attemptId
    expect(attempt).toBeTruthy()

    // 发送中修改草稿：不应影响已冻结的发送快照。
    store.draft = cloneDraft({
      ...store.draft,
      http: { ...store.draft.http, url: 'https://changed-during-send.example.com' },
    })
    const second = await store.send()
    expect(second).toBe(false)
    expect(api.runDraft).toHaveBeenCalledTimes(1)

    const sentPayload = api.runDraft.mock.calls[0][0]
    expect(sentPayload.mode).toBe('draft')
    expect(sentPayload.attemptId).toBe(attempt)
    expect(sentPayload.draft.http.url).toBe('https://api.example.com/users/42')
    expect(sentPayload.sendNotify).toBe(false)
    expect(sentPayload.variableMode).toBe('current')

    resolveRun!(runResponse({ historyId: 'hist-1' }))
    expect(await first).toBe(true)
    expect(store.sending).toBe(false)
    expect(store.result?.historyId).toBe('hist-1')
    expect(store.resultDraft?.http.url).toBe('https://api.example.com/users/42')
    // 旧响应没有覆盖发送期间的新草稿。
    expect(store.draft.http.url).toBe('https://changed-during-send.example.com')
    // 结果相对当前草稿已过期（但仍在结果区展示）。
    expect(store.resultOutdated).toBe(true)
    // 发送成功后静默刷新历史。
    expect(api.listHistory).toHaveBeenCalled()
  })

  it('旧响应不得覆盖新草稿：发送中切换草稿后，迟到的响应被丢弃且不会显示', async () => {
    let resolveRun: ((value: RunDraftResponse) => void) | null = null
    api.runDraft.mockReturnValue(
      new Promise<RunDraftResponse>((resolve) => {
        resolveRun = resolve
      }),
    )
    store.loadDraft(sampleDraft())
    const pending = store.send()
    await vi.waitFor(() => expect(api.runDraft).toHaveBeenCalledTimes(1))

    const fresh = createEmptyDraft('manual')
    fresh.http.url = 'https://fresh.example.com/other'
    store.loadDraft(fresh)
    expect(store.sending).toBe(false)

    resolveRun!(runResponse({ historyId: 'stale-hist' }))
    expect(await pending).toBe(false)
    expect(store.result).toBeNull()
    expect(store.resultError).toBe('')
    expect(store.draft.http.url).toBe('https://fresh.example.com/other')
    expect(store.sending).toBe(false)
  })

  it('重跑（再次发送）总是生成新的 attemptId', async () => {
    store.loadDraft(sampleDraft())
    expect(await store.send()).toBe(true)
    expect(await store.send()).toBe(true)
    const attempts = api.runDraft.mock.calls.map((call) => call[0].attemptId as string)
    expect(attempts).toHaveLength(2)
    expect(attempts[0]).toBeTruthy()
    expect(attempts[0]).not.toBe(attempts[1])
    expect(store.attemptId).toBe(attempts[1])
  })

  it('预览未通过时阻止发送，不调用 runDraft，保留错误供定位', async () => {
    api.previewDraft.mockResolvedValue(
      previewFixture({
        ok: false,
        main: null,
        errors: [
          { code: 'MISSING_VARIABLE', field: 'http.url', message: '缺少变量 userId' },
        ],
      }),
    )
    store.loadDraft(sampleDraft())
    expect(await store.send()).toBe(false)
    expect(api.runDraft).not.toHaveBeenCalled()
    expect(store.notice?.key).toBe('workspace.previewFailed')
    expect(store.preview?.errors[0]).toMatchObject({ field: 'http.url' })
    expect(store.result).toBeNull()
    expect(store.sending).toBe(false)
  })

  it('预览失效后不被复用：草稿修改后发送会先重新预览，并用新草稿发送', async () => {
    store.loadDraft(sampleDraft())
    expect((await store.runPreview())?.ok).toBe(true)
    expect(api.previewDraft).toHaveBeenCalledTimes(1)
    expect(store.previewStale).toBe(false)

    store.draft = cloneDraft({
      ...store.draft,
      http: { ...store.draft.http, url: 'https://changed.example.com/new' },
    })
    expect(store.previewStale).toBe(true)
    api.previewDraft.mockClear()

    expect(await store.send()).toBe(true)
    expect(api.previewDraft).toHaveBeenCalledTimes(1)
    expect(api.previewDraft.mock.calls[0][0].draft.http.url).toBe('https://changed.example.com/new')
    expect(api.runDraft.mock.calls[0][0].draft.http.url).toBe('https://changed.example.com/new')
  })

  it('cURL 视图未应用修改禁止发送；应用失败保留旧草稿并继续禁止；还原后解除', async () => {
    const curlDraft = sampleDraft()
    curlDraft.http.editorMode = 'curl'
    curlDraft.http.rawCurl = "curl 'https://api.example.com/users/42'"
    store.loadDraft(curlDraft)

    store.setCurlText("curl 'https://evil.example.com/other'")
    expect(store.curlBlocked).toBe(true)
    expect(await store.send()).toBe(false)
    expect(api.runDraft).not.toHaveBeenCalled()
    expect(api.previewDraft).not.toHaveBeenCalled()

    api.parseCurl.mockResolvedValue({
      draft: createEmptyDraft('curl'),
      params: [],
      warnings: [],
      errors: [{ code: 'UNCLOSED_QUOTE', field: 'curl', message: '引号未闭合' }],
    })
    expect(await store.applyCurl()).toBe(false)
    // 旧草稿保持（上次可用草稿），输入保留。
    expect(store.draft.http.url).toBe('https://api.example.com/users/42')
    expect(store.curl.text).toBe("curl 'https://evil.example.com/other'")
    expect(store.curl.errors).toHaveLength(1)
    expect(store.curlBlocked).toBe(true)
    expect(await store.send()).toBe(false)
    expect(api.runDraft).not.toHaveBeenCalled()

    store.resetCurlText()
    expect(store.curl.text).toBe("curl 'https://api.example.com/users/42'")
    expect(store.curlBlocked).toBe(false)

    // 成功应用：草稿替换为解析结果并停在 cURL 视图。
    api.parseCurl.mockResolvedValue({
      draft: {
        ...createEmptyDraft('curl'),
        http: { ...createEmptyDraft('curl').http, method: 'POST', url: 'https://api.example.com/parsed' },
      },
      params: [{ flag: '-X', kind: 'applied', detail: 'POST' }],
      warnings: [],
      errors: [],
    })
    store.setCurlText("curl -X POST 'https://api.example.com/parsed'")
    expect(await store.applyCurl()).toBe(true)
    expect(store.draft.http.url).toBe('https://api.example.com/parsed')
    expect(store.draft.http.method).toBe('POST')
    expect(store.draft.http.rawCurl).toBe("curl -X POST 'https://api.example.com/parsed'")
    expect(store.draft.http.editorMode).toBe('curl')
    expect(store.curl.params).toHaveLength(1)
    expect(store.curlBlocked).toBe(false)
  })

  it('留档失败 / duplicate：结果保留、明确提示、绝不自动重发', async () => {
    api.runDraft.mockResolvedValue(
      runResponse({ historyId: null, historySaved: false, historyError: 'disk full' }),
    )
    store.loadDraft(sampleDraft())
    expect(await store.send()).toBe(true)
    expect(api.runDraft).toHaveBeenCalledTimes(1)
    expect(store.result?.historySaved).toBe(false)
    expect(store.result?.historyError).toBe('disk full')
    expect(store.notice?.key).toBe('workspace.historySaveFailed')
    expect(store.notice?.params).toMatchObject({ error: 'disk full' })

    api.runDraft.mockClear()
    api.runDraft.mockResolvedValue(runResponse({ duplicate: true }))
    expect(await store.send()).toBe(true)
    expect(api.runDraft).toHaveBeenCalledTimes(1)
    expect(store.result?.duplicate).toBe(true)
    expect(store.notice?.key).toBe('workspace.duplicateAttempt')
  })

  it('真实通知仅在显式开启且通知启用时发送；打开历史 / 草稿后强制关闭', async () => {
    const draft = sampleDraft()
    const notify = createEmptyHttpDraft({ source: 'manual' })
    notify.url = 'https://hooks.example.com/notify'
    draft.notifyEnabled = true
    draft.notify = notify
    store.loadDraft(draft)
    store.sendNotify = true
    expect(await store.send()).toBe(true)
    expect(api.runDraft.mock.calls[0][0].sendNotify).toBe(true)

    // 再次打开 / 载入草稿后，真实通知授权重置为 false。
    store.sendNotify = true
    store.loadDraft(cloneDraft(draft))
    expect(store.sendNotify).toBe(false)
    api.runDraft.mockClear()
    expect(await store.send()).toBe(true)
    expect(api.runDraft.mock.calls[0][0].sendNotify).toBe(false)

    // 通知未启用时，即使临时开关为 true 也不真实发送。
    const noNotify = sampleDraft()
    store.loadDraft(noNotify)
    store.sendNotify = true
    api.runDraft.mockClear()
    expect(await store.send()).toBe(true)
    expect(api.runDraft.mock.calls[0][0].sendNotify).toBe(false)
  })
})

/* ============================================================
 * 环境 / 变量 / 预览
 * ============================================================ */

describe('workspace store · 环境与预览失效', () => {
  it('切换环境后旧预览立即失效；发送必须重新预览并使用新环境', async () => {
    api.listEnvironments.mockResolvedValue({
      environments: [envRow('env1', '测试环境'), envRow('env2', '预发环境')],
    })
    api.getVariables.mockImplementation(async (envId?: string | null) => ({
      global: [],
      environment:
        envId === 'env1'
          ? [{ id: 'v1', scope: 'environment', environmentId: 'env1', name: 'host', value: 'test', type: 'string', sortOrder: 0 }]
          : [],
    }))
    store.loadDraft(sampleDraft())
    await store.loadEnvironments()

    api.previewDraft.mockImplementation(async (payload: { draft: RequestDraft }) =>
      previewFixture({
        main: resolvedFixture({
          url: `https://api.example.com/${payload.draft.http.environmentId ?? 'global'}`,
        }),
      }),
    )
    const before = await store.runPreview()
    expect(before?.ok).toBe(true)
    expect(before?.main?.url).toBe('https://api.example.com/global')
    expect(store.previewStale).toBe(false)

    await store.selectEnvironment('env1')
    expect(store.draft.http.environmentId).toBe('env1')
    expect(store.preview).toBeNull()
    expect(store.previewStale).toBe(true)
    expect(store.environmentVariables.map((item) => item.name)).toEqual(['host'])

    api.previewDraft.mockClear()
    api.runDraft.mockClear()
    expect(await store.send()).toBe(true)
    expect(api.previewDraft).toHaveBeenCalledTimes(1)
    expect(api.previewDraft.mock.calls[0][0].draft.http.environmentId).toBe('env1')
    expect(api.runDraft.mock.calls[0][0].draft.http.environmentId).toBe('env1')
    expect(api.runDraft.mock.calls[0][0].variableMode).toBe('current')
  })

  it('变量保存后旧预览失效（variablesRevision 变化），发送前重新预览', async () => {
    store.loadDraft(sampleDraft())
    expect((await store.runPreview())?.ok).toBe(true)
    expect(store.previewStale).toBe(false)

    api.saveVariables.mockResolvedValue({
      variables: [
        { id: 'g1', scope: 'global', environmentId: null, name: 'token', value: 'new', type: 'string', sortOrder: 0 },
      ],
    })
    await store.saveVariables('global', null, [{ name: 'token', value: 'new', type: 'string' }])
    expect(store.previewStale).toBe(true)
    api.previewDraft.mockClear()
    expect(await store.send()).toBe(true)
    expect(api.previewDraft).toHaveBeenCalledTimes(1)
  })

  it('提取为请求级变量：替换 URL 并写入请求变量；全局作用域走 saveVariables 且同名被拒绝', async () => {
    const draft = sampleDraft()
    draft.http.url = 'https://api.example.com/users/42'
    store.loadDraft(draft)

    const count = await store.extractVariable(
      { literal: '42', source: 'url', path: 'url' },
      { name: 'userId', scope: 'request', replaceScope: 'field' },
    )
    expect(count).toBe(1)
    expect(store.draft.http.url).toBe('https://api.example.com/users/{{userId}}')
    expect(store.draft.http.variables.find((item) => item.name === 'userId')).toMatchObject({
      value: '42',
      type: 'string',
    })
    expect(api.saveVariables).not.toHaveBeenCalled()

    // 全局变量：已有 host 变量；提取 baseUrl 时追加到作用域变量并保存。
    api.getVariables.mockResolvedValue({
      global: [
        { id: 'g1', scope: 'global', environmentId: null, name: 'host', value: 'h', type: 'string', sortOrder: 0 },
      ],
      environment: [],
    })
    await store.loadVariables(null)
    api.saveVariables.mockResolvedValue({
      variables: [
        { id: 'g1', scope: 'global', environmentId: null, name: 'host', value: 'h', type: 'string', sortOrder: 0 },
        { id: 'g2', scope: 'global', environmentId: null, name: 'baseUrl', value: 'https://api.example.com', type: 'string', sortOrder: 1 },
      ],
    })
    const globalCount = await store.extractVariable(
      { literal: 'https://api.example.com', source: 'url', path: 'url' },
      { name: 'baseUrl', scope: 'global', replaceScope: 'all' },
    )
    expect(globalCount).toBe(1)
    expect(store.draft.http.url).toBe('{{baseUrl}}/users/{{userId}}')
    expect(api.saveVariables).toHaveBeenCalledTimes(1)
    const saveArg = api.saveVariables.mock.calls[0][0]
    expect(saveArg.scope).toBe('global')
    expect(saveArg.variables.map((item: { name: string }) => item.name)).toEqual(['host', 'baseUrl'])

    // 同名全局变量：拒绝并保持草稿不变。
    store.globalVariables = [
      { id: 'g9', scope: 'global', environmentId: null, name: 'taken', value: 'x', type: 'string', sortOrder: 0 },
    ]
    const beforeUrl = store.draft.http.url
    const blocked = await store.extractVariable(
      { literal: 'https://api.example.com', source: 'url', path: 'url' },
      { name: 'taken', scope: 'global', replaceScope: 'all' },
    )
    expect(blocked).toBe(-1)
    expect(store.draft.http.url).toBe(beforeUrl)
    expect(api.saveVariables).toHaveBeenCalledTimes(1)
    expect(store.notice?.key).toBe('workspace.variableNameTaken')
  })
})

/* ============================================================
 * 历史
 * ============================================================ */

describe('workspace store · 历史恢复 / 回放 / 置顶 / 分页', () => {
  it('恢复历史只回填草稿：不发送、不预览、不发任何目标请求；真实通知强制关闭', async () => {
    store.sendNotify = true
    api.getHistoryDetail.mockResolvedValue({ item: makeHistory() })
    api.runDraft.mockClear()
    api.previewDraft.mockClear()

    const ok = await store.restoreHistory('h-old')
    expect(ok).toBe(true)
    expect(api.runDraft).not.toHaveBeenCalled()
    expect(api.previewDraft).not.toHaveBeenCalled()
    expect(store.draft.http.url).toBe('https://api.example.com/users/{{userId}}')
    expect(store.draft.notifyEnabled).toBe(true)
    expect(store.sendNotify).toBe(false)
    expect(store.replaySnapshot).toEqual(OLD_SNAPSHOT)
    expect(store.openedHistory?.id).toBe('h-old')
    expect(store.dirty).toBe(false)
    expect(store.result).toBeNull()
    // 历史环境已不存在：保留原 environmentId 用于快照说明，但当前选择为空。
    expect(store.environmentSelection).toBeNull()
    expect(store.draft.http.environmentId).toBe('env-old')
    expect(store.willSendNotify).toBe(false)
  })

  it('按当时值重跑：使用历史变量快照与新的 attemptId，真实通知关闭，结果落库后展示', async () => {
    store.sendNotify = true
    api.getHistoryDetail.mockResolvedValue({ item: makeHistory() })
    api.previewDraft.mockResolvedValue(
      previewFixture({ main: resolvedFixture({ url: 'https://api.example.com/users/42' }) }),
    )
    api.runDraft.mockResolvedValue(runResponse({ historyId: 'hist-replay' }))

    const ok = await store.replayHistory('h-old', 'snapshot')
    expect(ok).toBe(true)

    const previewArg = api.previewDraft.mock.calls[0][0]
    expect(previewArg.variableMode).toBe('snapshot')
    expect(previewArg.variableSnapshot).toEqual(OLD_SNAPSHOT)

    const runArg = api.runDraft.mock.calls[0][0]
    expect(runArg.variableMode).toBe('snapshot')
    expect(runArg.variableSnapshot).toEqual(OLD_SNAPSHOT)
    expect(runArg.draft.http.url).toBe('https://api.example.com/users/{{userId}}')
    expect(runArg.sendNotify).toBe(false)
    expect(runArg.attemptId).toBeTruthy()
    expect(runArg.attemptId).not.toBe('att-old')
    expect(runArg.source).toBe('history')

    expect(store.result?.historyId).toBe('hist-replay')
    // 回放上下文保留，再次发送仍是新 attempt。
    expect(store.replaySnapshot).toEqual(OLD_SNAPSHOT)
    api.runDraft.mockClear()
    expect(await store.send()).toBe(true)
    expect(api.runDraft.mock.calls[0][0].attemptId).not.toBe(runArg.attemptId)
    expect(api.runDraft.mock.calls[0][0].variableMode).toBe('snapshot')
  })

  it('按当前环境重算：用工作区当前选择的环境，不带历史快照，真实通知关闭', async () => {
    api.listEnvironments.mockResolvedValue({ environments: [envRow('env-now', '当前环境')] })
    await store.loadEnvironments()
    await store.selectEnvironment('env-now')
    store.sendNotify = true
    api.getHistoryDetail.mockResolvedValue({ item: makeHistory() })
    api.previewDraft.mockResolvedValue(previewFixture())
    api.runDraft.mockResolvedValue(runResponse())

    const ok = await store.replayHistory('h-old', 'current')
    expect(ok).toBe(true)
    const previewArg = api.previewDraft.mock.calls[0][0]
    expect(previewArg.variableMode).toBe('current')
    expect(previewArg.variableSnapshot).toBeUndefined()
    expect(previewArg.draft.http.environmentId).toBe('env-now')

    const runArg = api.runDraft.mock.calls[0][0]
    expect(runArg.variableMode).toBe('current')
    expect(runArg.variableSnapshot).toBeUndefined()
    expect(runArg.draft.http.environmentId).toBe('env-now')
    expect(runArg.draft.http.url).toBe('https://api.example.com/users/{{userId}}')
    expect(runArg.sendNotify).toBe(false)
    expect(runArg.attemptId).not.toBe('att-old')
    expect(store.replaySnapshot).toBeNull()
  })

  it('缺少变量快照时禁止「按当时值重跑」，草稿不被替换；旧记录（无 draft）禁止恢复', async () => {
    api.getHistoryDetail.mockResolvedValue({ item: makeHistory({ variableSnapshot: null }) })
    store.loadDraft(sampleDraft())
    const before = cloneDraft(store.draft)

    expect(await store.replayHistory('h-old', 'snapshot')).toBe(false)
    expect(api.runDraft).not.toHaveBeenCalled()
    expect(api.previewDraft).not.toHaveBeenCalled()
    expect(store.notice?.key).toBe('workspace.historyNoSnapshot')
    expect(store.draft).toEqual(before)

    api.getHistoryDetail.mockResolvedValue({
      item: makeHistory({
        id: 'h-old-2',
        attemptId: 'att-old-2',
        draft: null,
        variableSnapshot: null,
        resolved: null,
        summary: null,
      }),
    })
    api.runDraft.mockClear()
    const restored = await store.restoreHistory('h-old-2')
    expect(restored).toBe(false)
    expect(store.notice?.key).toBe('workspace.historyNoDraft')
    expect(store.draft).toEqual(before)
    expect(api.runDraft).not.toHaveBeenCalled()
  })

  it('不引用变量的历史即使没有快照也允许按当时值重跑', async () => {
    const plain = createEmptyDraft('history')
    plain.http.url = 'https://api.example.com/plain'
    api.getHistoryDetail.mockResolvedValue({
      item: makeHistory({ draft: JSON.stringify(plain), variableSnapshot: null }),
    })
    api.runDraft.mockResolvedValue(runResponse())
    expect(await store.replayHistory('h-old', 'snapshot')).toBe(true)
    expect(api.runDraft.mock.calls[0][0].variableMode).toBe('current')
    expect(api.runDraft.mock.calls[0][0].variableSnapshot).toBeUndefined()
  })

  it('打开历史详情不改当前草稿；恢复历史才替换（由 store 动作区分）', async () => {
    store.loadDraft(sampleDraft())
    api.getHistoryDetail.mockResolvedValue({ item: makeHistory() })
    const detail = await store.openHistoryDetail('h-old')
    expect(detail?.id).toBe('h-old')
    expect(store.draft.http.url).toBe('https://api.example.com/users/42')
    expect(store.openedHistory).toBeNull()
    expect(store.historyDetailId).toBe('h-old')
    expect(api.runDraft).not.toHaveBeenCalled()

    store.closeHistoryDetail()
    expect(store.historyDetailId).toBeNull()
  })

  it('历史分页与筛选：pinned/status/q 传参；加载更多合并去重', async () => {
    api.listHistory
      .mockResolvedValueOnce({
        items: [summaryFixture('h1'), summaryFixture('h2')],
        total: 3,
        page: 1,
        pageSize: 20,
        hasMore: true,
      })
      .mockResolvedValueOnce({
        items: [summaryFixture('h3'), summaryFixture('h2')],
        total: 3,
        page: 2,
        pageSize: 20,
        hasMore: false,
      })
    await store.setHistoryFilters({ q: '用户', pinnedOnly: true, status: 'failed' })
    expect(api.listHistory).toHaveBeenCalledWith(
      expect.objectContaining({
        page: 1,
        pageSize: 20,
        q: '用户',
        pinned: true,
        status: 'failed',
        sort: 'pinned',
      }),
    )
    expect(store.historyItems.map((item) => item.id)).toEqual(['h1', 'h2'])
    expect(store.historyHasMore).toBe(true)

    await store.loadMoreHistory()
    expect(api.listHistory).toHaveBeenLastCalledWith(expect.objectContaining({ page: 2 }))
    expect(store.historyItems.map((item) => item.id)).toEqual(['h1', 'h2', 'h3'])
    expect(store.historyHasMore).toBe(false)
    expect(store.historyTotal).toBe(3)
  })

  it('置顶 / 取消置顶更新列表与详情；删除置顶记录需确认后才真正删除', async () => {
    const item = summaryFixture('h1')
    store.historyItems = [item]
    store.historyTotal = 1
    api.pinHistory.mockResolvedValue({ item: { ...item, pinnedAt: 5000 } })
    expect(await store.togglePin(item)).toBe(true)
    expect(api.pinHistory).toHaveBeenCalledWith('h1', true)
    expect(store.historyItems[0].pinnedAt).toBe(5000)

    api.pinHistory.mockResolvedValue({ item: { ...item, pinnedAt: null } })
    expect(await store.togglePin(store.historyItems[0])).toBe(true)
    expect(api.pinHistory).toHaveBeenLastCalledWith('h1', false)
    expect(store.historyItems[0].pinnedAt).toBeNull()

    // 置顶项：未确认 → 返回 needsConfirm，不调用删除；确认后才删。
    const pinned = summaryFixture('h2', { pinnedAt: 6000 })
    store.historyItems = [item, pinned]
    store.historyTotal = 2
    api.deleteHistory.mockRejectedValueOnce(
      new ApiError('置顶记录需要确认', 409, { code: 'PINNED_CONFIRM_REQUIRED' }),
    )
    const first = await store.deleteHistory('h2')
    expect(first).toEqual({ ok: false, needsConfirm: true })
    expect(api.deleteHistory).toHaveBeenCalledWith('h2', false)
    expect(store.historyItems.map((entry) => entry.id)).toContain('h2')

    api.deleteHistory.mockResolvedValueOnce({ ok: true })
    const second = await store.deleteHistory('h2', { confirmPinned: true })
    expect(second.ok).toBe(true)
    expect(api.deleteHistory).toHaveBeenLastCalledWith('h2', true)
    expect(store.historyItems.map((entry) => entry.id)).toEqual(['h1'])
    expect(store.historyTotal).toBe(1)
    expect(store.notice?.key).toBe('workspace.historyDeleted')
  })
})

/* ============================================================
 * 接口库 / 保存 / 版本冲突
 * ============================================================ */

describe('workspace store · 接口库保存与版本冲突', () => {
  it('保存模板保留禁用行 / 原始片段 / 变量 / 环境；成功后 baseline 干净并记录 currentSaved', async () => {
    const draft = sampleDraft()
    draft.http.query[1].enabled = false
    draft.http.environmentId = 'env1'
    draft.http.variables = [
      { id: 'v1', name: 'host', value: 'https://api.example.com', type: 'string', enabled: true },
    ]
    const saved: SavedRequest = {
      ...savedFixture(),
      url: draft.http.url,
      draft: cloneDraft(draft),
    }
    api.createSavedRequest.mockResolvedValue({ item: saved })

    store.loadDraft(draft)
    expect(store.dirty).toBe(false)
    await store.createSaved({ name: '  查询用户  ', notes: '备注', collectionId: null })

    const arg = api.createSavedRequest.mock.calls[0][0]
    expect(arg.name).toBe('查询用户')
    expect(arg.notes).toBe('备注')
    expect(arg.collectionId).toBeNull()
    expect(arg.draft.http.query[1]).toMatchObject({ enabled: false, raw: 'uid=42' })
    expect(arg.draft.http.variables[0]).toMatchObject({ name: 'host' })
    expect(arg.draft.http.environmentId).toBe('env1')
    expect(store.currentSaved?.id).toBe('s1')
    expect(store.dirty).toBe(false)
    expect(store.notice?.key).toBe('workspace.savedCreated')
  })

  it('保存当前接口带版本号；409 版本冲突写入 savedConflict；刷新最新版本后替换草稿并清除冲突', async () => {
    api.createSavedRequest.mockResolvedValue({ item: savedFixture() })
    store.loadDraft(sampleDraft())
    await store.createSaved({ name: '查询用户' })
    expect(store.currentSaved?.version).toBe(1)

    store.draft = cloneDraft({
      ...store.draft,
      http: { ...store.draft.http, url: 'https://local-edit.example.com/users' },
    })
    api.updateSavedRequest.mockRejectedValueOnce(
      new ApiError('接口已被其他窗口修改', 409, { code: 'VERSION_CONFLICT' }),
    )
    await expect(store.saveCurrent()).rejects.toThrow('接口已被其他窗口修改')
    expect(api.updateSavedRequest).toHaveBeenCalledTimes(1)
    const putArg = api.updateSavedRequest.mock.calls[0][1]
    expect(putArg.version).toBe(1)
    expect(putArg.draft.http.url).toBe('https://local-edit.example.com/users')
    expect(store.savedConflict).toMatchObject({ kind: 'draft', id: 's1', name: '查询用户' })

    // 服务端已有更新版本：刷新后以服务器版本为准，丢弃本地保存尝试的修改。
    const serverDraft = createEmptyDraft('saved')
    serverDraft.http.url = 'https://server.example.com/latest'
    api.getSavedRequest.mockResolvedValue({
      item: savedFixture({ version: 2, url: serverDraft.http.url, draft: serverDraft }),
    })
    api.listSavedRequests.mockResolvedValue({ items: [] })
    api.listCollections.mockResolvedValue({ collections: [] })

    expect(await store.refreshSavedAfterConflict(true)).toBe(true)
    expect(store.savedConflict).toBeNull()
    expect(store.draft.http.url).toBe('https://server.example.com/latest')
    expect(store.currentSaved?.version).toBe(2)
    expect(store.dirty).toBe(false)
  })

  it('openSaved 打开模板草稿并强制关闭真实通知；删除当前接口后草稿保留但标记未保存', async () => {
    const saved = savedFixture({
      draft: { ...sampleDraft(), notifyEnabled: true },
    })
    api.getSavedRequest.mockResolvedValue({ item: saved })
    store.sendNotify = true
    const item = await store.openSaved('s1')
    expect(item?.id).toBe('s1')
    expect(store.currentSaved?.id).toBe('s1')
    expect(store.sendNotify).toBe(false)
    expect(store.draft.http.url).toBe('https://api.example.com/users/42')
    expect(store.dirty).toBe(false)

    await store.deleteSaved('s1')
    expect(api.deleteSavedRequest).toHaveBeenCalledWith('s1')
    expect(store.currentSaved).toBeNull()
    expect(store.draft.http.url).toBe('https://api.example.com/users/42')
    expect(store.dirty).toBe(true)
  })

  it('打开接口失败时保留当前草稿并提示错误', async () => {
    store.loadDraft(sampleDraft())
    const before = cloneDraft(store.draft)
    api.getSavedRequest.mockRejectedValueOnce(new ApiError('接口不存在', 404))
    const item = await store.openSaved('missing')
    expect(item).toBeNull()
    expect(store.draft).toEqual(before)
    expect(store.notice?.kind).toBe('error')
  })
})

describe('workspace store · 缺失环境拦截 / 分组排序 / 复制接口', () => {
  it('环境被删除后（环境列表已加载）阻止用旧草稿发送；显式切回「仅全局变量」后才可发送', async () => {
    api.listEnvironments.mockResolvedValue({ environments: [envRow('env1', '测试环境')] })
    await store.loadEnvironments()
    const draft = sampleDraft()
    draft.http.environmentId = 'env1'
    store.loadDraft(draft)
    expect(store.environmentSelection).toBe('env1')
    api.previewDraft.mockResolvedValue(previewFixture())
    expect((await store.runPreview())?.ok).toBe(true)

    // 环境在别处被删除：先前的预览不应被当作有效，发送必须被拦截并提示。
    api.listEnvironments.mockResolvedValue({ environments: [] })
    await store.loadEnvironments()
    expect(store.missingEnvironmentId).toBe('env1')
    expect(store.previewStale).toBe(true)
    api.previewDraft.mockClear()
    api.runDraft.mockClear()
    expect(await store.send()).toBe(false)
    expect(api.runDraft).not.toHaveBeenCalled()
    expect(api.previewDraft).not.toHaveBeenCalled()
    expect(store.notice?.key).toBe('workspace.environment.missingBlock')

    // 用户明确切到「仅全局变量」：草稿 environmentId 清空，重新预览后可以发送。
    await store.selectEnvironment(null)
    expect(store.draft.http.environmentId).toBeNull()
    api.previewDraft.mockResolvedValue(previewFixture())
    api.runDraft.mockResolvedValue(runResponse())
    expect(await store.send()).toBe(true)
    expect(api.runDraft.mock.calls[0][0].draft.http.environmentId).toBeNull()
  })

  it('分组上移 / 下移交换 sortOrder（sortOrder 相同也能换位）', async () => {
    api.listCollections.mockResolvedValue({
      collections: [
        { id: 'c1', name: 'A', sortOrder: 0, requestCount: 0, createdAt: 1, updatedAt: 1 },
        { id: 'c2', name: 'B', sortOrder: 0, requestCount: 0, createdAt: 2, updatedAt: 2 },
        { id: 'c3', name: 'C', sortOrder: 0, requestCount: 0, createdAt: 3, updatedAt: 3 },
      ],
    })
    await store.loadCollections()
    api.updateCollection.mockResolvedValue({
      collection: { id: 'c1', name: 'A', sortOrder: 1, requestCount: 0, createdAt: 1, updatedAt: 1 },
    })
    await store.moveCollection('c2', -1)
    expect(api.updateCollection).toHaveBeenNthCalledWith(1, 'c2', { sortOrder: 0 })
    expect(api.updateCollection).toHaveBeenNthCalledWith(2, 'c1', { sortOrder: 1 })

    // 边界不动：第一个上移 / 最后一个下移不调用 API。
    api.updateCollection.mockClear()
    await store.moveCollection('c1', -1)
    await store.moveCollection('c3', 1)
    expect(api.updateCollection).not.toHaveBeenCalled()
  })

  it('复制接口库条目不会切换当前正在编辑的草稿 / 当前接口', async () => {
    api.createSavedRequest.mockResolvedValueOnce({ item: savedFixture() })
    store.loadDraft(sampleDraft())
    await store.createSaved({ name: '查询用户' })
    expect(store.currentSaved?.id).toBe('s1')
    const draftBefore = cloneDraft(store.draft)

    const source = savedFixture({ id: 's2', name: '另一个接口' })
    api.getSavedRequest.mockResolvedValue({ item: source })
    api.createSavedRequest.mockResolvedValueOnce({
      item: savedFixture({ id: 's3', name: '另一个接口 副本' }),
    })
    api.listSavedRequests.mockResolvedValue({ items: [] })
    const created = await store.duplicateSaved('s2', '另一个接口 副本')
    expect(created.id).toBe('s3')
    const createArg = api.createSavedRequest.mock.calls[1][0]
    expect(createArg).toMatchObject({ name: '另一个接口 副本', notes: source.notes })
    expect(createArg.draft.http.url).toBe(source.draft.http.url)
    // 当前编辑上下文保持不变。
    expect(store.currentSaved?.id).toBe('s1')
    expect(store.draft).toEqual(draftBefore)
    expect(store.dirty).toBe(false)
    expect(store.savedRequests.some((item) => item.id === 's3')).toBe(true)
  })
})

/* ============================================================
 * Review 回归：F1 发送锁 / F4 历史详情乱序 / F5 另存后退出回放
 * ============================================================ */

function deferredHistoryDetails() {
  const pending: Array<{ id: string; resolve: (value: { item: HistoryDetail }) => void }> = []
  api.getHistoryDetail.mockImplementation(
    (id: string) =>
      new Promise<{ item: HistoryDetail }>((resolve) => {
        pending.push({ id, resolve })
      }),
  )
  return pending
}

describe('workspace store · F1 发送锁（预览前占锁 + 预览后校验）', () => {
  it('预览仍在途时连点：只预览一次、只发送一次；第二次立即返回 false', async () => {
    store.loadDraft(sampleDraft())
    let resolvePreview: ((value: PreviewResponse) => void) | null = null
    api.previewDraft.mockImplementationOnce(
      () =>
        new Promise<PreviewResponse>((resolve) => {
          resolvePreview = resolve
        }),
    )

    const first = store.send()
    // 预览尚未返回，锁已经生效（不是等预览后才占锁）。
    expect(store.sending).toBe(true)
    expect(api.previewDraft).toHaveBeenCalledTimes(1)
    const second = await store.send()
    expect(second).toBe(false)
    expect(api.previewDraft).toHaveBeenCalledTimes(1)
    expect(api.runDraft).not.toHaveBeenCalled()

    await vi.waitFor(() => expect(resolvePreview).not.toBeNull())
    resolvePreview!(previewFixture())
    expect(await first).toBe(true)
    expect(api.runDraft).toHaveBeenCalledTimes(1)
    expect(store.sending).toBe(false)
    expect(store.attemptId).toBe(api.runDraft.mock.calls[0][0].attemptId)
    expect(store.result?.historyId).toBe('hist-new')
  })

  it('预览期间切换草稿：迟到预览被丢弃、不发送旧快照、不覆盖新草稿；锁释放后新草稿可正常发送', async () => {
    store.loadDraft(sampleDraft())
    let resolvePreview: ((value: PreviewResponse) => void) | null = null
    api.previewDraft.mockImplementationOnce(
      () =>
        new Promise<PreviewResponse>((resolve) => {
          resolvePreview = resolve
        }),
    )
    const pending = store.send()
    expect(store.sending).toBe(true)

    // 用户此时新建 / 打开历史 / 恢复草稿：旧发送必须失效。
    const fresh = createEmptyDraft('manual')
    fresh.http.url = 'https://fresh.example.com/after-preview'
    store.loadDraft(fresh)
    expect(store.sending).toBe(false)

    resolvePreview!(previewFixture())
    expect(await pending).toBe(false)
    expect(api.runDraft).not.toHaveBeenCalled()
    expect(store.result).toBeNull()
    expect(store.resultError).toBe('')
    // 迟到的预览不能写回新草稿的预览状态。
    expect(store.preview).toBeNull()
    expect(store.draft.http.url).toBe('https://fresh.example.com/after-preview')
    expect(store.sending).toBe(false)

    // 锁已释放：新草稿可以正常预览并发送。
    api.previewDraft.mockResolvedValue(previewFixture())
    api.runDraft.mockResolvedValue(runResponse())
    expect(await store.send()).toBe(true)
    expect(api.runDraft).toHaveBeenCalledTimes(1)
    expect(api.runDraft.mock.calls[0][0].draft.http.url).toBe(
      'https://fresh.example.com/after-preview',
    )
  })

  it('预览期间当前草稿被修改（无 seq 递增）：预览返回后指纹不符 → 中止且释放锁', async () => {
    store.loadDraft(sampleDraft())
    let resolvePreview: ((value: PreviewResponse) => void) | null = null
    api.previewDraft.mockImplementationOnce(
      () =>
        new Promise<PreviewResponse>((resolve) => {
          resolvePreview = resolve
        }),
    )
    const pending = store.send()
    expect(store.sending).toBe(true)
    // 模拟预览期间草稿被外部改动（例如另一处入口更新了 store.draft）。
    store.draft = cloneDraft({
      ...store.draft,
      http: { ...store.draft.http, url: 'https://edited-during-preview.example.com' },
    })
    resolvePreview!(previewFixture())
    expect(await pending).toBe(false)
    expect(api.runDraft).not.toHaveBeenCalled()
    expect(store.sending).toBe(false)
    expect(store.draft.http.url).toBe('https://edited-during-preview.example.com')
    expect(store.result).toBeNull()
  })
})

describe('workspace store · F4 历史详情乱序 / 关闭重开', () => {
  it('先点 h1 再点 h2：h2 先返回、h1 迟到也不能覆盖 h2 的视图', async () => {
    const pending = deferredHistoryDetails()
    const first = store.openHistoryDetail('h1')
    const second = store.openHistoryDetail('h2')
    expect(store.historyDetailId).toBe('h2')
    expect(pending).toHaveLength(2)

    pending.find((item) => item.id === 'h2')!.resolve({
      item: makeHistory({ id: 'h2', name: 'second' }),
    })
    await vi.waitFor(() => expect(store.historyDetail?.id).toBe('h2'))
    expect(store.historyDetail?.name).toBe('second')

    pending.find((item) => item.id === 'h1')!.resolve({
      item: makeHistory({ id: 'h1', name: 'first' }),
    })
    await Promise.all([first, second])

    expect(store.historyDetailId).toBe('h2')
    expect(store.historyDetail?.id).toBe('h2')
    expect(store.historyDetail?.name).toBe('second')
    expect(store.historyDetailLoading).toBe(false)
    // 缓存可保存不可变条目，但绝不能成为视图。
    expect(store.historyCache.h1?.id).toBe('h1')
  })

  it('h2 先点、h1 后点但 h2 迟到：只保留后点的 h1', async () => {
    const pending = deferredHistoryDetails()
    const first = store.openHistoryDetail('h2')
    const second = store.openHistoryDetail('h1')
    expect(store.historyDetailId).toBe('h1')

    pending.find((item) => item.id === 'h1')!.resolve({
      item: makeHistory({ id: 'h1', name: 'later-click' }),
    })
    await vi.waitFor(() => expect(store.historyDetail?.id).toBe('h1'))
    pending.find((item) => item.id === 'h2')!.resolve({
      item: makeHistory({ id: 'h2', name: 'earlier-click' }),
    })
    await Promise.all([first, second])

    expect(store.historyDetailId).toBe('h1')
    expect(store.historyDetail?.id).toBe('h1')
    expect(store.historyDetail?.name).toBe('later-click')
  })

  it('关闭详情后，在途响应不能写回；关闭再重开同一条时，旧请求的迟到响应也不能覆盖新请求', async () => {
    const pending = deferredHistoryDetails()
    const first = store.openHistoryDetail('h1')
    store.closeHistoryDetail()
    expect(store.historyDetailId).toBeNull()
    expect(store.historyDetail).toBeNull()
    expect(store.historyDetailLoading).toBe(false)
    pending[0].resolve({ item: makeHistory({ id: 'h1', name: 'stale-after-close' }) })
    expect((await first)?.id).toBe('h1')
    expect(store.historyDetailId).toBeNull()
    expect(store.historyDetail).toBeNull()
    expect(store.historyDetailLoading).toBe(false)

    // 关闭后立刻重新打开同一条：新请求先返回，旧请求后返回，视图保留新请求内容。
    const reopenStale = store.openHistoryDetail('h1')
    store.closeHistoryDetail()
    const fresh = store.openHistoryDetail('h1')
    expect(pending).toHaveLength(3)
    pending[2].resolve({ item: makeHistory({ id: 'h1', name: 'fresh-reopen' }) })
    await vi.waitFor(() => expect(store.historyDetail?.name).toBe('fresh-reopen'))
    pending[1].resolve({ item: makeHistory({ id: 'h1', name: 'stale-reopen' }) })
    await Promise.all([reopenStale, fresh])
    expect(store.historyDetailId).toBe('h1')
    expect(store.historyDetail?.name).toBe('fresh-reopen')
    expect(store.historyDetailLoading).toBe(false)
  })

  it('fetchHistoryDetail（恢复 / 另存等）的迟到响应不写视图、不影响当前打开的其它记录', async () => {
    const pending = deferredHistoryDetails()
    // 抽屉正打开 h2，同时后台为 h1 拉详情（例如保存后回读）。
    const openH2 = store.openHistoryDetail('h2')
    const background = store.fetchHistoryDetail('h1', true)
    expect(pending).toHaveLength(2)

    pending.find((item) => item.id === 'h2')!.resolve({
      item: makeHistory({ id: 'h2', name: 'open-second' }),
    })
    await vi.waitFor(() => expect(store.historyDetail?.id).toBe('h2'))
    pending.find((item) => item.id === 'h1')!.resolve({
      item: makeHistory({ id: 'h1', name: 'background-first' }),
    })
    await Promise.all([openH2, background])

    expect(store.historyDetailId).toBe('h2')
    expect(store.historyDetail?.id).toBe('h2')
    expect(store.historyDetail?.name).toBe('open-second')
    expect(store.historyDetailLoading).toBe(false)
    expect(store.historyCache.h1?.name).toBe('background-first')
  })

  it('当前打开的是 h2 时，针对 h1 的恢复 / 重跑动作被拒绝（操作前校验 detail 对应 historyDetailId）', async () => {
    store.historyDetailId = 'h2'
    store.historyDetail = makeHistory({ id: 'h2' })
    api.getHistoryDetail.mockResolvedValue({ item: makeHistory({ id: 'h1' }) })
    expect(await store.restoreHistory('h1')).toBe(false)
    expect(await store.replayHistory('h1', 'current')).toBe(false)
    expect(api.runDraft).not.toHaveBeenCalled()
    expect(store.draft.http.url).toBe('')
  })
})

describe('workspace store · F5 另存为接口后退出回放上下文', () => {
  it('恢复历史 → 另存为新接口：清空 openedHistory / taskOrigin / replaySnapshot，首发送归属新接口且按当前值预览', async () => {
    const historyDraft = createEmptyDraft('history')
    historyDraft.http.url = 'https://api.example.com/users/{{userId}}'
    historyDraft.http.environmentId = 'env-old'
    const snapshot = {
      environmentId: 'env-old',
      environmentName: 'old',
      entries: [
        { scope: 'environment' as const, scopeId: 'env-old', name: 'userId', value: '1', type: 'string' as const },
      ],
      takenAt: 1,
    }
    const detail = makeHistory({
      id: 'h-old',
      taskId: 'task-old',
      name: 'old task history',
      draft: JSON.stringify(historyDraft),
      variableSnapshot: JSON.stringify(snapshot),
    })
    api.getHistoryDetail.mockResolvedValue({ item: detail })
    await store.restoreHistory('h-old')
    expect(store.replaySnapshot).toBeTruthy()
    expect(store.openedHistory?.id).toBe('h-old')

    const savedDraft = cloneDraft(store.draft)
    api.createSavedRequest.mockResolvedValue({
      item: {
        id: 'saved-new',
        collectionId: null,
        name: 'new saved API',
        notes: '',
        method: 'GET',
        url: savedDraft.http.url,
        version: 1,
        createdAt: 1,
        updatedAt: 1,
        draft: savedDraft,
      },
    })
    await store.createSaved({ name: 'new saved API' })

    // 保存成功后：接口库条目成为当前归属，回放 / 任务上下文全部退出。
    expect(store.currentSaved?.id).toBe('saved-new')
    expect(store.openedHistory).toBeNull()
    expect(store.taskOrigin).toBeNull()
    expect(store.taskWarnings).toEqual([])
    expect(store.replaySnapshot).toBeNull()
    expect(store.currentSource).toBe('saved')
    expect(store.draft.http.source).toBe('saved')
    expect(store.sendNotify).toBe(false)
    expect(store.dirty).toBe(false)

    api.previewDraft.mockClear()
    api.runDraft.mockClear()
    api.previewDraft.mockResolvedValue(
      previewFixture({
        main: resolvedFixture({ url: 'https://api.example.com/users/1' }),
      }),
    )
    api.runDraft.mockResolvedValue(runResponse({ historyId: 'hist-new-saved' }))
    expect(await store.send()).toBe(true)

    const previewArg = api.previewDraft.mock.calls[0][0]
    expect(previewArg.variableMode).toBe('current')
    expect(previewArg.variableSnapshot).toBeUndefined()
    expect(previewArg.draft.http.url).toBe('https://api.example.com/users/{{userId}}')

    const runArg = api.runDraft.mock.calls[0][0]
    expect(runArg.source).toBe('saved')
    expect(runArg.taskId).toBeNull()
    expect(runArg.savedRequestId).toBe('saved-new')
    expect(runArg.variableMode).toBe('current')
    expect(runArg.variableSnapshot).toBeUndefined()
    expect(runArg.draft.http.url).toBe('https://api.example.com/users/{{userId}}')
    expect(store.result?.historyId).toBe('hist-new-saved')
  })

  it('保存期间草稿又被修改：不会把新修改误标为已保存；仍保留新内容并标记 dirty', async () => {
    const draft = sampleDraft()
    api.createSavedRequest.mockImplementation(async () => {
      // 模拟保存请求在途时用户又改了草稿（理论上模态框会挡住，但 store 必须自保）。
      store.draft = cloneDraft({
        ...store.draft,
        http: { ...store.draft.http, url: 'https://edited-while-saving.example.com' },
      })
      return {
        item: savedFixture({
          id: 's-late-edit',
          name: '保存时快照',
          url: draft.http.url,
          draft: cloneDraft(draft),
        }),
      }
    })
    store.loadDraft(draft)
    await store.createSaved({ name: '保存时快照' })
    expect(store.currentSaved?.id).toBe('s-late-edit')
    // 当前草稿是保存之后的新修改：必须仍是 dirty，不能被 baseline 覆盖成干净。
    expect(store.draft.http.url).toBe('https://edited-while-saving.example.com')
    expect(store.dirty).toBe(true)
    expect(store.currentSource).toBe('saved')
    expect(store.replaySnapshot).toBeNull()
  })
})
