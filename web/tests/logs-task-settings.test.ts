import { beforeEach, describe, expect, it, vi } from 'vitest'
import { nextTick } from 'vue'
import { flushPromises, mount } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import type { LogSummary, Task } from '@/types/task'
import { i18n } from '@/i18n'
import { useLogsStore } from '@/stores/logs'
import { useTasksStore } from '@/stores/tasks'
import LogsPanel from '@/components/logs/LogsPanel.vue'

const { listTasks, listLogs, getLogDetail } = vi.hoisted(() => ({
  listTasks: vi.fn(),
  listLogs: vi.fn(),
  getLogDetail: vi.fn().mockResolvedValue({ log: null }),
}))

vi.mock('@/api/tasks', () => ({
  listTasks: (...args: unknown[]) => listTasks(...args),
  reorderTasks: vi.fn(),
  listLogs: (...args: unknown[]) => listLogs(...args),
  getLogDetail: (...args: unknown[]) => getLogDetail(...args),
}))

function taskFixture(id: string, name: string): Task {
  return {
    id,
    name,
    status: 'active',
    schedule_kind: 'daily',
    window_start: '09:00',
    window_end: '10:00',
    interval_seconds: null,
    interval_jitter_seconds: 0,
    interval_start_at: null,
    daily_jitter_minutes: 0,
    next_run_at: null,
    running: false,
    running_since: null,
    last_run: null,
    precheck_enabled: 0,
    notify_enabled: 0,
    schedule_error: null,
    paused_from: null,
    paused_until: null,
  } as unknown as Task
}

function summaryOf(id: number, taskId = 't1'): LogSummary {
  return {
    id,
    task_id: taskId,
    executed_at: 1_700_000_000_000 + id,
    request_url: 'https://example.com/ping',
    request_method: 'GET',
    response_status: 200,
    duration_ms: 10,
    error: null,
    aborted: 0,
    kind: 'task',
    parent_log_id: null,
    matched: 1,
    run_source: 'scheduled',
  }
}

const FROM = '2026-11-30T10:00'
const TO = '2026-11-30T10:05'

function resetStorage(): void {
  localStorage.removeItem('jitter.logsSettingsByTask')
  localStorage.removeItem('jitter.logsOutcome')
  localStorage.removeItem('jitter.mergeLogs')
}

