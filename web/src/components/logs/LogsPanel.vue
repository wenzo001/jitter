<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, reactive, ref, watch } from 'vue'
import type { ComponentPublicInstance } from 'vue'
import { useI18n } from 'vue-i18n'
import dayjs from 'dayjs'
import type { LogSummary } from '@/types/task'
import { useLogsStore } from '@/stores/logs'
import { useTasksStore } from '@/stores/tasks'
import { useAppStore } from '@/stores/app'
import { formatTime } from '@/utils/format'
import { formatSchedule } from '@/utils/schedule'
import { groupLogs } from '@/utils/log-merge'
import { buildOffsets, virtualRange } from '@/utils/virtual-list'
import LogRow from './LogRow.vue'
import LogDetailDrawer from './LogDetailDrawer.vue'
import Icon from '@/components/common/Icon.vue'

const emit = defineEmits<{
  /** 清理日志：默认只清当前选中的任务。 */
  cleanup: []
}>()

const { t } = useI18n()

const logs = useLogsStore()
const tasks = useTasksStore()
const app = useAppStore()

const detailOpen = ref(false)
const detailId = ref<number | null>(null)
const rangeValue = ref<[dayjs.Dayjs, dayjs.Dayjs] | null>(null)

/** 已展开的合并组（存组 key）。 */
const expandedGroups = ref<string[]>([])

/**
 * 记录多到一定数量才启用虚拟列表：常规的 50 / 300 条保持原来的 DOM 结构，
 * 只有筛选 / 时间范围检索一次挂出几百上千条时才走窗口渲染。
 */
const VIRTUAL_THRESHOLD = 80
const VIRTUAL_OVERSCAN = 6
const DEFAULT_ROW_HEIGHT = 48
const ERROR_ROW_HEIGHT = 70
const FALLBACK_VIEWPORT_HEIGHT = 800
const MAX_MEASURED_HEIGHTS = 10_000

interface LogDisplayRow {
  /** 虚拟列表的稳定 key：组头 g:<id>，展开的子行 l:<id>。 */
  key: string
  groupKey: string
  log: LogSummary
  mergeCount: number
  expanded: boolean
  sub: boolean
  firstTop: boolean
  firstSub: boolean
  lastSub: boolean
  estimatedHeight: number
}

const selectedTask = computed(() => tasks.selectedTask)

/** 结果筛选：全部 / 只看成功 / 只看失败 / 只看跳过。 */
const outcomeOptions = computed(() => [
  { label: t('logs.filterAll'), value: 'all' },
  { label: t('logs.filterSuccess'), value: 'success' },
  { label: t('logs.filterFailed'), value: 'failed' },
  { label: t('logs.filterSkipped'), value: 'skipped' },
])

const filtering = computed(() => logs.filtering)

const meta = computed(() => {
  const task = selectedTask.value
  if (!task) return ''
  const parts = [formatSchedule(task, t), t('logs.next', { time: formatTime(task.next_run_at) })]
  if (task.running) parts.push(t('logs.running'))
  if (!logs.searching && logs.retentionDays > 0) {
    parts.push(t('logs.retentionWindow', { days: logs.retentionDays }))
  }
  return parts.join(' · ')
})

watch(
  () => tasks.selectedId,
  async (id) => {
    // 换任务时收起展开的组，别把上一个任务的展开状态带过来。
    expandedGroups.value = []
    try {
      await logs.load(id, { reset: true, pageSize: app.config.logsPageSize })
    } catch (error) {
      app.setStatus(error instanceof Error ? error.message : String(error), true)
    }
  },
  { immediate: true },
)

async function reloadLogs() {
  expandedGroups.value = []
  try {
    await logs.load(tasks.selectedId, { reset: true, pageSize: app.config.logsPageSize })
  } catch (error) {
    app.setStatus(error instanceof Error ? error.message : String(error), true)
  }
}

function onRangeChange(_dates: unknown, strings: [string, string] | null) {
  logs.setTimeRange(strings?.[0] || null, strings?.[1] || null)
  void reloadLogs()
}

/** 一键清掉全部查询条件（结果口径 + 时间范围），回到默认检索。 */
function resetFilters() {
  rangeValue.value = null
  logs.setOutcome('all')
  logs.setTimeRange(null, null)
  void reloadLogs()
}

function onMergeChange(value: unknown) {
  logs.setMergeEnabled(Boolean(value))
  expandedGroups.value = []
}

/** 切换任务或重置筛选后，时间选择器要显示当前任务保存的范围。 */
function syncRangeValue() {
  const from = logs.timeFrom ? dayjs(logs.timeFrom) : null
  const to = logs.timeTo ? dayjs(logs.timeTo) : null
  rangeValue.value = from?.isValid() && to?.isValid() ? [from, to] : null
}

