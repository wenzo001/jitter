/**
 * 接口调试工作区 · Pinia store（setup store）。
 *
 * 负责：草稿与 baseline/dirty、当前环境与变量、预览失效、发送快照与竞态序号、
 * 响应结果、历史分页与筛选、接口库/分组、环境/变量、localStorage 草稿降级持久化。
 *
 * 设计约定：
 * - 发送永远冻结点击时的 draft 快照；响应只写入 result，不回头改 draft。
 * - 每次发送 / 重跑都生成新 attemptId；发送前必须拿到与当前草稿一致的 ok 预览。
 * - 切换环境 / 改变量让当前预览失效；旧预览不允许用于发送。
 * - 打开历史 / 接口 / 任务后 `sendNotify`（真实发送通知）强制 false。
 * - 写操作（保存接口、环境、清理等）失败时抛出；调用方展示错误；列表/置顶等后台动作内部捕获并写 notice。
 */
import { computed, onScopeDispose, ref, watch } from 'vue'
import { defineStore } from 'pinia'
import { describeError, isApiError } from '@/api/client'
import * as workspaceApi from '@/api/workspace'
import { listTasks } from '@/api/tasks'
import {
  buildResolvedTaskPayload,
  cloneDraft,
  collectDraftVariableNames,
  compareHistory,
  createEmptyDraft,
  draftFingerprint,
  extractLiteralToVariable,
  isAttemptInProgress,
  isAttemptInterrupted,
  isEnvironmentInUse,
  isPinnedConfirmRequired,
  isTaskVersionConflict,
  isVersionConflict,
  normalizeRequestDraft,
  newAttemptId,
  upsertDraftVariable,
  validateTaskSyncSelection,
  type CleanupPreview,
  type CleanupResult,
  type CleanupScope,
  type Collection,
  type CurlEditorState,
  type CurlParamInfo,
  type DraftSource,
  type Environment,
  type ExtractScope,
  type ExtractTarget,
  type ExtractVariableRequest,
  type FieldIssue,
  type HistoryDetail,
  type HistorySummary,
  type PreviewResponse,
  type RequestDraft,
  type ResolvedTaskDraftPayload,
  type RunDraftPayload,
  type RunDraftResponse,
  type SavedRequest,
  type SavedRequestSummary,
  type TaskSyncSelection,
  type VariableInput,
  type VariableRow,
  type VariableSnapshot,
  type VariableType,
} from '@/types/workspace'

export interface WorkspaceNotice {
  kind: 'info' | 'success' | 'warning' | 'error'
  /** i18n key；与 text 二选一。 */
  key?: string
  params?: Record<string, unknown>
  /** 后端 / 网络错误原文或动态文字。 */
  text?: string
  hint?: string
}

export interface HistoryFilterState {
  q: string
  pinnedOnly: boolean
  status: string
  source: string
  method: string
  sort: 'time' | 'pinned'
}

export interface SavedFilterState {
  q: string
  /** null = 全部；'none' = 未分组；其它 = collection id。 */
  collectionId: string | null
}

export interface SavedConflictState {
  /** 冲突来源：保存当前草稿 / 修改已保存接口元信息。 */
  kind: 'draft' | 'saved'
  id: string | null
  name: string
  message: string
}

export interface LoadDraftOptions {
  source?: DraftSource
  name?: string
  saved?: SavedRequestSummary | null
  task?: { id: string; name: string } | null
  taskWarnings?: FieldIssue[]
  history?: HistoryDetail | null
  snapshot?: VariableSnapshot | null
}

export interface TaskImportOption {
  id: string
  name: string
}

export interface ExtractVariableOptions {
  name: string
  scope: 'request' | 'global' | 'environment'
  replaceScope: ExtractScope
  type?: VariableType
}

const STORAGE_KEY = 'jitter-workspace-draft-v1'
const PAGE_SIZE = 20

function errorMessage(error: unknown): string {
  if (error instanceof Error) return error.message
  return String(error)
}

function errorHint(error: unknown): string {
  return isApiError(error) ? error.hint || '' : ''
}

function storageAvailable(): boolean {
  try {
    return typeof window !== 'undefined' && !!window.localStorage
  } catch {
    return false
  }
}

