<script setup lang="ts">
import { computed, h } from 'vue'
import { useI18n } from 'vue-i18n'
import type { MenuInfo, MenuProps } from 'antdv-next'
import type { Task } from '@/types/task'
import ConditionBadge from './ConditionBadge.vue'
import {
  formatTime,
  formatDay,
  formatElapsed,
  formatRelative,
  formatTimeout,
  pauseStateOf,
  calendarDays,
} from '@/utils/format'
import { formatSchedule, isCrossMidnight } from '@/utils/schedule'
import { conditionSummary } from '@/utils/condition'
import { taskStatusKind, type TaskStatusKind } from '@/utils/taskStatus'
import ViewBadges from '@/components/view/ViewBadges.vue'
import Icon from '@/components/common/Icon.vue'

const props = defineProps<{
  task: Task
  now: number
  selected: boolean
  busy?: boolean
}>()

const emit = defineEmits<{
  select: [id: string]
  run: [task: Task]
  edit: [task: Task]
  /** 复制任务：把整份配置复制一份作为新任务。 */
  copy: [task: Task]
  test: [task: Task]
  pause: [task: Task]
  resumePause: [task: Task]
  stop: [task: Task]
  start: [task: Task]
  remove: [task: Task]
  move: [task: Task, delta: number]
}>()

const { t } = useI18n()

const pause = computed(() => (props.task.status === 'active' ? pauseStateOf(props.task, props.now) : null))

/**
 * 卡片要表达的状态：执行中 > 暂停中 > 已停止 > 已启用。
 *
 * 复制出来的新任务默认是 stopped（见 TaskForm 的 copyDraft 分支），
 * 所以「停用」必须在卡面上非常显眼，否则用户会以为它已经在跑了。
 */
const statusKind = computed<TaskStatusKind>(() => taskStatusKind(props.task, props.now))

/** 停用 / 暂停：整卡灰化。 */
const inactive = computed(() => statusKind.value === 'stopped' || statusKind.value === 'paused')

const statusTag = computed(() => {
  const tags = {
    running: {
      color: 'processing',
      text: t('task.statusRunning'),
      title: t('task.statusRunningTitle'),
    },
    paused: {
      color: 'warning',
      text: t('task.statusPaused'),
      title: t('task.statusPausedTitle'),
    },
    stopped: {
      color: 'default',
      text: t('task.statusStopped'),
      title: t('task.statusStoppedTitle'),
    },
    active: {
      color: 'success',
      text: t('task.statusActive'),
      title: t('task.statusActiveTitle'),
    },
  } as const
  return tags[statusKind.value]
})

/**
 * 上一次执行：成功 / 失败 / 未满足成功条件。
 *
 * 卡面上只留「结果 + 多久之前」一行，其余细节（准确时间、触发方式、
 * 状态码、耗时）放进 title 提示，鼠标悬停才看——这样卡片密度低、一眼扫得完。
 */
const lastRun = computed(() => {
  const run = props.task.last_run
  if (!run) return null
  const meta =
    run.outcome === 'success'
      ? { color: 'success', text: t('task.lastSuccess') }
      : run.outcome === 'condition_miss'
        ? { color: 'warning', text: t('task.lastConditionMiss') }
        : { color: 'error', text: t('task.lastFailed') }
  const source =
    run.runSource === 'manual'
      ? t('task.sourceManual')
      : run.runSource === 'startup'
        ? t('task.sourceStartup')
        : t('task.sourceScheduled')
  return { ...run, ...meta, source }
})

/** 悬停提示：把「上次执行」的完整信息一次性给全。 */
const lastRunTitle = computed(() => {
  const run = lastRun.value
  if (!run) return ''
  const parts = [formatTime(run.executedAt), run.source]
  if (run.status !== null) parts.push(`HTTP ${run.status}`)
  if (run.durationMs !== null) parts.push(`${run.durationMs} ms`)
  return parts.join(' · ')
})