watch([() => logs.timeFrom, () => logs.timeTo], syncRangeValue, { immediate: true })
watch(
  () => logs.searching,
  (active) => {
    if (!active) rangeValue.value = null
  },
)

async function refresh() {
  try {
    await tasks.load()
    await logs.load(tasks.selectedId, { reset: true, pageSize: app.config.logsPageSize })
  } catch (error) {
    app.setStatus(error instanceof Error ? error.message : String(error), true)
  }
}

async function loadOlder() {
  try {
    await logs.load(tasks.selectedId, { older: true, pageSize: app.config.logsPageSize })
  } catch (error) {
    app.setStatus(error instanceof Error ? error.message : String(error), true)
  }
}

function openDetail(log: LogSummary) {
  detailId.value = log.id
  detailOpen.value = true
}

/** 切换结果筛选口径（值来自分段控件，这里做一次白名单校验）。 */
function onOutcomeChange(value: unknown) {
  if (value === 'all' || value === 'success' || value === 'failed' || value === 'skipped') {
    if (value === logs.outcome) return
    logs.setOutcome(value)
    void reloadLogs()
  }
}

/** 合并后的分组：关掉合并时每条记录自成一组。 */
const groups = computed(() =>
  logs.mergeEnabled
    ? groupLogs(logs.logs)
    : logs.logs.map((log) => ({ key: String(log.id), items: [log] })),
)

function isExpanded(key: string): boolean {
  return expandedGroups.value.includes(key)
}

function toggleGroup(key: string) {
  expandedGroups.value = isExpanded(key)
    ? expandedGroups.value.filter((item) => item !== key)
    : [...expandedGroups.value, key]
}

function estimateRowHeight(log: LogSummary): number {
  return log.error || log.notify?.error ? ERROR_ROW_HEIGHT : DEFAULT_ROW_HEIGHT
}

/**
 * 把分组展开成「组头 + 展开的子行」的扁平列表：
 * 这样虚拟列表能按行窗口渲染，展开一个大组时也不会一次挂出几千条子行。
 */
const displayRows = computed<LogDisplayRow[]>(() => {
  const rows: LogDisplayRow[] = []
  const list = groups.value
  for (let groupIndex = 0; groupIndex < list.length; groupIndex++) {
    const group = list[groupIndex]
    const expanded = group.items.length > 1 && isExpanded(group.key)
    rows.push({
      key: `g:${group.key}`,
      groupKey: group.key,
      log: group.items[0],
      mergeCount: group.items.length,
      expanded,
      sub: false,
      firstTop: groupIndex === 0,
      firstSub: false,
      lastSub: false,
      estimatedHeight: estimateRowHeight(group.items[0]),
    })
    if (!expanded) continue
    const subItems = group.items.slice(1)
    for (let index = 0; index < subItems.length; index++) {
      rows.push({
        key: `l:${subItems[index].id}`,
        groupKey: group.key,
        log: subItems[index],
        mergeCount: 1,
        expanded: false,
        sub: true,
        firstTop: false,
        firstSub: index === 0,
        lastSub: index === subItems.length - 1,
        estimatedHeight: estimateRowHeight(subItems[index]),
      })
    }
  }
  return rows
})

const virtualMode = computed(() => displayRows.value.length > VIRTUAL_THRESHOLD)
const logListEl = ref<HTMLElement | null>(null)
const viewportHeight = ref(0)
const scrollTop = ref(0)
const measuredHeights = reactive(new Map<string, number>())

function rememberHeight(key: string, height: number): void {
  measuredHeights.delete(key)
  measuredHeights.set(key, height)
  while (measuredHeights.size > MAX_MEASURED_HEIGHTS) {
    const oldest = measuredHeights.keys().next().value
    if (oldest === undefined) break
    measuredHeights.delete(oldest)
  }
}

// 行高缓存只服务于当前这次查询；换任务 / 切筛选 / 改时间范围时清掉，
// 避免旧列表留下的 key 越积越多，也避免把旧滚动位置带进新结果。
watch(
  [
    () => tasks.selectedId,
    () => logs.outcome,
    () => logs.timeFrom,
    () => logs.timeTo,
    () => logs.mergeEnabled,
  ],
  () => {
    measuredHeights.clear()
    scrollTop.value = 0
    if (logListEl.value) logListEl.value.scrollTop = 0
  },
)
watch(
  () => displayRows.value.length,
  (length) => {
    if (length === 0) measuredHeights.clear()
  },
)

const layout = computed(() => {
  const heights = displayRows.value.map(
    (row) => measuredHeights.get(row.key) ?? row.estimatedHeight,
  )
  const offsets = buildOffsets(heights)
  return { offsets, total: offsets[offsets.length - 1] ?? 0 }
})

