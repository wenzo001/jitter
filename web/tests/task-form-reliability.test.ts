/**
 * TaskForm 可靠性回归：
 * - 保存失败必须显示在对话框内（不能只写全局状态行）；
 * - 复制任务提交 payload 默认 status='stopped'，并在对话框内提示「复制后默认停用」；
 * - 条件校验错误必须有可聚焦锚点（data-error-key）。
 */
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import { nextTick } from 'vue'
import { createPinia, setActivePinia } from 'pinia'
import type { Task } from '@/types/task'
import { i18n } from '@/i18n'
import { useTasksStore } from '@/stores/tasks'
import TaskForm from '@/components/task/TaskForm.vue'
import { ApiError } from '@/api/client'

const createTask = vi.fn()
const updateTask = vi.fn()
const listTasks = vi.fn()
const previewSchedule = vi.fn()

vi.mock('@/api/tasks', () => ({
  createTask: (...args: unknown[]) => createTask(...args),
  updateTask: (...args: unknown[]) => updateTask(...args),
  previewSchedule: (...args: unknown[]) => previewSchedule(...args),
  listTasks: (...args: unknown[]) => listTasks(...args),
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
    name: '每日签到',
    curl_command: "curl -X POST 'https://example.com/api'",
    request_url: 'https://example.com/api',
    request_method: 'POST',
    request_headers: null,
    request_body: null,
    request_options: null,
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
    notify_enabled: 0,
    notify_curl_command: null,
    notify_url: null,
    notify_method: null,
    notify_headers: null,
    notify_body: null,
    notify_options: null,
    precheck_enabled: 0,
    precheck_curl_command: null,
    precheck_url: null,
    precheck_method: null,
    precheck_headers: null,
    precheck_body: null,
    precheck_options: null,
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

function mountForm() {
  const pinia = createPinia()
  setActivePinia(pinia)
  return mount(TaskForm, {
    attachTo: document.body,
    global: { plugins: [i18n, pinia] },
  })
}

afterEach(() => {
  document.body.replaceChildren()
})

describe('TaskForm 保存失败反馈', () => {
  beforeEach(() => {
    createTask.mockReset()
    updateTask.mockReset()
    listTasks.mockReset()
    listTasks.mockResolvedValue({ tasks: [] })
  })

  it('保存失败时错误文案显示在对话框内，而不是只写全局状态', async () => {
    const wrapper = mountForm()
    const vm = wrapper.vm as any
    vm.model.name = '任务A'
    vm.model.curl = "curl 'https://example.com/x'"
    createTask.mockRejectedValue(new Error('任务名称重复'))

    await vm.submit()
    await flushPromises()

    expect(wrapper.text()).toContain('任务名称重复')
    wrapper.unmount()
  }, 20_000)

  it.each([
    {
      field: 'curl',
      setup: (vm: any) => {
        vm.model.curl = 'curl -X GET https://example.com/?group= lhcz'
      },
    },
    {
      field: 'notifyCurl',
      setup: (vm: any) => {
        vm.model.notifyEnabled = true
        vm.model.notifyCurl = 'curl -X GET https://example.com/?group= lhcz'
      },
    },
    {
      field: 'condCurl',
      setup: (vm: any) => {
        vm.precheckOn = true
        vm.model.conditions.curl = 'curl -X GET https://example.com/?group= lhcz'
      },
    },
  ])('后端指出 $field 错误时，字段标红、就地显示原因并聚焦输入框', async ({ field, setup }) => {
    const wrapper = mountForm()
    const vm = wrapper.vm as any
    vm.model.name = '任务A'
    vm.model.curl = "curl 'https://example.com/x'"
    setup(vm)
    await flushPromises()
    const message = '只支持一个目标 URL；请把完整 URL 加单引号或把空格编码为 %20'
    createTask.mockRejectedValue(new ApiError(message, 400, { code: 'TASK_CURL_INVALID', field }))

    await vm.submit()
    await flushPromises()

    const fieldNode = wrapper.find(`[data-error-key="${field}"]`)
    expect(fieldNode.find('.field-error').text()).toContain('单引号')
    expect(fieldNode.html()).toContain('ant-input-status-error')
    expect(wrapper.find('.form-submit-alert').exists()).toBe(false)
    await vi.waitFor(() => {
      expect(document.activeElement).toBe(fieldNode.find('textarea').element)
    })
    wrapper.unmount()
  })

  it('保存请求期间字段被隐藏时，错误回退到对话框顶部并滚动聚焦', async () => {
    const wrapper = mountForm()
    const vm = wrapper.vm as any
    const scrollIntoView = HTMLElement.prototype.scrollIntoView
    vi.mocked(scrollIntoView).mockClear()
    vm.model.name = '任务A'
    vm.model.curl = "curl 'https://example.com/x'"
    vm.model.notifyEnabled = true
    vm.model.notifyCurl = 'curl -X GET https://example.com/?group= lhcz'
    let reject!: (error: unknown) => void
    createTask.mockReturnValue(new Promise((_, rejectPromise) => (reject = rejectPromise)))

    const submitting = vm.submit()
    await flushPromises()
    vm.model.notifyEnabled = false
    await flushPromises()
    reject(new ApiError('通知 curl 有错', 400, { code: 'TASK_CURL_INVALID', field: 'notifyCurl' }))
    await submitting
    await flushPromises()

    const alert = wrapper.find('.form-submit-alert')
    expect(alert.text()).toContain('通知 curl 有错')
    await vi.waitFor(() => {
      expect(document.activeElement).toBe(alert.element)
    })
    expect(scrollIntoView).toHaveBeenCalled()
    wrapper.unmount()
  })

  it('重新提交前先清掉上一条对话框内错误', async () => {
    const wrapper = mountForm()
    const vm = wrapper.vm as any
    vm.model.name = '任务A'
    vm.model.curl = "curl 'https://example.com/x'"
    createTask.mockRejectedValueOnce(new Error('任务名称重复'))
    await vm.submit()
    await flushPromises()
    expect(wrapper.text()).toContain('任务名称重复')

    createTask.mockResolvedValueOnce({ task: taskFixture({ status: 'stopped' }) })
    await vm.submit()
    await flushPromises()
    expect(wrapper.text()).not.toContain('任务名称重复')
    wrapper.unmount()
  })
})

describe('TaskForm 复制任务', () => {
  beforeEach(() => {
    createTask.mockReset()
    updateTask.mockReset()
    listTasks.mockReset()
    listTasks.mockResolvedValue({ tasks: [] })
  })

  it('复制后对话框内提示「复制后默认停用」', async () => {
    const wrapper = mountForm()
    const vm = wrapper.vm as any
    vm.loadDraft(taskFixture())
    await flushPromises()
    expect(wrapper.text()).toContain('复制后默认停用')
    wrapper.unmount()
  })

  it('复制任务创建时 payload 默认 status=stopped', async () => {
    const wrapper = mountForm()
    const vm = wrapper.vm as any
    vm.loadDraft(taskFixture())
    await flushPromises()
    createTask.mockResolvedValue({ task: taskFixture({ id: 't2', status: 'stopped' }) })

    await vm.submit()
    await flushPromises()

    expect(createTask).toHaveBeenCalledTimes(1)
    const payload = createTask.mock.calls[0][0]
    expect(payload.status).toBe('stopped')
    wrapper.unmount()
  })

  it('普通新建不携带 status 字段', async () => {
    const wrapper = mountForm()
    const vm = wrapper.vm as any
    vm.startCreate()
    vm.model.name = '新任务'
    vm.model.curl = "curl 'https://example.com/x'"
    createTask.mockResolvedValue({ task: taskFixture({ id: 't3' }) })

    await vm.submit()
    await flushPromises()

    const payload = createTask.mock.calls[0][0]
    expect('status' in payload).toBe(false)
    wrapper.unmount()
  })
})

describe('TaskForm 计划预览竞态', () => {
  beforeEach(() => {
    vi.useFakeTimers()
    previewSchedule.mockReset()
  })

  afterEach(() => {
    vi.clearAllTimers()
    vi.useRealTimers()
  })

  it('输入变为无效后，迟到的旧预览不能回填', async () => {
    let resolve!: (value: unknown) => void
    previewSchedule.mockReturnValue(new Promise((r) => (resolve = r)))
    const wrapper = mountForm()
    const vm = wrapper.vm as any
    await nextTick()
    vi.clearAllTimers()
    previewSchedule.mockClear()
    vm.model.scheduleKind = 'daily'
    vm.model.dailyMode = 'exact'
    vm.model.exactTime = '09:00'
    await nextTick()
    await vi.advanceTimersByTimeAsync(300)
    expect(previewSchedule).toHaveBeenCalled()

    vm.model.exactTime = ''
    await nextTick()
    resolve({ kind: 'daily', next: [], window: null, jitter_minutes: 0, description: '旧预览' })
    await flushPromises()

    expect(vm.preview).toBeNull()
    wrapper.unmount()
  })
})

describe('TaskForm 创建成功后的列表刷新失败', () => {
  beforeEach(() => {
    createTask.mockReset()
    updateTask.mockReset()
    listTasks.mockReset()
    listTasks.mockResolvedValue({ tasks: [] })
  })

  it('保存前旧列表请求在途时，保存后仍强制刷新并保留新任务', async () => {
    const wrapper = mountForm()
    const vm = wrapper.vm as any
    const tasksStore = useTasksStore()
    let resolveOldLoad!: (value: { tasks: Task[] }) => void
    const oldLoad = new Promise<{ tasks: Task[] }>((resolve) => {
      resolveOldLoad = resolve
    })
    listTasks.mockReturnValueOnce(oldLoad)
    const pendingOldLoad = tasksStore.load()

    vm.startCreate()
    vm.model.name = '新任务'
    vm.model.curl = "curl 'https://example.com/x'"
    const created = taskFixture({ id: 't10', name: '新任务' })
    createTask.mockResolvedValue({ task: created })
    listTasks.mockResolvedValue({ tasks: [created] })

    const submitting = vm.submit()
    await flushPromises()
    expect(listTasks).toHaveBeenCalledTimes(2)

    resolveOldLoad({ tasks: [] })
    await Promise.all([pendingOldLoad, submitting])
    await flushPromises()
    expect(tasksStore.tasks.some((task) => task.id === 't10')).toBe(true)
    expect(wrapper.emitted('close')).toBeTruthy()
    wrapper.unmount()
  })

  it('create 成功但列表刷新失败：不显示保存错误、关闭表单、以服务端身份入列，不诱导重复创建', async () => {
    const wrapper = mountForm()
    const vm = wrapper.vm as any
    const tasksStore = useTasksStore()
    vm.startCreate()
    vm.model.name = '新任务'
    vm.model.curl = "curl 'https://example.com/x'"

    const created = taskFixture({ id: 't9', name: '新任务' })
    createTask.mockResolvedValue({ task: created })
    listTasks.mockRejectedValueOnce(new Error('network down'))

    await vm.submit()
    await flushPromises()

    // 只创建一次，且不能把「刷新失败」呈现为「保存失败」
    expect(createTask).toHaveBeenCalledTimes(1)
    expect(vm.submitError).toBe('')
    expect(wrapper.text()).not.toContain('network down')
    // 表单必须关闭，避免用户再次点击创建
    expect(wrapper.emitted('close')).toBeTruthy()
    // 列表刷新失败时，用服务端返回的身份补齐本地 store
    expect(tasksStore.tasks.some((t) => t.id === 't9')).toBe(true)
    expect(tasksStore.selectedId).toBe('t9')

    // 表单已关闭：再次 submit 不应重复调用 createTask
    await vm.submit()
    await flushPromises()
    expect(createTask).toHaveBeenCalledTimes(1)
    wrapper.unmount()
  })
})

describe('TaskForm 条件校验错误锚点', () => {
  beforeEach(() => {
    createTask.mockReset()
    listTasks.mockReset()
    listTasks.mockResolvedValue({ tasks: [] })
  })

  it('启用执行条件但未配置时，condAny 错误有 data-error-key 锚点并显示在对话框内', async () => {
    const wrapper = mountForm()
    const vm = wrapper.vm as any
    vm.precheckOn = true
    await flushPromises()

    await vm.submit()
    await flushPromises()

    expect(wrapper.text()).toContain('至少配置')
    expect(wrapper.find('[data-error-key="condAny"]').exists()).toBe(true)
    wrapper.unmount()
  })

  it('条件状态码越界且未填 curl 时，condCurl / condStatus 锚点可达', async () => {
    const wrapper = mountForm()
    const vm = wrapper.vm as any
    vm.precheckOn = true
    await flushPromises()
    vm.model.conditions.expectStatus = '999'

    await vm.submit()
    await flushPromises()

    expect(wrapper.find('[data-error-key="condStatus"]').exists()).toBe(true)
    expect(wrapper.find('[data-error-key="condCurl"]').exists()).toBe(true)
    wrapper.unmount()
  })
})
