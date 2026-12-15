<script setup lang="ts">
import { computed, onBeforeUnmount, ref } from 'vue'
import type { Task } from '@/types/task'
import TaskCard from './TaskCard.vue'

const props = defineProps<{
  tasks: Task[]
  selectedId: string | null
  now: number
  busyId?: string | null
}>()

const emit = defineEmits<{
  select: [id: string]
  run: [task: Task]
  edit: [task: Task]
  copy: [task: Task]
  test: [task: Task]
  pause: [task: Task]
  resumePause: [task: Task]
  stop: [task: Task]
  start: [task: Task]
  remove: [task: Task]
  reorder: [ids: string[]]
}>()

/**
 * 拖拽排序（Pointer Events）。
 *
 * 之前的实现用 HTML5 拖放：只有鼠标能拖、拖动时只有半透明幽灵、并且在触屏上完全不可用。
 * 这里改为：
 *   - 按下把手即开始，1:1 跟随指针（含抓取点偏移），不等待任何动画；
 *   - 松手前用 Apple 的动量投影（decelerationRate=0.998）算出「将要落在哪里」，
 *     再吸附到最近的插入点，并继承松手速度；
 *   - 真正移动发生在松手时（沿用 reorder emit），拖拽过程中只移动视觉、不改数据；
 *   - 键盘用户仍可在把手上按 ↑ / ↓ 逐项移动，Esc 取消拖拽。
 */
const listEl = ref<HTMLElement | null>(null)
/** 当前正在拖动的插入点：插到哪张卡之前；null 表示末尾。 */
const dropBeforeId = ref<string | null>(null)
const dropAtEnd = ref(false)
const dragOffset = ref(0)

interface DragState {
  id: string
  pointerId: number
  /** 指针按下时的 Y。 */
  startY: number
  /** 卡片顶边相对列表滚动内容的坐标（不受列表滚动影响）。 */
  cardContentTop: number
  /** 指针最近一次位置与时间，用于计算松手速度。 */
  lastY: number
  lastT: number
  /** 平滑后的指针速度（px/s）。 */
  velocity: number
}

const drag = ref<DragState | null>(null)
const dragId = computed(() => drag.value?.id ?? null)

/** 指针停住超过这个时间就认为速度归零，别让松手前的小修正带着旧速度。 */
const STILL_MS = 80

/** Apple《Designing Fluid Interfaces》里的动量投影公式。 */
function project(initialVelocity: number, decelerationRate = 0.998): number {
  if (!Number.isFinite(initialVelocity) || initialVelocity === 0) return 0
  return ((initialVelocity / 1000) * decelerationRate) / (1 - decelerationRate)
}

/** 当前这一帧里卡片顶边在视口中的位置（列表可能被滚动了）。 */
function cardTopInViewport(state: DragState): number {
  const list = listEl.value
  if (!list) return 0
  return list.getBoundingClientRect().top + state.cardContentTop - list.scrollTop
}

function slotOf(id: string): HTMLElement | null {
  const slots = listEl.value?.querySelectorAll<HTMLElement>('.task-slot') ?? []
  for (const slot of slots) {
    if (slot.dataset.taskId === id) return slot
  }
  return null
}

/** 根据「卡片顶边会落在哪里」更新插入指示线。 */
function updateDropTarget(projectedCardTop: number): void {
  const source = drag.value?.id
  if (!source) return
  const rest = props.tasks.filter((task) => task.id !== source)
  let before: string | null = null
  let atEnd = true
  for (const task of rest) {
    const slot = slotOf(task.id)
    if (!slot) continue
    const rect = slot.getBoundingClientRect()
    if (projectedCardTop < rect.top + rect.height / 2) {
      before = task.id
      atEnd = false
      break
    }
  }
  dropBeforeId.value = before
  dropAtEnd.value = atEnd
}

function resetDrag(): void {
  const state = drag.value
  if (state) {
    const handle = slotOf(state.id)?.querySelector<HTMLElement>('.drag-handle')
    handle?.removeEventListener('lostpointercapture', onLostPointerCapture)
    if (handle?.hasPointerCapture?.(state.pointerId)) {
      handle.releasePointerCapture(state.pointerId)
    }
  }
  drag.value = null
  dragOffset.value = 0
  dropBeforeId.value = null
  dropAtEnd.value = false
  window.removeEventListener('keydown', onDragKeyDown)
  window.removeEventListener('pointerup', onWindowPointerUp)
  window.removeEventListener('pointercancel', onWindowPointerCancel)
}

