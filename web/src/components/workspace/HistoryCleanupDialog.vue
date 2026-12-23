<script setup lang="ts">
/**
 * 清理调试历史：先预览（数量 / 容量 / 置顶排除数），再确认执行。
 * 默认只清理早于 N 天的未置顶记录；包含置顶需显式勾选并二次确认。
 * 只清理 request_history，不影响正式日志 / 任务 / 接口库。
 */
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import Icon from '@/components/common/Icon.vue'
import { useWorkspaceStore } from '@/stores/workspace'
import { formatBytes, formatTime } from '@/utils/format'
import type { CleanupPreview, CleanupScope } from '@/types/workspace'

const props = defineProps<{ open: boolean }>()

const emit = defineEmits<{
  'update:open': [value: boolean]
  done: [deleted: number]
}>()

const { t } = useI18n()
const store = useWorkspaceStore()

const mode = ref<'days' | 'all'>('days')
const days = ref(180)
const includePinned = ref(false)
const preview = ref<CleanupPreview | null>(null)
const loading = ref(false)
const error = ref('')
const confirming = ref(false)
const running = ref(false)
const needPinConfirm = ref(false)
let seq = 0

const dayOptions = computed(() =>
  [7, 30, 90, 180, 365].map((value) => ({ value, label: t('workspace.cleanup.daysOption', { days: value }) })),
)

const scope = computed<CleanupScope>(() => {
  if (mode.value === 'all') return { all: true, includePinned: includePinned.value }
  return { keepDays: days.value, includePinned: includePinned.value }
})

const canRun = computed(
  () => !loading.value && !running.value && preview.value !== null && preview.value.count > 0,
)

async function loadPreview(): Promise<void> {
  const mySeq = ++seq
  loading.value = true
  error.value = ''
  preview.value = null
  needPinConfirm.value = false
  try {
    const data = await store.previewCleanup(scope.value)
    if (mySeq !== seq) return
    preview.value = data
  } catch (err) {
    if (mySeq !== seq) return
    error.value = err instanceof Error ? err.message : String(err)
  } finally {
    if (mySeq === seq) loading.value = false
  }
}

watch(
  () => props.open,
  (open) => {
    if (!open) return
    mode.value = 'days'
    days.value = 180
    includePinned.value = false
    preview.value = null
    error.value = ''
    needPinConfirm.value = false
    running.value = false
    void loadPreview()
  },
)

watch(
  () => [mode.value, days.value, includePinned.value] as const,
  () => {
    if (!props.open) return
    needPinConfirm.value = false
    void loadPreview()
  },
)

function close(): void {
  if (running.value) return
  emit('update:open', false)
}

async function confirmRun(): Promise<void> {
  if (!canRun.value) return
  if (includePinned.value && !needPinConfirm.value) {
    // 包含置顶记录：第一次点击只切换到二次确认状态，不调用清理接口。
    needPinConfirm.value = true
    return
  }
  running.value = true
  error.value = ''
  try {
    const data = await store.runCleanup(scope.value)
    emit('done', data.deleted)
    emit('update:open', false)
  } catch (err) {
    error.value = err instanceof Error ? err.message : String(err)
  } finally {
    running.value = false
  }
}

const scopeDescription = computed(() => {
  if (mode.value === 'all') {
    return includePinned.value
      ? t('workspace.cleanup.scopeAllWithPinned')
      : t('workspace.cleanup.scopeAll')
  }
  return includePinned.value
    ? t('workspace.cleanup.scopeDaysWithPinned', { days: days.value })
    : t('workspace.cleanup.scopeDays', { days: days.value })
})
</script>

