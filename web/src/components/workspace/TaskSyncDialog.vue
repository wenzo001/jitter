<script setup lang="ts">
/**
 * 同步到已有任务：
 * - 列出任务 → 选择目标（GET 最新版本）→ 并排差异；
 * - 默认只勾选主请求；前置/判定/通知分别可选；
 * - 取消零写入；保存前再次核对 updated_at，冲突提示「重新比较」，不自动重试；
 * - PUT 带 expected_updated_at 与完整旧字段（名称、排期、启停、展示、日志配置不变）。
 */
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import Icon from '@/components/common/Icon.vue'
import { listTasks } from '@/api/tasks'
import { getTaskForSync, saveTaskSync } from '@/api/workspace'
import { useWorkspaceStore } from '@/stores/workspace'
import { formatTime } from '@/utils/format'
import {
  buildTaskSyncPlan,
  cloneDraft,
  isTaskVersionConflict,
  validateTaskSyncSelection,
  type RequestDraft,
  type ResolvedTaskDraftPayload,
  type Task,
  type TaskSyncChange,
  type TaskSyncSelection,
} from '@/types/workspace'

const props = defineProps<{ open: boolean }>()

const emit = defineEmits<{
  'update:open': [value: boolean]
  synced: [taskId: string, taskName: string]
}>()

const { t } = useI18n()
const store = useWorkspaceStore()

const taskOptions = ref<Array<{ id: string; name: string; updatedAt: number }>>([])
const tasksLoading = ref(false)
const tasksError = ref('')
const targetId = ref('')
const targetTask = ref<Task | null>(null)
const targetLoading = ref(false)
const targetError = ref('')
const conflict = ref('')
const info = ref('')
const error = ref('')
const saving = ref(false)
const onlyChanged = ref(false)
const selection = ref<TaskSyncSelection>({
  main: true,
  precheck: false,
  judgment: false,
  notify: false,
})
/** 打开弹窗时冻结：本次要写入的固定值与条件（避免弹窗期间底层草稿变化）。 */
const lockedPayload = ref<ResolvedTaskDraftPayload | null>(null)
const lockedDraft = ref<RequestDraft | null>(null)

let targetSeq = 0
let tasksSeq = 0

const selectOptions = computed(() =>
  taskOptions.value.map((item) => ({ value: item.id, label: item.name })),
)

const groupSelected = computed<Record<TaskSyncChange['group'], boolean>>(() => ({
  main: selection.value.main,
  precheck: selection.value.precheck,
  judgment: selection.value.judgment,
  notify: selection.value.notify,
}))

const hasSelection = computed(
  () =>
    selection.value.main ||
    selection.value.precheck ||
    selection.value.judgment ||
    selection.value.notify,
)

const plan = computed(() => {
  if (!targetTask.value || !lockedPayload.value || !lockedDraft.value) return null
  return buildTaskSyncPlan(
    targetTask.value,
    lockedPayload.value,
    selection.value,
    lockedDraft.value,
  )
})

const validationErrors = computed<string[]>(() => {
  if (!lockedPayload.value || !lockedDraft.value) return ['main-missing']
  return validateTaskSyncSelection(lockedDraft.value, lockedPayload.value, selection.value)
})

const errorMessages = computed(() =>
  validationErrors.value.map((key) => t(`workspace.sync.errors.${key}`)),
)

const visibleChanges = computed<TaskSyncChange[]>(() => {
  if (!plan.value) return []
  return plan.value.changes.filter(
    (change) =>
      groupSelected.value[change.group] && (!onlyChanged.value || change.changed),
  )
})

const groups = computed<
  Array<{ key: TaskSyncChange['group']; label: string; changes: TaskSyncChange[] }>
>(() => {
  const defs: Array<{ key: TaskSyncChange['group']; label: string }> = [
    { key: 'main', label: t('workspace.sync.groupMain') },
    { key: 'precheck', label: t('workspace.sync.groupPrecheck') },
    { key: 'judgment', label: t('workspace.sync.groupJudgment') },
    { key: 'notify', label: t('workspace.sync.groupNotify') },
  ]
  return defs
    .filter((def) => groupSelected.value[def.key])
    .map((def) => ({
      ...def,
      changes: visibleChanges.value.filter((change) => change.group === def.key),
    }))
    .filter((group) => group.changes.length > 0 || !onlyChanged.value)
})

