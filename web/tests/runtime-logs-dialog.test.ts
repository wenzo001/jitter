/**
 * 阶段 9 红测 3：RuntimeLogsDialog 分块读取闭环。
 * - 关闭 / 切换文件后立即使在途读取失效，迟到分块不得 append；
 * - 分块读取有总上限，超限后停止读取并显示截断。
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { i18n } from '@/i18n'
import RuntimeLogsDialog from '@/components/dialogs/RuntimeLogsDialog.vue'
import type { LogFileInfo } from '@/types/system'

const { listRuntimeLogs, readRuntimeLog } = vi.hoisted(() => ({
  listRuntimeLogs: vi.fn(),
  readRuntimeLog: vi.fn(),
}))

vi.mock('@/api/system', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/api/system')>()),
  listRuntimeLogs: (...args: unknown[]) => listRuntimeLogs(...args),
  readRuntimeLog: (...args: unknown[]) => readRuntimeLog(...args),
}))

const CHUNK = 64 * 1024

interface Chunk {
  name: string
  content: string
  offset: number
  next_offset: number
  size: number
}

function deferred<T>() {
  let resolve!: (value: T) => void
  let reject!: (error: unknown) => void
  const promise = new Promise<T>((res, rej) => {
    resolve = res
    reject = rej
  })
  return { promise, resolve, reject }
}

function chunkOf(name: string, offset: number, nextOffset: number, size: number, content: string): Chunk {
  return { name, content, offset, next_offset: nextOffset, size }
}

function clickLoadMore() {
  const button = Array.from(document.body.querySelectorAll('button')).find((item) =>
    (item.textContent ?? '').replace(/\s+/g, '').includes('加载更多'),
  )
  expect(button).toBeTruthy()
  button!.click()
}

function mountedDialog() {
  const pinia = createPinia()
  setActivePinia(pinia)
  return mount(RuntimeLogsDialog, {
    props: { open: false },
    global: { plugins: [i18n, pinia] },
    attachTo: document.body,
  })
}

beforeEach(() => {
  listRuntimeLogs.mockReset()
  readRuntimeLog.mockReset()
})

afterEach(() => {
  document.body.innerHTML = ''
})

describe('RuntimeLogsDialog 在途读取失效', () => {
  it('关闭弹窗后迟到的分块不 append', async () => {
    listRuntimeLogs.mockResolvedValue({
      dir: '/logs',
      retentionDays: 7,
      files: [{ name: 'app-2.log', size: 200, modified_at: 0 }],
    })
    const first = deferred<Chunk>()
    readRuntimeLog.mockReturnValueOnce(first.promise)

    const wrapper = mountedDialog()
    await wrapper.setProps({ open: true })
    await flushPromises()
    first.resolve(chunkOf('app-2.log', 0, 100, 200, 'AAA'))
    await flushPromises()
    expect(document.body.querySelector('pre')?.textContent).toContain('AAA')

    // 「加载更多」在途时关闭弹窗：迟到响应必须被丢弃。
    const second = deferred<Chunk>()
    readRuntimeLog.mockReturnValueOnce(second.promise)
    clickLoadMore()
    await flushPromises()
    await wrapper.setProps({ open: false })
    second.resolve(chunkOf('app-2.log', 100, 200, 200, 'LATE-CHUNK'))
    await flushPromises()

    expect(document.body.querySelector('pre')?.textContent).not.toContain('LATE-CHUNK')
    wrapper.unmount()
  })

  it('刷新同一文件后旧分块的迟到响应不覆盖新内容', async () => {
    listRuntimeLogs.mockResolvedValue({
      dir: '/logs',
      retentionDays: 7,
      files: [{ name: 'app.log', size: 200, modified_at: 0 }],
    })
    const first = deferred<Chunk>()
    readRuntimeLog.mockReturnValueOnce(first.promise)

    const wrapper = mountedDialog()
    await wrapper.setProps({ open: true })
    await flushPromises()
    first.resolve(chunkOf('app.log', 0, 100, 200, 'AAA'))
    await flushPromises()

    const stale = deferred<Chunk>()
    readRuntimeLog.mockReturnValueOnce(stale.promise)
    clickLoadMore()
    await flushPromises()
    readRuntimeLog.mockResolvedValueOnce(chunkOf('app.log', 0, 100, 200, 'FRESH'))
    await (wrapper.vm as unknown as { reload: () => Promise<void> }).reload()
    await flushPromises()
    expect(document.body.querySelector('pre')?.textContent).toContain('FRESH')

    stale.resolve(chunkOf('app.log', 100, 200, 200, 'STALE-CHUNK'))
    await flushPromises()
    expect(document.body.querySelector('pre')?.textContent).not.toContain('STALE-CHUNK')
    expect(document.body.querySelector('pre')?.textContent).toContain('FRESH')
    wrapper.unmount()
  })

  it('切换文件后旧文件的迟到分块不 append', async () => {
    listRuntimeLogs.mockResolvedValue({
      dir: '/logs',
      retentionDays: 7,
      files: [
        { name: 'app-2.log', size: 500, modified_at: 0 },
        { name: 'app-1.log', size: 500, modified_at: 0 },
      ],
    })
    const first = deferred<Chunk>()
    readRuntimeLog.mockReturnValueOnce(first.promise)

    const wrapper = mountedDialog()
    await wrapper.setProps({ open: true })
    await flushPromises()
    first.resolve(chunkOf('app-2.log', 0, 100, 500, 'FROM-FILE-2'))
    await flushPromises()

    // 在 app-2 上还有一笔在途读取时切到 app-1：迟到分块必须被丢弃。
    readRuntimeLog.mockImplementation((name: string, offset = 0) =>
      Promise.resolve(chunkOf(name, offset, Math.min(offset + CHUNK, 500), 500, 'D0')),
    )
    const pendingOnFile2 = deferred<Chunk>()
    readRuntimeLog.mockReturnValueOnce(pendingOnFile2.promise)
    clickLoadMore()
    await flushPromises()
    const vm = wrapper.vm as unknown as { current: string }
    vm.current = 'app-1.log'
    await flushPromises()
    // 切换后内容重新从新文件首块读起。
    expect(document.body.querySelector('pre')?.textContent).toContain('D0')

    pendingOnFile2.resolve(chunkOf('app-2.log', 100, 200, 500, 'STALE-FILE-2'))
    await flushPromises()
    expect(document.body.querySelector('pre')?.textContent).not.toContain('STALE-FILE-2')
    wrapper.unmount()
  })
})

interface ListData {
  dir: string
  retentionDays: number
  files: LogFileInfo[]
}

interface DialogVm {
  dir: string
  current: string
  files: LogFileInfo[]
  error: string
  loading: boolean
}

describe('RuntimeLogsDialog 列表请求迟到响应失效', () => {
  it('关闭重开后迟到的列表响应不覆盖当前状态', async () => {
    const staleList = deferred<ListData>()
    listRuntimeLogs.mockReturnValueOnce(staleList.promise)
    listRuntimeLogs.mockResolvedValue({
      dir: '/fresh',
      retentionDays: 3,
      files: [{ name: 'fresh.log', size: 10, modified_at: 0 }],
    })
    readRuntimeLog.mockImplementation((name: string, offset = 0) =>
      Promise.resolve(chunkOf(name, offset, 10, 10, 'FRESH')),
    )

    const wrapper = mountedDialog()
    await wrapper.setProps({ open: true })
    await flushPromises() // 第一轮列表请求在途

    // 关闭再重开：第二轮列表已经完成，第一轮属于迟到响应。
    await wrapper.setProps({ open: false })
    await wrapper.setProps({ open: true })
    await flushPromises()

    const vm = wrapper.vm as unknown as DialogVm
    expect(vm.dir).toBe('/fresh')
    expect(vm.current).toBe('fresh.log')
    expect(document.body.querySelector('pre')?.textContent).toContain('FRESH')

    staleList.resolve({
      dir: '/stale',
      retentionDays: 7,
      files: [{ name: 'stale.log', size: 99, modified_at: 0 }],
    })
    await flushPromises()

    expect(vm.dir).toBe('/fresh')
    expect(vm.files.map((file) => file.name)).toEqual(['fresh.log'])
    expect(vm.current).toBe('fresh.log')
    expect(vm.loading).toBe(false)
    expect(document.body.querySelector('pre')?.textContent).toContain('FRESH')
    wrapper.unmount()
  })

  it('关闭后迟到的列表请求失败不再写入错误', async () => {
    const staleList = deferred<ListData>()
    listRuntimeLogs.mockReturnValueOnce(staleList.promise)

    const wrapper = mountedDialog()
    await wrapper.setProps({ open: true })
    await flushPromises()
    await wrapper.setProps({ open: false })

    staleList.reject(new Error('网络断了'))
    await flushPromises()

    const vm = wrapper.vm as unknown as DialogVm
    expect(vm.error).toBe('')
    expect(vm.loading).toBe(false)
    wrapper.unmount()
  })
})

describe('RuntimeLogsDialog 分块读取总上限', () => {
  it('超过总上限后停止读取并显示截断', async () => {
    const huge = 200 * CHUNK
    listRuntimeLogs.mockResolvedValue({
      dir: '/logs',
      retentionDays: 7,
      files: [{ name: 'big.log', size: huge, modified_at: 0 }],
    })
    readRuntimeLog.mockImplementation((name: string, offset: number) =>
      Promise.resolve(chunkOf(name, offset, offset + CHUNK, huge, 'x'.repeat(10))),
    )

    const wrapper = mountedDialog()
    await wrapper.setProps({ open: true })
    await flushPromises()

    const vm = wrapper.vm as unknown as { hasMore: boolean; truncated: boolean; loadMore: () => Promise<void> }
    for (let i = 0; i < 200 && vm.hasMore; i += 1) {
      await vm.loadMore()
      await flushPromises()
    }

    // 到达总上限即停止：不会把 12.5MB 全部翻完。
    expect(vm.truncated).toBe(true)
    expect(readRuntimeLog.mock.calls.length).toBeLessThanOrEqual(40)
    const loadMoreBtn = Array.from(document.body.querySelectorAll('button')).find((item) =>
      (item.textContent ?? '').replace(/\s+/g, '').includes('加载更多'),
    )
    expect((loadMoreBtn as HTMLButtonElement | undefined)?.disabled).toBe(true)
    wrapper.unmount()
  })
})
