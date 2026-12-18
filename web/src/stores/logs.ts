import { defineStore } from 'pinia'
import { computed, ref, shallowRef } from 'vue'
import { getLogDetail, listLogs } from '@/api/tasks'
import { localizeBackendMessage } from '@/api/client'
import type { LogDetail, LogSummary } from '@/types/task'

/** 不筛选时最多显示多少条记录（超出部分要靠「加载更早的记录」翻出来）。 */
const MAX_LOG_ROWS = 300

/** 筛选时最多显示多少条：筛选是用户明确要「一次看完」的动作，所以给足。 */
const MAX_FILTERED_LOG_ROWS = 5000

/** 时间范围检索的单页大小；前端自动翻页查全。 */
const TIME_RANGE_PAGE_SIZE = 500

/** 结果筛选口径。 */
export type LogOutcome = 'all' | 'success' | 'failed' | 'skipped'

/** 每个任务独立保存的日志查看设置。 */
export interface LogTaskSettings {
  outcome: LogOutcome
  timeFrom: string | null
  timeTo: string | null
  mergeEnabled: boolean
}

const TASK_SETTINGS_KEY = 'jitter.logsSettingsByTask'
const LEGACY_OUTCOME_KEY = 'jitter.logsOutcome'
const LEGACY_MERGE_KEY = 'jitter.mergeLogs'

function isLogOutcome(value: unknown): value is LogOutcome {
  return value === 'all' || value === 'success' || value === 'failed' || value === 'skipped'
}

function readLocal(key: string): string | null {
  try {
    return localStorage.getItem(key)
  } catch {
    return null
  }
}

function removeLocal(key: string): void {
  try {
    localStorage.removeItem(key)
  } catch {
    // 隐私模式写不进去时，仅保留当前内存状态。
  }
}

function writeLocal(key: string, value: string): void {
  try {
    localStorage.setItem(key, value)
  } catch {
    // 隐私模式写不进去时，仅保留当前内存状态。
  }
}

const DEFAULT_TASK_SETTINGS: LogTaskSettings = {
  outcome: 'all',
  timeFrom: null,
  timeTo: null,
  mergeEnabled: true,
}

interface LegacyDefaults {
  outcome?: LogOutcome
  mergeEnabled?: boolean
}

/**
 * 旧版本只有一个全局筛选/合并设置。首次打开某个任务时把它迁移给该任务，
 * 随后移除旧键，其它任务仍使用各自独立的默认值。
 */
function takeLegacyDefaults(): LegacyDefaults {
  const legacy: LegacyDefaults = {}
  const legacyOutcome = readLocal(LEGACY_OUTCOME_KEY)
  if (isLogOutcome(legacyOutcome)) {
    legacy.outcome = legacyOutcome
    removeLocal(LEGACY_OUTCOME_KEY)
  }
  const legacyMerge = readLocal(LEGACY_MERGE_KEY)
  if (legacyMerge !== null) {
    legacy.mergeEnabled = legacyMerge !== 'false'
    removeLocal(LEGACY_MERGE_KEY)
  }
  return legacy
}

function normalizeTaskSettings(raw: unknown, fallback: LogTaskSettings): LogTaskSettings {
  if (!raw || typeof raw !== 'object') return { ...fallback }
  const value = raw as Partial<Record<keyof LogTaskSettings, unknown>>
  return {
    outcome: isLogOutcome(value.outcome) ? value.outcome : fallback.outcome,
    timeFrom:
      typeof value.timeFrom === 'string' && value.timeFrom ? value.timeFrom : fallback.timeFrom,
    timeTo: typeof value.timeTo === 'string' && value.timeTo ? value.timeTo : fallback.timeTo,
    mergeEnabled:
      typeof value.mergeEnabled === 'boolean' ? value.mergeEnabled : fallback.mergeEnabled,
  }
}

function sameTaskSettings(a: Partial<LogTaskSettings> | undefined, b: LogTaskSettings): boolean {
  return (
    Boolean(a) &&
    a?.outcome === b.outcome &&
    a?.timeFrom === b.timeFrom &&
    a?.timeTo === b.timeTo &&
    a?.mergeEnabled === b.mergeEnabled
  )
}

function readTaskSettingsMap(): Record<string, LogTaskSettings> {
  const raw = readLocal(TASK_SETTINGS_KEY)
  if (!raw) return {}
  try {
    const parsed: unknown = JSON.parse(raw)
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return {}
    const map: Record<string, LogTaskSettings> = {}
    for (const [taskId, value] of Object.entries(parsed)) {
      map[taskId] = normalizeTaskSettings(value, DEFAULT_TASK_SETTINGS)
    }
    return map
  } catch {
    return {}
  }
}

