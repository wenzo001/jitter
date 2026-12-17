/**
 * 清理日志弹窗范围切换回归：
 * - 初始预检还在途时切到「全部任务」，旧任务的预检响应不能覆盖新范围；
 * - 新范围预检返回前不能展示旧范围内容/执行按钮（避免按错误范围删除）。
 */
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { defineComponent } from 'vue'
import { i18n } from '@/i18n'
import CleanupLogsDialog from '@/components/dialogs/CleanupLogsDialog.vue'
import type { CleanupPreview } from '@/types/system'

const { cleanupPreview, cleanupLogs } = vi.hoisted(() => ({
  cleanupPreview: vi.fn(),
  cleanupLogs: vi.fn(),
}))

vi.mock('@/api/system', () => ({
  cleanupPreview: (...args: unknown[]) => cleanupPreview(...args),
  cleanupLogs: (...args: unknown[]) => cleanupLogs(...args),
}))

function preview(total: number): CleanupPreview {
  return {
    generated_at: 1000,
    total_count: total,
    total_bytes: 2048,
    oldest_executed_at: 1000,
    newest_executed_at: 2000,
    storage: { db_bytes: 1024, wal_bytes: 1024, shm_bytes: 0, total_bytes: 2048 },
    options: [{ days: 30, label: '30 天', cutoff: 500, count: total, bytes: 2048 }],
    all: { count: total, bytes: 2048, oldest: 1000, newest: 2000 },
  }
}

function deferred<T>() {
  let resolve!: (value: T) => void
  const promise = new Promise<T>((r) => (resolve = r))
  return { promise, resolve }
}

const RadioGroupStub = defineComponent({
  name: 'ARadioGroup',
  emits: ['update:value'],
  template: `
    <div class="radio-group">
      <button class="opt-task" @click="$emit('update:value', 'task')">task</button>
      <button class="opt-all" @click="$emit('update:value', 'all')">all</button>
      <slot />
    </div>
  `,
})

const ButtonStub = defineComponent({
  name: 'AButton',
  props: { disabled: Boolean },
  emits: ['click'],
  template: `<button :disabled="disabled" @click="$emit('click', $event)"><slot /></button>`,
})

const passThrough = (name: string) =>
  defineComponent({
    name,
    template: '<div><slot /></div>',
  })

function mountDialog() {
  const pinia = createPinia()
  setActivePinia(pinia)
  return mount(CleanupLogsDialog, {
    props: { open: false, taskId: 't1', taskName: '任务一' },
    global: {
      plugins: [i18n, pinia],
      stubs: {
        'a-modal': passThrough('AModal'),
        'a-radio-group': RadioGroupStub,
        'a-radio': passThrough('ARadio'),
        'a-alert': defineComponent({
          name: 'AAlert',
          props: { message: String },
          template: '<div class="alert">{{ message }}</div>',
        }),
        'a-descriptions': passThrough('ADescriptions'),
        'a-descriptions-item': passThrough('ADescriptionsItem'),
        'a-button': ButtonStub,
        'a-checkbox': passThrough('ACheckbox'),
        'a-input': defineComponent({ name: 'AInput', template: '<input />' }),
        'a-spin': passThrough('ASpin'),
        'a-result': passThrough('AResult'),
      },
    },
  })
}

describe('CleanupLogsDialog 范围切换竞态', () => {
  beforeEach(() => {
    cleanupPreview.mockReset()
    cleanupLogs.mockReset()
  })

  it('初始预检途中切到全部任务：旧任务响应被丢弃，不会展示成全部预览', async () => {
    const taskPreview = deferred<CleanupPreview>()
    const allPreview = deferred<CleanupPreview>()
    cleanupPreview.mockImplementation((taskId: string | null) =>
      taskId === 't1' ? taskPreview.promise : allPreview.promise,
    )

    const wrapper = mountDialog()
    await wrapper.setProps({ open: true })
    await flushPromises()
    expect(cleanupPreview).toHaveBeenCalledWith('t1')

    // 初始预检还没回来，用户切到「全部任务」。
    const setupState = (wrapper.vm as any).$.setupState
    setupState.scope = 'all'
    await flushPromises()
    expect(cleanupPreview).toHaveBeenLastCalledWith(null)

    // 旧任务的响应先到：不能覆盖页面，也不能出现可执行按钮。
    taskPreview.resolve(preview(11))
    await flushPromises()
    expect(wrapper.text()).not.toContain('11')
    expect(wrapper.findAll('button').some((button) => button.text().includes('清理'))).toBe(false)

    // 新范围响应到达后才展示对应统计。
    allPreview.resolve(preview(99))
    await flushPromises()
    expect(wrapper.text()).toContain('99')
    expect(wrapper.findAll('button').some((button) => button.text().includes('清理'))).toBe(true)
    wrapper.unmount()
  })

  it('旧范围较晚返回也不会覆盖已经生效的新范围预览', async () => {
    const taskPreview = deferred<CleanupPreview>()
    const allPreview = deferred<CleanupPreview>()
    cleanupPreview.mockImplementation((taskId: string | null) =>
      taskId === 't1' ? taskPreview.promise : allPreview.promise,
    )

    const wrapper = mountDialog()
    await wrapper.setProps({ open: true })
    await flushPromises()
    const setupState = (wrapper.vm as any).$.setupState
    setupState.scope = 'all'
    await flushPromises()

    allPreview.resolve(preview(99))
    await flushPromises()
    expect(wrapper.text()).toContain('99')

    taskPreview.resolve(preview(11))
    await flushPromises()
    expect(wrapper.text()).toContain('99')
    expect(wrapper.text()).not.toContain('11')
    wrapper.unmount()
  })
})