const timeoutText = computed(() => {
  try {
    const options = JSON.parse(props.task.request_options ?? '{}') as { timeoutMs?: number }
    return options.timeoutMs ? formatTimeout(options.timeoutMs) : ''
  } catch {
    return ''
  }
})

const footText = computed(() => {
  const task = props.task
  if (task.status !== 'active') return t('task.footDisabled')
  const current = pause.value
  if (!current) return t('task.footNext', { time: formatTime(task.next_run_at) })
  if (current.started) {
    return t('task.footPaused', {
      days: calendarDays(current.from, current.until),
      from: formatDay(current.from),
      until: formatTime(current.until),
    })
  }
  return t('task.footPausedFrom', {
    days: calendarDays(current.from, current.until),
    from: formatDay(current.from),
    until: formatTime(current.until),
  })
})

/**
 * 这个任务自己的日志保留策略。
 *
 * null = 跟随全局设置（不显示，避免每张卡都挂一个没信息量的标签）；
 * 0 = 永久保留；N = 保留 N 天。
 */
const retentionTag = computed(() => {
  const days = props.task.log_retention_days
  if (days === null || days === undefined) return null
  if (days === 0) return { color: 'default', text: t('task.retentionTagForever') }
  return { color: 'default', text: t('task.retentionTagDays', { days }) }
})
function act(
  name: 'run' | 'edit' | 'copy' | 'test' | 'pause' | 'resumePause' | 'stop' | 'start' | 'remove',
) {
  switch (name) {
    case 'run':
      emit('run', props.task)
      break
    case 'edit':
      emit('edit', props.task)
      break
    case 'copy':
      emit('copy', props.task)
      break
    case 'test':
      emit('test', props.task)
      break
    case 'pause':
      emit('pause', props.task)
      break
    case 'resumePause':
      emit('resumePause', props.task)
      break
    case 'stop':
      emit('stop', props.task)
      break
    case 'start':
      emit('start', props.task)
      break
    case 'remove':
      emit('remove', props.task)
      break
  }
}

const menu = computed<MenuProps>(() => {
  const task = props.task
  const icon = (name: string) => () => h(Icon, { name, size: 14 })
  const items: NonNullable<MenuProps['items']> = [
    { key: 'edit', label: t('task.edit'), icon: icon('pencil') },
    { key: 'test', label: t('task.menuTest'), icon: icon('play') },
  ]
  items.push({ key: 'copy', label: t('task.menuCopy'), icon: icon('copy') })
  if (task.status === 'active') {
    items.push({
      key: 'pause',
      label: pause.value ? t('task.menuAdjustPause') : t('task.menuPause'),
      icon: icon('pause'),
    })
    if (pause.value) {
      items.push({ key: 'resumePause', label: t('task.menuResumePause'), icon: icon('play') })
    }
  }
  items.push({ type: 'divider' })
  items.push(
    task.status === 'active'
      ? { key: 'stop', label: t('task.menuStop'), icon: icon('stop') }
      : { key: 'start', label: t('task.menuStart'), icon: icon('play') },
  )
  items.push({ type: 'divider' })
  items.push({ key: 'remove', label: t('task.menuRemove'), danger: true, icon: icon('trash') })
  return { items, onClick: onMenuClick }
})

function onMenuClick(info: MenuInfo) {
  act(
    String(info.key) as
      | 'test'
      | 'edit'
      | 'copy'
      | 'pause'
      | 'resumePause'
      | 'stop'
      | 'start'
      | 'remove',
  )
}

</script>

