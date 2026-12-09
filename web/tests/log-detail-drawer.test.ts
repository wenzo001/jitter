/**
 * LogDetailDrawer 竞态回归：A→B 切换后，迟到的 A 响应不能覆盖 B。
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import type { LogDetail } from '@/types/task'
import { i18n } from '@/i18n'
import LogDetailDrawer from '@/components/logs/LogDetailDrawer.vue'

const { getLogDetail, listLogs } = vi.hoisted(() => ({
  getLogDetail: vi.fn(),
  listLogs: vi.fn().mockResolvedValue({ logs: [], has_more: false, retention_days: 30 }),
}))
vi.mock('@/api/tasks', () => ({
  getLogDetail: (...args: unknown[]) => getLogDetail(...args),
  listLogs: (...args: unknown[]) => listLogs(...args),
}))

function detailOf(id: number, url: string): LogDetail {
  return {
    id,
    task_id: 't1',
    executed_at: 1_700_000_000_000,
    request_url: url,
    request_method: 'GET',
    response_status: 200,
    duration_ms: 5,
    error: null,
    aborted: 0,
    kind: 'task',
    parent_log_id: null,
    matched: 1,
    run_source: 'scheduled',
    request_headers: null,
    request_body: null,
    response_headers: null,
    response_body: null,
  }
}

function deferred<T>() {
  let resolve!: (value: T) => void
  const promise = new Promise<T>((r) => (resolve = r))
  return { promise, resolve }
}

describe('LogDetailDrawer 请求代际保护', () => {
  beforeEach(() => {
    getLogDetail.mockReset()
    setActivePinia(createPinia())
  })

  it('通知 HTTP 500 即使没有传输层 error 也显示失败', async () => {
    const notify = {
      ...detailOf(2, 'https://example.com/notify'),
      kind: 'notify',
      parent_log_id: 1,
      response_status: 500,
      error: null,
    }
    getLogDetail.mockResolvedValue({
      log: { ...detailOf(1, 'https://example.com/task'), notify },
    })

    const pinia = createPinia()
    setActivePinia(pinia)
    const wrapper = mount(LogDetailDrawer, {
      props: { open: true, logId: 1 },
      global: {
        plugins: [i18n, pinia],
        stubs: { 'a-drawer': { template: '<div><slot /></div>' } },
      },
    })
    await flushPromises()

    expect(wrapper.find('.notify-state').text()).toContain('失败')
    expect(wrapper.find('.notify-state').text()).not.toContain('已发送')
    wrapper.unmount()
  })

  it('关闭后重开同一条日志：共享在途请求并展示结果', async () => {
    const pending = deferred<{ log: LogDetail }>()
    getLogDetail.mockReturnValue(pending.promise)
    const pinia = createPinia()
    setActivePinia(pinia)
    const wrapper = mount(LogDetailDrawer, {
      props: { open: true, logId: 1 },
      global: { plugins: [i18n, pinia] },
    })
    await flushPromises()
    await wrapper.setProps({ open: false })
    await wrapper.setProps({ open: true })
    await flushPromises()

    expect(getLogDetail).toHaveBeenCalledTimes(1)
    pending.resolve({ log: detailOf(1, 'https://example.com/reopened') })
    await flushPromises()

    const vm = wrapper.vm as any
    expect(vm.detail?.id).toBe(1)
    expect(vm.error).toBe('')
    wrapper.unmount()
  })

  it('A→B 后迟到的 A 响应不得覆盖 B 的详情', async () => {
    const a = deferred<{ log: LogDetail }>()
    const b = deferred<{ log: LogDetail }>()
    getLogDetail.mockImplementation((id: number) => (id === 1 ? a.promise : b.promise))

    const pinia = createPinia()
    setActivePinia(pinia)
    const wrapper = mount(LogDetailDrawer, {
      props: { open: true, logId: 1 },
      global: { plugins: [i18n, pinia] },
    })
    await flushPromises()
    expect(getLogDetail).toHaveBeenCalledWith(1)

    // 用户切去看记录 2。
    await wrapper.setProps({ logId: 2 })
    await flushPromises()
    expect(getLogDetail).toHaveBeenCalledWith(2)

    // B 先回来。
    b.resolve({ log: detailOf(2, 'https://example.com/B') })
    await flushPromises()
    // 迟到的 A 后回来——不能覆盖 B。
    a.resolve({ log: detailOf(1, 'https://example.com/A') })
    await flushPromises()

    const vm = wrapper.vm as any
    expect(vm.detail?.id).toBe(2)
    expect(vm.detail?.request_url).toBe('https://example.com/B')
    wrapper.unmount()
  })
})
/** 详情里的「一键复制」：请求头 / 响应头 / 请求体 / 响应体 / 请求行 / 错误。 */
describe('LogDetailDrawer 一键复制', () => {
  const writeText = vi.fn()

  beforeEach(() => {
    getLogDetail.mockReset()
    setActivePinia(createPinia())
    writeText.mockReset().mockResolvedValue(undefined)
    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      value: { writeText },
    })
  })

  afterEach(() => {
    Reflect.deleteProperty(navigator, 'clipboard')
  })

  function mountWith(detail: LogDetail) {
    getLogDetail.mockResolvedValue({ log: detail })
    const pinia = createPinia()
    setActivePinia(pinia)
    return mount(LogDetailDrawer, {
      props: { open: true, logId: detail.id },
      global: {
        plugins: [i18n, pinia],
        stubs: { 'a-drawer': { template: '<div><slot /></div>' } },
      },
    })
  }

  function blockOf(wrapper: ReturnType<typeof mount>, title: string) {
    return wrapper
      .findAll('.detail-block')
      .find((block) => block.find('h4').exists() && block.find('h4').text() === title)
  }

  it('请求头 / 响应头 / 请求体 / 响应体都有一键复制，复制的内容与看到的一致', async () => {
    const wrapper = mountWith({
      ...detailOf(1, 'https://example.com/api'),
      request_headers: 'accept: application/json\nx-trace: abc',
      request_body: '{"q":1}',
      response_headers: 'content-type: application/json',
      response_body: '{"ok":true,"list":[1,2]}',
    })
    await flushPromises()

    for (const title of ['请求头', '响应头', '请求体', '响应体']) {
      const block = blockOf(wrapper, title)
      expect(block, title).toBeTruthy()
      expect(block!.find('.copy-button').exists(), title).toBe(true)
    }

    const headers = blockOf(wrapper, '请求头')!
    await headers.find('.copy-button').trigger('click')
    expect(writeText).toHaveBeenLastCalledWith('accept: application/json\nx-trace: abc')

    const responseHeaders = blockOf(wrapper, '响应头')!
    await responseHeaders.find('.copy-button').trigger('click')
    expect(writeText).toHaveBeenLastCalledWith('content-type: application/json')

    // 响应体复制的是排版后的 JSON（和界面上看到的一致）
    const body = blockOf(wrapper, '响应体')!
    await body.find('.copy-button').trigger('click')
    expect(writeText).toHaveBeenLastCalledWith('{\n  "ok": true,\n  "list": [\n    1,\n    2\n  ]\n}')
    wrapper.unmount()
  })

  it('请求行（方法 + URL）也能一键复制', async () => {
    const wrapper = mountWith(detailOf(1, 'https://example.com/api?x=1'))
    await flushPromises()
    const request = blockOf(wrapper, '请求')!
    expect(request.find('.copy-button').exists()).toBe(true)
    await request.find('.copy-button').trigger('click')
    expect(writeText).toHaveBeenLastCalledWith('GET https://example.com/api?x=1')
    wrapper.unmount()
  })

  it('错误信息也能一键复制', async () => {
    const wrapper = mountWith({ ...detailOf(1, 'https://example.com/api'), error: '连接被拒绝' })
    await flushPromises()
    const error = blockOf(wrapper, '错误')!
    expect(error.find('.copy-button').exists()).toBe(true)
    await error.find('.copy-button').trigger('click')
    expect(writeText).toHaveBeenLastCalledWith('连接被拒绝')
    wrapper.unmount()
  })

  it('没有请求头/响应体等空内容时不出现复制按钮', async () => {
    const wrapper = mountWith(detailOf(1, 'https://example.com/api'))
    await flushPromises()
    // detailOf 默认 headers/body 全是 null：整页只剩「请求」行一个复制按钮。
    expect(wrapper.findAll('.copy-button')).toHaveLength(1)
    wrapper.unmount()
  })
})