function onDragKeyDown(event: KeyboardEvent): void {
  if (event.key === 'Escape' && drag.value) {
    event.preventDefault()
    resetDrag()
  }
}

/*
 * 窗口级兜底：拖动中如果 handle 被移出 DOM（比如轮询把列表清空、切到另一栏），
 * 仅靠 .task-list 上的 pointerup 会收不到事件，drag 状态就会卡住、之后再也拖不动。
 */
function onWindowPointerUp(event: PointerEvent): void {
  if (drag.value?.pointerId === event.pointerId) onPointerUp(event)
}

function onWindowPointerCancel(event: PointerEvent): void {
  if (drag.value?.pointerId === event.pointerId) resetDrag()
}

function onLostPointerCapture(event: PointerEvent): void {
  if (drag.value?.pointerId === event.pointerId) resetDrag()
}

function onPointerDown(event: PointerEvent): void {
  // 鼠标只响应左键；触屏 / 触控笔没有 button 概念（button 仍为 0）。
  if (event.pointerType === 'mouse' && event.button !== 0) return
  if (drag.value) return
  const target = event.target as HTMLElement | null
  const handle = target?.closest<HTMLElement>('.drag-handle')
  if (!handle) return
  const slot = handle.closest<HTMLElement>('.task-slot')
  const id = slot?.dataset.taskId
  if (!slot || !id) return

  const card = slot.querySelector<HTMLElement>('.task-card') ?? slot
  const rect = card.getBoundingClientRect()
  const list = listEl.value
  const listTop = list?.getBoundingClientRect().top ?? 0
  const listScroll = list?.scrollTop ?? 0
  event.preventDefault()
  try {
    handle.setPointerCapture(event.pointerId)
  } catch {
    // 某些环境（例如合成事件）不支持指针捕获：后续事件仍会冒泡到列表，不影响功能。
  }

  drag.value = {
    id,
    pointerId: event.pointerId,
    startY: event.clientY,
    cardContentTop: rect.top - listTop + listScroll,
    lastY: event.clientY,
    lastT: performance.now(),
    velocity: 0,
  }
  dragOffset.value = 0
  dropBeforeId.value = null
  dropAtEnd.value = false
  window.addEventListener('keydown', onDragKeyDown)
  window.addEventListener('pointerup', onWindowPointerUp)
  window.addEventListener('pointercancel', onWindowPointerCancel)
  handle.addEventListener('lostpointercapture', onLostPointerCapture)
}

function onPointerMove(event: PointerEvent): void {
  const state = drag.value
  if (!state || event.pointerId !== state.pointerId) return
  event.preventDefault()

  const now = performance.now()
  const dt = now - state.lastT
  // 停住一段时间后旧的平滑速度已经不代表当前手势了，先清零再按新移动重新算。
  if (dt > STILL_MS) state.velocity = 0
  if (dt > 0) {
    const instant = ((event.clientY - state.lastY) / dt) * 1000
    // 轻度低通，避免单帧抖动把松手目标甩出去。
    state.velocity = state.velocity === 0 ? instant : state.velocity * 0.3 + instant * 0.7
  }
  state.lastY = event.clientY
  state.lastT = now

  dragOffset.value = event.clientY - state.startY
  const projectedTop =
    cardTopInViewport(state) + dragOffset.value + project(state.velocity)
  updateDropTarget(projectedTop)
}

function onPointerUp(event: PointerEvent): void {
  const state = drag.value
  if (!state || event.pointerId !== state.pointerId) return
  // 指针停住一段时间再松手 → 速度视为 0，不做投射。
  const idle = performance.now() - state.lastT > STILL_MS
  const velocity = idle ? 0 : state.velocity
  // 用 pointerup 自带的坐标，避免最后一个 pointermove 之后指针又动了一点。
  const offset = event.clientY - state.startY
  dragOffset.value = offset
  const projectedTop = cardTopInViewport(state) + offset + project(velocity)
  updateDropTarget(projectedTop)

  const source = state.id
  const restIds = props.tasks.map((task) => task.id).filter((id) => id !== source)
  const originalIndex = props.tasks.findIndex((task) => task.id === source)

  let insertIndex = restIds.length
  if (!dropAtEnd.value && dropBeforeId.value) {
    const index = restIds.indexOf(dropBeforeId.value)
    if (index >= 0) insertIndex = index
  }

  resetDrag()

  // 插入位置等于原位置 → 顺序没变，不写库（避免无意义的保存 / 提示）。
  if (originalIndex >= 0 && insertIndex !== originalIndex) {
    const ids = [...restIds]
    ids.splice(Math.min(insertIndex, ids.length), 0, source)
    emit('reorder', ids)
  }
}

