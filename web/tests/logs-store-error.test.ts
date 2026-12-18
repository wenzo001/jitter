/**
 * logs store 可靠性回归：
 * - 查询失败要有 error 状态、可 retry() 重试；
 * - 查询失败时保留旧日志，而不是先清空再失败；
 * - loading 状态在失败后必须复位。
 */
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { createPinia, setActivePinia } from 'pinia'
import type { LogDetail, LogSummary } from '@/types/task'

const { listLogs, getLogDetail } = vi.hoisted(() => ({
  listLogs: vi.fn(),
  getLogDetail: vi.fn(),
}))
vi.mock('@/api/tasks', () => ({
  listLogs: (...args: unknown[]) => listLogs(...args),
  getLogDetail: (...args: unknown[]) => getLogDetail(...args),
}))

import { useLogsStore } from '@/stores/logs'

function logOf(id: number, overrides: Partial<LogSummary> = {}): LogSummary {
  return {
    id,
    task_id: 't1',
    executed_at: 1_700_000_000_000 + id,
    request_url: 'https://example.com/x',
    request_method: 'GET',
    response_status: 200,
    duration_ms: 10,
    error: null,
    aborted: 0,
    kind: 'task',
    parent_log_id: null,
    matched: 1,
    run_source: 'scheduled',
    ...overrides,
  }
}

function logDetailOf(id: number, overrides: Partial<LogDetail> = {}): LogDetail {
  return {
    ...logOf(id),
    request_headers: null,
    request_body: null,
    response_headers: null,
    response_body: null,
    ...overrides,
  }
}