const virtualWindow = computed(() => {
  if (!virtualMode.value) {
    return {
      start: 0,
      end: displayRows.value.length,
      top: 0,
      total: layout.value.total,
    }
  }
  return virtualRange(
    layout.value.offsets,
    scrollTop.value,
    viewportHeight.value || FALLBACK_VIEWPORT_HEIGHT,
    VIRTUAL_OVERSCAN,
  )
})

const visibleRows = computed(() => {
  const { start, end } = virtualWindow.value
  return displayRows.value.slice(start, end)
})
const virtualTop = computed(() => virtualWindow.value.top)
const virtualTotalHeight = computed(() => layout.value.total)

function logRowClasses(row: LogDisplayRow): Record<string, boolean> {
  if (!row.sub) {
    return {
      'log-row-top': true,
      'is-first-top': row.firstTop,
      'has-body': row.expanded,
    }
  }
  return {
    'log-row-sub': true,
    'is-sub-first': row.firstSub,
    'is-sub-last': row.lastSub,
  }
}

let resizeObserver: ResizeObserver | null = null
let observedList: HTMLElement | null = null
const observedRows = new Map<string, HTMLElement>()
let scrollRaf = 0

function ensureResizeObserver(): void {
  if (resizeObserver || typeof ResizeObserver === 'undefined') return
  resizeObserver = new ResizeObserver((entries) => {
    for (const entry of entries) {
      const target = entry.target as HTMLElement
      if (target === observedList) {
        const height = target.clientHeight
        if (height > 0) viewportHeight.value = height
        continue
      }
      const key = target.dataset.rowKey
      if (!key) continue
      const height = target.getBoundingClientRect().height
      if (height > 0 && Math.abs((measuredHeights.get(key) ?? 0) - height) > 0.5) {
        rememberHeight(key, height)
      }
    }
  })
}

function disconnectObservers(): void {
  resizeObserver?.disconnect()
  resizeObserver = null
  observedList = null
  observedRows.clear()
}

function syncObservers(): void {
  if (!virtualMode.value) {
    disconnectObservers()
    return
  }
  ensureResizeObserver()
  if (!resizeObserver) return
  const list = logListEl.value
  if (observedList !== list) {
    if (observedList) resizeObserver.unobserve(observedList)
    observedList = list
    if (list) resizeObserver.observe(list)
  }
  if (list) {
    viewportHeight.value = list.clientHeight || viewportHeight.value
    scrollTop.value = list.scrollTop
  }
}

function setRowEl(key: string, el: Element | ComponentPublicInstance | null): void {
  const element = el instanceof HTMLElement ? el : null
  const previous = observedRows.get(key)
  if (previous === element) return
  if (previous) {
    resizeObserver?.unobserve(previous)
    observedRows.delete(key)
  }
  if (!element) return
  ensureResizeObserver()
  observedRows.set(key, element)
  resizeObserver?.observe(element)
  // 首次挂载立即量一次，不等 ResizeObserver 的下一帧，避免窗口跳动。
  const height = element.getBoundingClientRect().height
  if (height > 0 && Math.abs((measuredHeights.get(key) ?? 0) - height) > 0.5) {
    rememberHeight(key, height)
  }
}

function onLogScroll(event: Event): void {
  if (!virtualMode.value) return
  const target = event.target as HTMLElement
  if (scrollRaf) return
  if (typeof window.requestAnimationFrame === 'function') {
    scrollRaf = window.requestAnimationFrame(() => {
      scrollRaf = 0
      scrollTop.value = target.scrollTop
    })
  } else {
    scrollTop.value = target.scrollTop
  }
}

watch([virtualMode, logListEl], syncObservers, { flush: 'post' })
onMounted(syncObservers)
onBeforeUnmount(() => {
  disconnectObservers()
  if (scrollRaf && typeof window.cancelAnimationFrame === 'function') {
    window.cancelAnimationFrame(scrollRaf)
  }
})

const emptyText = computed(() => {
  if (!tasks.selectedId) {
    return tasks.tasks.length === 0 ? t('logs.emptyNoTask') : t('logs.emptyNoSelection')
  }
  if (filtering.value) return t('logs.emptyNoMatch')
  return t('logs.emptyNoRecords')
})
</script>