const changedCount = computed(
  () =>
    plan.value?.changes.filter(
      (change) => groupSelected.value[change.group] && change.changed,
    ).length ?? 0,
)

const canConfirm = computed(
  () =>
    !saving.value &&
    !!targetTask.value &&
    !targetLoading.value &&
    hasSelection.value &&
    errorMessages.value.length === 0 &&
    !conflict.value &&
    !!plan.value,
)

function fieldLabel(group: TaskSyncChange['group'], field: string): string {
  return t(`workspace.sync.fields.${group}.${field}`)
}

function emptyText(value: string): string {
  return value === '' ? t('workspace.sync.emptyValue') : value
}

async function loadTaskOptions(): Promise<void> {
  const seq = ++tasksSeq
  tasksLoading.value = true
  tasksError.value = ''
  try {
    const data = await listTasks()
    if (seq !== tasksSeq) return
    taskOptions.value = (data.tasks ?? []).map((task) => ({
      id: task.id,
      name: task.name,
      updatedAt: task.updated_at,
    }))
  } catch (err) {
    if (seq !== tasksSeq) return
    tasksError.value = err instanceof Error ? err.message : String(err)
  } finally {
    if (seq === tasksSeq) tasksLoading.value = false
  }
}

async function loadTarget(): Promise<boolean> {
  const id = targetId.value
  const seq = ++targetSeq
  conflict.value = ''
  info.value = ''
  error.value = ''
  targetError.value = ''
  if (!id) {
    targetTask.value = null
    return false
  }
  targetLoading.value = true
  try {
    const data = await getTaskForSync(id)
    if (seq !== targetSeq) return false
    targetTask.value = data.task
    return true
  } catch (err) {
    if (seq !== targetSeq) return false
    targetTask.value = null
    targetError.value = err instanceof Error ? err.message : String(err)
    return false
  } finally {
    if (seq === targetSeq) targetLoading.value = false
  }
}

async function onTargetChange(value: unknown): Promise<void> {
  targetId.value = typeof value === 'string' ? value : ''
  await loadTarget()
}

async function recompare(): Promise<void> {
  if (targetLoading.value || saving.value) return
  const ok = await loadTarget()
  if (ok) {
    info.value = t('workspace.sync.recompared')
    conflict.value = ''
  }
}

watch(
  () => props.open,
  async (open) => {
    if (!open) return
    targetId.value = ''
    targetTask.value = null
    targetLoading.value = false
    targetError.value = ''
    conflict.value = ''
    info.value = ''
    error.value = ''
    saving.value = false
    onlyChanged.value = false
    selection.value = { main: true, precheck: false, judgment: false, notify: false }
    lockedDraft.value = store.draft ? cloneDraft(store.draft) : null
    lockedPayload.value = store.resolvedTaskPayload()
    await loadTaskOptions()
  },
)

function close(): void {
  if (saving.value) return
  emit('update:open', false)
}

async function confirm(): Promise<void> {
  if (!canConfirm.value || !targetTask.value || !lockedPayload.value || !lockedDraft.value) return
  const current = targetTask.value
  saving.value = true
  error.value = ''
  conflict.value = ''
  info.value = ''
  try {
    // 保存前复核目标版本：被并发修改时只提示重新比较，绝不覆盖或自动重试。
    const latest = await getTaskForSync(current.id)
    if (latest.task.updated_at !== current.updated_at) {
      targetTask.value = latest.task
      conflict.value = t('workspace.sync.conflict')
      return
    }
    const freshPlan = buildTaskSyncPlan(
      latest.task,
      lockedPayload.value,
      selection.value,
      lockedDraft.value,
    )
    const data = await saveTaskSync(current.id, freshPlan.payload)
    const savedName = data.task?.name || current.name
    emit('synced', current.id, savedName)
    emit('update:open', false)
  } catch (err) {
    if (isTaskVersionConflict(err)) {
      conflict.value = t('workspace.sync.conflict')
    } else {
      error.value = err instanceof Error ? err.message : String(err)
    }
  } finally {
    saving.value = false
  }
}