describe('stores/logs 错误与重试', () => {
  beforeEach(() => {
    localStorage.removeItem('jitter.logsSettingsByTask')
    localStorage.removeItem('jitter.logsOutcome')
    localStorage.removeItem('jitter.mergeLogs')
    setActivePinia(createPinia())
    listLogs.mockReset()
    getLogDetail.mockReset()
  })

  it('查询成功后失败：保留旧日志并记录 error，loading 复位', async () => {
    listLogs.mockResolvedValueOnce({
      logs: [logOf(1)],
      has_more: false,
      retention_days: 30,
    })
    const logs = useLogsStore()
    await logs.load('t1', { reset: true })
    expect(logs.logs.map((l) => l.id)).toEqual([1])

    listLogs.mockRejectedValueOnce(new Error('连不上后台服务'))
    await logs.load('t1', { reset: true })

    // 旧日志必须还在：失败不能把已展示的数据清空。
    expect(logs.logs.map((l) => l.id)).toEqual([1])
    expect(logs.error).toContain('连不上后台服务')
    expect(logs.loading).toBe(false)
  })

  it('retry() 重放上一次查询，成功后清除 error', async () => {
    listLogs.mockRejectedValueOnce(new Error('boom'))
    const logs = useLogsStore()
    await logs.load('t1', { reset: true })
    expect(logs.error).toBe('boom')
    expect(logs.logs).toEqual([])

    listLogs.mockResolvedValueOnce({
      logs: [logOf(7)],
      has_more: false,
      retention_days: 30,
    })
    await logs.retry()
    expect(logs.error).toBe('')
    expect(logs.logs.map((l) => l.id)).toEqual([7])
  })

  it('切换到别的任务查询失败：不把上一个任务的日志冒充当前任务', async () => {
    listLogs.mockResolvedValueOnce({
      logs: [logOf(1)],
      has_more: false,
      retention_days: 30,
    })
    const logs = useLogsStore()
    await logs.load('t1', { reset: true })

    listLogs.mockRejectedValueOnce(new Error('网络错误'))
    await logs.load('t2', { reset: true })
    expect(logs.logs).toEqual([])
    expect(logs.error).toBe('网络错误')
  })

  it('切换结果筛选后查询失败：不把旧筛选的日志冒充当前筛选', async () => {
    const logs = useLogsStore()
    logs.outcome = 'all'
    listLogs.mockResolvedValueOnce({
      logs: [logOf(1, { error: 'failed' })],
      has_more: false,
      retention_days: 30,
      matched_total: 1,
    })
    await logs.load('t1', { reset: true })
    expect(logs.logs.map((l) => l.id)).toEqual([1])

    logs.outcome = 'success'
    listLogs.mockRejectedValueOnce(new Error('网络错误'))
    await logs.load('t1', { reset: true })

    expect(listLogs).toHaveBeenLastCalledWith('t1', expect.objectContaining({ outcome: 'success' }))
    expect(logs.logs).toEqual([])
    expect(logs.matchedTotal).toBe(0)
    expect(logs.error).toBe('网络错误')
  })

  it('切换任务时立即清空旧口径，迟到的旧响应也不能填回来', async () => {
    let resolveOld!: (value: { logs: LogSummary[]; has_more: boolean; retention_days: number }) => void
    let resolveNext!: (value: {
      logs: LogSummary[]
      has_more: boolean
      retention_days: number
      matched_total?: number
    }) => void
    listLogs.mockResolvedValueOnce({
      logs: [logOf(1)],
      has_more: false,
      retention_days: 30,
    })
    const logs = useLogsStore()
    await logs.load('t1', { reset: true })

    listLogs.mockReturnValueOnce(new Promise((resolve) => (resolveOld = resolve)))
    const oldRequest = logs.load('t1', { reset: true })
    listLogs.mockReturnValueOnce(new Promise((resolve) => (resolveNext = resolve)))
    const nextRequest = logs.load('t2', { reset: true })

    expect(logs.logs).toEqual([])

    resolveOld({ logs: [logOf(2)], has_more: false, retention_days: 30 })
    await oldRequest
    expect(logs.logs).toEqual([])

    resolveNext({ logs: [logOf(3, { task_id: 't2' })], has_more: false, retention_days: 30 })
    await nextRequest
    expect(logs.logs.map((row) => row.id)).toEqual([3])
  })

  it('切换结果筛选时立即清空旧口径，不等新请求落定', async () => {
    let resolveNext!: (value: {
      logs: LogSummary[]
      has_more: boolean
      retention_days: number
      matched_total?: number
    }) => void
    const logs = useLogsStore()
    logs.outcome = 'all'
    listLogs.mockResolvedValueOnce({
      logs: [logOf(1, { error: 'failed' })],
      has_more: false,
      retention_days: 30,
      matched_total: 1,
    })
    await logs.load('t1', { reset: true })

    logs.outcome = 'success'
    listLogs.mockReturnValueOnce(new Promise((resolve) => (resolveNext = resolve)))
    const nextRequest = logs.load('t1', { reset: true })

    expect(logs.logs).toEqual([])
    expect(logs.matchedTotal).toBe(0)

    resolveNext({ logs: [], has_more: false, retention_days: 30, matched_total: 0 })
    await nextRequest
    expect(logs.logs).toEqual([])
  })

  it('加载更早记录时切换筛选：旧请求不能把新口径永久留在加载态', async () => {
    let resolveOlder!: (value: { logs: LogSummary[]; has_more: boolean; retention_days: number }) => void
    const logs = useLogsStore()
    logs.outcome = 'all'
    listLogs.mockResolvedValueOnce({
      logs: [logOf(1)],
      has_more: true,
      retention_days: 30,
    })
    await logs.load('t1', { reset: true })

    listLogs.mockReturnValueOnce(new Promise((resolve) => (resolveOlder = resolve)))
    const olderRequest = logs.load('t1', { older: true })
    expect(logs.loadingOlder).toBe(true)

    logs.outcome = 'success'
    listLogs.mockResolvedValueOnce({
      logs: [],
      has_more: false,
      retention_days: 30,
      matched_total: 0,
    })
    const nextRequest = logs.load('t1', { reset: true })
    expect(logs.loadingOlder).toBe(false)
    await nextRequest

    resolveOlder({ logs: [logOf(2)], has_more: false, retention_days: 30 })
    await olderRequest
    expect(logs.loadingOlder).toBe(false)
  })

  it('时间范围与结果筛选取交集，并绕过 300 条上限', async () => {
    const fromText = '2026-11-30T10:00'
    const toText = '2026-11-30T10:05'
    const from = new Date(fromText).getTime()
    const to = new Date(toText).getTime()
    listLogs.mockResolvedValueOnce({
      logs: Array.from({ length: 350 }, (_, index) => logOf(index + 1)),
      has_more: false,
      retention_days: 30,
      matched_total: 350,
    })
    const logs = useLogsStore()
    logs.outcome = 'success'
    ;(logs as any).timeFrom = fromText
    ;(logs as any).timeTo = toText

    await logs.load('t1', { reset: true })

    expect(listLogs).toHaveBeenLastCalledWith(
      't1',
      expect.objectContaining({ outcome: 'success', from, to }),
    )
    expect(logs.logs).toHaveLength(350)
    expect(logs.capped).toBe(false)
  })

  it('时间范围检索按页加载，可一直加载到全部匹配', async () => {
    const fromText = '2026-11-30T10:00'
    const toText = '2026-11-30T10:05'
    const firstPage = Array.from({ length: 300 }, (_, index) => logOf(index + 1))
    const secondPage = Array.from({ length: 50 }, (_, index) => logOf(index + 301))
    listLogs
      .mockResolvedValueOnce({
        logs: firstPage,
        has_more: true,
        retention_days: 30,
        matched_total: 350,
      })
      .mockResolvedValueOnce({
        logs: secondPage,
        has_more: false,
        retention_days: 30,
        matched_total: 0,
      })
    const logs = useLogsStore()
    logs.timeFrom = fromText
    logs.timeTo = toText

    await logs.load('t1', { reset: true })
    expect(listLogs).toHaveBeenCalledTimes(1)
    expect(logs.logs).toHaveLength(300)
    expect(logs.hasMore).toBe(true)
    expect(logs.matchedTotal).toBe(350)

    await logs.load('t1', { older: true })
    expect(listLogs).toHaveBeenCalledTimes(2)
    expect(listLogs.mock.calls[1][1]).toEqual(
      expect.objectContaining({ before: `${firstPage[0].executed_at}:${firstPage[0].id}` }),
    )
    expect(logs.logs).toHaveLength(350)
    expect(logs.hasMore).toBe(false)
    expect(logs.matchedTotal).toBe(350)
  })

  it('clear() 复位仍在途的加载更早状态', async () => {
    let resolveOlder!: (value: { logs: LogSummary[]; has_more: boolean; retention_days: number }) => void
    const logs = useLogsStore()
    listLogs.mockResolvedValueOnce({
      logs: [logOf(1)],
      has_more: true,
      retention_days: 30,
    })
    await logs.load('t1', { reset: true })

    listLogs.mockReturnValueOnce(new Promise((resolve) => (resolveOlder = resolve)))
    const olderRequest = logs.load('t1', { older: true })
    expect(logs.loadingOlder).toBe(true)

    logs.clear()
    expect(logs.loadingOlder).toBe(false)

    resolveOlder({ logs: [logOf(2)], has_more: false, retention_days: 30 })
    await olderRequest
    expect(logs.loadingOlder).toBe(false)
  })

  it('查询成功后 error 清空', async () => {
    const logs = useLogsStore()
    listLogs.mockRejectedValueOnce(new Error('boom'))
    await logs.load('t1', { reset: true })
    expect(logs.error).toBe('boom')

    listLogs.mockResolvedValueOnce({
      logs: [logOf(2)],
      has_more: false,
      retention_days: 30,
    })
    await logs.load('t1', { reset: true })
    expect(logs.error).toBe('')
  })

  it('同一条日志的并发详情请求共享在途 Promise', async () => {
    let resolve!: (value: { log: LogSummary }) => void
    getLogDetail.mockReturnValue(new Promise((r) => (resolve = r)))
    const logs = useLogsStore()

    const first = logs.loadDetail(1)
    const second = logs.loadDetail(1)
    expect(getLogDetail).toHaveBeenCalledTimes(1)

    resolve({ log: logOf(1) })
    const results = await Promise.all([first, second])
    expect(results[0]?.id).toBe(1)
    expect(results[1]?.id).toBe(1)
  })

  it('切换任务时立即清掉上一个任务的旧错误，不等新请求返回', async () => {
    let resolveNext!: (value: { logs: LogSummary[]; has_more: boolean; retention_days: number }) => void
    const logs = useLogsStore()
    listLogs.mockRejectedValueOnce(new Error('上一个任务的错误'))
    await logs.load('t1', { reset: true })
    expect(logs.error).toContain('上一个任务的错误')

    listLogs.mockReturnValueOnce(new Promise((resolve) => (resolveNext = resolve)))
    const pending = logs.load('t2', { reset: true })
    expect(logs.error, '新任务加载中不应继续显示旧任务的错误').toBe('')
    resolveNext({ logs: [logOf(2, { task_id: 't2' })], has_more: false, retention_days: 30 })
    await pending
    expect(logs.error).toBe('')
  })

  it('clear() 清掉详情缓存，后续详情请求必须重新拉取', async () => {
    const logs = useLogsStore()
    getLogDetail.mockResolvedValueOnce({ log: logDetailOf(1) })
    const first = await logs.loadDetail(1)
    expect(first?.id).toBe(1)
    expect(getLogDetail).toHaveBeenCalledTimes(1)

    // 命中缓存时不重复请求。
    await logs.loadDetail(1)
    expect(getLogDetail).toHaveBeenCalledTimes(1)

    logs.clear()
    getLogDetail.mockResolvedValueOnce({ log: logDetailOf(1, { task_id: 't2' }) })
    const after = await logs.loadDetail(1)
    expect(getLogDetail).toHaveBeenCalledTimes(2)
    expect(after?.task_id).toBe('t2')
  })

  it('清空后在途详情响应不会回填缓存', async () => {
    let resolveOld!: (value: { log: LogDetail }) => void
    getLogDetail.mockReturnValueOnce(new Promise((resolve) => (resolveOld = resolve)))
    const logs = useLogsStore()
    const oldRequest = logs.loadDetail(1)
    logs.clear()

    resolveOld({ log: logDetailOf(1) })
    expect(await oldRequest).toBeNull()

    getLogDetail.mockResolvedValueOnce({ log: logDetailOf(1, { task_id: 'new-db' }) })
    const fresh = await logs.loadDetail(1)
    expect(getLogDetail).toHaveBeenCalledTimes(2)
    expect(fresh?.task_id).toBe('new-db')
  })

  it('clear() 同时清掉 error', async () => {
    const logs = useLogsStore()
    listLogs.mockRejectedValueOnce(new Error('boom'))
    await logs.load('t1', { reset: true })
    logs.clear()
    expect(logs.error).toBe('')
    expect(logs.logs).toEqual([])
  })
})
