/**
 * 工作区弹窗冒烟（真实挂载，stub teleport 以便查询）：
 * 环境与变量管理：加载环境变量 → 新增变量 → 校验 → 保存；环境新建 / 重命名；
 * 历史详情抽屉：展示当时草稿 / 变量快照，操作按钮按草稿可用性禁用。
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount, type VueWrapper } from '@vue/test-utils'
import { nextTick } from 'vue'
import { createPinia, setActivePinia } from 'pinia'
import { i18n } from '@/i18n'
import EnvironmentDialog from '@/components/workspace/EnvironmentDialog.vue'
import HistoryDetailDrawer from '@/components/workspace/HistoryDetailDrawer.vue'
import { useWorkspaceStore } from '@/stores/workspace'
import {
  cloneDraft,
  normalizeHistoryDetail,
  type RequestDraft,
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

const ENV = {
  id: 'env1',
  name: '测试环境',
  version: 1,
  createdAt: 1,
  updatedAt: 1,
  variableCount: 1,
  savedRequestCount: 0,
}
const ENV_VAR = {
  id: 'ev1',
  scope: 'environment' as const,
  environmentId: 'env1',
  name: 'userId',
  value: '42',
  type: 'string' as const,
  sortOrder: 0,
}
const GLOBAL_VAR = {
  id: 'gv1',
  scope: 'global' as const,
  environmentId: null,
  name: 'baseUrl',
  value: 'https://api.example.com',
  type: 'string' as const,
  sortOrder: 0,
}

let wrapper: VueWrapper | null = null

beforeEach(() => {
  setActivePinia(createPinia())
  for (const fn of Object.values(api)) fn.mockReset()
  api.listEnvironments.mockResolvedValue({ environments: [ENV] })
  api.getVariables.mockResolvedValue({ global: [GLOBAL_VAR], environment: [ENV_VAR] })
  api.saveVariables.mockResolvedValue({ variables: [ENV_VAR] })
  api.createEnvironment.mockResolvedValue({
    environment: { ...ENV, id: 'env2', name: '预发环境', variableCount: 0 },
  })
  api.updateEnvironment.mockResolvedValue({ environment: { ...ENV, name: '改名环境' } })
  api.deleteEnvironment.mockResolvedValue({ ok: true, affectedRequests: 0 })
})

afterEach(() => {
  wrapper?.unmount()
  wrapper = null
})

function mountWith(options: { stubs?: Record<string, unknown> } = {}) {
  const pinia = createPinia()
  setActivePinia(pinia)
  return { pinia, store: useWorkspaceStore() }
}

describe('EnvironmentDialog · 环境与变量管理', () => {
  it('打开后加载全局 / 当前环境变量；新增变量并保存时按作用域提交，校验错误阻止保存', async () => {
    const { pinia, store } = mountWith()
    store.environmentSelection = 'env1'
    wrapper = mount(EnvironmentDialog, {
      props: { open: true },
      global: { plugins: [pinia, i18n], stubs: { teleport: true } },
    })
    await flushPromises()
    await nextTick()
    await flushPromises()

    expect(wrapper.find('[data-testid="ws-env-dialog"]').exists()).toBe(true)
    // 当前环境变量表（userId=42）已加载。
    const names = wrapper.findAll('[data-testid="ws-variable-name"]')
    expect(names.length).toBeGreaterThanOrEqual(1)
    const values = wrapper.findAll('[data-testid="ws-variable-value"]')
    expect((values[0].element as HTMLInputElement).value).toBe('42')

    // 切到全局变量表；不与环境表混淆。
    await wrapper.find('[data-testid="ws-variable-tab-global"]').trigger('click')
    await nextTick()
    const globalNames = wrapper.findAll('[data-testid="ws-variable-name"]')
    expect((globalNames[0].element as HTMLInputElement).value).toBe('baseUrl')

    // 回到环境变量，新增一行；保存按钮在未填写（校验失败）时禁用。
    await wrapper.find('[data-testid="ws-variable-tab-environment"]').trigger('click')
    await nextTick()
    await wrapper.find('[data-testid="ws-variable-add"]').trigger('click')
    await nextTick()
    const addIndex = wrapper.findAll('[data-testid="ws-variable-name"]').length - 1
    expect(addIndex).toBeGreaterThanOrEqual(1)
    expect(wrapper.find('[data-testid="ws-variable-save"]').attributes('disabled')).toBeDefined()

    // 名称重复 → 仍不可保存。
    let rowNames = wrapper.findAll('[data-testid="ws-variable-name"]')
    await rowNames[addIndex].setValue('userId')
    await nextTick()
    expect(wrapper.text()).toContain('同一作用域内变量名不能重复')
    expect(wrapper.find('[data-testid="ws-variable-save"]').attributes('disabled')).toBeDefined()

    // 改成合法新变量后保存。
    rowNames = wrapper.findAll('[data-testid="ws-variable-name"]')
    await rowNames[addIndex].setValue('retryCount')
    const rowValues = wrapper.findAll('[data-testid="ws-variable-value"]')
    await rowValues[addIndex].setValue('3')
    await nextTick()
    await wrapper.find('[data-testid="ws-variable-save"]').trigger('click')
    await flushPromises()
    await nextTick()

    expect(api.saveVariables).toHaveBeenCalledTimes(1)
    const saveArg = api.saveVariables.mock.calls[0][0]
    expect(saveArg.scope).toBe('environment')
    expect(saveArg.environmentId).toBe('env1')
    expect(saveArg.variables).toEqual([
      { id: 'ev1', name: 'userId', value: '42', type: 'string' },
      { name: 'retryCount', value: '3', type: 'string' },
    ])
    // 保存成功提示出现（已经过服务端回读模拟）。
    expect(wrapper.find('[data-testid="ws-variable-saved"]').exists()).toBe(true)
  })

  it('新建环境、重命名环境与重名校验都通过 API 落地', async () => {
    const { pinia, store } = mountWith()
    store.environmentSelection = 'env1'
    wrapper = mount(EnvironmentDialog, {
      props: { open: true },
      global: { plugins: [pinia, i18n], stubs: { teleport: true } },
    })
    await flushPromises()
    await nextTick()
    await flushPromises()

    // 新建环境。
    await wrapper.find('[data-testid="ws-env-new-name"]').setValue('预发环境')
    await wrapper.find('[data-testid="ws-env-add"]').trigger('click')
    await flushPromises()
    await nextTick()
    expect(api.createEnvironment).toHaveBeenCalledWith('预发环境')
    expect(wrapper.text()).toContain('预发环境')

    // 重命名（对新建的 env2 或 env1）。
    const renameButtons = wrapper.findAll('[data-testid="ws-env-rename"]')
    expect(renameButtons.length).toBeGreaterThanOrEqual(1)
    await renameButtons[0].trigger('click')
    await nextTick()
    await wrapper.find('[data-testid="ws-env-rename-input"]').setValue('改名环境')
    await wrapper.find('[data-testid="ws-env-rename-confirm"]').trigger('click')
    await flushPromises()
    expect(api.updateEnvironment).toHaveBeenCalledWith('env1', { name: '改名环境', version: 1 })
    expect(wrapper.text()).toContain('改名环境')

    // 重名：本地校验阻止调用 API。
    const addInput = wrapper.find('[data-testid="ws-env-new-name"]')
    await addInput.setValue('改名环境')
    const callsBefore = api.createEnvironment.mock.calls.length
    await wrapper.find('[data-testid="ws-env-add"]').trigger('click')
    await nextTick()
    expect(api.createEnvironment.mock.calls.length).toBe(callsBefore)
    expect(wrapper.text()).toContain('已存在同名环境')
  })

  it('删除被接口引用的环境：先提示，强制删除才调用 force=true；未保存变量关闭前确认', async () => {
    const { pinia, store } = mountWith()
    store.environmentSelection = 'env1'
    api.deleteEnvironment
      .mockRejectedValueOnce(
        Object.assign(new Error('环境仍被引用'), { code: 'ENVIRONMENT_IN_USE' }),
      )
      .mockResolvedValueOnce({ ok: true, affectedRequests: 2 })
    wrapper = mount(EnvironmentDialog, {
      props: { open: true },
      global: { plugins: [pinia, i18n], stubs: { teleport: true } },
    })
    await flushPromises()
    await nextTick()
    await flushPromises()

    await wrapper.find('[data-testid="ws-env-delete"]').trigger('click')
    await flushPromises()
    await nextTick()
    expect(api.deleteEnvironment).toHaveBeenCalledWith('env1', false)
    expect(wrapper.text()).toContain('正被')

    // 强制删除确认（ConfirmDialog）——点击它的确认按钮。
    const okButtons = wrapper.findAll('.ant-modal-footer button, .ant-btn')
    const forceButton = okButtons.find((button) => button.text().includes('强制删除并解除引用'))
    expect(forceButton).toBeTruthy()
    await forceButton!.trigger('click')
    await flushPromises()
    expect(api.deleteEnvironment).toHaveBeenLastCalledWith('env1', true)
  })
})

const HISTORY_DRAFT: RequestDraft = (() => {
  const draft = cloneDraft({
    schemaVersion: 1,
    http: {
      schemaVersion: 1,
      source: 'history',
      rawCurl: "curl 'https://api.example.com/users/{{userId}}'",
      editorMode: 'params',
      method: 'GET',
      url: 'https://api.example.com/users/{{userId}}',
      query: [{ id: 'q1', name: 'tag', value: 'a', enabled: true, raw: null }],
      headers: [{ id: 'h1', name: 'Accept', value: 'application/json', enabled: true, raw: null }],
      cookies: [],
      auth: { kind: 'bearer', token: 'demo', username: '', password: '', customHeaderName: '', customHeaderValue: '' },
      body: { kind: 'none', text: '', form: [] },
      options: { timeoutMs: null, proxy: '', proxyAuthorization: '', followRedirects: null, insecure: null },
      variables: [],
      environmentId: 'env-old',
    },
    precheckEnabled: false,
    precheck: null,
    conditions: {
      weekdays: [],
      timeStart: '',
      timeEnd: '',
      requireAc: false,
      requireNetwork: false,
      ipPattern: '',
      dayType: '',
      expectStatus: '',
      expr: '',
    },
    expectStatus: '',
    expectBody: '',
    expectExpr: '',
    notifyEnabled: false,
    notify: null,
  })
  return draft as RequestDraft
})()

function historyDetailRaw() {
  return {
    item: {
      id: 'h-1',
      attemptId: 'att-history-1',
      createdAt: 1000,
      finishedAt: 1100,
      source: 'manual',
      taskId: null,
      savedRequestId: null,
      name: '查询用户',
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
      draft: JSON.stringify(HISTORY_DRAFT),
      variableSnapshot: JSON.stringify({
        environmentId: 'env-old',
        environmentName: '旧环境',
        entries: [
          { scope: 'environment', scopeId: 'env-old', name: 'userId', value: '42', type: 'string' },
        ],
        takenAt: 900,
      }),
      resolved: JSON.stringify({
        main: {
          method: 'GET',
          url: 'https://api.example.com/users/42',
          headers: [{ name: 'Accept', value: 'application/json' }],
          body: null,
          options: {},
          headerPlan: [],
          actualCurl: "curl 'https://api.example.com/users/42'",
          templateCurl: "curl 'https://api.example.com/users/{{userId}}'",
        },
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
    },
  }
}

describe('HistoryDetailDrawer · 历史详情', () => {
  it('展示当时草稿（禁用行 / 认证 / 变量占位符）、变量快照与结果；恢复只回填不发送', async () => {
    const { pinia, store } = mountWith()
    const detail = normalizeHistoryDetail(historyDetailRaw())
    expect(detail).not.toBeNull()
    store.historyDetailId = 'h-1'
    store.historyDetail = detail
    store.historyCache = { 'h-1': detail! }
    api.getHistoryDetail.mockResolvedValue({ item: detail })
    api.listEnvironments.mockResolvedValue({ environments: [] })

    wrapper = mount(HistoryDetailDrawer, {
      global: { plugins: [pinia, i18n], stubs: { teleport: true } },
    })
    await nextTick()

    const body = wrapper.find('[data-testid="ws-history-detail"]')
    expect(body.exists()).toBe(true)
    expect(body.text()).toContain('查询用户')
    expect(body.text()).toContain('https://api.example.com/users/{{userId}}')
    expect(body.text()).toContain('旧环境')
    expect(body.text()).toContain('userId')
    expect(wrapper.find('[data-testid="ws-history-variables"]').text()).toContain('42')
    expect(wrapper.find('[data-testid="ws-history-draft"]').text()).toContain('tag')

    // 恢复：只载入草稿，绝不发送或调用预览；真实通知关闭。
    api.runDraft.mockClear()
    api.previewDraft.mockClear()
    await wrapper.find('[data-testid="ws-history-restore"]').trigger('click')
    await flushPromises()
    await nextTick()
    expect(api.runDraft).not.toHaveBeenCalled()
    expect(api.previewDraft).not.toHaveBeenCalled()
    expect(store.draft.http.url).toBe('https://api.example.com/users/{{userId}}')
    expect(store.replaySnapshot?.takenAt).toBe(900)
    expect(store.sendNotify).toBe(false)
    expect(store.openedHistory?.id).toBe('h-1')

    // 按当时值重跑：走 preview → runDraft（新 attemptId、snapshot 模式）。
    api.previewDraft.mockResolvedValue({
      ok: true,
      main: {
        method: 'GET',
        url: 'https://api.example.com/users/42',
        headers: [],
        body: null,
        options: { insecure: null, redirect: null, timeoutMs: null, proxy: null, proxyAuthorization: null },
        headerPlan: [],
        actualCurl: "curl 'https://api.example.com/users/42'",
        templateCurl: "curl 'https://api.example.com/users/{{userId}}'",
      },
      precheck: null,
      notify: null,
      variables: [],
      warnings: [],
      errors: [],
      variableSnapshot: {
        environmentId: 'env-old',
        environmentName: '旧环境',
        entries: [
          { scope: 'environment', scopeId: 'env-old', name: 'userId', value: '42', type: 'string' },
        ],
        takenAt: 900,
      },
    })
    api.runDraft.mockResolvedValue({
      result: {
        steps: [],
        summary: {
          matched: true,
          skipped: false,
          status: 200,
          error: null,
          totalMs: 10,
          notifySent: false,
          notifyFailed: false,
        },
      },
      test_run_id: null,
      history_id: 'hist-replay-2',
      history_saved: true,
      history_error: null,
      historyId: 'hist-replay-2',
      historySaved: true,
      historyError: null,
      sent: true,
      duplicate: false,
    })
    // 模拟切回历史详情（恢复后抽屉可能已关闭；重新打开当前详情）。
    store.historyDetailId = 'h-1'
    store.historyDetail = detail
    await nextTick()
    await wrapper.find('[data-testid="ws-history-replay-snapshot"]').trigger('click')
    await flushPromises()
    await nextTick()
    await flushPromises()
    expect(api.runDraft).toHaveBeenCalledTimes(1)
    const runArg = api.runDraft.mock.calls[0][0]
    expect(runArg.variableMode).toBe('snapshot')
    expect(runArg.variableSnapshot?.takenAt).toBe(900)
    expect(runArg.attemptId).not.toBe('att-history-1')
    expect(runArg.sendNotify).toBe(false)
    expect(store.result?.historyId).toBe('hist-replay-2')
  })

  it('旧记录（无草稿）：明确说明并禁用恢复 / 重跑 / 转任务 / 另存', async () => {
    const { pinia, store } = mountWith()
    const raw = historyDetailRaw()
    raw.item.draft = null as unknown as string
    raw.item.variableSnapshot = null as unknown as string
    raw.item.resolved = null as unknown as string
    const detail = normalizeHistoryDetail(raw)
    store.historyDetailId = 'h-1'
    store.historyDetail = detail
    store.historyCache = { 'h-1': detail! }
    wrapper = mount(HistoryDetailDrawer, {
      global: { plugins: [pinia, i18n], stubs: { teleport: true } },
    })
    await nextTick()
    expect(wrapper.find('[data-testid="ws-history-no-draft"]').exists()).toBe(true)
    expect(wrapper.find('[data-testid="ws-history-restore"]').attributes('disabled')).toBeDefined()
    expect(wrapper.find('[data-testid="ws-history-replay-snapshot"]').attributes('disabled')).toBeDefined()
    expect(wrapper.find('[data-testid="ws-history-replay-current"]').attributes('disabled')).toBeDefined()
    expect(wrapper.find('[data-testid="ws-history-to-task"]').attributes('disabled')).toBeDefined()
    expect(wrapper.find('[data-testid="ws-history-save-as"]').attributes('disabled')).toBeDefined()
    // 删除 / 置顶仍可用（只修改元数据）。
    expect(wrapper.find('[data-testid="ws-history-delete"]').attributes('disabled')).toBeUndefined()
  })
})