const selectionOptions = computed<
  Array<{ key: keyof TaskSyncSelection; testId: string; title: string; hint: string }>
>(() => [
  {
    key: 'main',
    testId: 'ws-sync-main',
    title: t('workspace.sync.selMain'),
    hint: t('workspace.sync.selMainHint'),
  },
  {
    key: 'precheck',
    testId: 'ws-sync-precheck',
    title: t('workspace.sync.selPrecheck'),
    hint: t('workspace.sync.selPrecheckHint'),
  },
  {
    key: 'judgment',
    testId: 'ws-sync-judgment',
    title: t('workspace.sync.selJudgment'),
    hint: t('workspace.sync.selJudgmentHint'),
  },
  {
    key: 'notify',
    testId: 'ws-sync-notify',
    title: t('workspace.sync.selNotify'),
    hint: t('workspace.sync.selNotifyHint'),
  },
])

const resolvedSummary = computed(() => lockedPayload.value?.main ?? null)

const selectedTaskName = computed(
  () => taskOptions.value.find((item) => item.id === targetId.value)?.name ?? '',
)
</script>

<template>
  <a-modal
    :open="open"
    :title="t('workspace.sync.title')"
    width="min(1000px, 96vw)"
    wrap-class-name="ws-modal ws-sync-modal"
    :mask-closable="false"
    @cancel="close"
  >
    <div class="ws-sync" data-testid="ws-sync-dialog">
      <p class="field-hint">{{ t('workspace.sync.intro') }}</p>

      <div class="ws-sync-top">
        <div class="field ws-sync-target-field">
          <label class="field-label" for="ws-sync-target">{{ t('workspace.sync.targetLabel') }}</label>
          <a-select
            id="ws-sync-target"
            :value="targetId || undefined"
            :options="selectOptions"
            :loading="tasksLoading"
            show-search
            option-filter-prop="label"
            :placeholder="t('workspace.sync.targetPlaceholder')"
            :disabled="saving"
            style="width: 100%"
            data-testid="ws-sync-target"
            @update:value="onTargetChange"
          />
          <p v-if="tasksError" class="field-error">{{ tasksError }}</p>
          <p v-else-if="!tasksLoading && taskOptions.length === 0 && !tasksError" class="field-hint">
            {{ t('workspace.sync.noTasks') }}
          </p>
        </div>
        <div v-if="resolvedSummary" class="ws-sync-resolved" data-testid="ws-sync-resolved">
          <span class="ws-sub-title">{{ t('workspace.sync.fixedSummary') }}</span>
          <div class="ws-sync-resolved-line">
            <span class="ws-badge ws-method-badge" :class="`is-${resolvedSummary.method}`">{{ resolvedSummary.method }}</span>
            <span class="mono ws-sync-resolved-url" :title="resolvedSummary.url">{{ resolvedSummary.url }}</span>
          </div>
          <p class="field-hint">
            {{ t('workspace.sync.fixedMeta', {
              headers: resolvedSummary.headers.length,
              precheck: lockedPayload?.precheckEnabled ? (lockedPayload?.precheck ? t('workspace.sync.included') : t('workspace.sync.localOnly')) : t('workspace.sync.notIncluded'),
              notify: lockedPayload?.notifyEnabled ? t('workspace.sync.included') : t('workspace.sync.notIncluded'),
              judgment: lockedPayload?.expectStatus || lockedPayload?.expectBody || lockedPayload?.expectExpr ? t('workspace.sync.included') : t('workspace.sync.notIncluded'),
            }) }}
          </p>
        </div>
        <div v-else class="ws-inline-warning" role="alert">
          <Icon name="warning" :size="13" />
          {{ t('workspace.sync.previewRequired') }}
        </div>
      </div>

      <div v-if="targetLoading" class="ws-sync-loading" role="status">
        <span class="ws-spinner" aria-hidden="true" />
        {{ t('workspace.sync.loadingTarget') }}
      </div>
      <div v-else-if="targetError" class="ws-inline-warning" role="alert">
        <Icon name="warning" :size="13" />
        {{ targetError }}
      </div>

      <template v-if="targetTask">
        <div class="ws-sync-target-info">
          <Icon name="calendar" :size="13" />
          <strong>{{ targetTask.name }}</strong>
          <span class="muted">· {{ targetTask.schedule_description || `${targetTask.window_start}–${targetTask.window_end}` }}</span>
          <span class="muted">· {{ t('workspace.sync.versionTime', { time: formatTime(targetTask.updated_at) }) }}</span>
        </div>

        <!-- 选择要更新的组 -->
        <fieldset class="ws-sync-select">
          <legend class="field-label">{{ t('workspace.sync.selectLabel') }}</legend>
          <div class="ws-sync-select-grid">
            <label v-for="item in selectionOptions" :key="item.key" class="ws-sync-select-item" :class="{ 'is-checked': selection[item.key] }">
              <input
                v-model="selection[item.key]"
                type="checkbox"
                class="ws-check"
                :disabled="saving"
                :data-testid="item.testId"
              />
              <span class="ws-sync-select-text">
                <strong>{{ item.title }}</strong>
                <span class="muted">{{ item.hint }}</span>
              </span>
            </label>
          </div>
          <p class="field-hint">{{ t('workspace.sync.preserveHint') }}</p>
        </fieldset>

        <!-- 冲突 / 提示 / 校验 -->
        <div v-if="conflict" class="ws-sync-conflict" role="alert" data-testid="ws-sync-conflict">
          <Icon name="warning" :size="14" />
          <div class="ws-sync-conflict-text">
            <strong>{{ t('workspace.sync.conflictTitle') }}</strong>
            <p>{{ conflict }}</p>
          </div>
          <a-button size="small" :loading="targetLoading" data-testid="ws-sync-recompare" @click="recompare">
            <Icon name="refresh" :size="12" />
            {{ t('workspace.sync.recompare') }}
          </a-button>
        </div>
        <div v-else-if="info" class="ws-inline-warning is-soft" role="status">
          <Icon name="info" :size="13" />
          {{ info }}
        </div>
        <div v-if="errorMessages.length > 0" class="ws-sync-conflict" role="alert">
          <Icon name="warning" :size="14" />
          <div class="ws-sync-conflict-text">
            <strong>{{ t('workspace.sync.invalidTitle') }}</strong>
            <ul>
              <li v-for="message in errorMessages" :key="message">{{ message }}</li>
            </ul>
          </div>
        </div>
        <div v-if="error" class="ws-inline-warning" role="alert">{{ error }}</div>

        <!-- 并排差异 -->
        <div class="ws-sync-diff-head">
          <h4 class="ws-sync-diff-title">
            {{ t('workspace.sync.diffTitle') }}
            <span v-if="changedCount > 0" class="ws-badge is-info">{{ t('workspace.sync.changedCount', { count: changedCount }) }}</span>
          </h4>
          <label class="ws-filter-check">
            <input v-model="onlyChanged" type="checkbox" class="ws-check" data-testid="ws-sync-only-changed" />
            <span>{{ t('workspace.sync.onlyChanged') }}</span>
          </label>
        </div>

        <div v-if="!hasSelection" class="ws-empty-inline" data-testid="ws-sync-none-selected">
          {{ t('workspace.sync.noneSelected') }}
        </div>
        <div v-else-if="groups.length === 0" class="ws-empty-inline">
          {{ onlyChanged ? t('workspace.sync.noChanges') : t('workspace.sync.noDiff') }}
        </div>
        <div v-else class="ws-sync-diff" data-testid="ws-sync-diff">
          <section v-for="group in groups" :key="group.key" class="ws-sync-group">
            <h5 class="ws-sync-group-title">{{ group.label }}</h5>
            <div class="ws-diff-table">
              <div class="ws-diff-head">
                <span>{{ t('workspace.sync.colField') }}</span>
                <span>{{ t('workspace.sync.colBefore') }}</span>
                <span>{{ t('workspace.sync.colAfter') }}</span>
              </div>
              <div
                v-for="change in group.changes"
                :key="`${change.group}-${change.field}`"
                class="ws-diff-row"
                :class="{ 'is-changed': change.changed }"
                :data-field="`${change.group}.${change.field}`"
                :data-changed="change.changed ? 'true' : 'false'"
              >
                <span class="ws-diff-field">
                  {{ fieldLabel(change.group, change.field) }}
                  <span v-if="change.changed" class="ws-diff-dot" :title="t('workspace.sync.changed')" />
                </span>
                <pre class="ws-diff-value" :class="{ 'is-empty': !change.before }">{{ emptyText(change.before) }}</pre>
                <pre class="ws-diff-value is-after" :class="{ 'is-empty': !change.after }">{{ emptyText(change.after) }}</pre>
              </div>
            </div>
          </section>
        </div>
        <p class="field-hint">{{ t('workspace.sync.footerHint') }}</p>
      </template>
    </div>
    <template #footer>
      <a-button :disabled="saving" data-testid="ws-sync-cancel" @click="close">
        {{ t('common.cancel') }}
      </a-button>
      <a-button
        type="primary"
        :loading="saving"
        :disabled="!canConfirm"
        data-testid="ws-sync-confirm"
        @click="confirm"
      >
        {{ t('workspace.sync.confirm') }}
      </a-button>
    </template>
  </a-modal>