function compareLogsDesc(a: LogSummary, b: LogSummary): number {
  if (b.executed_at !== a.executed_at) return b.executed_at - a.executed_at
  return b.id - a.id
}

export const useLogsStore = defineStore('logs', () => {
  /**
   * 日志行数组只整体替换、不原地改单条；用 shallowRef 避免给几千条记录
   * 逐个创建深度响应式代理。虚拟列表只按数组引用变化重算窗口。
   */
  const logs = shallowRef<LogSummary[]>([])
  const hasMore = ref(false)
  const retentionDays = ref(30)
  const loading = ref(false)
  const loadingOlder = ref(false)
  /** 最近一次列表查询的错误信息（空串 = 没有错误）。失败时旧日志保持展示，界面给「重试」入口。 */
  const error = ref('')
  /** 已经到「最多显示 N 条」的上限，更早的记录不再继续加载。 */
  const capped = ref(false)
  /** 结果筛选：当前选中任务的结果口径。 */
  const outcome = ref<LogOutcome>('all')
  /** 时间范围使用本地 datetime 字符串，精确到分钟；空串表示不限制。 */
  const timeFrom = ref<string | null>(null)
  const timeTo = ref<string | null>(null)
  /** 合并连续同型记录：每个任务独立保存。 */
  const mergeEnabled = ref(true)
  /** 任务 id -> 该任务的筛选/合并设置；与全局设置隔离，切换任务互不影响。 */
  const settingsByTask = ref<Record<string, LogTaskSettings>>(readTaskSettingsMap())
  let settingsTaskId: string | null = null
  let hasSelectedTask = false
  const searching = computed(() => Boolean(timeFrom.value || timeTo.value))
  const filtering = computed(() => outcome.value !== 'all' || searching.value)
  /** 当前筛选口径下、保留窗口内的匹配总数。 */
  const matchedTotal = ref(0)

  /** 时间范围检索按页加载，可一直加载到全部匹配；结果筛选维持 5000 条；默认仍为 300 条。 */
  const maxRows = computed(() =>
    searching.value
      ? Number.MAX_SAFE_INTEGER
      : outcome.value !== 'all'
        ? MAX_FILTERED_LOG_ROWS
        : MAX_LOG_ROWS,
  )

  const detailCache = new Map<number, LogDetail>()
  const detailLoading = new Map<number, Promise<LogDetail | null>>()
  /** 详情缓存代际：清空/恢复备份后，在途旧响应不能回填缓存。 */
  let detailEpoch = 0

  let cursor: { executedAt: number; id: number } | null = null
  let epoch = 0
  let currentTaskId: string | null = null
  let currentOutcome: LogOutcome | null = null
  let currentTimeFrom: string | null = null
  let currentTimeTo: string | null = null
  /** 上一次查询的参数，供「重试」按钮重放。 */
  let lastQuery: {
    taskId: string
    options: { reset?: boolean; older?: boolean; pageSize?: number; incremental?: boolean }
  } | null = null

  function saveTaskSettings(taskId: string, settings: LogTaskSettings): void {
    const next = { ...settingsByTask.value, [taskId]: settings }
    settingsByTask.value = next
    writeLocal(TASK_SETTINGS_KEY, JSON.stringify(next))
  }

  function applyTaskSettings(taskId: string): void {
    const firstTask = !hasSelectedTask
    hasSelectedTask = true
    settingsTaskId = taskId
    const existing = settingsByTask.value?.[taskId]
    let fallback = DEFAULT_TASK_SETTINGS
    if (!existing && firstTask) {
      // 首次加载时允许调用方（以及旧版本直接写入的 ref）先设置初始口径；
      // 旧全局键若存在，则迁移给第一个打开的任务并随即移除。
      const legacy = takeLegacyDefaults()
      fallback = {
        outcome: legacy.outcome ?? outcome.value,
        timeFrom: timeFrom.value,
        timeTo: timeTo.value,
        mergeEnabled: legacy.mergeEnabled ?? mergeEnabled.value,
      }
    } else if (!existing) {
      const legacy = takeLegacyDefaults()
      fallback = {
        outcome: legacy.outcome ?? DEFAULT_TASK_SETTINGS.outcome,
        timeFrom: DEFAULT_TASK_SETTINGS.timeFrom,
        timeTo: DEFAULT_TASK_SETTINGS.timeTo,
        mergeEnabled: legacy.mergeEnabled ?? DEFAULT_TASK_SETTINGS.mergeEnabled,
      }
    }
    const settings = normalizeTaskSettings(existing, fallback)
    outcome.value = settings.outcome
    timeFrom.value = settings.timeFrom
    timeTo.value = settings.timeTo
    mergeEnabled.value = settings.mergeEnabled
    if (!sameTaskSettings(existing, settings)) {
      saveTaskSettings(taskId, settings)
    }
  }

  function persistCurrentSettings(): void {
    if (!settingsTaskId) return
    const next: LogTaskSettings = {
      outcome: outcome.value,
      timeFrom: timeFrom.value,
      timeTo: timeTo.value,
      mergeEnabled: mergeEnabled.value,
    }
    const current = settingsByTask.value?.[settingsTaskId]
    if (sameTaskSettings(current, next)) return
    saveTaskSettings(settingsTaskId, next)
  }

  function setOutcome(value: LogOutcome): void {
    if (!isLogOutcome(value) || outcome.value === value) return
    outcome.value = value
    persistCurrentSettings()
  }

  function setTimeRange(from: string | null, to: string | null): void {
    const nextFrom = from || null
    const nextTo = to || null
    if (timeFrom.value === nextFrom && timeTo.value === nextTo) return
    timeFrom.value = nextFrom
    timeTo.value = nextTo
    persistCurrentSettings()
  }

  function setMergeEnabled(value: boolean): void {
    if (mergeEnabled.value === value) return
    mergeEnabled.value = value
    persistCurrentSettings()
  }

  function clear(): void {
    logs.value = []
    loading.value = false
    loadingOlder.value = false
    hasMore.value = false
    capped.value = false
    matchedTotal.value = 0
    cursor = null
    currentTaskId = null
    currentOutcome = null
    currentTimeFrom = null
    currentTimeTo = null
    settingsTaskId = null
    outcome.value = 'all'
    timeFrom.value = null
    timeTo.value = null
    mergeEnabled.value = true
    error.value = ''
    lastQuery = null
    epoch += 1
    detailEpoch += 1
    detailCache.clear()
    detailLoading.clear()
  }

  async function load(
    taskId: string | null,
    options: {
      reset?: boolean
      older?: boolean
      pageSize?: number
      /**
       * 周期轮询专用：筛选 / 时间范围列表可能一次有几千条，轮询只取最新一页
       * 再合并到已有列表里；否则每 4 秒都重新拉 5000 条，会把渲染进程的
       * native 内存一路推高。行为上仍保持 4 秒轮询与最新记录自动出现。
       */
      incremental?: boolean
    } = {},
  ): Promise<void> {
    const { reset = false, older = false, pageSize = 50, incremental = false } = options
    if (!taskId) {
      clear()
      return
    }
    if (settingsTaskId !== taskId) applyTaskSettings(taskId)
    const requestedOutcome = outcome.value
    const requestedTimeFrom = timeFrom.value
    const requestedTimeTo = timeTo.value
    // 直接改 store 字段（测试或旧调用方）时也同步到按任务保存的设置里。
    persistCurrentSettings()
    const from = requestedTimeFrom ? new Date(requestedTimeFrom).getTime() : undefined
    const to = requestedTimeTo ? new Date(requestedTimeTo).getTime() : undefined
    const isSearching = typeof from === 'number' || typeof to === 'number'
    const isFiltered = requestedOutcome !== 'all' || isSearching
    const rowLimit = isSearching
      ? Number.MAX_SAFE_INTEGER
      : isFiltered
        ? MAX_FILTERED_LOG_ROWS
        : MAX_LOG_ROWS
    lastQuery = { taskId, options: { reset, older, pageSize, incremental } }

    // 重置换算一次代际；查询失败时**不动**现有数据，只记录 error，
    // 界面继续展示旧日志并提供「重试」，不会出现「失败 = 没有记录」的误导。
    const identityChanged =
      currentTaskId !== taskId ||
      currentOutcome !== requestedOutcome ||
      currentTimeFrom !== requestedTimeFrom ||
      currentTimeTo !== requestedTimeTo
    const restarting = reset || identityChanged
    if (identityChanged) {
      logs.value = []
      // 旧任务的错误提示不能继续遮住新任务的加载状态。
      error.value = ''
      cursor = null
      currentTaskId = taskId
      currentOutcome = requestedOutcome
      currentTimeFrom = requestedTimeFrom
      currentTimeTo = requestedTimeTo
    }
    if (restarting) {
      loading.value = false
      loadingOlder.value = false
      hasMore.value = false
      capped.value = false
      matchedTotal.value = 0
      epoch += 1
    }

    // 已经显示到上限就不再往回翻了：再翻也只是把新加载的记录挤掉，
    // 按钮点了没反应。直接告诉用户上限，并让他去「数据库」里看更早的。
    if (older && !isSearching && logs.value.length >= rowLimit) {
      hasMore.value = false
      capped.value = true
      return
    }

    const myEpoch = epoch
    const requestCursor = restarting ? null : cursor
    if (older) loadingOlder.value = true
    else loading.value = true

    try {
      const params: {
        limit?: number
        before?: string | null
        outcome?: string
        from?: number
        to?: number
      } = {
        before: older && requestCursor ? `${requestCursor.executedAt}:${requestCursor.id}` : null,
        outcome: requestedOutcome,
      }
      if (isSearching) {
        params.limit = incremental ? pageSize : TIME_RANGE_PAGE_SIZE
        if (typeof from === 'number') params.from = from
        if (typeof to === 'number') params.to = to
      } else {
        params.limit = incremental
          ? pageSize
          : isFiltered
            ? MAX_FILTERED_LOG_ROWS
            : pageSize
      }
      const data = await listLogs(taskId, params)
      if (myEpoch !== epoch) return
      error.value = ''
      if (restarting) {
        currentTaskId = taskId
        currentOutcome = requestedOutcome
        currentTimeFrom = requestedTimeFrom
        currentTimeTo = requestedTimeTo
      }

      const merged = new Map<number, LogSummary>()
      for (const row of restarting ? [] : logs.value) merged.set(row.id, row)
      for (const row of data.logs ?? []) merged.set(row.id, row)
      const sorted = [...merged.values()].sort(compareLogsDesc)
      // 时间范围检索按页加载，用户可一直加载到全部匹配；普通筛选与默认分页保留原上限。
      const overflow = !isSearching && sorted.length > rowLimit
      logs.value = isSearching ? sorted : sorted.slice(0, rowLimit)
      capped.value = overflow

      const oldest = logs.value[logs.value.length - 1]
      cursor = oldest ? { executedAt: oldest.executed_at, id: oldest.id } : null
      if (reset || older) hasMore.value = Boolean(data.has_more) && !overflow
      if (typeof data.retention_days === 'number') retentionDays.value = data.retention_days
      if (typeof data.matched_total === 'number' && (!isSearching || !older)) {
        matchedTotal.value = data.matched_total
      }
    } catch (cause) {
      if (myEpoch !== epoch) return
      const message = cause instanceof Error ? cause.message : String(cause)
      error.value = localizeBackendMessage(message)
    } finally {
      if (myEpoch === epoch) {
        loading.value = false
        loadingOlder.value = false
      }
    }
  }

  /** 用上一次查询的参数重放；给错误提示里的「重试」按钮用。 */
  async function retry(): Promise<void> {
    if (!lastQuery) return
    await load(lastQuery.taskId, lastQuery.options)
  }

  async function loadDetail(id: number): Promise<LogDetail | null> {
    const cached = detailCache.get(id)
    if (cached) return cached
    const pending = detailLoading.get(id)
    if (pending) return pending
    const myEpoch = detailEpoch
    let request!: Promise<LogDetail | null>
    request = (async () => {
      try {
        const data = await getLogDetail(id)
        // 清空/恢复备份后，旧数据库的在途响应不得进入新缓存。
        if (myEpoch !== detailEpoch) return null
        if (data?.log) {
          detailCache.set(id, data.log)
          while (detailCache.size > 40) {
            const oldest = detailCache.keys().next().value
            if (oldest === undefined) break
            detailCache.delete(oldest)
          }
          return data.log
        }
        return null
      } finally {
        if (myEpoch === detailEpoch && detailLoading.get(id) === request) {
          detailLoading.delete(id)
        }
      }
    })()
    detailLoading.set(id, request)
    return request
  }

  return {
    logs,
    hasMore,
    capped,
    retentionDays,
    loading,
    loadingOlder,
    error,
    outcome,
    timeFrom,
    timeTo,
    mergeEnabled,
    searching,
    filtering,
    matchedTotal,
    maxRows,
    setOutcome,
    setTimeRange,
    setMergeEnabled,
    clear,
    load,
    retry,
    loadDetail,
  }
})
