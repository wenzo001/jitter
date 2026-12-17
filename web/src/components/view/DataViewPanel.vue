<script setup lang="ts">
/**
 * 右栏顶部的数据看板。
 *
 * 刷新策略（定稿，只针对「开启数据展示」的任务）：
 * - 打开页面 / 切回前台 → **立即执行一次查询**（真发请求），保证看到的是当下的数字；
 * - 选中该任务且页面可见 → 按右侧间隔（10/30/60/300 秒）**执行查询**，跑完刷新看板；
 * - 页面不可见 → 完全停止（定时器暂停、不发请求）；任务本身仍由调度器按自己的计划执行；
 * - 未选中该任务 → 界面不轮询（数据由任务自己的计划刷新，任务列表轮询会更新卡片徽标）；
 * - 静默执行：不弹确认、不清空旧数据、失败只保留旧值等下一轮。
 */
import { computed, onBeforeUnmount, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import {
  useDocumentVisibility,
  useEventListener,
  useIntervalFn,
  useStorage,
} from '@vueuse/core'
import { runTask } from '@/api/tasks'
import { useViewStore } from '@/stores/view'
import { formatTime } from '@/utils/format'
import ViewBlock from './ViewBlock.vue'
import ViewBadges from './ViewBadges.vue'
import Icon from '@/components/common/Icon.vue'

const props = withDefaults(
  defineProps<{
    taskId: string | null
    taskName?: string
    /** 任务处于启用且未暂停时才自动查询；停用/暂停的任务只能手动刷新或立即查询。 */
    autoQuery?: boolean
  }>(),
  // 布尔 prop 不写默认值时 Vue 会当成 false，导致默认不自动查询。
  { autoQuery: true },
)

const emit = defineEmits<{
  run: [taskId: string]
  manageTemplates: []
}>()

const { t } = useI18n()
const store = useViewStore()
const visibility = useDocumentVisibility()

const collapsed = useStorage('jitter.view.collapsed', false)
const refreshMs = useStorage('jitter.view.refreshMs', 10_000)

/** 正在执行查询：避免上一轮没跑完又叠一轮。 */
const querying = ref(false)
/** 上一次自动查询的任务与时刻（切任务/重复触发时的去重）。 */
let lastQueryId: string | null = null
let lastQueryAt = 0
/** 同一任务 3 秒内不重复自动查询（挂载 + pageshow + 可见性会同时触发）。 */
const QUERY_DEDUPE_MS = 3_000

const intervalOptions = computed(() =>
  [10_000, 30_000, 60_000, 300_000].map((value) => ({
    value,
    label: t('view.everySeconds', { seconds: Math.round(value / 1000) }),
  })),
)

const view = computed(() => store.view)
const active = computed(() => Boolean(props.taskId) && !collapsed.value && visibility.value === 'visible')

/** 静默重读本地结果（不发上游请求）：窗口聚焦、手动刷新用。 */
function silentReload(): void {
  if (!props.taskId) return
  if (store.updatedAt && Date.now() - store.updatedAt < 5_000) return
  void store.load(props.taskId, { silent: true })
}

/**
 * 立即执行一次查询：跑任务 → 重读看板。
 *
 * 静默：不弹确认、不写全局状态行；失败保留旧数据，下一轮再试。
 */
let manualQueued = false

async function queryOnce(manual = false): Promise<void> {
  const id = props.taskId
  if (!id) return
  if (querying.value) {
    if (manual) manualQueued = true
    return
  }
  // 折叠状态、停用/暂停的任务不做自动查询（避免"明明折叠/暂停了却还在跑"）。
  if (!manual && (collapsed.value || props.autoQuery === false)) return
  // 页面不可见时绝不发上游请求（用户明确要求：后台零请求）。
  if (visibility.value !== 'visible') return
  if (!manual && id === lastQueryId && Date.now() - lastQueryAt < QUERY_DEDUPE_MS) return
  lastQueryId = id
  lastQueryAt = Date.now()
  querying.value = true
  try {
    await runTask(id)
  } catch {
    // 自动查询失败不打扰用户：保留上一次成功的数据。
  } finally {
    querying.value = false
  }
  try {
    // 查询期间用户可能已经切到别的任务：不要用旧任务的结果覆盖当前看板。
    if (props.taskId === id) {
      await store.load(id, { silent: true })
    }
  } finally {
    if (manualQueued) {
      manualQueued = false
      void queryOnce(true)
    }
  }
}

const { pause, resume } = useIntervalFn(
  () => void queryOnce(),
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
    manualQueued = false
    if (id) {
      // 先显示本地已有结果（毫秒级），再执行一次查询拿最新数字。
      void store.load(id)
      void queryOnce()
    } else {
      store.clear()
    }
  },
  { immediate: true },
)

watch(visibility, (state) => {
  if (state === 'visible') void queryOnce()
})

// 从浏览器前进/后退缓存恢复时也要查一次（此时不会触发 visibilitychange）。
useEventListener(window, 'pageshow', () => {
  void queryOnce()
})

// 只是重新聚焦窗口（页面一直可见）时不发上游请求，最多重读一次本地结果。
useEventListener(window, 'focus', () => silentReload())

onBeforeUnmount(() => {
  pause()
})


const sampleText = computed(() => {
  const sample = view.value?.sample
  if (!sample) return ''
  return t('view.sampleAt', { time: formatTime(sample.executedAt) })
})

/** 「刷新」= 立即执行一次查询（不是只重读本地结果）。 */
function refresh(): void {
  if (props.taskId) void queryOnce(true)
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
        <a-button size="small" :loading="querying || store.loading" @click="refresh">
          <Icon v-if="!(querying || store.loading)" name="refresh" :size="13" />
          {{ $t('common.refresh') }}
        </a-button>
        <a-button size="small" type="primary" ghost :loading="false" @click="runNow">
          <Icon name="play" :size="12" />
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
  margin-bottom: 0;
}
.view-body {
  padding: 12px 16px 16px;
  min-height: 0;
  overflow-y: auto;
  overscroll-behavior: contain;
}
.view-updated {
  color: var(--text-tertiary);
  font-size: 11.5px;
  font-variant-numeric: tabular-nums;
}
.view-updated.is-stale {
  color: var(--warn);
}
.view-builtin {
  color: var(--text-tertiary);
  font-size: 11px;
  margin-left: 4px;
}
.view-alert {
  margin-top: 6px;
  font-size: 12px;
}

.view-empty {
  color: var(--text-secondary);
  font-size: 12.5px;
  padding: 10px 0;
}
.view-empty.is-error {
  color: var(--err);
}

@media (max-width: 720px) {
  /* 手机上把标题与操作拆成两行，避免一串控件把标题挤成斜排。 */
  .data-view-panel .panel-head {
    align-items: flex-start;
    gap: 6px;
  }

  .data-view-panel .panel-head > .panel-title {
    flex: 1 1 100%;
  }

  .data-view-panel .panel-actions {
    flex: 1 1 100%;
    justify-content: flex-start;
  }

  .view-updated {
    flex: 1 1 100%;
  }
}
</style>