<template>
  <div class="panel">
    <div class="panel-head">
      <div class="panel-head-main">
        <h2 class="panel-title">
          {{ $t('logs.panelTitle') }}
          <small v-if="selectedTask">· {{ selectedTask.name }}</small>
        </h2>
        <span v-if="meta" class="muted panel-meta">{{ meta }}</span>
      </div>
      <div class="panel-actions panel-actions-end">
        <label class="logs-merge-toggle" :title="$t('logs.mergeHint')">
          <a-switch size="small" :checked="logs.mergeEnabled" @change="onMergeChange" />
          <span class="muted">{{ $t('logs.mergeToggle') }}</span>
        </label>
        <a-button
          size="small"
          type="text"
          :disabled="!selectedTask"
          :title="selectedTask ? $t('logs.cleanupTaskLogsHint') : $t('logs.cleanupNeedSelect')"
          @click="emit('cleanup')"
        >
          <Icon name="trash" :size="13" />
          {{ selectedTask ? $t('logs.cleanupTaskLogs') : $t('logs.cleanup') }}
        </a-button>
        <a-button size="small" type="text" @click="refresh">
          <Icon name="refresh" :size="13" />
          {{ $t('common.refresh') }}
        </a-button>
      </div>
    </div>

    <!-- 查询条件区：独立一条，带底色与分隔线，和下面的结果列表明确分开。 -->
    <div class="logs-filters">
      <div class="logs-filter-field">
        <span class="logs-filter-label">{{ $t('logs.filterLabel') }}</span>
        <a-segmented
          :value="logs.outcome"
          size="small"
          :options="outcomeOptions"
          class="logs-filter"
          :title="$t('logs.filterHint')"
          @change="onOutcomeChange"
        />
      </div>
      <div class="logs-filter-field logs-filter-field-end">
        <span class="logs-filter-label">{{ $t('logs.rangeLabel') }}</span>
        <a-range-picker
          v-model:value="rangeValue"
          class="logs-range-picker"
          size="small"
          :show-time="{ format: 'HH:mm' }"
          format="YYYY-MM-DD HH:mm"
          :title="t('logs.rangeHint')"
          :placeholder="[t('logs.rangeStart'), t('logs.rangeEnd')]"
          @change="onRangeChange"
        />
        <a-button v-if="filtering" size="small" type="text" @click="resetFilters">
          {{ $t('logs.resetFilters') }}
        </a-button>
        <span v-if="filtering" class="logs-filter-count">
          {{ t('logs.filterMatched', { count: logs.matchedTotal }) }}
        </span>
      </div>
    </div>

    <!-- 查询失败：明确说「加载失败 + 原因 + 重试」，绝不能伪装成「没有记录」。 -->
    <a-alert
      v-if="logs.error"
      class="logs-error-alert"
      type="error"
      show-icon
      :message="$t('logs.loadFailed', { error: logs.error })"
    >
      <template #action>
        <a-button size="small" :loading="logs.loading" @click="logs.retry()">
          {{ $t('common.retry') }}
        </a-button>
      </template>
    </a-alert>

    <div v-if="logs.logs.length === 0 && !logs.error" class="empty">
      {{ logs.loading ? $t('common.loading') : emptyText }}
    </div>
    <div
      v-else
      ref="logListEl"
      class="log-list"
      :class="{ 'is-virtual': virtualMode }"
      @scroll.passive="onLogScroll"
    >
      <template v-if="virtualMode">
        <div class="log-virtual-content" :style="{ height: `${virtualTotalHeight}px` }">
          <div class="log-virtual-window" :style="{ transform: `translateY(${virtualTop}px)` }">
            <div
              v-for="row in visibleRows"
              :key="row.key"
              :ref="(el) => setRowEl(row.key, el)"
              :data-row-key="row.key"
              class="log-row"
              :class="logRowClasses(row)"
            >
              <LogRow
                :log="row.log"
                :class="{ 'log-item-sub': row.sub }"
                :merge-count="row.sub ? undefined : row.mergeCount"
                :expanded="row.sub ? false : row.expanded"
                @select="openDetail(row.log)"
                @toggle="toggleGroup(row.groupKey)"
              />
            </div>
          </div>
        </div>
      </template>
      <template v-else>
        <div
          v-for="row in displayRows"
          :key="row.key"
          class="log-row"
          :class="logRowClasses(row)"
        >
          <LogRow
            :log="row.log"
            :class="{ 'log-item-sub': row.sub }"
            :merge-count="row.sub ? undefined : row.mergeCount"
            :expanded="row.sub ? false : row.expanded"
            @select="openDetail(row.log)"
            @toggle="toggleGroup(row.groupKey)"
          />
        </div>
      </template>
    </div>

    <div v-if="logs.hasMore || logs.loadingOlder" class="logs-footer">
      <a-button size="small" type="text" :loading="logs.loadingOlder" @click="loadOlder">
        {{ logs.searching ? t('logs.loadMoreMatches', { loaded: logs.logs.length, total: logs.matchedTotal }) : t('logs.loadOlder') }}
      </a-button>
    </div>
    <p v-else-if="logs.searching" class="logs-cap muted">
      {{ t('logs.allMatchesLoaded', { count: logs.matchedTotal }) }}
    </p>
    <p v-else-if="logs.capped" class="logs-cap muted">
      {{ $t('logs.capHint', { count: logs.maxRows }) }}
    </p>

    <LogDetailDrawer v-model:open="detailOpen" :log-id="detailId" />
  </div>
</template>
