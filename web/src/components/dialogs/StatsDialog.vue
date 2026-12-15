<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { useAppStore } from '@/stores/app'
import { useTasksStore } from '@/stores/tasks'
import { formatDuration, formatRate, formatTime } from '@/utils/format'

const props = defineProps<{ open: boolean }>()
const emit = defineEmits<{ 'update:open': [value: boolean] }>()

const { t } = useI18n()

const app = useAppStore()
const tasks = useTasksStore()

watch(
  () => props.open,
  (open) => {
    if (open) void app.refreshMetrics()
  },
)

const overview = computed(() => app.metrics?.overview ?? null)

const rows = computed(() => {
  const names = new Map(tasks.tasks.map((task) => [task.id, task.name]))
  return (app.metrics?.tasks ?? [])
    .filter((entry) => entry.runs > 0)
    .sort((a, b) => (b.success_rate ?? -1) - (a.success_rate ?? -1) || b.runs - a.runs)
    .map((entry) => ({ ...entry, name: names.get(entry.task_id) ?? t('stats.deleted') }))
})

function lastText(entry: { last_error: string | null; last_status: number | null; last_kind: string | null }): string {
  if (entry.last_error !== null) return t('stats.lastFailed', { error: entry.last_error })
  if (entry.last_status !== null) return `HTTP ${entry.last_status}`
  if (entry.last_kind === 'missed') return t('stats.lastMissed')
  return '—'
}
</script>

<template>
  <a-modal
    :open="open"
    :title="$t('stats.title')"
    :footer="null"
    width="min(760px, 94vw)"
    wrap-class-name="jit-modal-sheet"
    @update:open="emit('update:open', $event)"
  >
    <template v-if="overview">
      <a-descriptions :column="2" size="small" bordered style="margin-bottom: 14px">
        <a-descriptions-item :label="$t('stats.labelTasks')">
          {{ $t('stats.tasksEnabled', { active: overview.active, total: overview.tasks }) }}
        </a-descriptions-item>
        <a-descriptions-item :label="$t('stats.labelRunning')">
          {{ overview.running }}
        </a-descriptions-item>
        <a-descriptions-item :label="$t('stats.labelToday')">
          {{ $t('stats.todayRuns', { count: overview.today_runs, ok: overview.today_ok }) }}
        </a-descriptions-item>
        <a-descriptions-item :label="$t('stats.labelWeek')">
          {{ $t('stats.weekRuns', { count: overview.week_runs }) }}
        </a-descriptions-item>
        <a-descriptions-item :label="$t('stats.labelSuccessRate')">
          {{ formatRate(overview.success_rate_7d) }}
        </a-descriptions-item>
        <a-descriptions-item :label="$t('stats.labelAvgDuration')">
          {{ formatDuration(overview.avg_duration_ms_7d) }}
        </a-descriptions-item>
      </a-descriptions>

      <div v-if="rows.length === 0" class="empty">{{ $t('stats.empty') }}</div>
      <div v-else class="stats-table-wrap">
        <table class="stats-table">
          <thead>
            <tr>
              <th>{{ $t('stats.columnTask') }}</th>
              <th>{{ $t('stats.columnRuns') }}</th>
              <th>{{ $t('stats.columnSuccessRate') }}</th>
              <th>{{ $t('stats.columnAvgDuration') }}</th>
              <th>{{ $t('stats.columnLast') }}</th>
            </tr>
          </thead>
          <tbody>
            <tr v-for="entry in rows" :key="entry.task_id">
              <td>{{ entry.name }}</td>
              <td>{{ entry.runs }}</td>
              <td>{{ formatRate(entry.success_rate) }}</td>
              <td>{{ formatDuration(entry.avg_duration_ms) }}</td>
              <td>
                {{ entry.last_executed_at ? formatTime(entry.last_executed_at) : '—' }} · {{ lastText(entry) }}
              </td>
            </tr>
          </tbody>
        </table>
      </div>
    </template>
    <div v-else class="empty">{{ $t('stats.loading') }}</div>
  </a-modal>
</template>

<style scoped>
.stats-table-wrap {
  overflow-x: auto;
  border: 1px solid var(--border);
  border-radius: 12px;
}

.stats-table {
  width: 100%;
  border-collapse: collapse;
  font-size: 12.5px;
  font-variant-numeric: tabular-nums;
}

.stats-table th {
  padding: 9px 12px;
  background: var(--bg-secondary);
  color: var(--text-secondary);
  font-size: 11.5px;
  font-weight: 500;
  text-align: left;
  white-space: nowrap;
}

.stats-table td {
  padding: 9px 12px;
  border-top: 1px solid var(--border);
  white-space: nowrap;
}

.stats-table td:last-child {
  white-space: normal;
}
</style>
