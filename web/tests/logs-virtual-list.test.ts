/**
 * 大列表虚拟渲染回归：
 * - 一次筛选加载 5000 条时，DOM 里只能挂载视口附近的少量行；
 * - 日志数据仍完整保留在 store 中，不因为虚拟化丢记录；
 * - 小列表（<= 阈值）仍按原来的 DOM 结构全部渲染，不影响现有交互与测试。
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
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

const BASE_TIME = 1_700_000_000_000

function taskFixture(): Task {
  return {
    id: 't1',
    name: '每日签到',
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

function logOf(id: number, url = `https://example.com/ping/${id}`): LogSummary {
  return {
    id,
    task_id: 't1',
    executed_at: BASE_TIME + id,
    request_url: url,
    request_method: 'GET',
    response_status: 200,
    duration_ms: 10,
    error: null,
    aborted: 0,
    kind: 'task',
    parent_log_id: null,
    matched: 1,
    run_source: 'scheduled',
  } as unknown as LogSummary
}

async function mountPanel() {
  const pinia = createPinia()
  setActivePinia(pinia)
  await useTasksStore().load()
  const wrapper = mount(LogsPanel, { global: { plugins: [i18n, pinia] } })
  await flushPromises()
  await flushPromises()
  return wrapper
}

describe('LogsPanel 大列表虚拟渲染', () => {
  beforeEach(() => {
    localStorage.removeItem('jitter.logsSettingsByTask')
    localStorage.removeItem('jitter.logsOutcome')
    localStorage.removeItem('jitter.mergeLogs')
    listTasks.mockReset()
    listLogs.mockReset()
    listTasks.mockResolvedValue({ tasks: [taskFixture()] })
    localStorage.setItem('jitter.logsOutcome', 'success')
  })

  afterEach(() => {
    localStorage.removeItem('jitter.logsSettingsByTask')
    localStorage.removeItem('jitter.logsOutcome')
    localStorage.removeItem('jitter.mergeLogs')
  })

  it('筛选加载 5000 条时只挂载视口附近的行，数据仍完整保留', async () => {
    const logs = Array.from({ length: 5000 }, (_, index) => {
      const id = 5000 - index
      const url =
        id === 5000
          ? 'https://example.com/ping/newest'
          : id === 1
            ? 'https://example.com/ping/oldest'
            : `https://example.com/ping/${id}`
      return logOf(id, url)
    })
    listLogs.mockResolvedValue({ logs, has_more: false, retention_days: 30 })

    const wrapper = await mountPanel()
    const rendered = wrapper.findAll('.log-item').length

    expect(useLogsStore().logs).toHaveLength(5000)
    expect(rendered).toBeGreaterThan(0)
    expect(rendered).toBeLessThan(80)
    expect(wrapper.text()).toContain('https://example.com/ping/newest')
    expect(wrapper.text()).not.toContain('https://example.com/ping/oldest')
    wrapper.unmount()
  })

  it('小列表仍渲染全部记录，保持原有 DOM 结构', async () => {
    localStorage.setItem('jitter.logsOutcome', 'all')
    listLogs.mockResolvedValue({
      logs: Array.from({ length: 10 }, (_, index) => logOf(index + 1)),
      has_more: false,
      retention_days: 30,
    })

    const wrapper = await mountPanel()
    expect(wrapper.findAll('.log-item')).toHaveLength(10)
    expect(wrapper.find('.log-virtual-content').exists()).toBe(false)
    wrapper.unmount()
  })
})
