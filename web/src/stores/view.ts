/**
 * 数据展示看板的状态。
 *
 * 刷新语义（见计划文档「刷新策略」）：
 * - `silent: true` 时不碰 `loading`，旧数据一直留在屏幕上，数字直接替换；
 * - 静默刷新失败不弹错，只记 `lastError` + 保留旧数据；
 * - 切任务时才清空旧数据，避免把上一个任务的数字短暂显示给新任务。
 */
import { defineStore } from 'pinia'
import { computed, ref } from 'vue'
import { getTaskView } from '@/api/view'
import type { TaskView } from '@/types/view'

export const useViewStore = defineStore('view', () => {
  const taskId = ref<string | null>(null)
  const view = ref<TaskView | null>(null)
  const loading = ref(false)
  const refreshing = ref(false)
  const error = ref<string | null>(null)
  const updatedAt = ref<number | null>(null)

  /** 请求序号：慢请求回来时如果已经切了任务，直接丢弃。 */
  let sequence = 0

  const enabled = computed(() => view.value?.enabled === true)

  async function load(id: string | null, options: { silent?: boolean } = {}): Promise<void> {
    if (!id) {
      clear()
      return
    }
    const switching = taskId.value !== id
    if (switching) {
      view.value = null
      error.value = null
      updatedAt.value = null
    }
    taskId.value = id
    const current = ++sequence
    const silent = options.silent === true && !switching
    if (silent) refreshing.value = true
    else loading.value = true
    try {
      const data = await getTaskView(id)
      if (current !== sequence) return
      view.value = data
      error.value = null
      updatedAt.value = Date.now()
    } catch (err) {
      if (current !== sequence) return
      error.value = err instanceof Error ? err.message : String(err)
      // 静默刷新失败：保留旧数据，只记错误。
    } finally {
      if (current === sequence) {
        loading.value = false
        refreshing.value = false
      }
    }
  }

  function clear(): void {
    sequence += 1
    taskId.value = null
    view.value = null
    error.value = null
    updatedAt.value = null
    loading.value = false
    refreshing.value = false
  }

  return { taskId, view, loading, refreshing, error, updatedAt, enabled, load, clear }
})
