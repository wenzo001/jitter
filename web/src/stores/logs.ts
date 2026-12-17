import { defineStore } from 'pinia'
import { computed, ref, shallowRef } from 'vue'
import { useStorage } from '@vueuse/core'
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
  /** 结果筛选：按成功 / 失败 / 跳过过滤执行记录（记住上次选择）。 */
  const outcome = useStorage<LogOutcome>('jitter.logsOutcome', 'all')
  /** 时间范围使用本地 datetime 字符串，精确到分钟；空串表示不限制。 */
  const timeFrom = ref<string | null>(null)
  const timeTo = ref<string | null>(null)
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
    timeFrom.value = null
    timeTo.value = null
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
    const requestedOutcome = outcome.value
    const requestedTimeFrom = timeFrom.value
    const requestedTimeTo = timeTo.value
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
    searching,
    filtering,
    matchedTotal,
    maxRows,
    clear,
    load,
    retry,
    loadDetail,
  }
})