</template>

<style scoped>
.ws-sync {
  display: flex;
  flex-direction: column;
  gap: 9px;
  min-width: 0;
}
.ws-sync-top {
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.ws-sync-target-field {
  margin: 0;
}
.ws-sync-resolved {
  padding: 8px 10px;
  border: 1px solid var(--border);
  border-radius: var(--radius-sm);
  background: var(--bg-secondary);
  min-width: 0;
}
.ws-sync-resolved-line {
  display: flex;
  align-items: center;
  gap: 5px;
  min-width: 0;
  margin: 2px 0 3px;
}
.ws-sync-resolved-url {
  flex: 1 1 auto;
  min-width: 0;
  font-size: 11.5px;
  overflow-wrap: anywhere;
}
.ws-sync-resolved .field-hint {
  margin: 0;
}
.ws-sync-loading {
  display: flex;
  align-items: center;
  gap: 7px;
  padding: 10px 0;
  font-size: 12px;
  color: var(--text-secondary);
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
.ws-sync-target-info {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 5px;
  padding: 7px 10px;
  border: 1px solid var(--border);
  border-radius: var(--radius-sm);
  background: var(--panel);
  font-size: 12px;
}
.ws-sync-select {
  border: 1px solid var(--border);
  border-radius: var(--radius-md);
  padding: 8px 10px 6px;
  margin: 0;
  min-width: 0;
  background: var(--bg-secondary);
}
.ws-sync-select legend {
  padding: 0 4px;
  margin: 0;
}
.ws-sync-select-grid {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(200px, 1fr));
  gap: 4px 8px;
  margin: 4px 0;
}
.ws-sync-select-item {
  display: flex;
  align-items: flex-start;
  gap: 6px;
  padding: 5px 7px;
  border: 1px solid transparent;
  border-radius: var(--radius-sm);
  cursor: pointer;
  font-size: 11.5px;
  line-height: 1.5;
}
.ws-sync-select-item:hover {
  background: var(--fill);
}
.ws-sync-select-item.is-checked {
  background: var(--panel);
  border-color: var(--border);
}
.ws-sync-select-item .ws-check {
  margin-top: 2px;
}
.ws-sync-select-text {
  display: flex;
  flex-direction: column;
  min-width: 0;
}
.ws-sync-select .field-hint {
  margin: 2px 0 0;
}
.ws-sync-conflict {
  display: flex;
  align-items: flex-start;
  gap: 8px;
  padding: 9px 11px;
  border: 1px solid var(--warn);
  border-radius: var(--radius-md);
  background: var(--warn-soft);
  color: var(--warn);
  font-size: 12px;
}
.ws-sync-conflict-text {
  flex: 1 1 auto;
  min-width: 0;
}
.ws-sync-conflict-text p {
  margin: 3px 0 0;
  line-height: 1.55;
}
.ws-sync-conflict-text ul {
  margin: 4px 0 0;
  padding-left: 16px;
  display: flex;
  flex-direction: column;
  gap: 2px;
}
.ws-sync-conflict .ant-btn {
  flex: none;
}
.ws-sync-diff-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  flex-wrap: wrap;
}
.ws-sync-diff-title {
  margin: 0;
  font-size: 12.5px;
  font-weight: 600;
  display: inline-flex;
  align-items: center;
  gap: 6px;
}
.ws-filter-check {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  font-size: 11.5px;
  cursor: pointer;
}
.ws-sync-diff {
  display: flex;
  flex-direction: column;
  gap: 8px;
  max-height: 46vh;
  overflow: auto;
  padding-right: 2px;
}
.ws-sync-group {
  min-width: 0;
}
.ws-sync-group-title {
  margin: 0 0 3px;
  font-size: 11.5px;
  font-weight: 600;
  color: var(--text-secondary);
}
.ws-diff-table {
  border: 1px solid var(--border);
  border-radius: var(--radius-sm);
  overflow: hidden;
  min-width: 0;
}
.ws-diff-head,
.ws-diff-row {
  display: grid;
  grid-template-columns: 112px minmax(0, 1fr) minmax(0, 1fr);
  gap: 0;
  min-width: 0;
}
.ws-diff-head {
  background: var(--bg-secondary);
  border-bottom: 1px solid var(--border);
  font-size: 10px;
  text-transform: uppercase;
  letter-spacing: 0.04em;
  color: var(--text-tertiary);
}
.ws-diff-head > span {
  padding: 4px 8px;
}
.ws-diff-row {
  border-bottom: 1px solid var(--border);
  background: var(--panel);
}
.ws-diff-row:last-child {
  border-bottom: none;
}
.ws-diff-row.is-changed {
  background: color-mix(in srgb, var(--accent-soft) 35%, var(--panel));
}
.ws-diff-field {
  display: flex;
  align-items: flex-start;
  gap: 4px;
  padding: 6px 8px;
  font-size: 11.5px;
  font-weight: 550;
  color: var(--text-secondary);
  border-right: 1px solid var(--border);
}
.ws-diff-dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: var(--accent);
  margin-top: 5px;
  flex: none;
}
.ws-diff-value {
  margin: 0;
  padding: 6px 8px;
  border-right: 1px solid var(--border);
  font-family: var(--font-mono);
  font-size: 11px;
  line-height: 1.55;
  white-space: pre-wrap;
  overflow-wrap: anywhere;
  max-height: 180px;
  overflow: auto;
  color: var(--text);
  min-width: 0;
}
.ws-diff-row > .ws-diff-value:last-child {
  border-right: none;
}
.ws-diff-row.is-changed .ws-diff-value.is-after {
  background: color-mix(in srgb, var(--ok-soft) 40%, transparent);
}
.ws-diff-value.is-empty {
  color: var(--text-tertiary);
  font-family: var(--font-sans);
  font-style: italic;
}
@media (max-width: 720px) {
  .ws-diff-head {
    display: none;
  }
  .ws-diff-row {
    grid-template-columns: 1fr;
    padding: 4px 0;
  }
  .ws-diff-field {
    border-right: none;
    padding-bottom: 2px;
  }
  .ws-diff-value {
    border-right: none;
    padding: 3px 8px;
    max-height: 120px;
  }
  .ws-diff-value.is-after::before {
    content: '→ ';
    color: var(--accent);
    font-family: var(--font-sans);
  }
}
</style>