describe('每个任务的日志筛选与合并设置互相独立', () => {
  beforeEach(() => {
    resetStorage()
    setActivePinia(createPinia())
    listTasks.mockReset()
    listLogs.mockReset()
    getLogDetail.mockReset()
    listLogs.mockResolvedValue({ logs: [], has_more: false, retention_days: 30 })
    getLogDetail.mockResolvedValue({ log: null })
  })

  it('切换任务后恢复该任务自己的结果筛选、时间范围和合并开关', async () => {
    const logs = useLogsStore()
    await logs.load('t1', { reset: true })

    logs.setOutcome('success')
    logs.setTimeRange(FROM, TO)
    logs.setMergeEnabled(false)
    await logs.load('t1', { reset: true })

    await logs.load('t2', { reset: true })
    expect(logs.outcome).toBe('all')
    expect(logs.timeFrom).toBeNull()
    expect(logs.timeTo).toBeNull()
    expect(logs.mergeEnabled).toBe(true)

    logs.setOutcome('failed')
    logs.setMergeEnabled(true)
    await logs.load('t2', { reset: true })

    await logs.load('t1', { reset: true })
    expect(logs.outcome).toBe('success')
    expect(logs.mergeEnabled).toBe(false)
    expect(logs.timeFrom).toBe(FROM)
    expect(logs.timeTo).toBe(TO)
    expect(listLogs).toHaveBeenLastCalledWith(
      't1',
      expect.objectContaining({
        outcome: 'success',
        from: new Date(FROM).getTime(),
        to: new Date(TO).getTime(),
      }),
    )

    await logs.load('t2', { reset: true })
    expect(logs.outcome).toBe('failed')
    expect(logs.timeFrom).toBeNull()
    expect(logs.mergeEnabled).toBe(true)
    expect(listLogs).toHaveBeenLastCalledWith(
      't2',
      expect.objectContaining({ outcome: 'failed' }),
    )
  })

  it('设置会持久化，重新创建 store 后仍按任务恢复', async () => {
    const logs = useLogsStore()
    await logs.load('t1', { reset: true })
    logs.setOutcome('skipped')
    logs.setMergeEnabled(false)
    logs.setTimeRange(FROM, TO)
    await nextTick()
    await flushPromises()

    setActivePinia(createPinia())
    const restored = useLogsStore()
    await restored.load('t1', { reset: true })
    expect(restored.outcome).toBe('skipped')
    expect(restored.mergeEnabled).toBe(false)
    expect(restored.timeFrom).toBe(FROM)
    expect(restored.timeTo).toBe(TO)
  })

  it('旧版全局设置只迁移给第一个任务并移除旧键，其它任务保持默认', async () => {
    localStorage.setItem('jitter.logsOutcome', 'failed')
    localStorage.setItem('jitter.mergeLogs', 'false')
    const logs = useLogsStore()

    await logs.load('t1', { reset: true })
    expect(logs.outcome).toBe('failed')
    expect(logs.mergeEnabled).toBe(false)
    expect(localStorage.getItem('jitter.logsOutcome')).toBeNull()
    expect(localStorage.getItem('jitter.mergeLogs')).toBeNull()

    await logs.load('t2', { reset: true })
    expect(logs.outcome).toBe('all')
    expect(logs.mergeEnabled).toBe(true)
  })

  it('日志面板切换任务时各自显示并保存自己的设置', async () => {
    listTasks.mockResolvedValue({
      tasks: [taskFixture('t1', '任务一'), taskFixture('t2', '任务二')],
    })
    listLogs.mockResolvedValue({ logs: [summaryOf(1)], has_more: false, retention_days: 30 })
    const pinia = createPinia()
    setActivePinia(pinia)
    const tasks = useTasksStore()
    await tasks.load()
    const wrapper = mount(LogsPanel, { global: { plugins: [i18n, pinia] } })
    await flushPromises()
    await flushPromises()

    const segmented = () => wrapper.findComponent({ name: 'ASegmented' })
    const mergeSwitch = () => wrapper.findComponent({ name: 'ASwitch' })
    const picker = () => wrapper.findComponent({ name: 'ARangePicker' })
    const logs = useLogsStore()

    segmented().vm.$emit('change', 'success')
    await flushPromises()
    mergeSwitch().vm.$emit('change', false)
    await nextTick()
    expect(logs.outcome).toBe('success')
    expect(logs.mergeEnabled).toBe(false)

    tasks.select('t2')
    await flushPromises()
    await flushPromises()
    expect(logs.outcome).toBe('all')
    expect(logs.mergeEnabled).toBe(true)
    expect(segmented().props('value')).toBe('all')
    expect(mergeSwitch().props('checked')).toBe(true)
    expect(listLogs).toHaveBeenLastCalledWith(
      't2',
      expect.objectContaining({ outcome: 'all' }),
    )

    segmented().vm.$emit('change', 'failed')
    await flushPromises()
    picker().vm.$emit('change', [], [FROM, TO])
    await flushPromises()
    await nextTick()
    expect(logs.outcome).toBe('failed')
    expect(logs.timeFrom).toBe(FROM)
    expect(picker().props('value')).toBeTruthy()

    tasks.select('t1')
    await flushPromises()
    await flushPromises()
    expect(logs.outcome).toBe('success')
    expect(logs.mergeEnabled).toBe(false)
    expect(logs.timeFrom).toBeNull()
    expect(segmented().props('value')).toBe('success')
    expect(mergeSwitch().props('checked')).toBe(false)
    expect(picker().props('value')).toBeFalsy()

    tasks.select('t2')
    await flushPromises()
    await flushPromises()
    expect(logs.outcome).toBe('failed')
    expect(logs.timeFrom).toBe(FROM)
    expect(logs.timeTo).toBe(TO)
    expect(segmented().props('value')).toBe('failed')
    expect(picker().props('value')).toBeTruthy()
    wrapper.unmount()
  })
})
