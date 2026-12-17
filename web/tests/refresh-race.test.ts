/**
 * 阶段 9 红测 1：refreshAll 竞态闭环。
 * - 并发触发两次 refreshAll 只发一轮合并请求（in-flight 合并）；
 * - 迟到的旧 generation 响应不覆盖新数据（列表重排 / 保存身份优先）。
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import type { Task } from '@/types/task'
import { i18n } from '@/i18n'
import App from '@/App.vue'
import { useTasksStore } from '@/stores/tasks'

const { listTasks, listLogs, reorderTasks } = vi.hoisted(() => ({
  listTasks: vi.fn(),
  listLogs: vi.fn(),
  reorderTasks: vi.fn(),
}))

vi.mock('@/api/tasks', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/api/tasks')>()),
  listTasks: (...args: unknown[]) => listTasks(...args),
  listLogs: (...args: unknown[]) => listLogs(...args),
  reorderTasks: (...args: unknown[]) => reorderTasks(...args),
}))

vi.mock('@/api/system', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/api/system')>()),
  getConfig: vi.fn().mockResolvedValue({}),
  getSystemInfo: vi
    .fn()
    .mockResolvedValue({ version: '2.1.24', compiled: false, instance: 'prod', default_instance: true }),
  getHolidayStatus: vi.fn().mockResolvedValue({ today: null, hasCurrentYear: false, years: [] }),
  getHealth: vi.fn().mockResolvedValue({
    ok: true,
    now: Date.now(),
    version: '2.1.24',
    uptimeMs: 1000,
    dbOk: true,
    dbPath: 'db',
    logDir: 'logs',
    lastError: null,
  }),
  getEnvironment: vi.fn().mockResolvedValue(null),
}))

// App 挂载时会先问一次「有没有开访问密码」；这个用例只关心轮询，
// 固定成「未开启密码」即可（访问密码的门控行为另有用例）。
vi.mock('@/api/auth', () => ({
  getAuthStatus: vi.fn().mockResolvedValue({
    mode: 'disabled',
    authenticated: true,
    bindSessionToIp: true,
    passwordUpdatedAt: null,
    session: null,
  }),
  login: vi.fn(),
  logout: vi.fn(),
  enablePassword: vi.fn(),
  changePassword: vi.fn(),
  disablePassword: vi.fn(),
  listSessions: vi.fn().mockResolvedValue({ sessions: [] }),
  deleteSession: vi.fn(),
}))

vi.mock('@/api/metrics', () => ({
  getMetrics: vi.fn().mockResolvedValue({
    overview: { today_runs: 0, success_rate_7d: 1, avg_duration_ms_7d: 0, running: 0 },
  }),
}))

function deferred<T>() {
  let resolve!: (value: T) => void
  let reject!: (error: unknown) => void
  const promise = new Promise<T>((res, rej) => {
    resolve = res
    reject = rej
  })
  return { promise, resolve, reject }
}

function taskFixture(id: string): Task {
  return {
    id,
    name: `任务${id}`,
    status: 'active',
    schedule_kind: 'daily',
    window_start: '09:00',
    window_end: '10:00',
    running: false,
    next_run_at: null,
  } as unknown as Task
}

describe('App refreshAll：并发合并', () => {
  beforeEach(() => {
    listTasks.mockReset()
    listLogs.mockReset()
    listTasks.mockResolvedValue({ tasks: [] })
    listLogs.mockResolvedValue({ logs: [], has_more: false })
  })

  it('页面以隐藏状态启动时，列表轮询保持暂停', async () => {
    vi.useFakeTimers()
    Object.defineProperty(document, 'visibilityState', {
      configurable: true,
      get: () => 'hidden',
    })
    try {
      const pinia = createPinia()
      setActivePinia(pinia)
      const wrapper = mount(App, { global: { plugins: [i18n, pinia] }, attachTo: document.body })
      await flushPromises()
      await vi.advanceTimersByTimeAsync(0)
      await flushPromises()
      listTasks.mockClear()

      await vi.advanceTimersByTimeAsync(5_000)
      expect(listTasks).not.toHaveBeenCalled()
      wrapper.unmount()
    } finally {
      delete (document as unknown as Record<string, unknown>).visibilityState
      vi.useRealTimers()
    }
    // 这个用例要整棵挂载 App（含 antd 控件）后再推假定时器；并行跑 28 个 jsdom 环境时
    // 挂载本身就可能超过默认的 5s，给足余量，避免把「挂得慢」误判成「轮询没停」。
  }, 20_000)

  it('访问密码已开启且未登录时，不加载任何业务数据', async () => {
    // 门没开就加载数据，等于把「未登录拿不到数据」这件事做成了形式主义。
    const authApi = await import('@/api/auth')
    vi.mocked(authApi.getAuthStatus).mockResolvedValueOnce({
      mode: 'enabled',
      authenticated: false,
      bindSessionToIp: true,
      passwordUpdatedAt: null,
      session: null,
    })
    const pinia = createPinia()
    setActivePinia(pinia)
    listTasks.mockClear()
    const wrapper = mount(App, { global: { plugins: [i18n, pinia] }, attachTo: document.body })
    await flushPromises()
    expect(listTasks).not.toHaveBeenCalled()
    expect(wrapper.find('.login-gate').exists()).toBe(true)
    expect(wrapper.find('.app-shell').exists()).toBe(false)

    // 登录门盖着时切回前台也不能恢复轮询/补刷，否则会持续发 401。
    document.dispatchEvent(new Event('visibilitychange'))
    await flushPromises()
    expect(listTasks).not.toHaveBeenCalled()
    wrapper.unmount()
  })

  it('并发触发两次刷新只发一轮 listTasks 请求', async () => {
    const pinia = createPinia()
    setActivePinia(pinia)
    const wrapper = mount(App, { global: { plugins: [i18n, pinia] }, attachTo: document.body })
    await flushPromises()

    listTasks.mockClear()
    const gate = deferred<{ tasks: Task[] }>()
    listTasks.mockReturnValue(gate.promise)

    const refreshBtn = wrapper
      .findAll('button')
      .find((button) => button.text().replace(/\s+/g, '').includes('刷新'))
    expect(refreshBtn).toBeTruthy()
    // 同一拍连点两次：第二轮请求必须被合并进 in-flight 的那一轮。
    await refreshBtn!.trigger('click')
    await refreshBtn!.trigger('click')
    expect(listTasks).toHaveBeenCalledTimes(1)

    gate.resolve({ tasks: [] })
    await flushPromises()
    wrapper.unmount()
  }, 20_000)
})

describe('tasks store：generation 防护', () => {
  beforeEach(() => {
    listTasks.mockReset()
    reorderTasks.mockReset()
  })

  it('迟到的旧 generation 响应不覆盖重排后的新状态', async () => {
    setActivePinia(createPinia())
    const tasks = useTasksStore()

    const gate = deferred<{ tasks: Task[] }>()
    listTasks.mockReturnValueOnce(gate.promise)
    const pending = tasks.load()

    // 重排先完成：列表状态已经是新顺序。
    const reordered = [taskFixture('b'), taskFixture('a')]
    reorderTasks.mockResolvedValueOnce({ tasks: reordered })
    await tasks.applyOrder(['b', 'a'])

    // 旧请求的响应迟到返回：不能把重排结果盖掉。
    gate.resolve({ tasks: [taskFixture('a'), taskFixture('b')] })
    await pending

    expect(tasks.tasks.map((task) => task.id)).toEqual(['b', 'a'])
  })

  it('强制刷新作废旧代响应，旧响应不能清除新请求的 loading', async () => {
    setActivePinia(createPinia())
    const tasks = useTasksStore()
    const oldRequest = deferred<{ tasks: Task[] }>()
    const newRequest = deferred<{ tasks: Task[] }>()
    listTasks.mockReturnValueOnce(oldRequest.promise).mockReturnValueOnce(newRequest.promise)

    const oldLoad = tasks.load()
    const newLoad = tasks.load(true)
    expect(listTasks).toHaveBeenCalledTimes(2)

    oldRequest.resolve({ tasks: [taskFixture('old')] })
    await oldLoad
    expect(tasks.loading).toBe(true)
    expect(tasks.tasks).toEqual([])

    newRequest.resolve({ tasks: [taskFixture('new')] })
    await newLoad
    expect(tasks.tasks.map((task) => task.id)).toEqual(['new'])
    expect(tasks.loading).toBe(false)
  })

  it('并发调用 load 只发一轮请求', async () => {
    setActivePinia(createPinia())
    const tasks = useTasksStore()
    const gate = deferred<{ tasks: Task[] }>()
    listTasks.mockReturnValueOnce(gate.promise)

    const p1 = tasks.load()
    const p2 = tasks.load()
    expect(listTasks).toHaveBeenCalledTimes(1)

    gate.resolve({ tasks: [taskFixture('a')] })
    await Promise.all([p1, p2])
    expect(tasks.tasks.map((task) => task.id)).toEqual(['a'])
  })

  it('连续排序乐观更新并串行请求，旧响应不回滚新顺序', async () => {
    setActivePinia(createPinia())
    const tasks = useTasksStore()
    listTasks.mockResolvedValueOnce({
      tasks: [taskFixture('a'), taskFixture('b'), taskFixture('c')],
    })
    await tasks.load()

    const first = deferred<{ tasks: Task[] }>()
    const second = deferred<{ tasks: Task[] }>()
    reorderTasks.mockReturnValueOnce(first.promise).mockReturnValueOnce(second.promise)

    const p1 = tasks.applyOrder(['b', 'a', 'c'])
    expect(tasks.tasks.map((task) => task.id)).toEqual(['b', 'a', 'c'])
    const p2 = tasks.applyOrder(['b', 'c', 'a'])
    expect(tasks.tasks.map((task) => task.id)).toEqual(['b', 'c', 'a'])
    await flushPromises()
    expect(reorderTasks).toHaveBeenCalledTimes(1)
    expect(reorderTasks).toHaveBeenLastCalledWith(['b', 'a', 'c'])

    // 第一轮响应迟到：第二轮顺序已经生效，不能被它回滚。
    first.resolve({
      tasks: [taskFixture('b'), taskFixture('a'), taskFixture('c')],
    })
    await flushPromises()
    expect(reorderTasks).toHaveBeenCalledTimes(2)
    expect(reorderTasks).toHaveBeenLastCalledWith(['b', 'c', 'a'])
    expect(tasks.tasks.map((task) => task.id)).toEqual(['b', 'c', 'a'])

    second.resolve({
      tasks: [taskFixture('b'), taskFixture('c'), taskFixture('a')],
    })
    await Promise.all([p1, p2])
    expect(tasks.tasks.map((task) => task.id)).toEqual(['b', 'c', 'a'])
  })
})

afterEach(() => {
  document.body.innerHTML = ''
})
