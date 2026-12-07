<script setup lang="ts">
/**
 * 右栏顶部的数据看板。
 *
 * 刷新策略（定稿）：
 * - 页面不可见 → 完全不发请求（定时器停掉）；数据新鲜度交给任务自己的调度周期；
 * - 切回标签 / 窗口聚焦 → 静默刷新一次（5 秒去重）；
 * - 可见且任务选中 → 按间隔轮询（默认 10 秒，可选 10/30/60/300）；
 * - 手动刷新 / 立即查询后 → 刷新一次。
 * 静默刷新不显示骨架屏、不清空旧数据，失败只提示小字。
 */
import { computed, onBeforeUnmount, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import {
  useDocumentVisibility,
  useEventListener,
  useIntervalFn,
  useStorage,
} from '@vueuse/core'
import { useViewStore } from '@/stores/view'
import { formatTime } from '@/utils/format'
import ViewBlock from './ViewBlock.vue'
import ViewBadges from './ViewBadges.vue'

const props = defineProps<{
  taskId: string | null
  taskName?: string
}>()

const emit = defineEmits<{
  run: [taskId: string]
  manageTemplates: []
}>()

const { t } = useI18n()
const store = useViewStore()
const visibility = useDocumentVisibility()

const collapsed = useStorage('jitter.view.collapsed', false)
const refreshMs = useStorage('jitter.view.refreshMs', 10_000)

const intervalOptions = computed(() =>
  [10_000, 30_000, 60_000, 300_000].map((value) => ({
    value,
    label: t('view.everySeconds', { seconds: Math.round(value / 1000) }),
  })),
)

const view = computed(() => store.view)
const active = computed(() => Boolean(props.taskId) && !collapsed.value && visibility.value === 'visible')

/** 静默刷新：5 秒内已经刷过就跳过（`focus` 与 `visibilitychange` 会同时触发）。 */
function silentReload(): void {
  if (!props.taskId) return
  if (store.updatedAt && Date.now() - store.updatedAt < 5_000) return
  void store.load(props.taskId, { silent: true })
}

const { pause, resume } = useIntervalFn(
  () => void store.load(props.taskId, { silent: true }),
  () => Math.max(5_000, Number(refreshMs.value) || 10_000),
  { immediate: false },
)

watch(
  active,
  (on) => {
    if (on) resume()
    else pause()
  },
  { immediate: true },
)

watch(
  () => props.taskId,
  (id) => {
    if (id) void store.load(id)
    else store.clear()
  },
  { immediate: true },
)

watch(visibility, (state) => {
  if (state === 'visible') silentReload()
})

useEventListener(window, 'focus', () => silentReload())

onBeforeUnmount(() => {
  pause()
})

const warnings = computed(() => (view.value?.warnings ?? []).slice(0, 3))
const hasMoreWarnings = computed(() => (view.value?.warnings?.length ?? 0) > 3)
const sampleText = computed(() => {
  const sample = view.value?.sample
  if (!sample) return ''
  return t('view.sampleAt', { time: formatTime(sample.executedAt) })
})

function refresh(): void {
  if (props.taskId) void store.load(props.taskId)
}

function runNow(): void {
  if (props.taskId) emit('run', props.taskId)
}
</script>

<template>
  <section class="panel data-view-panel">
    <div class="panel-head">
      <h2 class="panel-title">
        {{ $t('view.title') }}
        <small v-if="view?.template?.name">{{ view.template.name }}</small>
        <small v-if="view?.template?.builtin" class="view-builtin">{{ $t('view.builtin') }}</small>
      </h2>
      <div class="panel-actions">
        <span v-if="view?.sample" class="view-updated" :class="{ 'is-stale': view?.stale }">
          {{ sampleText }}
          <template v-if="store.error"> · {{ $t('view.refreshFailed') }}</template>
        </span>
        <a-select
          v-model:value="refreshMs"
          size="small"
          :options="intervalOptions"
          style="width: 108px"
          :title="$t('view.intervalTitle')"
        />
        <a-button size="small" :loading="store.loading" @click="refresh">
          {{ $t('common.refresh') }}
        </a-button>
        <a-button size="small" type="primary" ghost :loading="false" @click="runNow">
          {{ $t('view.runNow') }}
        </a-button>
        <a-button size="small" type="text" @click="emit('manageTemplates')">
          {{ $t('view.manageTemplates') }}
        </a-button>
        <a-button size="small" type="text" @click="collapsed = !collapsed">
          {{ collapsed ? $t('view.expand') : $t('view.collapse') }}
        </a-button>
      </div>
    </div>

    <div v-if="!collapsed" class="view-body">
      <a-spin v-if="store.loading && !view" size="small" />
      <template v-else-if="view && view.enabled">
        <a-alert
          v-if="store.error && !view.sample"
          type="error"
          show-icon
          :message="store.error"
          class="view-alert"
        />
        <a-alert
          v-if="view.stale"
          type="warning"
          show-icon
          :message="$t('view.staleHint')"
          class="view-alert"
        />
        <a-alert
          v-for="warning in warnings"
          :key="warning"
          type="warning"
          :message="warning"
          class="view-alert"
        />
        <div v-if="hasMoreWarnings" class="view-more-warnings">
          {{ $t('view.moreWarnings', { count: (view.warnings.length - 3) }) }}
        </div>

        <ViewBadges v-if="view.card.length > 0" :items="view.card" />
        <ViewBlock v-for="(block, index) in view.blocks" :key="index" :block="block" />
      </template>
      <div v-else-if="view && !view.enabled" class="view-empty">
        {{ $t('view.notEnabled') }}
      </div>
      <div v-else-if="store.error" class="view-empty is-error">{{ store.error }}</div>
      <div v-else class="view-empty">{{ $t('view.loading') }}</div>
    </div>
  </section>
</template>

<style scoped>
.data-view-panel {
  margin-bottom: 12px;
}
.view-body {
  padding: 10px 16px 14px;
  min-height: 0;
  overflow-y: auto;
}
.view-updated {
  color: var(--muted);
  font-size: 11.5px;
  font-variant-numeric: tabular-nums;
}
.view-updated.is-stale {
  color: #b45309;
}
.view-builtin {
  color: var(--muted);
  font-size: 11px;
  margin-left: 4px;
}
.view-alert {
  margin-top: 6px;
  font-size: 12px;
}
.view-more-warnings {
  color: var(--muted);
  font-size: 11.5px;
  margin-top: 4px;
}
.view-empty {
  color: var(--muted);
  font-size: 12.5px;
  padding: 10px 0;
}
.view-empty.is-error {
  color: var(--danger, #b91c1c);
}
</style>