export const useWorkspaceStore = defineStore('workspace', () => {
  /* ============================================================
   * 状态
   * ============================================================ */

  const initialized = ref(false)
  let initPromise: Promise<void> | null = null

  /** 当前工作区草稿。 */
  const draft = ref<RequestDraft>(createEmptyDraft())
  /** 已保存 / 载入时的草稿指纹；与当前指纹不同即 dirty。 */
  const baseline = ref<string>(draftFingerprint(draft.value))
  const currentSource = ref<DraftSource>('manual')
  const currentSaved = ref<SavedRequestSummary | null>(null)
  const openedHistory = ref<HistoryDetail | null>(null)
  const taskOrigin = ref<{ id: string; name: string } | null>(null)
  const taskWarnings = ref<FieldIssue[]>([])
  /** 历史回放快照：非 null 时预览 / 发送使用「按当时值」。 */
  const replaySnapshot = ref<VariableSnapshot | null>(null)
  /** 真实发送通知的临时授权：打开历史 / 接口 / 任务后强制 false，永不持久化。 */
  const sendNotify = ref(false)

  /** 环境：当前选择 + 列表 + 变量缓存。 */
  const environmentSelection = ref<string | null>(null)
  const environments = ref<Environment[]>([])
  /** 环境列表是否成功加载过（用于区分「环境已删除」与「还没加载」）。 */
  const environmentsLoaded = ref(false)
  const variablesByEnv = ref<Record<string, VariableRow[]>>({})
  const globalVariables = ref<VariableRow[]>([])
  const variablesLoading = ref(false)
  const variablesRevision = ref(0)

  /** 预览。 */
  const preview = ref<PreviewResponse | null>(null)
  const previewFingerprint = ref('')
  const previewMode = ref<'current' | 'snapshot'>('current')
  const previewVariablesRevision = ref(-1)
  const previewLoading = ref(false)
  const previewError = ref('')

  /** cURL 视图编辑会话。 */
  const curl = ref<CurlEditorState>({
    text: '',
    params: [],
    warnings: [],
    errors: [],
    parsing: false,
    unapplied: false,
  })

  /** 结果与发送状态。 */
  const result = ref<RunDraftResponse | null>(null)
  const resultError = ref('')
  const resultPreview = ref<PreviewResponse | null>(null)
  const resultDraft = ref<RequestDraft | null>(null)
  const resultAttemptId = ref<string | null>(null)
  const resultVariablesRevision = ref(-1)
  const sending = ref(false)
  const attemptId = ref<string | null>(null)
  /** 发送竞态序号：切换草稿 / 新发送都会推进；只有同序号的响应才能落地。 */
  const sendSeq = ref(0)

  /** 提示条。 */
  const notice = ref<WorkspaceNotice | null>(null)

  /** 历史列表与详情。 */
  const historyFilters = ref<HistoryFilterState>({
    q: '',
    pinnedOnly: false,
    status: '',
    source: '',
    method: '',
    sort: 'pinned',
  })
  const historyItems = ref<HistorySummary[]>([])
  const historyTotal = ref(0)
  const historyPage = ref(1)
  const historyPageSize = ref(PAGE_SIZE)
  const historyHasMore = ref(false)
  const historyLoading = ref(false)
  const historyError = ref('')
  const historyLoaded = ref(false)
  const historyDetail = ref<HistoryDetail | null>(null)
  const historyDetailId = ref<string | null>(null)
  const historyDetailLoading = ref(false)
  const historyDetailError = ref('')
  /** 详情缓存（恢复 / 重跑 / 历史另存时复用，避免重复网络读取）。 */
  const historyCache = ref<Record<string, HistoryDetail>>({})

  /** 接口库与分组。 */
  const collections = ref<Collection[]>([])
  const collectionsLoading = ref(false)
  const savedRequests = ref<SavedRequestSummary[]>([])
  const savedLoading = ref(false)
  const savedError = ref('')
  const savedLoaded = ref(false)
  const savedFilter = ref<SavedFilterState>({ q: '', collectionId: null })
  const savingRequest = ref(false)
  const savedConflict = ref<SavedConflictState | null>(null)

  /** 从任务导入的下拉数据。 */
  const tasksForImport = ref<TaskImportOption[]>([])
  const tasksImportLoading = ref(false)

  /** 替换草稿前的 dirty 守卫（由 ApiWorkspace 注册；未注册时直接执行）。 */
  const replaceGuard = ref<((action: () => void | Promise<void>) => Promise<boolean>) | null>(
    null,
  )

  let curlSeq = 0
  let previewSeq = 0
  let historySeq = 0
  let historyDetailSeq = 0
  let savedSeq = 0
  let noticeTimer: ReturnType<typeof setTimeout> | null = null
  let persistTimer: ReturnType<typeof setTimeout> | null = null
  let stopPersistWatch: (() => void) | null = null
  let hydrated = false
  let persistenceStarted = false

  /* ============================================================
   * 计算属性
   * ============================================================ */

  const draftFingerprintNow = computed(() => draftFingerprint(draft.value))

  /** 当前草稿相对已保存 / 载入基线是否有修改。 */
  const dirty = computed(() => draftFingerprintNow.value !== baseline.value)

  const currentEnvironment = computed<Environment | null>(
    () => environments.value.find((item) => item.id === environmentSelection.value) ?? null,
  )

  /** 当前选择环境的变量（来自缓存）。 */
  const environmentVariables = computed<VariableRow[]>(() =>
    environmentSelection.value ? variablesByEnv.value[environmentSelection.value] ?? [] : [],
  )

  /** 历史草稿引用的环境已不存在（用于 UI 明确提示，不静默假装正常）。 */
  const missingEnvironmentId = computed<string | null>(() => {
    const id = draft.value.http.environmentId
    if (!id) return null
    if (!environmentsLoaded.value && environments.value.length === 0) return null
    return environments.value.some((item) => item.id === id) ? null : id
  })

  /** 预览是否已失效（草稿改了 / 变量改了 / 无预览）。 */
  const previewStale = computed(() => {
    if (!preview.value) return true
    if (previewFingerprint.value !== draftFingerprintNow.value) return true
    if (previewMode.value === 'current' && previewVariablesRevision.value !== variablesRevision.value) {
      return true
    }
    return false
  })

  /** cURL 视图里编辑了文本但尚未成功应用。 */
  const curlUnapplied = computed(
    () =>
      draft.value.http.editorMode === 'curl' &&
      curl.value.text !== (draft.value.http.rawCurl ?? ''),
  )

  /** cURL 视图解析失败 / 未应用 / 解析中：一律禁止发送。 */
  const curlBlocked = computed(
    () =>
      draft.value.http.editorMode === 'curl' &&
      (curlUnapplied.value || curl.value.errors.length > 0 || curl.value.parsing),
  )

  const canSend = computed(() => !sending.value && !curlBlocked.value)

  /** 结果是否对应一份与当前草稿不同（或变量已变）的快照。 */
  const resultOutdated = computed(() => {
    if (!result.value) return false
    if (resultDraft.value && draftFingerprintNow.value !== draftFingerprint(resultDraft.value)) {
      return true
    }
    if (resultVariablesRevision.value !== variablesRevision.value) return true
    return false
  })

  const isSnapshotReplay = computed(() => replaySnapshot.value !== null)

  const willSendNotify = computed(() => sendNotify.value && draft.value.notifyEnabled)

  const historyGroups = computed(() => historyItems.value)

  /* ============================================================
   * 提示条
   * ============================================================ */

  function clearNoticeTimer(): void {
    if (noticeTimer !== null) {
      clearTimeout(noticeTimer)
      noticeTimer = null
    }
  }

  function clearNotice(): void {
    clearNoticeTimer()
    notice.value = null
  }

  function setNotice(
    kind: WorkspaceNotice['kind'],
    key: string,
    params?: Record<string, unknown>,
  ): void {
    clearNoticeTimer()
    notice.value = { kind, key, params }
    if (kind !== 'error' && typeof window !== 'undefined') {
      noticeTimer = window.setTimeout(() => {
        notice.value = null
        noticeTimer = null
      }, 6000)
    }
  }

  function setNoticeError(error: unknown, fallback?: string): void {
    clearNoticeTimer()
    const described = describeError(error)
    notice.value = {
      kind: 'error',
      text: described.message || fallback || '',
      hint: described.hint || undefined,
    }
  }

  function clearResult(): void {
    result.value = null
    resultError.value = ''
    resultPreview.value = null
    resultDraft.value = null
    resultAttemptId.value = null
    resultVariablesRevision.value = -1
  }

  function clearPreview(): void {
    preview.value = null
    previewFingerprint.value = ''
    previewError.value = ''
    previewLoading.value = false
  }

  /* ============================================================
   * 本地持久化（失败时降级为仅会话内）
   * ============================================================ */

  function readPersisted(): {
    draft: RequestDraft
    saved?: SavedRequestSummary | null
    source?: DraftSource
  } | null {
    if (!storageAvailable()) return null
    try {
      const raw = window.localStorage.getItem(STORAGE_KEY)
      if (!raw) return null
      const parsed = JSON.parse(raw) as Record<string, unknown>
      if (!parsed || typeof parsed !== 'object' || !parsed.draft) return null
      const restored = normalizeRequestDraft(parsed.draft)
      return {
        draft: restored,
        saved:
          parsed.saved && typeof parsed.saved === 'object'
            ? (parsed.saved as SavedRequestSummary)
            : null,
        source:
          parsed.source === 'curl' ||
          parsed.source === 'manual' ||
          parsed.source === 'history' ||
          parsed.source === 'saved' ||
          parsed.source === 'task' ||
          parsed.source === 'debug'
            ? parsed.source
            : restored.http.source,
      }
    } catch {
      return null
    }
  }

  function writePersisted(): void {
    if (!storageAvailable()) return
    try {
      window.localStorage.setItem(
        STORAGE_KEY,
        JSON.stringify({
          version: 1,
          savedAt: Date.now(),
          draft: draft.value,
          saved: currentSaved.value,
          source: currentSource.value,
        }),
      )
    } catch {
      // 隐私模式 / 配额不足：降级为仅本次会话内保留，不打断用户操作。
    }
  }

  function schedulePersist(): void {
    if (!persistenceStarted || typeof window === 'undefined') return
    if (persistTimer !== null) clearTimeout(persistTimer)
    persistTimer = window.setTimeout(() => {
      persistTimer = null
      writePersisted()
    }, 350)
  }

  function startPersistence(): void {
    if (persistenceStarted) return
    persistenceStarted = true
    stopPersistWatch = watch(
      [draft, currentSaved, currentSource],
      () => schedulePersist(),
      { deep: true },
    )
    onScopeDispose(() => {
      if (persistTimer !== null) clearTimeout(persistTimer)
      stopPersistWatch?.()
      stopPersistWatch = null
      persistenceStarted = false
    })
  }

  /** 从 localStorage 恢复上次草稿（失败 / 损坏时静默忽略）。 */
  function hydrateFromStorage(): void {
    if (hydrated) return
    hydrated = true
    const stored = readPersisted()
    if (!stored) return
    draft.value = stored.draft
    baseline.value = draftFingerprint(stored.draft)
    currentSaved.value = stored.saved ?? null
    currentSource.value = stored.source ?? stored.draft.http.source
    environmentSelection.value = stored.draft.http.environmentId
    sendNotify.value = false
    replaySnapshot.value = null
    curl.value = {
      text: stored.draft.http.rawCurl ?? '',
      params: [],
      warnings: [],
      errors: [],
      parsing: false,
      unapplied: false,
    }
  }

  /* ============================================================
   * 初始化 / 环境 / 变量
   * ============================================================ */

  async function loadEnvironments(): Promise<Environment[]> {
    try {
      const previousSelection = environmentSelection.value
      const data = await workspaceApi.listEnvironments()
      environments.value = data.environments
      environmentsLoaded.value = true
      validateEnvironmentSelection()
      // 环境被删除 / 当前选择发生变化：旧预览不能再视为有效。
      if (previewMode.value === 'current' && preview.value) {
        const draftEnv = draft.value.http.environmentId
        const draftEnvMissing =
          draftEnv !== null && !environments.value.some((item) => item.id === draftEnv)
        if (draftEnvMissing || previousSelection !== environmentSelection.value) {
          previewVariablesRevision.value = -1
        }
      }
      return data.environments
    } catch (error) {
      setNoticeError(error)
      return environments.value
    }
  }

  function validateEnvironmentSelection(): void {
    const exists = (id: string | null) =>
      id !== null && environments.value.some((item) => item.id === id)
    if (environmentSelection.value !== null && !exists(environmentSelection.value)) {
      environmentSelection.value = null
    }
    if (environmentSelection.value === null) {
      const draftEnv = draft.value.http.environmentId
      if (draftEnv !== null && exists(draftEnv)) {
        environmentSelection.value = draftEnv
      }
    }
  }

  async function loadVariables(environmentId: string | null = environmentSelection.value): Promise<void> {
    variablesLoading.value = true
    try {
      const data = await workspaceApi.getVariables(environmentId)
      const prevGlobal = JSON.stringify(globalVariables.value)
      const prevEnv = environmentId ? JSON.stringify(variablesByEnv.value[environmentId] ?? []) : ''
      globalVariables.value = data.global
      if (environmentId) {
        variablesByEnv.value = { ...variablesByEnv.value, [environmentId]: data.environment }
      }
      const changedGlobal = JSON.stringify(data.global) !== prevGlobal
      const changedEnv =
        environmentId !== null &&
        environmentId === environmentSelection.value &&
        JSON.stringify(data.environment) !== prevEnv
      if (changedGlobal || changedEnv) {
        variablesRevision.value += 1
        if (previewMode.value === 'current' && preview.value) {
          // 变量变了：旧预览失效（保留数据以显示 stale，发送前必须重新预览）。
          previewVariablesRevision.value = -1
        }
      }
    } catch (error) {
      setNoticeError(error)
    } finally {
      variablesLoading.value = false
    }
  }

  /** 切换当前环境：旧预览立即失效；退出「当时值」回放；发送前必须重新预览。 */
  async function selectEnvironment(id: string | null): Promise<void> {
    const next = id && environments.value.some((item) => item.id === id) ? id : null
    if (next === environmentSelection.value && draft.value.http.environmentId === next) {
      await loadVariables(next)
      return
    }
    environmentSelection.value = next
    draft.value = cloneDraft({
      ...draft.value,
      http: { ...draft.value.http, environmentId: next },
    })
    replaySnapshot.value = null
    clearPreview()
    previewSeq += 1
    previewMode.value = 'current'
    variablesRevision.value += 1
    await loadVariables(next)
  }

  /** 环境弹窗用：读取任意环境（或仅全局）的变量，写入缓存。 */
  async function loadVariablesFor(environmentId: string | null): Promise<void> {
    await loadVariables(environmentId)
  }

  async function createEnvironment(name: string): Promise<Environment> {
    const trimmed = name.trim()
    if (!trimmed) throw new Error('EMPTY_NAME')
    const data = await workspaceApi.createEnvironment(trimmed)
    environments.value = [...environments.value, data.environment]
    return data.environment
  }

  async function renameEnvironment(id: string, name: string, version?: number): Promise<Environment> {
    const trimmed = name.trim()
    if (!trimmed) throw new Error('EMPTY_NAME')
    const data = await workspaceApi.updateEnvironment(
      id,
      version === undefined ? { name: trimmed } : { name: trimmed, version },
    )
    environments.value = environments.value.map((item) =>
      item.id === id ? data.environment : item,
    )
    return data.environment
  }

  async function deleteEnvironment(id: string, force = false): Promise<number> {
    const resultData = await workspaceApi.deleteEnvironment(id, force)
    environments.value = environments.value.filter((item) => item.id !== id)
    const nextCache = { ...variablesByEnv.value }
    delete nextCache[id]
    variablesByEnv.value = nextCache
    if (environmentSelection.value === id) {
      await selectEnvironment(null)
    }
    if (currentSaved.value?.id) {
      // 被删除环境引用过的接口可能被后端重置 environmentId；刷新列表避免陈旧。
      void loadSaved()
    }
    variablesRevision.value += 1
    if (previewMode.value === 'current' && preview.value) previewVariablesRevision.value = -1
    return resultData.affectedRequests ?? 0
  }

  /** 保存某作用域的全部变量（事务替换）；成功后刷新缓存并使预览失效。 */
  async function saveVariables(
    scope: 'global' | 'environment',
    environmentId: string | null,
    inputs: VariableInput[],
  ): Promise<VariableRow[]> {
    if (scope === 'environment' && !environmentId) throw new Error('ENVIRONMENT_REQUIRED')
    const payload = {
      scope,
      environmentId: scope === 'environment' ? environmentId : undefined,
      variables: inputs.map((item) => ({
        ...(item.id ? { id: item.id } : {}),
        name: item.name.trim(),
        value: item.value,
        type: item.type ?? 'string',
      })),
    }
    const data = await workspaceApi.saveVariables(payload)
    const list = data.variables ?? (scope === 'global' ? data.global : data.environment) ?? []
    if (scope === 'global') {
      globalVariables.value = data.global ?? list
    } else if (environmentId) {
      variablesByEnv.value = {
        ...variablesByEnv.value,
        [environmentId]: data.environment ?? list,
      }
    }
    // 重新读取一次全局变量，确保其它环境编辑后本页同步。
    try {
      const fresh = await workspaceApi.getVariables(
        scope === 'environment' && environmentId ? environmentId : environmentSelection.value,
      )
      globalVariables.value = fresh.global
      if (scope === 'environment' && environmentId) {
        variablesByEnv.value = { ...variablesByEnv.value, [environmentId]: fresh.environment }
      }
    } catch {
      // 保存已经成功；刷新失败不推翻结果，下次进入环境弹窗会重新读取。
    }
    const affectsCurrent =
      scope === 'global' ||
      (environmentId !== null && environmentId === environmentSelection.value)
    if (affectsCurrent) {
      variablesRevision.value += 1
      if (previewMode.value === 'current' && preview.value) previewVariablesRevision.value = -1
    }
    return list
  }

  /* ============================================================
   * 草稿载入 / 新建 / 保存
   * ============================================================ */

  function setReplaceGuard(
    guard: ((action: () => void | Promise<void>) => Promise<boolean>) | null,
  ): void {
    replaceGuard.value = guard
  }

  /** 有未保存修改时交给 ApiWorkspace 弹出「取消 / 丢弃 / 保存并继续」。 */
  async function guarded(action: () => void | Promise<void>): Promise<boolean> {
    if (!dirty.value || !replaceGuard.value) {
      await action()
      return true
    }
    // 守卫只负责询问用户是否继续；选择继续后由这里执行替换动作。
    const proceed = await replaceGuard.value(action)
    if (proceed) await action()
    return proceed
  }

  /**
   * 退出「按当时值」回放，改用当前选择的环境重新计算（不发送）。
   * 当前没有选择环境时显式回退到「仅全局变量」，避免静默沿用已删除环境。
   */
  function useCurrentEnvironment(): void {
    if (!replaySnapshot.value) return
    replaySnapshot.value = null
    const nextEnv =
      environmentSelection.value &&
      environments.value.some((item) => item.id === environmentSelection.value)
        ? environmentSelection.value
        : null
    environmentSelection.value = nextEnv
    draft.value = cloneDraft({
      ...draft.value,
      http: { ...draft.value.http, environmentId: nextEnv },
    })
    previewSeq += 1
    clearPreview()
    previewMode.value = 'current'
    variablesRevision.value += 1
    setNotice('info', 'workspace.history.switchedToCurrent')
  }

  function invalidateInFlight(): void {
    sendSeq.value += 1
    sending.value = false
    attemptId.value = null
  }

  /**
   * 载入一份草稿（历史恢复 / 打开接口 / 任务导入 / 新建 / 导入 cURL 共用）。
   * 不发任何网络请求（除按需加载环境变量）；旧预览与在途响应全部作废；真实通知开关强制 false。
   */
  function loadDraft(input: RequestDraft, opts: LoadDraftOptions = {}): void {
    const next = normalizeRequestDraft(input)
    if (opts.source) next.http.source = opts.source
    invalidateInFlight()
    curlSeq += 1
    previewSeq += 1
    // 换草稿时关闭详情抽屉，并让仍在途的详情响应作废（不能写回视图）。
    historyDetailSeq += 1
    historyDetailId.value = null
    historyDetail.value = null
    historyDetailError.value = ''
    historyDetailLoading.value = false

    replaySnapshot.value = opts.snapshot ?? null
    const envId = next.http.environmentId
    const envExists = envId !== null && environments.value.some((item) => item.id === envId)
    environmentSelection.value = envExists ? envId : null
    draft.value = next
    baseline.value = draftFingerprint(next)
    currentSaved.value = opts.saved ?? null
    openedHistory.value = opts.history ?? null
    currentSource.value = opts.source ?? next.http.source
    taskOrigin.value = opts.task ?? null
    taskWarnings.value = opts.taskWarnings ?? []
    sendNotify.value = false
    clearPreview()
    clearResult()
    curl.value = {
      text: next.http.rawCurl ?? '',
      params: [],
      warnings: [],
      errors: [],
      parsing: false,
      unapplied: false,
    }
    clearNotice()
    if (environmentSelection.value) {
      void loadVariables(environmentSelection.value)
    }
  }

  /** 新建空白草稿（保留当前选择的环境作为新请求的默认环境）。 */
  function resetDraft(): void {
    const next = createEmptyDraft('manual')
    next.http.environmentId = environmentSelection.value
    loadDraft(next, { source: 'manual' })
  }

  async function requestNewDraft(): Promise<boolean> {
    return await guarded(async () => resetDraft())
  }

  function ensureDraftEnvironment(): void {
    if (replaySnapshot.value) return
    if (environmentSelection.value !== null) {
      if (draft.value.http.environmentId === environmentSelection.value) return
      draft.value = cloneDraft({
        ...draft.value,
        http: { ...draft.value.http, environmentId: environmentSelection.value },
      })
      return
    }
    // 当前选择为空：若草稿引用的环境实际存在（例如环境列表晚于草稿加载），自动对齐；
    // 若确实是被删除的环境，则保持原值，由预览 / 发送前的缺失环境校验明确拦截。
    const draftEnv = draft.value.http.environmentId
    if (draftEnv && environments.value.some((item) => item.id === draftEnv)) {
      environmentSelection.value = draftEnv
    }
  }

  /* ---------------- 接口库 / 历史保存 ---------------- */

  /**
   * 保存成功后的上下文切换：接口库条目成为当前归属。
   * 退出历史回放 / 任务导入上下文（否则后续发送仍带旧 taskId、旧变量快照与旧来源）。
   * `savedDraft` 是真正提交给服务端的草稿快照：若保存期间草稿又被修改，则保留 dirty，
   * 不把新修改误标为已保存。
   */
  function markSaved(item: SavedRequest, savedDraft?: RequestDraft): void {
    const summary: SavedRequestSummary = {
      id: item.id,
      collectionId: item.collectionId,
      name: item.name,
      notes: item.notes,
      method: item.method,
      url: item.url,
      version: item.version,
      createdAt: item.createdAt,
      updatedAt: item.updatedAt,
    }
    currentSaved.value = summary
    // 保存为新接口 / 更新当前接口后：不再属于历史回放或任务导入，也不沿用旧变量快照。
    openedHistory.value = null
    taskOrigin.value = null
    taskWarnings.value = []
    replaySnapshot.value = null
    currentSource.value = 'saved'
    sendNotify.value = false
    const snapshotDraft = savedDraft ?? draft.value
    if (draftFingerprint(draft.value) === draftFingerprint(snapshotDraft)) {
      draft.value = cloneDraft({
        ...draft.value,
        http: { ...draft.value.http, source: 'saved' },
      })
      baseline.value = draftFingerprint(draft.value)
    } else {
      baseline.value = draftFingerprint(snapshotDraft)
    }
    savedRequests.value = [
      summary,
      ...savedRequests.value.filter((saved) => saved.id !== summary.id),
    ]
  }

  async function createSaved(meta: {
    name: string
    notes?: string
    collectionId?: string | null
  }): Promise<SavedRequest> {
    const name = meta.name.trim()
    if (!name) throw new Error('EMPTY_NAME')
    savingRequest.value = true
    try {
      const savedDraft = cloneDraft(draft.value)
      const data = await workspaceApi.createSavedRequest({
        name,
        notes: meta.notes ?? '',
        collectionId: meta.collectionId ?? null,
        draft: savedDraft,
      })
      markSaved(data.item, savedDraft)
      savedConflict.value = null
      void loadCollections()
      setNotice('success', 'workspace.savedCreated', { name })
      return data.item
    } finally {
      savingRequest.value = false
    }
  }

  /** 更新当前已保存接口（名称/备注/分组可选）；版本冲突写入 savedConflict 并抛出。 */
  async function saveCurrent(meta?: {
    name?: string
    notes?: string
    collectionId?: string | null
  }): Promise<SavedRequest> {
    const current = currentSaved.value
    if (!current) {
      throw new Error('NO_SAVED_REQUEST')
    }
    const name = (meta?.name ?? current.name).trim()
    if (!name) throw new Error('EMPTY_NAME')
    savingRequest.value = true
    try {
      const savedDraft = cloneDraft(draft.value)
      const data = await workspaceApi.updateSavedRequest(current.id, {
        name,
        notes: meta?.notes ?? current.notes,
        collectionId: meta?.collectionId === undefined ? current.collectionId : meta.collectionId,
        draft: savedDraft,
        version: current.version,
      })
      markSaved(data.item, savedDraft)
      savedConflict.value = null
      void loadCollections()
      setNotice('success', 'workspace.savedUpdated', { name })
      return data.item
    } catch (error) {
      if (isVersionConflict(error)) {
        savedConflict.value = {
          kind: 'draft',
          id: current.id,
          name: current.name,
          message: errorMessage(error),
        }
      }
      throw error
    } finally {
      savingRequest.value = false
    }
  }

  /** 另存为 / 复制当前草稿为新接口。 */
  async function saveCurrentAsNew(meta: {
    name: string
    notes?: string
    collectionId?: string | null
  }): Promise<SavedRequest> {
    // createSaved → markSaved 已按「保存时的草稿快照」处理 baseline 与回放上下文。
    return await createSaved(meta)
  }

  /** 保存历史详情中的草稿为新的接口，不改当前编辑器。 */
  async function saveHistoryAsNew(
    historyId: string,
    meta: { name: string; notes?: string; collectionId?: string | null },
  ): Promise<SavedRequest> {
    const detail = await ensureHistoryDetail(historyId)
    if (!detail?.draft) throw new Error('NO_HISTORY_DRAFT')
    const name = meta.name.trim()
    if (!name) throw new Error('EMPTY_NAME')
    const data = await workspaceApi.createSavedRequest({
      name,
      notes: meta.notes ?? '',
      collectionId: meta.collectionId ?? null,
      draft: cloneDraft(detail.draft),
    })
    savedRequests.value = [
      {
        id: data.item.id,
        collectionId: data.item.collectionId,
        name: data.item.name,
        notes: data.item.notes,
        method: data.item.method,
        url: data.item.url,
        version: data.item.version,
        createdAt: data.item.createdAt,
        updatedAt: data.item.updatedAt,
      },
      ...savedRequests.value.filter((item) => item.id !== data.item.id),
    ]
    void loadCollections()
    setNotice('success', 'workspace.savedCreated', { name })
    return data.item
  }

  /* ============================================================
   * 接口库：列表 / 打开 / 分组 / 元信息 / 删除 / 冲突
   * ============================================================ */

  async function loadCollections(): Promise<void> {
    collectionsLoading.value = true
    try {
      const data = await workspaceApi.listCollections()
      collections.value = data.collections
    } catch (error) {
      setNoticeError(error)
    } finally {
      collectionsLoading.value = false
    }
  }

  async function loadSaved(): Promise<void> {
    const seq = ++savedSeq
    savedLoading.value = true
    savedError.value = ''
    try {
      const data = await workspaceApi.listSavedRequests({
        q: savedFilter.value.q.trim() || undefined,
        collectionId: savedFilter.value.collectionId || undefined,
      })
      if (seq !== savedSeq) return
      savedRequests.value = data.items
      savedLoaded.value = true
    } catch (error) {
      if (seq !== savedSeq) return
      savedError.value = errorMessage(error)
    } finally {
      if (seq === savedSeq) savedLoading.value = false
    }
  }

  async function setSavedQuery(q: string): Promise<void> {
    savedFilter.value = { ...savedFilter.value, q }
    await loadSaved()
  }

  async function setSavedCollection(collectionId: string | null): Promise<void> {
    savedFilter.value = { ...savedFilter.value, collectionId }
    await loadSaved()
  }

  /** 打开已保存接口：载入模板草稿；保留禁用项 / 变量 / 环境引用；强制关闭真实通知。 */
  async function openSaved(id: string): Promise<SavedRequest | null> {
    try {
      const data = await workspaceApi.getSavedRequest(id)
      const item = data.item
      const draft = cloneDraft(item.draft)
      draft.http.source = 'saved'
      loadDraft(draft, {
        source: 'saved',
        name: item.name,
        saved: {
          id: item.id,
          collectionId: item.collectionId,
          name: item.name,
          notes: item.notes,
          method: item.method,
          url: item.url,
          version: item.version,
          createdAt: item.createdAt,
          updatedAt: item.updatedAt,
        },
      })
      currentSaved.value = {
        id: item.id,
        collectionId: item.collectionId,
        name: item.name,
        notes: item.notes,
        method: item.method,
        url: item.url,
        version: item.version,
        createdAt: item.createdAt,
        updatedAt: item.updatedAt,
      }
      baseline.value = draftFingerprint(draft)
      return item
    } catch (error) {
      setNoticeError(error)
      return null
    }
  }

  async function requestOpenSaved(id: string): Promise<boolean> {
    return await guarded(async () => {
      await openSaved(id)
    })
  }

  async function createCollection(name: string): Promise<Collection> {
    const trimmed = name.trim()
    if (!trimmed) throw new Error('EMPTY_NAME')
    const data = await workspaceApi.createCollection(trimmed)
    collections.value = [...collections.value, data.collection]
    return data.collection
  }

  async function renameCollection(id: string, name: string): Promise<Collection> {
    const trimmed = name.trim()
    if (!trimmed) throw new Error('EMPTY_NAME')
    const data = await workspaceApi.updateCollection(id, { name: trimmed })
    collections.value = collections.value.map((item) =>
      item.id === id ? data.collection : item,
    )
    return data.collection
  }

  /** 上移 / 下移（交换 sortOrder 后重新读取；首版单层分组）。 */
  async function moveCollection(id: string, direction: -1 | 1): Promise<void> {
    const sorted = [...collections.value].sort(
      (a, b) => a.sortOrder - b.sortOrder || a.createdAt - b.createdAt,
    )
    const index = sorted.findIndex((item) => item.id === id)
    const swapIndex = index + direction
    if (index === -1 || swapIndex < 0 || swapIndex >= sorted.length) return
    const first = sorted[index]
    const second = sorted[swapIndex]
    // 以两者较小的 sortOrder 为基准互换；相等时（初始数据常见）也能真正换位。
    const base = Math.min(first.sortOrder, second.sortOrder)
    const firstOrder = direction === -1 ? base : base + 1
    const secondOrder = direction === -1 ? base + 1 : base
    await workspaceApi.updateCollection(first.id, { sortOrder: firstOrder })
    await workspaceApi.updateCollection(second.id, { sortOrder: secondOrder })
    await loadCollections()
  }

  async function deleteCollection(id: string): Promise<number> {
    const data = await workspaceApi.deleteCollection(id)
    collections.value = collections.value.filter((item) => item.id !== id)
    if (savedFilter.value.collectionId === id) {
      savedFilter.value = { ...savedFilter.value, collectionId: null }
    }
    if (currentSaved.value?.collectionId === id) {
      currentSaved.value = { ...currentSaved.value, collectionId: null }
    }
    void loadSaved()
    return data.movedRequests
  }

  /** 更新已保存接口的元信息（名称 / 备注 / 移动分组）；冲突时写 savedConflict 并抛出。 */
  async function updateSavedMeta(
    id: string,
    patch: { name?: string; notes?: string; collectionId?: string | null },
  ): Promise<SavedRequest> {
    let summary =
      savedRequests.value.find((item) => item.id === id) ??
      (currentSaved.value?.id === id ? currentSaved.value : null)
    if (!summary) {
      const latest = await workspaceApi.getSavedRequest(id)
      summary = latest.item
    }
    const nextName = patch.name === undefined ? summary.name : patch.name.trim()
    if (!nextName) throw new Error('EMPTY_NAME')
    try {
      const data = await workspaceApi.updateSavedRequest(id, {
        name: nextName,
        notes: patch.notes === undefined ? summary.notes : patch.notes,
        collectionId:
          patch.collectionId === undefined ? summary.collectionId : patch.collectionId,
        version: summary.version,
      })
      savedRequests.value = savedRequests.value.map((item) =>
        item.id === id
          ? {
              id: data.item.id,
              collectionId: data.item.collectionId,
              name: data.item.name,
              notes: data.item.notes,
              method: data.item.method,
              url: data.item.url,
              version: data.item.version,
              createdAt: data.item.createdAt,
              updatedAt: data.item.updatedAt,
            }
          : item,
      )
      if (currentSaved.value?.id === id) {
        currentSaved.value = {
          id: data.item.id,
          collectionId: data.item.collectionId,
          name: data.item.name,
          notes: data.item.notes,
          method: data.item.method,
          url: data.item.url,
          version: data.item.version,
          createdAt: data.item.createdAt,
          updatedAt: data.item.updatedAt,
        }
      }
      savedConflict.value = null
      if (patch.collectionId !== undefined) void loadCollections()
      return data.item
    } catch (error) {
      if (isVersionConflict(error)) {
        savedConflict.value = {
          kind: 'saved',
          id,
          name: summary.name,
          message: errorMessage(error),
        }
      }
      throw error
    }
  }

  async function duplicateSaved(id: string, newName: string): Promise<SavedRequest> {
    const data = await workspaceApi.getSavedRequest(id)
    const item = data.item
    const created = await workspaceApi.createSavedRequest({
      name: newName.trim() || `${item.name} copy`,
      notes: item.notes,
      collectionId: item.collectionId,
      draft: cloneDraft(item.draft),
    })
    // 复制接口库里的条目不应切换当前正在编辑的草稿 / 已保存关联。
    savedRequests.value = [
      {
        id: created.item.id,
        collectionId: created.item.collectionId,
        name: created.item.name,
        notes: created.item.notes,
        method: created.item.method,
        url: created.item.url,
        version: created.item.version,
        createdAt: created.item.createdAt,
        updatedAt: created.item.updatedAt,
      },
      ...savedRequests.value.filter((saved) => saved.id !== created.item.id),
    ]
    void loadCollections()
    return created.item
  }

  async function deleteSaved(id: string): Promise<void> {
    await workspaceApi.deleteSavedRequest(id)
    const wasCurrent = currentSaved.value?.id === id
    savedRequests.value = savedRequests.value.filter((item) => item.id !== id)
    if (wasCurrent) {
      currentSaved.value = null
      // 删除后当前草稿成为未保存草稿：标记 dirty，提醒保存。
      baseline.value = ''
    }
    if (savedConflict.value?.id === id) savedConflict.value = null
    void loadCollections()
    setNotice('success', 'workspace.savedDeleted')
  }

  function dismissSavedConflict(): void {
    savedConflict.value = null
  }

  /**
   * 版本冲突后的「刷新」：
   * - replaceDraft=true：当前草稿保存冲突 → 放弃本地修改，载入服务器最新版本；
   * - replaceDraft=false：元信息修改冲突 → 只刷新已保存接口摘要，保留当前草稿内容。
   */
  async function refreshSavedAfterConflict(replaceDraft: boolean): Promise<boolean> {
    const conflict = savedConflict.value
    if (!conflict?.id) return false
    try {
      if (replaceDraft) {
        const item = await openSaved(conflict.id)
        savedConflict.value = null
        await loadSaved()
        await loadCollections()
        return item !== null
      }
      const data = await workspaceApi.getSavedRequest(conflict.id)
      const item = data.item
      const summary: SavedRequestSummary = {
        id: item.id,
        collectionId: item.collectionId,
        name: item.name,
        notes: item.notes,
        method: item.method,
        url: item.url,
        version: item.version,
        createdAt: item.createdAt,
        updatedAt: item.updatedAt,
      }
      if (currentSaved.value?.id === item.id) currentSaved.value = summary
      savedRequests.value = savedRequests.value.map((saved) =>
        saved.id === item.id ? summary : saved,
      )
      savedConflict.value = null
      await loadSaved()
      await loadCollections()
      setNotice('success', 'workspace.savedRefreshed')
      return true
    } catch (error) {
      setNoticeError(error)
      return false
    }
  }

  /* ============================================================
   * 预览
   * ============================================================ */

  async function refreshPreview(
    options: { mode?: 'current' | 'snapshot'; snapshot?: VariableSnapshot | null } = {},
  ): Promise<PreviewResponse | null> {
    if (curlBlocked.value) {
      setNotice('warning', 'workspace.curlApplyFirst')
      return null
    }
    const mode = options.mode ?? (replaySnapshot.value ? 'snapshot' : 'current')
    const snapshot = mode === 'snapshot' ? options.snapshot ?? replaySnapshot.value : null
    if (mode === 'snapshot' && !snapshot) {
      setNotice('error', 'workspace.historyNoSnapshot')
      return null
    }
    if (mode === 'current') ensureDraftEnvironment()
    if (mode === 'current') {
      const envId = draft.value.http.environmentId
      if (
        envId &&
        environmentsLoaded.value &&
        !environments.value.some((item) => item.id === envId)
      ) {
        clearPreview()
        setNotice('error', 'workspace.environment.missingBlock', { id: envId })
        return null
      }
    }
    const draftSnapshot = cloneDraft(draft.value)
    const seq = ++previewSeq
    previewLoading.value = true
    previewError.value = ''
    try {
      const response = await workspaceApi.previewDraft({
        draft: draftSnapshot,
        variableMode: mode,
        ...(mode === 'snapshot' && snapshot ? { variableSnapshot: snapshot } : {}),
      })
      if (seq !== previewSeq) return response
      preview.value = response
      previewFingerprint.value = draftFingerprint(draftSnapshot)
      previewMode.value = mode
      previewVariablesRevision.value = variablesRevision.value
      previewError.value = ''
      return response
    } catch (error) {
      if (seq === previewSeq) {
        clearPreview()
        previewError.value = errorMessage(error)
        setNoticeError(error)
      }
      return null
    } finally {
      if (seq === previewSeq) previewLoading.value = false
    }
  }

  /** 若当前预览有效且 ok 直接复用；否则重新预览。发送前也走这条路径。 */
  async function ensurePreview(): Promise<PreviewResponse | null> {
    if (preview.value && !previewStale.value) return preview.value
    return await refreshPreview()
  }

  /** 工具栏「刷新预览」：强制重新预览当前草稿。 */
  async function runPreview(): Promise<PreviewResponse | null> {
    const response = await refreshPreview()
    if (!response) return null
    if (!response.ok) {
      setNotice('error', 'workspace.previewFailed', { count: response.errors.length })
    } else if (response.warnings.length > 0) {
      setNotice('warning', 'workspace.previewWarnings', { count: response.warnings.length })
    } else {
      setNotice('success', 'workspace.previewOk')
    }
    return response
  }

  /* ============================================================
   * cURL 视图
   * ============================================================ */

  function setCurlText(text: string): void {
    curl.value = {
      ...curl.value,
      text,
      // 与已生效原文不一致即「未应用」：用于显示「还原」按钮并阻止误发。
      unapplied: text !== (draft.value.http.rawCurl ?? ''),
    }
  }

  /** 切到 cURL 视图时同步原文；从 cURL 切回表格前要求先应用或还原。 */
  function setEditorMode(mode: 'params' | 'curl'): boolean {
    if (mode === 'curl') {
      const text = draft.value.http.rawCurl ?? ''
      curl.value = { ...curl.value, text }
      draft.value = cloneDraft({ ...draft.value, http: { ...draft.value.http, editorMode: 'curl' } })
      return true
    }
    if (draft.value.http.editorMode === 'curl' && curlBlocked.value) {
      setNotice('warning', 'workspace.curlApplyFirst')
      return false
    }
    curl.value = { ...curl.value, errors: [], params: [], warnings: [] }
    draft.value = cloneDraft({ ...draft.value, http: { ...draft.value.http, editorMode: 'params' } })
    return true
  }

  /** 还原 cURL 文本为上次成功应用的原文（清除错误、解除发送阻止）。 */
  function resetCurlText(): void {
    curlSeq += 1
    const text = draft.value.http.rawCurl ?? ''
    curl.value = {
      text,
      params: [],
      warnings: [],
      errors: [],
      parsing: false,
      unapplied: false,
    }
  }

  /** 应用 cURL 原文：成功才替换主请求草稿；失败保留输入与上次可用草稿并阻止发送。 */
  async function applyCurl(text?: string): Promise<boolean> {
    const source = text ?? curl.value.text
    curlSeq += 1
    const seq = curlSeq
    curl.value = { ...curl.value, text: source, parsing: true, errors: [] }
    try {
      const parsed = await workspaceApi.parseCurl(source)
      if (seq !== curlSeq) return false
      if (parsed.errors.length > 0) {
        curl.value = {
          ...curl.value,
          params: parsed.params,
          warnings: parsed.warnings,
          errors: parsed.errors,
          parsing: false,
        }
        // 保持 draft 不变（上次可用草稿）；发送被 curlBlocked 阻止。
        setNotice('error', 'workspace.curlParseFailed', { count: parsed.errors.length })
        return false
      }
      const parsedHttp = cloneDraft(parsed.draft.http)
      parsedHttp.source = 'curl'
      parsedHttp.rawCurl = source
      parsedHttp.editorMode = 'curl'
      parsedHttp.environmentId = environmentSelection.value
      parsedHttp.variables = cloneDraft(draft.value.http.variables)
      draft.value = cloneDraft({
        ...draft.value,
        http: parsedHttp,
      })
      curl.value = {
        text: source,
        params: parsed.params,
        warnings: parsed.warnings,
        errors: [],
        parsing: false,
        unapplied: false,
      }
      previewSeq += 1
      clearPreview()
      clearResult()
      setNotice(
        parsed.warnings.length > 0 ? 'warning' : 'success',
        parsed.warnings.length > 0 ? 'workspace.curlAppliedWarnings' : 'workspace.curlApplied',
        { count: parsed.warnings.length },
      )
      return true
    } catch (error) {
      if (seq !== curlSeq) return false
      curl.value = {
        ...curl.value,
        parsing: false,
        errors: [
          {
            code: 'PARSE_FAILED',
            field: 'curl',
            message: errorMessage(error),
            hint: errorHint(error) || null,
          },
        ],
      }
      setNoticeError(error)
      return false
    }
  }

  /** cURL 导入弹窗：只解析，不改当前草稿。 */
  async function parseCurlSource(text: string): Promise<ReturnType<typeof workspaceApi.parseCurl> extends Promise<infer T> ? T : never> {
    return await workspaceApi.parseCurl(text)
  }

  /** cURL 导入弹窗确认：以解析结果替换整个草稿并停在 cURL 视图。 */
  function applyImportedCurl(text: string, parsed: Awaited<ReturnType<typeof workspaceApi.parseCurl>>): void {
    const next = normalizeRequestDraft(parsed.draft)
    next.http.source = 'curl'
    next.http.rawCurl = text
    next.http.editorMode = 'curl'
    next.http.environmentId = environmentSelection.value
    next.notifyEnabled = false
    next.precheckEnabled = false
    loadDraft(next, { source: 'curl' })
    curl.value = {
      text,
      params: parsed.params,
      warnings: parsed.warnings,
      errors: [],
      parsing: false,
      unapplied: false,
    }
  }

  /* ============================================================
   * 发送
   * ============================================================ */

  async function send(): Promise<boolean> {
    if (sending.value) return false
    if (curlBlocked.value) {
      setNotice('warning', 'workspace.curlApplyFirst')
      return false
    }

    // 发送上下文在加锁前同步确定；已保存接口优先（保存成功后不再沿用历史回放上下文）。
    const savedNow = currentSaved.value
    const historyNow = savedNow ? null : openedHistory.value
    const mode: 'current' | 'snapshot' = savedNow
      ? 'current'
      : replaySnapshot.value
        ? 'snapshot'
        : 'current'
    const snapshot = mode === 'snapshot' ? replaySnapshot.value : null
    if (mode === 'current') ensureDraftEnvironment()
    if (mode === 'current') {
      const envId = draft.value.http.environmentId
      if (
        envId &&
        environmentsLoaded.value &&
        !environments.value.some((item) => item.id === envId)
      ) {
        clearPreview()
        setNotice('error', 'workspace.environment.missingBlock', { id: envId })
        return false
      }
    }
    const draftSnapshot = cloneDraft(draft.value)
    const draftKey = draftFingerprint(draftSnapshot)
    const variablesRevAtLock = variablesRevision.value

    // 先占锁再进入任何 await：连点第二次直接返回；预览期间切草稿 / 恢复历史 / 关闭重开等
    // 动作会让本次发送失效（seq 递增或草稿指纹变化），绝不把旧快照发出去。
    // 所有 finally 都按 seq 释放，旧发送不会清掉新发送的锁。
    const seq = ++sendSeq.value
    sending.value = true
    attemptId.value = null

    try {
      // 发送前确认预览：只有「当前草稿的、未过期的、ok 的」预览才可复用。
      let previewForSend: PreviewResponse | null = null
      if (
        preview.value &&
        !previewStale.value &&
        previewFingerprint.value === draftKey &&
        (mode !== 'snapshot' || previewMode.value === 'snapshot') &&
        (mode !== 'current' || previewVariablesRevision.value === variablesRevision.value)
      ) {
        previewForSend = preview.value
      } else {
        previewForSend = await refreshPreview({ mode, snapshot })
      }

      // 预览返回后复核：预览期间草稿 / 回放上下文 / 环境变量 / 当前打开动作任一变化，
      // 都中止本次发送（不会退回发送旧快照，也不会覆盖新草稿的预览状态）。
      if (seq !== sendSeq.value) return false
      if (draftFingerprint(draft.value) !== draftKey) return false
      const modeNow: 'current' | 'snapshot' = currentSaved.value
        ? 'current'
        : replaySnapshot.value
          ? 'snapshot'
          : 'current'
      if (modeNow !== mode) return false
      if (mode === 'snapshot' && replaySnapshot.value !== snapshot) return false
      if (mode === 'current' && variablesRevision.value !== variablesRevAtLock) return false
      if (mode === 'current' && environmentsLoaded.value) {
        const envId = draft.value.http.environmentId
        if (envId && !environments.value.some((item) => item.id === envId)) {
          clearPreview()
          setNotice('error', 'workspace.environment.missingBlock', { id: envId })
          return false
        }
      }
      if (!previewForSend) return false
      if (!previewForSend.ok || !previewForSend.main) {
        setNotice('error', 'workspace.previewFailed', { count: previewForSend.errors.length })
        return false
      }

      const attempt = newAttemptId()
      attemptId.value = attempt
      resultError.value = ''
      result.value = null
      resultPreview.value = null
      resultDraft.value = null
      resultAttemptId.value = null
      resultVariablesRevision.value = -1

      const payload: RunDraftPayload = {
        mode: 'draft',
        draft: draftSnapshot,
        attemptId: attempt,
        source: savedNow ? 'saved' : currentSource.value,
        name: savedNow?.name ?? historyNow?.name ?? '',
        taskId: historyNow?.taskId ?? null,
        savedRequestId: savedNow?.id ?? null,
        variableMode: mode,
        sendNotify: sendNotify.value && draftSnapshot.notifyEnabled,
      }
      if (mode === 'snapshot' && snapshot) payload.variableSnapshot = snapshot

      const response = await workspaceApi.runDraft(payload)
      if (seq !== sendSeq.value) return false
      result.value = response
      resultPreview.value = previewForSend
      resultDraft.value = draftSnapshot
      resultAttemptId.value = attempt
      resultVariablesRevision.value = variablesRevision.value
      if (!response.historySaved && response.historyError) {
        setNotice('warning', 'workspace.historySaveFailed', { error: response.historyError })
      } else if (response.duplicate) {
        setNotice('info', 'workspace.duplicateAttempt')
      }
      // 新记录落库后刷新历史列表第一页（静默，不阻塞结果展示）。
      void loadHistory({ reset: true })
      return true
    } catch (error) {
      if (seq !== sendSeq.value) return false
      resultError.value = errorMessage(error)
      if (isAttemptInProgress(error)) {
        setNotice('warning', 'workspace.attemptInProgress')
      } else if (isAttemptInterrupted(error)) {
        setNotice('warning', 'workspace.attemptInterrupted')
      } else {
        setNoticeError(error)
      }
      return false
    } finally {
      if (seq === sendSeq.value) sending.value = false
    }
  }

  /* ============================================================
   * 历史
   * ============================================================ */

  function historyQuery(page: number) {
    const filters = historyFilters.value
    return {
      page,
      pageSize: historyPageSize.value,
      q: filters.q.trim() || undefined,
      pinned: filters.pinnedOnly || undefined,
      status: filters.status || undefined,
      source: filters.source || undefined,
      method: filters.method || undefined,
      sort: filters.sort,
    }
  }

  async function loadHistory(options: { reset?: boolean; append?: boolean } = {}): Promise<void> {
    const append = options.append === true
    const nextPage = append ? historyPage.value + 1 : 1
    const seq = ++historySeq
    historyLoading.value = true
    historyError.value = ''
    try {
      const data = await workspaceApi.listHistory(historyQuery(nextPage))
      if (seq !== historySeq) return
      if (append) {
        const seen = new Set(historyItems.value.map((item) => item.id))
        historyItems.value = [
          ...historyItems.value,
          ...data.items.filter((item) => !seen.has(item.id)),
        ]
      } else {
        historyItems.value = data.items
      }
      historyPage.value = data.page || nextPage
      historyPageSize.value = data.pageSize || historyPageSize.value
      historyTotal.value = data.total
      historyHasMore.value = data.hasMore
      historyLoaded.value = true
    } catch (error) {
      if (seq !== historySeq) return
      historyError.value = errorMessage(error)
    } finally {
      if (seq === historySeq) historyLoading.value = false
    }
  }

  async function loadMoreHistory(): Promise<void> {
    if (historyLoading.value || !historyHasMore.value) return
    await loadHistory({ append: true })
  }

  async function setHistoryFilters(patch: Partial<HistoryFilterState>): Promise<void> {
    historyFilters.value = { ...historyFilters.value, ...patch }
    await loadHistory({ reset: true })
  }

  async function setHistoryQuery(q: string): Promise<void> {
    await setHistoryFilters({ q })
  }

  function cacheHistoryDetail(item: HistoryDetail): void {
    historyCache.value = { ...historyCache.value, [item.id]: item }
  }

  async function fetchHistoryDetail(id: string, force = false): Promise<HistoryDetail | null> {
    if (!force && historyCache.value[id]) return historyCache.value[id]
    // 记录视图代际：只有「当前打开的仍是这条记录」且期间没有新的打开 / 关闭动作时，
    // 才允许把响应写进 historyDetail；缓存可以始终更新（条目不可变）。
    const viewSeqAtStart = historyDetailSeq
    const isCurrentView = historyDetailId.value === id
    if (isCurrentView) {
      historyDetailLoading.value = true
      historyDetailError.value = ''
    }
    try {
      const data = await workspaceApi.getHistoryDetail(id)
      cacheHistoryDetail(data.item)
      if (historyDetailId.value === id && viewSeqAtStart === historyDetailSeq) {
        historyDetail.value = data.item
        historyDetailError.value = ''
      }
      return data.item
    } catch (error) {
      if (historyDetailId.value === id && viewSeqAtStart === historyDetailSeq) {
        historyDetailError.value = errorMessage(error)
      }
      return null
    } finally {
      if (isCurrentView && viewSeqAtStart === historyDetailSeq) historyDetailLoading.value = false
    }
  }

  async function ensureHistoryDetail(id: string): Promise<HistoryDetail | null> {
    const cached = historyCache.value[id]
    if (cached) return cached
    const fetched = await fetchHistoryDetail(id, true)
    return fetched
  }

  /** 打开详情：只回填抽屉，不改当前草稿、不发任何发送请求。 */
  async function openHistoryDetail(id: string): Promise<HistoryDetail | null> {
    // 每次打开 / 关闭都递增代际：先点 h1 再点 h2、或关闭后迟到的 h1 响应都不能写入视图。
    const mySeq = ++historyDetailSeq
    historyDetailId.value = id
    historyDetail.value = historyCache.value[id] ?? null
    historyDetailError.value = ''
    historyDetailLoading.value = true
    try {
      const data = await workspaceApi.getHistoryDetail(id)
      cacheHistoryDetail(data.item)
      if (mySeq !== historyDetailSeq || historyDetailId.value !== id) return data.item
      historyDetail.value = data.item
      historyDetailError.value = ''
      return data.item
    } catch (error) {
      if (mySeq === historyDetailSeq && historyDetailId.value === id) {
        historyDetailError.value = errorMessage(error)
      }
      return null
    } finally {
      if (mySeq === historyDetailSeq && historyDetailId.value === id) {
        historyDetailLoading.value = false
      }
    }
  }

  function closeHistoryDetail(): void {
    historyDetailSeq += 1
    historyDetailId.value = null
    historyDetail.value = null
    historyDetailError.value = ''
    historyDetailLoading.value = false
  }

  function snapshotReplayAvailable(detail: HistoryDetail | null | undefined): boolean {
    if (!detail?.draft) return false
    const usesVariables = collectDraftVariableNames(detail.draft).length > 0
    if (!usesVariables) return true
    return Boolean(detail.variableSnapshot && detail.variableSnapshot.entries.length > 0)
  }

  /** 把历史详情载入编辑器；mode=snapshot 用当时快照，current 用当前环境重算。不发送。 */
  function applyHistoryDetail(
    detail: HistoryDetail,
    mode: 'snapshot' | 'current',
    currentEnvironmentId: string | null,
  ): boolean {
    if (!detail.draft) return false
    const next = cloneDraft(detail.draft)
    next.http.source = 'history'
    next.notifyEnabled = detail.draft.notifyEnabled
    loadDraft(next, { source: 'history', name: detail.name || undefined, history: detail })
    openedHistory.value = detail
    if (mode === 'snapshot') {
      replaySnapshot.value = detail.variableSnapshot ?? null
    } else {
      replaySnapshot.value = null
      draft.value = cloneDraft({
        ...draft.value,
        http: { ...draft.value.http, environmentId: currentEnvironmentId },
      })
      environmentSelection.value = currentEnvironmentId
    }
    // 恢复 / 重算只是载入一份历史视图：视为该视图的干净基线，用户再改才 dirty。
    baseline.value = draftFingerprint(draft.value)
    sendNotify.value = false
    return true
  }

  /** 恢复历史到编辑器（明确动作；不发送、不预览、不发任何目标请求）。 */
  async function restoreHistory(
    id: string,
    detailOverride?: HistoryDetail | null,
  ): Promise<boolean> {
    // 操作前确认当前详情仍对应这条历史（抽屉已切到别的记录 / 已关闭时不做旧动作）。
    if (historyDetailId.value !== null && historyDetailId.value !== id) return false
    const detail = detailOverride ?? (await ensureHistoryDetail(id))
    if (historyDetailId.value !== null && historyDetailId.value !== id) return false
    if (!detail) {
      setNoticeError(new Error('HISTORY_DETAIL_FAILED'))
      return false
    }
    if (!detail.draft) {
      setNotice('error', 'workspace.historyNoDraft')
      return false
    }
    applyHistoryDetail(detail, 'snapshot', environmentSelection.value)
    setNotice(
      'info',
      replaySnapshot.value ? 'workspace.historyRestoredSnapshot' : 'workspace.historyRestoredCurrent',
    )
    return true
  }

  async function requestRestoreHistory(id: string): Promise<boolean> {
    let restored = false
    await guarded(async () => {
      restored = await restoreHistory(id)
    })
    return restored
  }

  /**
   * 历史重跑：
   * - snapshot：用历史当时的变量快照（缺失且草稿确实引用变量时拒绝，绝不静默用当前值）；
   * - current：用工作区当前选择的环境重新计算。
   * 无论哪种都生成新 attemptId；真实通知保持关闭。
   */
  async function replayHistory(id: string, mode: 'snapshot' | 'current'): Promise<boolean> {
    if (sending.value) {
      setNotice('warning', 'workspace.sendingBusy')
      return false
    }
    if (historyDetailId.value !== null && historyDetailId.value !== id) return false
    const currentEnv = environmentSelection.value
    const detail = await ensureHistoryDetail(id)
    if (historyDetailId.value !== null && historyDetailId.value !== id) return false
    if (!detail || !detail.draft) {
      setNotice('error', detail ? 'workspace.historyNoDraft' : 'workspace.historyDetailFailed')
      return false
    }
    if (mode === 'snapshot' && !snapshotReplayAvailable(detail)) {
      setNotice('error', 'workspace.historyNoSnapshot')
      return false
    }
    if (!applyHistoryDetail(detail, mode, currentEnv)) {
      setNotice('error', 'workspace.historyNoDraft')
      return false
    }
    return await send()
  }

  async function requestReplayHistory(id: string, mode: 'snapshot' | 'current'): Promise<boolean> {
    let sent = false
    await guarded(async () => {
      sent = await replayHistory(id, mode)
    })
    return sent
  }

  async function togglePin(item: HistorySummary): Promise<boolean> {
    const nextPinned = item.pinnedAt === null
    try {
      const data = await workspaceApi.pinHistory(item.id, nextPinned)
      const updated = data.item
      const apply = (current: HistorySummary): HistorySummary =>
        current.id === item.id ? { ...current, ...updated } : current
      historyItems.value = historyItems.value
        .map(apply)
        .filter((entry) => !(historyFilters.value.pinnedOnly && entry.pinnedAt === null))
        .sort(compareHistory)
      historyDetail.value = historyDetail.value ? apply(historyDetail.value) as HistoryDetail : null
      if (openedHistory.value?.id === item.id) {
        openedHistory.value = { ...openedHistory.value, pinnedAt: updated.pinnedAt }
      }
      const cached = historyCache.value[item.id]
      if (cached) historyCache.value = { ...historyCache.value, [item.id]: { ...cached, ...updated } }
      if (historyFilters.value.pinnedOnly && !nextPinned) {
        historyTotal.value = Math.max(0, historyTotal.value - 1)
      }
      setNotice('success', nextPinned ? 'workspace.historyPinned' : 'workspace.historyUnpinned')
      return true
    } catch (error) {
      setNoticeError(error)
      return false
    }
  }

  /** 删除历史；置顶项未确认时返回 needsConfirm=true（不请求删除）。 */
  async function deleteHistory(
    id: string,
    options: { confirmPinned?: boolean } = {},
  ): Promise<{ ok: boolean; needsConfirm?: boolean }> {
    const item = historyItems.value.find((entry) => entry.id === id)
    const pinned = item ? item.pinnedAt !== null : false
    try {
      await workspaceApi.deleteHistory(id, options.confirmPinned === true)
    } catch (error) {
      if (isPinnedConfirmRequired(error) && !options.confirmPinned) {
        return { ok: false, needsConfirm: true }
      }
      setNoticeError(error)
      return { ok: false }
    }
    historyItems.value = historyItems.value.filter((entry) => entry.id !== id)
    historyTotal.value = Math.max(0, historyTotal.value - (pinned ? 1 : 1))
    if (historyDetailId.value === id) {
      closeHistoryDetail()
      historyDetail.value = null
    }
    if (openedHistory.value?.id === id) openedHistory.value = null
    const cache = { ...historyCache.value }
    delete cache[id]
    historyCache.value = cache
    setNotice('success', 'workspace.historyDeleted')
    // 当前页变短且仍有更多时，自动补一页，避免列表出现空洞。
    if (historyHasMore.value && historyItems.value.length < historyPage.value * historyPageSize.value) {
      const nextPage = Math.max(1, Math.ceil(historyItems.value.length / historyPageSize.value) + 1)
      try {
        const data = await workspaceApi.listHistory(historyQuery(nextPage))
        const seen = new Set(historyItems.value.map((entry) => entry.id))
        historyItems.value = [
          ...historyItems.value,
          ...data.items.filter((entry) => !seen.has(entry.id)),
        ]
        historyPage.value = data.page || nextPage
        historyHasMore.value = data.hasMore
        historyTotal.value = data.total
      } catch {
        // 自动补页失败不影响删除结果；用户可以手动加载更多。
      }
    }
    return { ok: true }
  }

  async function previewCleanup(scope: CleanupScope): Promise<CleanupPreview> {
    return await workspaceApi.previewHistoryCleanup(scope)
  }

  async function runCleanup(scope: CleanupScope): Promise<CleanupResult> {
    const data = await workspaceApi.cleanupHistory(scope)
    if (openedHistory.value?.id && !(openedHistory.value.id in historyCache.value)) {
      openedHistory.value = null
    }
    await loadHistory({ reset: true })
    setNotice('success', 'workspace.cleanupDone', { count: data.deleted })
    return data
  }

  /* ============================================================
   * 任务导入 / 转为任务 / 同步
   * ============================================================ */

  async function loadTasksForImport(): Promise<TaskImportOption[]> {
    tasksImportLoading.value = true
    try {
      const data = await listTasks()
      tasksForImport.value = (data.tasks ?? []).map((task) => ({ id: task.id, name: task.name }))
      return tasksForImport.value
    } catch {
      tasksForImport.value = []
      return []
    } finally {
      tasksImportLoading.value = false
    }
  }

  async function loadTaskDraft(taskId: string): Promise<boolean> {
    try {
      const data = await workspaceApi.getTaskDraft(taskId)
      const next = cloneDraft(data.draft)
      next.http.source = 'task'
      loadDraft(next, {
        source: 'task',
        name: data.task.name || undefined,
        task: { id: data.task.id, name: data.task.name },
        taskWarnings: data.warnings,
      })
      baseline.value = draftFingerprint(next)
      sendNotify.value = false
      setNotice(
        data.warnings.length > 0 ? 'warning' : 'success',
        data.warnings.length > 0 ? 'workspace.taskImportedWarnings' : 'workspace.taskImported',
        { name: data.task.name, count: data.warnings.length },
      )
      return true
    } catch (error) {
      setNoticeError(error)
      return false
    }
  }

  async function requestLoadTaskDraft(taskId: string): Promise<boolean> {
    let loaded = false
    await guarded(async () => {
      loaded = await loadTaskDraft(taskId)
    })
    return loaded
  }

  function resolvedTaskPayload(): ResolvedTaskDraftPayload | null {
    return buildResolvedTaskPayload(
      draft.value,
      preview.value,
      currentSaved.value?.name ?? openedHistory.value?.name ?? taskOrigin.value?.name ?? '',
    )
  }

  /* ============================================================
   * 提取变量
   * ============================================================ */

  function existingVariableNames(scope: 'request' | 'global' | 'environment'): string[] {
    if (scope === 'request') return draft.value.http.variables.map((item) => item.name)
    if (scope === 'global') return globalVariables.value.map((item) => item.name)
    return environmentVariables.value.map((item) => item.name)
  }

  /**
   * 执行「提取为变量」：按所选范围替换字面量为 {{name}}，并写入对应作用域。
   * 全局 / 环境变量通过 API 保存；请求级变量写入草稿。返回替换次数；失败返回 -1。
   */
  async function extractVariable(
    request: ExtractVariableRequest,
    options: ExtractVariableOptions,
  ): Promise<number> {
    const name = options.name.trim()
    if (!name) {
      setNotice('error', 'workspace.variableNameRequired')
      return -1
    }
    if (existingVariableNames(options.scope).includes(name)) {
      // 同名请求级变量允许覆盖；全局 / 环境保持同名唯一，拒绝覆盖。
      if (options.scope !== 'request') {
        setNotice('error', 'workspace.variableNameTaken', { name })
        return -1
      }
    }
    const target: ExtractTarget = {
      literal: request.literal,
      variableName: name,
      scope: options.replaceScope,
      table: request.table,
      rowId: request.rowId,
      rowField: request.rowField,
      path: request.path,
    }
    const extracted = extractLiteralToVariable(draft.value, target)
    if (extracted.count === 0) {
      setNotice('warning', 'workspace.extractNoMatch')
      return 0
    }
    if (options.scope === 'request') {
      draft.value = cloneDraft(upsertDraftVariable(extracted.draft, {
        name,
        value: request.literal,
        type: options.type ?? 'string',
      }))
    } else {
      try {
        const rows =
          options.scope === 'global' ? globalVariables.value : environmentVariables.value
        if (options.scope === 'environment' && !environmentSelection.value) {
          setNotice('error', 'workspace.environmentRequired')
          return -1
        }
        await saveVariables(
          options.scope,
          options.scope === 'environment' ? environmentSelection.value : null,
          [
            ...rows.map((row) => ({
              id: row.id,
              name: row.name,
              value: row.value,
              type: row.type,
            })),
            { name, value: request.literal, type: options.type ?? 'string' },
          ],
        )
        draft.value = cloneDraft(extracted.draft)
      } catch (error) {
        setNoticeError(error)
        return -1
      }
    }
    clearResult()
    setNotice('success', 'workspace.extracted', { name, count: extracted.count })
    return extracted.count
  }

  /* ============================================================
   * 初始化
   * ============================================================ */

  async function ensureInit(): Promise<void> {
    if (initialized.value) return
    if (initPromise) return initPromise
    initPromise = (async () => {
      hydrateFromStorage()
      startPersistence()
      await loadEnvironments()
      validateEnvironmentSelection()
      await Promise.all([
        loadVariables(environmentSelection.value),
        loadCollections(),
        loadSaved(),
        loadHistory({ reset: true }),
        loadTasksForImport(),
      ])
      initialized.value = true
    })()
    try {
      await initPromise
    } finally {
      initPromise = null
    }
  }

  function markInitializedForTest(): void {
    initialized.value = true
  }

  /* ============================================================
   * 返回
   * ============================================================ */

  return {
    // state
    initialized,
    draft,
    baseline,
    currentSource,
    currentSaved,
    openedHistory,
    taskOrigin,
    taskWarnings,
    replaySnapshot,
    sendNotify,
    environmentSelection,
    environments,
    environmentsLoaded,
    variablesByEnv,
    globalVariables,
    environmentVariables,
    variablesLoading,
    variablesRevision,
    preview,
    previewFingerprint,
    previewMode,
    previewVariablesRevision,
    previewLoading,
    previewError,
    curl,
    result,
    resultError,
    resultPreview,
    resultDraft,
    resultAttemptId,
    resultVariablesRevision,
    sending,
    attemptId,
    sendSeq,
    notice,
    historyFilters,
    historyItems,
    historyTotal,
    historyPage,
    historyPageSize,
    historyHasMore,
    historyLoading,
    historyError,
    historyLoaded,
    historyDetail,
    historyDetailId,
    historyDetailLoading,
    historyDetailError,
    historyCache,
    collections,
    collectionsLoading,
    savedRequests,
    savedLoading,
    savedError,
    savedLoaded,
    savedFilter,
    savingRequest,
    savedConflict,
    tasksForImport,
    tasksImportLoading,
    replaceGuard,
    // getters
    draftFingerprintNow,
    dirty,
    currentEnvironment,
    missingEnvironmentId,
    previewStale,
    curlUnapplied,
    curlBlocked,
    canSend,
    resultOutdated,
    isSnapshotReplay,
    willSendNotify,
    historyGroups,
    // notice
    setNotice,
    setNoticeError,
    clearNotice,
    clearResult,
    // init / persistence
    ensureInit,
    hydrateFromStorage,
    startPersistence,
    markInitializedForTest,
    // env / variables
    loadEnvironments,
    loadVariables,
    loadVariablesFor,
    selectEnvironment,
    createEnvironment,
    renameEnvironment,
    deleteEnvironment,
    saveVariables,
    // draft
    loadDraft,
    resetDraft,
    requestNewDraft,
    useCurrentEnvironment,
    setReplaceGuard,
    guarded,
    // curl
    setCurlText,
    setEditorMode,
    resetCurlText,
    applyCurl,
    parseCurlSource,
    applyImportedCurl,
    // preview
    refreshPreview,
    ensurePreview,
    runPreview,
    // send
    send,
    // saved / collections
    loadCollections,
    loadSaved,
    setSavedQuery,
    setSavedCollection,
    openSaved,
    requestOpenSaved,
    createSaved,
    saveCurrent,
    saveCurrentAsNew,
    saveHistoryAsNew,
    createCollection,
    renameCollection,
    moveCollection,
    deleteCollection,
    updateSavedMeta,
    duplicateSaved,
    deleteSaved,
    dismissSavedConflict,
    refreshSavedAfterConflict,
    // history
    loadHistory,
    loadMoreHistory,
    setHistoryFilters,
    setHistoryQuery,
    fetchHistoryDetail,
    ensureHistoryDetail,
    openHistoryDetail,
    closeHistoryDetail,
    snapshotReplayAvailable,
    restoreHistory,
    requestRestoreHistory,
    replayHistory,
    requestReplayHistory,
    togglePin,
    deleteHistory,
    previewCleanup,
    runCleanup,
    // tasks
    loadTasksForImport,
    loadTaskDraft,
    requestLoadTaskDraft,
    resolvedTaskPayload,
    // extract
    extractVariable,
    existingVariableNames,
  }
})

export type WorkspaceStore = ReturnType<typeof useWorkspaceStore>

/* 供组件做本地类型收窄的辅助导出（避免重复 import 逻辑）。 */
export function taskSyncErrorKeys(
  draft: RequestDraft,
  payload: ResolvedTaskDraftPayload | null,
  selection: TaskSyncSelection,
): ReturnType<typeof validateTaskSyncSelection> {
  return validateTaskSyncSelection(draft, payload, selection)
}