function onPointerCancel(event: PointerEvent): void {
  if (drag.value?.pointerId === event.pointerId) resetDrag()
}

function moveBy(task: Task, delta: number): void {
  const ids = props.tasks.map((entry) => entry.id)
  const index = ids.indexOf(task.id)
  const next = index + delta
  if (index < 0 || next < 0 || next >= ids.length) return
  ids.splice(index, 1)
  ids.splice(next, 0, task.id)
  emit('reorder', ids)
}

onBeforeUnmount(() => {
  // 卸载时也要清掉窗口级监听与可能残留的拖动状态。
  resetDrag()
})
</script>

<template>
  <div v-if="tasks.length === 0" class="empty">
    {{ $t('task.empty') }}
  </div>
  <div
    v-else
    ref="listEl"
    class="task-list"
    :class="{ 'is-drop-end': dropAtEnd, 'is-dragging': dragId !== null }"
    @pointerdown="onPointerDown"
    @pointermove="onPointerMove"
    @pointerup="onPointerUp"
    @pointercancel="onPointerCancel"
  >
    <div
      v-for="task in tasks"
      :key="task.id"
      :data-task-id="task.id"
      :class="{
        'is-insert-before': dropBeforeId === task.id,
        'is-dragging': dragId === task.id,
      }"
      class="task-slot"
      :style="
        dragId === task.id
          ? { transform: `translate3d(0, ${dragOffset}px, 0)` }
          : undefined
      "
    >
      <TaskCard
        :task="task"
        :now="now"
        :selected="task.id === selectedId"
        :busy="busyId === task.id"
        @select="emit('select', $event)"
        @run="emit('run', $event)"
        @edit="emit('edit', $event)"
        @copy="emit('copy', $event)"
        @test="emit('test', $event)"
        @pause="emit('pause', $event)"
        @resume-pause="emit('resumePause', $event)"
        @stop="emit('stop', $event)"
        @start="emit('start', $event)"
        @remove="emit('remove', $event)"
        @move="moveBy"
      />
    </div>
  </div>
</template>

<style scoped>
/* 拖动排序：卡片上/下边缘的吸附指示线（从中间展开的小动画）。 */
.task-slot {
  position: relative;
}

.task-slot.is-dragging {
  z-index: 5;
  transition: none;
  will-change: transform;
}

.task-slot.is-dragging :deep(.task-card) {
  border-color: var(--border-strong);
  box-shadow: var(--shadow-lg);
  cursor: grabbing;
  transition:
    box-shadow var(--duration-fast) var(--ease-out),
    border-color var(--duration-fast) var(--ease-out);
}

.task-slot::before {
  content: '';
  position: absolute;
  left: 2px;
  right: 2px;
  top: -6px;
  height: 3px;
  border-radius: 999px;
  background: var(--accent);
  opacity: 0;
  transform: scaleX(0);
  transition:
    opacity var(--duration-fast) var(--ease-out),
    transform var(--duration-base) var(--ease-spring);
  pointer-events: none;
  z-index: 2;
}

.task-slot.is-insert-before::before {
  opacity: 1;
  transform: scaleX(1);
}

.task-list.is-dragging {
  user-select: none;
  cursor: grabbing;
  /* 拖动时暂时不要滚动，避免手指滑动误触列表滚动。 */
  overscroll-behavior: contain;
}

.task-list.is-drop-end::after {
  content: '';
  display: block;
  height: 3px;
  margin-top: 1px;
  border-radius: 999px;
  background: var(--accent);
  animation: drop-end-in var(--duration-base) var(--ease-out);
}

@keyframes drop-end-in {
  from {
    opacity: 0;
    transform: scaleX(0.2);
  }
  to {
    opacity: 1;
    transform: scaleX(1);
  }
}
</style>