<template>
  <article
    class="task-card"
    :class="{
      'is-selected': selected,
      'is-inactive': inactive,
      'is-paused': statusKind === 'paused',
      'is-stopped': statusKind === 'stopped',
    }"
    tabindex="0"
    :aria-label="$t('task.cardAria', { name: task.name })"
    :aria-current="selected ? 'true' : undefined"
    :title="$t('task.cardTitle')"
    @click="emit('select', task.id)"
    @keydown.enter.self.prevent="emit('select', task.id)"
    @keydown.space.self.prevent="emit('select', task.id)"
  >
    <div class="task-head">
      <div class="task-title">
        <button
          class="drag-handle"
          type="button"
          :title="$t('task.dragTitle')"
          :aria-label="$t('task.dragAria')"
          @click.stop
          @keydown.up.prevent.stop="emit('move', task, -1)"
          @keydown.down.prevent.stop="emit('move', task, 1)"
        >
          <Icon name="grip" :size="14" />
        </button>
        <h3 class="task-name" :title="task.name">{{ task.name }}</h3>
      </div>

      <div class="task-actions" @click.stop>
        <a-button
          v-if="task.running"
          size="small"
          disabled
          :title="$t('task.runningTitle')"
        >
          {{ $t('task.running') }}
        </a-button>
        <a-button
          v-else
          :type="inactive ? 'default' : 'primary'"
          size="small"
          :loading="busy"
          :title="$t('task.runNowTitle')"
          @click="act('run')"
        >
          <Icon :name="task.view_enabled === 1 ? 'search' : 'play'" :size="12" />
          {{ task.view_enabled === 1 ? $t('view.runNow') : $t('task.runNow') }}
        </a-button>
        <a-dropdown :trigger="['click']" :menu="menu" placement="bottomRight">
          <a-button
            size="small"
            class="task-more-btn"
            :title="$t('task.more')"
            :aria-label="$t('task.more')"
            @click.stop
          >
            <Icon name="ellipsis" :size="16" />
          </a-button>
        </a-dropdown>
      </div>
    </div>

    <ViewBadges v-if="task.view_card && task.view_card.length > 0" :items="task.view_card" />
    <ViewBadges v-else-if="task.view_card_error" :items="[]" :error="task.view_card_error" />

    <div
      class="task-last"
      :class="lastRun ? `is-${lastRun.outcome}` : 'is-empty'"
      :title="lastRunTitle"
    >
      <template v-if="lastRun">
        <a-tag :color="lastRun.color" class="task-last-tag">{{ lastRun.text }}</a-tag>
        <span class="task-last-rel">{{ formatRelative(lastRun.executedAt, now, t) }}</span>
      </template>
      <template v-else>
        <a-tag color="default" class="task-last-tag">{{ $t('task.neverRun') }}</a-tag>
        <span class="muted">{{ $t('task.noRunRecord') }}</span>
      </template>
    </div>

    <div class="task-meta">
      <a-tag :color="statusTag.color" class="task-status" :title="statusTag.title">
        {{ statusTag.text }}
      </a-tag>
      <ConditionBadge :task="task" :now="now" />
      <a-tag v-if="isCrossMidnight(task)" color="purple">{{ $t('task.crossMidnight') }}</a-tag>
      <a-tag v-if="timeoutText" color="default">{{ $t('task.timeoutTag', { value: timeoutText }) }}</a-tag>
      <a-tag v-if="retentionTag" color="default">{{ retentionTag.text }}</a-tag>
      <span class="task-meta-schedule">
        <span class="muted task-meta-label">{{ $t('task.scheduleLabel') }}</span>{{ formatSchedule(task, t) }}
      </span>
    </div>

    <div class="task-request" :title="`${task.request_method} ${task.request_url}`">
      {{ task.request_method }} {{ task.request_url }}
    </div>

    <div class="task-foot">
      <span>{{ footText }}</span>
      <span class="sep">·</span>
      <span>{{ task.notify_enabled ? $t('task.notifyOn') : $t('task.notifyOff') }}</span>
      <span class="sep">·</span>
      <span>{{ conditionSummary(task, t) }}</span>
      <span v-if="task.running" class="sep">·</span>
      <span v-if="task.running" class="muted">
        {{ $t('task.runningElapsed', { value: formatElapsed(now - (task.running_since ?? now)) }) }}
      </span>
    </div>
  </article>
</template>
