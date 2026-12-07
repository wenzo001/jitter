/**
 * 硬要求：数据展示模板「不管数据怎么样都不能报错」。
 *
 * 这里专门喂脏数据 / 缺字段 / 类型全错的数据，断言：
 * 1. store 归一化后字段都是安全类型；
 * 2. 看板块/迷你图渲染不抛错、不出现任何"缺少数据"提示；
 * 3. 面板拿到畸形响应也不会炸。
 */
import { describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { i18n } from '@/i18n'
import ViewBlock from '@/components/view/ViewBlock.vue'
import ViewSpark from '@/components/view/ViewSpark.vue'
import DataViewPanel from '@/components/view/DataViewPanel.vue'
import { normalizeTaskView, useViewStore } from '@/stores/view'
import type { ResolvedBlock } from '@/types/view'

const { getTaskView, runTask } = vi.hoisted(() => ({
  getTaskView: vi.fn(),
  runTask: vi.fn(),
}))

vi.mock('@/api/view', () => ({
  getTaskView: (...args: unknown[]) => getTaskView(...args),
  previewTaskView: vi.fn(),
  listViewTemplates: vi.fn().mockResolvedValue({ templates: [] }),
  createViewTemplate: vi.fn(),
  updateViewTemplate: vi.fn(),
  deleteViewTemplate: vi.fn(),
  duplicateViewTemplate: vi.fn(),
  resetViewTemplate: vi.fn(),
  inferViewTemplate: vi.fn(),
}))

vi.mock('@/api/tasks', () => ({
  runTask: (...args: unknown[]) => runTask(...args),
  listTasks: vi.fn(),
  reorderTasks: vi.fn(),
  listLogs: vi.fn(),
  getLogDetail: vi.fn(),
}))

const GARBAGE = [
  null,
  undefined,
  'string',
  42,
  [],
  {},
  { enabled: 'yes', card: 'nope', blocks: 1, warnings: 'x', template: 7 },
  { enabled: true, card: [null, 1, 'x', {}], blocks: [null, {}, { kind: 1 }, { kind: 'table' }] },
]

function mountBlock(block: ResolvedBlock) {
  return mount(ViewBlock, {
    props: { block },
    global: { plugins: [i18n, createPinia()] },
  })
}

describe('看板数据的防御式归一化', () => {
  it('任何畸形响应都能归一化成安全结构', () => {
    for (const raw of GARBAGE) {
      const view = normalizeTaskView(raw)
      expect(Array.isArray(view.card)).toBe(true)
      expect(Array.isArray(view.blocks)).toBe(true)
      expect(Array.isArray(view.warnings)).toBe(true)
      expect(typeof view.enabled).toBe('boolean')
      expect(typeof view.stale).toBe('boolean')
    }
    const fromGarbage = normalizeTaskView({
      enabled: true,
      card: [null, { label: 'x', text: '1%' }],
      blocks: [null, { kind: 'table' }, { kind: 1 }],
    })
    expect(fromGarbage.card).toHaveLength(1)
    expect(fromGarbage.blocks).toHaveLength(1)
  })

  it('store 收到畸形响应也不抛错', async () => {
    setActivePinia(createPinia())
    const store = useViewStore()
    getTaskView.mockReset()
    getTaskView.mockResolvedValueOnce({ enabled: true } as never)
    await store.load('t1')
    expect(store.view?.card).toEqual([])
    expect(store.view?.blocks).toEqual([])
    expect(store.error).toBeNull()
  })
})

describe('看板块的防御式渲染', () => {
  it('body 为 null / 类型全错时不抛错', () => {
    const blocks = [
      { kind: 'table', body: null },
      { kind: 'table', body: { columns: 'x', rows: 'y' } },
      { kind: 'table', body: { rows: [null, [null, 1, 'x'], 'nope'] } },
      { kind: 'fields', body: { items: [null, {}, 'x'] } },
      { kind: 'kpi', body: { items: null } },
      { kind: 'status', body: { item: null } },
      { kind: 'trend', body: { points: [null, {}, 'x', { x: Number.NaN, y: 1 }] } },
      { kind: 'text', body: { text: 12345 } },
    ] as unknown as ResolvedBlock[]
    for (const block of blocks) {
      const wrapper = mountBlock(block)
      // 没有抛错即可；顺带确认不会出现"缺少数据"之类的提示。
      expect(wrapper.text()).not.toContain('缺少')
      wrapper.unmount()
    }
  })

  it('迷你图点数据畸形也不抛错', () => {
    const wrapper = mount(ViewSpark, {
      props: { points: [{ x: 0, y: 0 }, null, { x: 'a', y: 1 }, {}] as never },
      global: { plugins: [i18n, createPinia()] },
    })
    expect(wrapper.find('path').attributes('d')).toContain('M')
    wrapper.unmount()
  })

  it('面板拿到畸形看板数据时不崩', async () => {
    setActivePinia(createPinia())
    getTaskView.mockReset()
    getTaskView.mockResolvedValue({ enabled: true, card: null, blocks: 'x' } as never)
    runTask.mockReset()
    runTask.mockResolvedValue({ ok: true })
    const wrapper = mount(DataViewPanel, {
      props: { taskId: 't1', taskName: 'x' },
      global: { plugins: [i18n, createPinia()] },
    })
    await flushPromises()
    expect(wrapper.text()).not.toContain('缺少')
    wrapper.unmount()
  })
})