<template>
  <a-modal
    :open="open"
    :title="t('workspace.cleanup.title')"
    width="min(560px, 96vw)"
    wrap-class-name="ws-modal"
    :mask-closable="false"
    @cancel="close"
  >
    <div class="ws-cleanup" data-testid="ws-cleanup-dialog">
      <p class="field-hint">{{ t('workspace.cleanup.intro') }}</p>

      <div class="field">
        <label class="field-label">{{ t('workspace.cleanup.scopeLabel') }}</label>
        <div class="ws-cleanup-modes" role="radiogroup" :aria-label="t('workspace.cleanup.scopeLabel')">
          <button
            type="button"
            role="radio"
            class="body-kind-btn"
            :class="{ 'is-active': mode === 'days' }"
            :aria-checked="mode === 'days'"
            :disabled="running"
            data-testid="ws-cleanup-mode-days"
            @click="mode = 'days'"
          >
            {{ t('workspace.cleanup.modeDays') }}
          </button>
          <button
            type="button"
            role="radio"
            class="body-kind-btn"
            :class="{ 'is-active': mode === 'all' }"
            :aria-checked="mode === 'all'"
            :disabled="running"
            data-testid="ws-cleanup-mode-all"
            @click="mode = 'all'"
          >
            {{ t('workspace.cleanup.modeAll') }}
          </button>
        </div>
      </div>

      <div v-if="mode === 'days'" class="field">
        <label class="field-label">{{ t('workspace.cleanup.keepLabel') }}</label>
        <a-select
          v-model:value="days"
          :options="dayOptions"
          :disabled="running"
          style="width: 220px"
          data-testid="ws-cleanup-days"
        />
        <p class="field-hint">{{ t('workspace.cleanup.keepHint', { days }) }}</p>
      </div>

      <label class="ws-switch-label ws-cleanup-pin-toggle">
        <input
          v-model="includePinned"
          type="checkbox"
          class="ws-check"
          :disabled="running"
          data-testid="ws-cleanup-include-pinned"
        />
        <span>
          <strong>{{ t('workspace.cleanup.includePinned') }}</strong>
          <span class="muted"> · {{ t('workspace.cleanup.includePinnedHint') }}</span>
        </span>
      </label>

      <div class="ws-cleanup-preview" data-testid="ws-cleanup-preview">
        <div v-if="loading" class="ws-cleanup-loading">
          <span class="ws-spinner" aria-hidden="true" />
          {{ t('workspace.cleanup.previewing') }}
        </div>
        <template v-else-if="preview">
          <div class="ws-cleanup-stats">
            <div class="ws-cleanup-stat">
              <span class="ws-cleanup-stat-label">{{ t('workspace.cleanup.previewCount') }}</span>
              <strong class="ws-cleanup-stat-value" data-testid="ws-cleanup-count">{{ preview.count }}</strong>
            </div>
            <div class="ws-cleanup-stat">
              <span class="ws-cleanup-stat-label">{{ t('workspace.cleanup.previewBytes') }}</span>
              <strong class="ws-cleanup-stat-value">{{ formatBytes(preview.bytes) }}</strong>
            </div>
            <div class="ws-cleanup-stat">
              <span class="ws-cleanup-stat-label">{{ t('workspace.cleanup.previewPinned') }}</span>
              <strong class="ws-cleanup-stat-value">{{ preview.pinnedExcluded }}</strong>
            </div>
          </div>
          <p class="field-hint">
            {{ t('workspace.cleanup.scopeSummary', { scope: scopeDescription }) }}
          </p>
          <p v-if="preview.oldestCreatedAt || preview.newestCreatedAt" class="field-hint">
            {{ t('workspace.cleanup.timeRange', {
              oldest: preview.oldestCreatedAt ? formatTime(preview.oldestCreatedAt) : '—',
              newest: preview.newestCreatedAt ? formatTime(preview.newestCreatedAt) : '—',
            }) }}
          </p>
          <p v-if="preview.count === 0" class="field-hint">{{ t('workspace.cleanup.nothing') }}</p>
        </template>
        <p v-else-if="error" class="field-error">{{ error }}</p>
      </div>

      <div v-if="includePinned && preview && preview.count > 0" class="ws-inline-warning is-soft" role="note">
        <Icon name="warning" :size="13" />
        {{ t('workspace.cleanup.includePinnedConfirm') }}
      </div>
      <p class="field-hint">{{ t('workspace.cleanup.safetyNote') }}</p>
      <div v-if="error" class="field-error" role="alert">{{ error }}</div>
    </div>
    <template #footer>
      <a-button :disabled="running" data-testid="ws-cleanup-cancel" @click="close">
        {{ t('common.cancel') }}
      </a-button>
      <a-button
        danger
        :loading="running"
        :disabled="!canRun"
        data-testid="ws-cleanup-confirm"
        @click="confirmRun"
      >
        {{ needPinConfirm ? t('workspace.cleanup.confirmWithPinned') : t('workspace.cleanup.confirm') }}
      </a-button>
    </template>
  </a-modal>
</template>

<style scoped>
.ws-cleanup {
  display: flex;
  flex-direction: column;
  gap: 10px;
}
.ws-cleanup .field {
  margin: 0;
}
.ws-cleanup-modes {
  display: inline-flex;
  flex-wrap: wrap;
  gap: 2px;
  padding: 2px;
  border-radius: 9px;
  background: var(--fill);
  align-self: flex-start;
}
.ws-cleanup-pin-toggle {
  padding: 8px 10px;
  border: 1px solid var(--border);
  border-radius: var(--radius-sm);
  background: var(--bg-secondary);
}
.ws-cleanup-preview {
  padding: 10px 12px;
  border: 1px solid var(--border);
  border-radius: var(--radius-md);
  background: var(--bg-secondary);
  min-height: 64px;
  display: flex;
  flex-direction: column;
  gap: 5px;
}
.ws-cleanup-preview .field-hint {
  margin: 0;
}
.ws-cleanup-stats {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 8px;
}
.ws-cleanup-stat {
  display: flex;
  flex-direction: column;
  gap: 1px;
  padding: 6px 8px;
  border-radius: var(--radius-sm);
  background: var(--panel);
  border: 1px solid var(--border);
}
.ws-cleanup-stat-label {
  font-size: 10.5px;
  color: var(--text-tertiary);
  text-transform: uppercase;
  letter-spacing: 0.03em;
}
.ws-cleanup-stat-value {
  font-size: 17px;
  font-weight: 650;
  font-variant-numeric: tabular-nums;
  letter-spacing: -0.01em;
}
.ws-cleanup-loading {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 12px;
  color: var(--text-secondary);
  padding: 6px 0;
}
.ws-spinner {
  width: 15px;
  height: 15px;
  flex: none;
  border: 2px solid var(--fill-strong);
  border-top-color: var(--accent);
  border-radius: 50%;
  animation: ws-spin 0.8s linear infinite;
}
@media (max-width: 480px) {
  .ws-cleanup-stats {
    grid-template-columns: 1fr;
  }
}
</style>
