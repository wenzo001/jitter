import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest'
import { mount } from '@vue/test-utils'
import { nextTick } from 'vue'
import { createPinia, setActivePinia } from 'pinia'
import type { Task } from '@/types/task'
import { i18n } from '@/i18n'
import TaskForm from '@/components/task/TaskForm.vue'

vi.mock('@/api/tasks', () => ({
  createTask: vi.fn(),
  updateTask: vi.fn(),
  previewSchedule: vi.fn().mockResolvedValue({ next: [], description: '' }),
  listTasks: vi.fn().mockResolvedValue({ tasks: [] }),
  reorderTasks: vi.fn(),
}))
vi.mock('@/api/testbench', () => ({
  runTestBench: vi.fn(),
  listTestRuns: vi.fn().mockResolvedValue({ runs: [] }),
  getTestRun: vi.fn(),
}))

function taskFixture(overrides: Partial<Task> = {}): Task {
  return {
    id: 't1',
    name: '旧任务',
    curl_command: "curl -k 'http://127.0.0.1:18081/api'",
    request_url: 'http://127.0.0.1:18081/api',
    request_method: 'GET',
    request_headers: null,
    request_body: null,
    request_options: '{"timeoutMs":5000,"redirect":"manual"}',
    window_start: '09:00',
    window_end: '10:00',
    daily_jitter_minutes: 0,
    schedule_kind: 'daily',
    interval_seconds: null,
    interval_jitter_seconds: 0,
    interval_start_at: null,
    status: 'active',
    next_run_at: null,
    paused_from: null,
    paused_until: null,
    created_at: 0,
    updated_at: 0,
    sort_order: 0,
    notify_enabled: 1,
    notify_curl_command: "curl -X POST 'http://127.0.0.1:18081/notify'",
    notify_url: null,
    notify_method: null,
    notify_headers: null,
    notify_body: null,
    notify_options: '{"insecure":true}',
    precheck_enabled: 1,
    precheck_curl_command: "curl -k 'http://127.0.0.1:18081/status/200'",
    precheck_url: null,
    precheck_method: null,
    precheck_headers: null,
    precheck_body: null,
    precheck_options: '{"timeoutMs":1111}',
    precheck_expect_status: null,
    precheck_expr: null,
    precheck_weekdays: null,
    precheck_time_start: null,
    precheck_time_end: null,
    precheck_require_ac: 0,
    precheck_require_network: 0,
    log_retention_days: null,
    precheck_ip_pattern: null,
    precheck_day_type: null,
    run_on_startup: 0,
    expect_status: null,
    expect_body: null,
    expect_expr: null,
    schedule_description: '每天 09:00–10:00',
    running: false,
    running_since: null,
    schedule_error: null,
    last_run: null,
    ...overrides,
  } as Task
}

beforeAll(() => {
  HTMLElement.prototype.scrollIntoView = vi.fn()
})
afterEach(() => {
  document.body.replaceChildren()
})

describe('TaskForm 隐藏高级选项与 cURL 编辑', () => {
  it('不改 cURL 时保留旧 options；改了主/前置/通知 cURL 就丢弃对应旧 options', async () => {
    const pinia = createPinia()
    setActivePinia(pinia)
    const wrapper = mount(TaskForm, { attachTo: document.body, global: { plugins: [i18n, pinia] } })
    const vm = wrapper.vm as any
    vm.loadTask(taskFixture())
    await nextTick()
    expect(JSON.parse(vm.model.requestOptions)).toMatchObject({ timeoutMs: 5000, redirect: 'manual' })
    expect(JSON.parse(vm.model.precheckOptions)).toMatchObject({ timeoutMs: 1111 })
    expect(JSON.parse(vm.model.notifyOptions)).toMatchObject({ insecure: true })

    vm.model.curl = "curl -k 'http://127.0.0.1:18081/changed'"
    vm.model.conditions.curl = "curl -k 'http://127.0.0.1:18081/status/500'"
    vm.model.notifyCurl = "curl -X POST 'http://127.0.0.1:18081/notify2'"
    await nextTick()
    expect(vm.model.requestOptions).toBe('')
    expect(vm.model.precheckOptions).toBe('')
    expect(vm.model.notifyOptions).toBe('')
    wrapper.unmount()
  })

  it('切到结构化模式编辑表单时不会因为 curl 为空而误清 options；重新载入任务会恢复快照', async () => {
    const pinia = createPinia()
    setActivePinia(pinia)
    const wrapper = mount(TaskForm, { attachTo: document.body, global: { plugins: [i18n, pinia] } })
    const vm = wrapper.vm as any
    vm.loadTask(taskFixture({ curl_command: null, request_options: '{"proxy":"http://127.0.0.1:8888"}' }))
    await nextTick()
    vm.model.url = 'http://127.0.0.1:18081/structured-changed'
    vm.model.body = '{"ok":true}'
    await nextTick()
    expect(JSON.parse(vm.model.requestOptions)).toMatchObject({ proxy: 'http://127.0.0.1:8888' })
    wrapper.unmount()
  })
})
