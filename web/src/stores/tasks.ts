import { defineStore } from 'pinia'
import { computed, ref } from 'vue'
import { listTasks, reorderTasks } from '@/api/tasks'
import type { Task } from '@/types/task'

export const useTasksStore = defineStore('tasks', () => {
  const tasks = ref<Task[]>([])
  const selectedId = ref<string | null>(null)
  const loading = ref(false)
  /** 每秒推进一次，用于「执行中 · 已 x 秒」徽标。 */
  const now = ref(Date.now())

  /**
   * 竞态防护（阶段 9）：
   * - generation：每次本地写入（重排 / 服务端身份 upsert）都推进版本号，
   *   迟到的旧响应发现版本不一致就整包丢弃，不覆盖新状态；
   * - inflight：并发触发的刷新合并为同一轮请求，避免互相踩踏。
   */
  let generation = 0
  let loadRequest = 0
  let inflight: Promise<void> | null = null
  /** 排序请求按调用顺序串行发送，并只采用最新一次调用的响应。 */
  let orderSeq = 0
  let orderChain: Promise<void> = Promise.resolve()

  const selectedTask = computed(
    () => tasks.value.find((task) => task.id === selectedId.value) ?? null,
  )

  function select(id: string | null): void {
    if (selectedId.value === id) return
    selectedId.value = id
  }

  function load(force = false): Promise<void> {
    if (inflight && !force) return inflight
    const gen = ++generation
    const request = ++loadRequest
    loading.value = true
    let pending!: Promise<void>
    pending = (async () => {
      try {
        const data = await listTasks()
        if (gen !== generation) return
        const next = data.tasks ?? []
        const previous = selectedId.value
        tasks.value = next
        if (previous && !next.some((task) => task.id === previous)) {
          selectedId.value = next[0]?.id ?? null
        } else if (!previous && next.length > 0) {
          selectedId.value = next[0].id
        }
      } finally {
        if (request === loadRequest) loading.value = false
        if (inflight === pending) inflight = null
      }
    })()
    inflight = pending
    return pending
  }

  function tick(): void {
    now.value = Date.now()
  }

  function applyOrder(ids: string[]): Promise<void> {
    const seq = ++orderSeq
    const previous = tasks.value
    // 先按目标顺序乐观更新，下一次键盘/拖拽移动才基于新顺序计算。
    const byId = new Map(previous.map((task) => [task.id, task]))
    const optimistic = ids
      .map((id) => byId.get(id))
      .filter((task): task is Task => Boolean(task))
    if (optimistic.length === previous.length && optimistic.length === ids.length) {
      tasks.value = optimistic
    }
    // 重排是本地新状态：作废在途的旧列表响应。
    generation += 1
    inflight = null
    const run = orderChain.then(async () => {
      const data = await reorderTasks(ids)
      if (seq !== orderSeq) return
      tasks.value = data.tasks ?? tasks.value
      generation += 1
      inflight = null
    })
    // 失败不能让后续排队的排序请求卡死。
    orderChain = run.then(
      () => undefined,
      () => undefined,
    )
    return run.catch((error) => {
      if (seq !== orderSeq) return
      // 最新一次排序失败：恢复到请求前顺序，由调用方刷新/提示。
      tasks.value = previous
      throw error
    })
  }

  /** 保存成功后以服务端返回的身份直接更新列表（列表刷新失败时的兜底）。 */
  function upsert(task: Task): void {
    generation += 1
    inflight = null
    const index = tasks.value.findIndex((item) => item.id === task.id)
    if (index >= 0) {
      tasks.value = tasks.value.map((item) => (item.id === task.id ? task : item))
    } else {
      tasks.value = [...tasks.value, task]
    }
    selectedId.value = task.id
  }

  return {
    tasks,
    selectedId,
    selectedTask,
    loading,
    now,
    select,
    load,
    tick,
    applyOrder,
    upsert,
  }
})
