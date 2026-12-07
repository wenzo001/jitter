/**
 * 展示型任务的卡片：指标徽标 + 「立即查询」文案（普通任务仍是「立即执行」）。
 */
import { describe, expect, it, vi } from 'vitest'
import { mount } from '@vue/test-utils'
import { createPinia } from 'pinia'
import type { Task } from '@/types/task'
import { i18n } from '@/i18n'
import TaskCard from '@/components/task/TaskCard.vue'

vi.mock('@/api/tasks', () => ({
  listTasks: vi.fn(),
  reorderTasks: vi.fn(),
  listLogs: vi.fn(),
  getLogDetail: vi.fn(),
}))

function taskFixture(overrides: Partial<Task>): Task {
  return {
    id: 't1',
    name: '额度查询',
    status: 'active',
    schedule_kind: 'daily',
    window_start: '09:00',
    window_end: '10:00',
    next_run_at: Date.now() + 60_000,
    running: false,
    precheck_enabled: 0,
    notify_enabled: 0,
    schedule_error: null,
    last_run: null,
    view_enabled: 0,
    view_template_id: null,
    view_template: null,
    view_card_fields: null,
    ...overrides,
  } as unknown as Task
}

function mountCard(task: Task) {
  return mount(TaskCard, {
    props: { task, now: Date.now(), selected: false },
    global: { plugins: [i18n, createPinia()] },
  })
}

describe('TaskCard 数据展示', () => {
  it('展示型任务显示「立即查询」', () => {
    const wrapper = mountCard(taskFixture({ view_enabled: 1 }))
    expect(wrapper.text()).toContain('立即查询')
    expect(wrapper.text()).not.toContain('立即执行')
  })

  it('普通任务保持「立即执行」', () => {
    const wrapper = mountCard(taskFixture({ view_enabled: 0 }))
    expect(wrapper.text()).toContain('立即执行')
  })

  it('渲染后端算好的指标徽标', () => {
    const wrapper = mountCard(
      taskFixture({
        view_enabled: 1,
        view_card: [
          { label: 'flash', text: '1.81%', full: '3.62M / 200M (1.81%)' },
          { label: 'pro', text: '0.00%' },
        ],
      }),
    )
    expect(wrapper.findAll('.view-badge')).toHaveLength(2)
    expect(wrapper.text()).toContain('1.81%')
  })

  it('徽标计算失败时给出可读提示', () => {
    const wrapper = mountCard(
      taskFixture({ view_enabled: 1, view_card: [], view_card_error: '模板有问题' }),
    )
    expect(wrapper.text()).toContain('看板数据不可用')
  })
})
