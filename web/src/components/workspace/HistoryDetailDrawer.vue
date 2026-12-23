<script setup lang="ts">
/**
 * 历史详情抽屉：只读展示当时草稿 / 变量快照 / 最终配置 / 响应与步骤。
 * 打开详情不改当前草稿、不发发送请求；恢复 / 重跑 / 另存 / 转任务都是明确动作。
 */
import { computed, ref } from 'vue'
import { useI18n } from 'vue-i18n'
import Icon from '@/components/common/Icon.vue'
import CodeBlock from '@/components/common/CodeBlock.vue'
import CopyButton from '@/components/common/CopyButton.vue'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import ResponseViewer from './ResponseViewer.vue'
import SaveRequestDialog from './SaveRequestDialog.vue'
import { useWorkspaceStore } from '@/stores/workspace'
import { formatTime } from '@/utils/format'
import {
  cloneDraft,
  collectDraftVariableNames,
  type DraftSource,
  type HistoryDetail,
  type ResolvedTaskDraftPayload,
} from '@/types/workspace'

const emit = defineEmits<{
  'to-task': [payload: ResolvedTaskDraftPayload]
}>()

const { t } = useI18n()
const store = useWorkspaceStore()

const deleteOpen = ref(false)
const deleting = ref(false)
const saveOpen = ref(false)

/**
 * 只展示「当前 historyDetailId 对应的」详情：迟到响应 / 切换瞬间绝不把旧记录当成当前记录
 * 来展示或执行操作（恢复、重跑、置顶、删除、转任务、另存）。
 */
const detail = computed<HistoryDetail | null>(() => {
  const current = store.historyDetail
  if (!current) return null
  if (store.historyDetailId !== null && current.id !== store.historyDetailId) return null
  return current
})
const open = computed(() => store.historyDetailId !== null)
const loading = computed(() => store.historyDetailLoading)
const error = computed(() => store.historyDetailError)

const draft = computed(() => detail.value?.draft ?? null)

const usesVariables = computed(() =>
  draft.value ? collectDraftVariableNames(draft.value).length > 0 : false,
)

const isOldRecord = computed(() => Boolean(detail.value && !detail.value.draft))
const snapshotMissing = computed(
  () => Boolean(draft.value && usesVariables.value && !detail.value?.variableSnapshot?.entries?.length),
)

const snapshotAvailable = computed(() =>
  detail.value ? store.snapshotReplayAvailable(detail.value) : false,
)

const canRestore = computed(() => Boolean(draft.value))
const canToTask = computed(() => Boolean(draft.value && detail.value?.resolved?.main))
const busy = computed(() => store.sending)

const environmentName = computed(() => {
  const env = detail.value?.variableSnapshot
  if (env?.environmentName) return env.environmentName
  const id = draft.value?.http.environmentId
  if (!id) return t('workspace.environment.globalOnly')
  return store.environments.find((item) => item.id === id)?.name ?? t('workspace.history.environmentMissing')
})

const currentEnvName = computed(
  () => store.currentEnvironment?.name ?? t('workspace.environment.globalOnly'),
)

const outcomeKey = computed(() => {
  switch (detail.value?.outcome) {
    case 'success':
      return 'workspace.result.outcomeSuccess'
    case 'condition_miss':
      return 'workspace.result.outcomeConditionMiss'
    case 'skipped':
      return 'workspace.result.outcomeSkipped'
    case 'interrupted':
      return 'workspace.result.outcomeInterrupted'
    case 'pending':
      return 'workspace.result.outcomePending'
    default:
      return 'workspace.result.outcomeFailed'
  }
})

const outcomeTone = computed(() => {
  switch (detail.value?.outcome) {
    case 'success':
      return 'is-ok'
    case 'skipped':
      return 'is-warn'
    case 'pending':
      return 'is-info'
    default:
      return 'is-err'
  }
})

function sourceLabel(source: string): string {
  switch (source) {
    case 'manual':
      return t('workspace.source.manual')
    case 'curl':
      return t('workspace.source.curl')
    case 'history':
      return t('workspace.source.history')
    case 'saved':
      return t('workspace.source.saved')
    case 'task':
      return t('workspace.source.task')
    case 'debug':
      return t('workspace.source.debug')
    default:
      return source || t('workspace.source.unknown')
  }
}

function scopeLabel(scope: string): string {
  if (scope === 'request') return t('workspace.variables.scopeRequest')
  if (scope === 'environment') return t('workspace.variables.scopeEnvironment')
  return t('workspace.variables.scopeGlobal')
}

function authKindLabel(kind: string): string {
  if (kind === 'bearer') return t('workspace.auth.kindBearer')
  if (kind === 'basic') return t('workspace.auth.kindBasic')
  if (kind === 'custom') return t('workspace.auth.kindCustom')
  return t('workspace.auth.kindNone')
}

function bodyLanguage(): string {
  if (!draft.value) return 'plaintext'
  if (draft.value.http.body.kind === 'json') return 'json'
  return 'plaintext'
}

function onDrawerOpen(value: boolean): void {
  if (!value) {
    store.closeHistoryDetail()
  } else if (store.historyDetailId && !store.historyDetail) {
    void store.fetchHistoryDetail(store.historyDetailId, true)
  }
}

async function togglePin(): Promise<void> {
  if (!detail.value || detail.value.id !== store.historyDetailId) return
  await store.togglePin(detail.value)
}

async function restore(): Promise<void> {
  if (!detail.value || !canRestore.value || detail.value.id !== store.historyDetailId) return
  const id = detail.value.id
  await store.requestRestoreHistory(id)
  if (store.openedHistory?.id === id) store.closeHistoryDetail()
}

async function replay(mode: 'snapshot' | 'current'): Promise<void> {
  if (!detail.value || !canRestore.value || busy.value) return
  if (detail.value.id !== store.historyDetailId) return
  const id = detail.value.id
  if (mode === 'snapshot' && !snapshotAvailable.value) return
  await store.requestReplayHistory(id, mode)
  // applyHistoryDetail 成功后 openedHistory 指向该记录；此时关闭抽屉让用户看到结果。
  if (store.openedHistory?.id === id) store.closeHistoryDetail()
}

async function requestDelete(): Promise<void> {
  if (!detail.value || detail.value.id !== store.historyDetailId) return
  if (detail.value.pinnedAt !== null) {
    deleteOpen.value = true
    return
  }
  await performDelete(false)
}

async function confirmPinnedDelete(): Promise<void> {
  deleting.value = true
  try {
    await performDelete(true)
  } finally {
    deleting.value = false
    deleteOpen.value = false
  }
}

async function performDelete(confirmPinned: boolean): Promise<void> {
  if (!detail.value || detail.value.id !== store.historyDetailId) return
  const result = await store.deleteHistory(detail.value.id, { confirmPinned })
  if (result.needsConfirm) {
    deleteOpen.value = true
    return
  }
  if (result.ok) deleteOpen.value = false
}

function toTask(): void {
  const current = detail.value
  if (!current || current.id !== store.historyDetailId) return
  const resolved = current.resolved
  const main = resolved?.main
  if (!current.draft || !resolved || !main) return
  const payload: ResolvedTaskDraftPayload = {
    main,
    precheck: current.draft.precheckEnabled ? resolved.precheck ?? null : null,
    notify: current.draft.notifyEnabled ? resolved.notify ?? null : null,
    conditions: cloneDraft(current.draft.conditions),
    expectStatus: current.draft.expectStatus,
    expectBody: current.draft.expectBody,
    expectExpr: current.draft.expectExpr,
    precheckEnabled: current.draft.precheckEnabled,
    notifyEnabled: current.draft.notifyEnabled,
  }
  if (current.name) payload.name = current.name
  emit('to-task', payload)
  store.closeHistoryDetail()
}

function sourceOf(detailValue: HistoryDetail): DraftSource {
  return detailValue.draft?.http.source ?? 'debug'
}

const saveInitialName = computed(() => {
  const current = detail.value
  if (!current) return ''
  const base = current.name || `${current.method} ${current.url}`.trim()
  return `${base} ${t('workspace.save.copySuffix')}`.trim()
})
</script>

<template>
  <a-drawer
    :open="open"
    :title="t('workspace.history.detailTitle')"
    size="min(900px, 96vw)"
    wrap-class-name="ws-history-drawer"
    @update:open="onDrawerOpen"
  >
    <div class="ws-history-detail" data-testid="ws-history-detail">
      <div v-if="loading && !detail" class="ws-history-loading">
        <span class="ws-spinner" aria-hidden="true" />
        {{ t('workspace.history.detailLoading') }}
      </div>
      <a-alert
        v-else-if="error && !detail"
        type="error"
        show-icon
        :message="t('workspace.history.detailFailed')"
        :description="error"
      />

      <template v-else-if="detail">
        <!-- 概览 -->
        <div class="ws-hd-head">
          <div class="ws-hd-title-row">
            <span class="ws-badge" :class="outcomeTone" data-testid="ws-hd-outcome">{{ t(outcomeKey) }}</span>
            <span v-if="detail.status !== null" class="ws-badge ws-status-badge" :class="detail.status >= 400 ? 'is-err' : detail.status >= 300 ? 'is-warn' : 'is-ok'">
              HTTP {{ detail.status }}
            </span>
            <span v-if="detail.pinnedAt !== null" class="ws-badge is-info" data-testid="ws-hd-pinned">
              <Icon name="archive" :size="11" />
              {{ t('workspace.history.pinned') }}
            </span>
            <span v-if="detail.sent === false" class="ws-badge is-neutral">{{ t('workspace.result.notSent') }}</span>
            <span v-if="detail.truncated" class="ws-badge is-warn">{{ t('workspace.result.truncated') }}</span>
            <span class="ws-hd-name">{{ detail.name || t('workspace.history.unnamed') }}</span>
          </div>
          <div class="ws-hd-meta">
            <span class="ws-meta-chip">{{ sourceLabel(detail.source) }}</span>
            <span class="ws-meta-chip">{{ formatTime(detail.createdAt) }}</span>
            <span v-if="detail.durationMs !== null" class="ws-meta-chip">{{ detail.durationMs }} ms</span>
            <span v-if="detail.taskId" class="ws-meta-chip">{{ t('workspace.history.fromTask') }}: {{ detail.taskId }}</span>
            <span v-if="detail.savedRequestId" class="ws-meta-chip">{{ t('workspace.history.fromSaved') }}: {{ detail.savedRequestId }}</span>
            <span class="ws-meta-chip mono" :title="detail.attemptId">attempt: {{ detail.attemptId?.slice(0, 8) || '—' }}</span>
          </div>
          <div class="ws-hd-target">
            <span class="ws-badge ws-method-badge" :class="`is-${detail.method}`">{{ detail.method || '—' }}</span>
            <span class="mono ws-hd-url" :title="detail.url">{{ detail.url }}</span>
            <CopyButton v-if="detail.url" :text="detail.url" :title="t('workspace.result.copyTarget')" />
          </div>
          <p v-if="detail.attemptId || detail.finishedAt" class="field-hint ws-hd-attempt">
            {{ t('workspace.history.attemptFull') }}: <span class="mono">{{ detail.attemptId }}</span>
            <template v-if="detail.finishedAt"> · {{ t('workspace.history.finishedAt') }}: {{ formatTime(detail.finishedAt) }}</template>
          </p>
        </div>

        <!-- 旧记录 / 无快照说明 -->
        <div v-if="isOldRecord" class="ws-inline-warning" role="status" data-testid="ws-history-no-draft">
          <Icon name="warning" :size="13" />
          <span>{{ t('workspace.history.oldRecord') }}</span>
        </div>
        <div v-else-if="snapshotMissing" class="ws-inline-warning is-soft" role="status" data-testid="ws-history-no-snapshot">
          <Icon name="info" :size="13" />
          <span>{{ t('workspace.history.noSnapshot') }}</span>
        </div>

        <!-- 操作 -->
        <div class="ws-hd-actions">
          <a-button
            size="small"
            :disabled="!canRestore || busy"
            :title="canRestore ? t('workspace.history.restoreHint') : t('workspace.history.noDraftHint')"
            data-testid="ws-history-restore"
            @click="restore"
          >
            <Icon name="download" :size="12" />
            {{ t('workspace.history.restore') }}
          </a-button>
          <a-button
            size="small"
            :disabled="!canRestore || !snapshotAvailable || busy"
            :title="snapshotAvailable ? t('workspace.history.replaySnapshotHint') : t('workspace.history.noSnapshotHint')"
            data-testid="ws-history-replay-snapshot"
            @click="replay('snapshot')"
          >
            <Icon name="play" :size="11" />
            {{ t('workspace.history.replaySnapshot') }}
          </a-button>
          <a-button
            size="small"
            :disabled="!canRestore || busy"
            :title="t('workspace.history.replayCurrentHint', { env: currentEnvName })"
            data-testid="ws-history-replay-current"
            @click="replay('current')"
          >
            <Icon name="refresh" :size="12" />
            {{ t('workspace.history.replayCurrent') }}
          </a-button>
          <a-button
            size="small"
            :data-testid="'ws-history-detail-pin'"
            @click="togglePin"
          >
            <Icon name="archive" :size="12" />
            {{ detail.pinnedAt !== null ? t('workspace.history.unpin') : t('workspace.history.pin') }}
          </a-button>
          <a-button
            size="small"
            :disabled="!canRestore"
            data-testid="ws-history-save-as"
            @click="saveOpen = true"
          >
            <Icon name="copy" :size="12" />
            {{ t('workspace.history.saveAs') }}
          </a-button>
          <a-button
            size="small"
            :disabled="!canToTask"
            :title="canToTask ? t('workspace.history.toTaskHint') : t('workspace.history.toTaskDisabled')"
            data-testid="ws-history-to-task"
            @click="toTask"
          >
            <Icon name="calendar" :size="12" />
            {{ t('workspace.history.toTask') }}
          </a-button>
          <a-button
            size="small"
            danger
            data-testid="ws-history-delete"
            @click="requestDelete"
          >
            <Icon name="trash" :size="12" />
            {{ t('common.delete') }}
          </a-button>
        </div>
        <p class="field-hint ws-hd-actions-hint">{{ t('workspace.history.actionsHint') }}</p>

        <!-- 当时草稿 -->
        <details class="ws-hd-section" open data-testid="ws-history-draft">
          <summary class="ws-hd-summary">{{ t('workspace.history.sectionDraft') }}</summary>
          <template v-if="draft">
            <div class="ws-hd-sub">
              <h4 class="ws-sub-title">{{ t('workspace.history.draftRequest') }}</h4>
              <div class="ws-hd-line">
                <span class="ws-badge ws-method-badge" :class="`is-${draft.http.method}`">{{ draft.http.method }}</span>
                <span class="mono ws-hd-url">{{ draft.http.url || '—' }}</span>
              </div>
              <p class="field-hint">
                {{ t('workspace.history.draftEnv', { env: environmentName }) }}
                · {{ t('workspace.history.draftEditorMode', { mode: draft.http.editorMode === 'curl' ? 'cURL' : t('workspace.editor.modeParams') }) }}
                · {{ t('workspace.history.draftSource', { source: sourceLabel(draft.http.source || sourceOf(detail)) }) }}
              </p>
            </div>

            <div v-if="draft.http.query.length > 0" class="ws-hd-sub">
              <h4 class="ws-sub-title">{{ t('workspace.tabs.query') }} ({{ draft.http.query.length }})</h4>
              <div class="ws-header-table">
                <div v-for="row in draft.http.query" :key="row.id" class="ws-header-row" :class="{ 'is-off': !row.enabled }">
                  <span class="ws-header-name mono">{{ row.name || '—' }}<span v-if="!row.enabled" class="ws-off-tag">{{ t('workspace.history.disabled') }}</span></span>
                  <span class="ws-header-value mono">{{ row.value }}</span>
                </div>
              </div>
            </div>

            <div v-if="draft.http.headers.length > 0" class="ws-hd-sub">
              <h4 class="ws-sub-title">{{ t('workspace.tabs.headers') }} ({{ draft.http.headers.length }})</h4>
              <div class="ws-header-table">
                <div v-for="row in draft.http.headers" :key="row.id" class="ws-header-row" :class="{ 'is-off': !row.enabled }">
                  <span class="ws-header-name mono">{{ row.name || '—' }}<span v-if="!row.enabled" class="ws-off-tag">{{ t('workspace.history.disabled') }}</span></span>
                  <span class="ws-header-value mono">{{ row.value }}</span>
                </div>
              </div>
            </div>

            <div v-if="draft.http.cookies.length > 0" class="ws-hd-sub">
              <h4 class="ws-sub-title">{{ t('workspace.tabs.cookies') }} ({{ draft.http.cookies.length }})</h4>
              <div class="ws-header-table">
                <div v-for="row in draft.http.cookies" :key="row.id" class="ws-header-row" :class="{ 'is-off': !row.enabled }">
                  <span class="ws-header-name mono">{{ row.name || '—' }}<span v-if="!row.enabled" class="ws-off-tag">{{ t('workspace.history.disabled') }}</span></span>
                  <span class="ws-header-value mono">{{ row.value }}</span>
                </div>
              </div>
            </div>

            <div v-if="draft.http.auth.kind !== 'none'" class="ws-hd-sub">
              <h4 class="ws-sub-title">{{ t('workspace.tabs.auth') }} · {{ authKindLabel(draft.http.auth.kind) }}</h4>
              <div class="ws-hd-auth">
                <template v-if="draft.http.auth.kind === 'bearer'">
                  <span class="muted">{{ t('workspace.auth.token') }}</span>
                  <span class="mono">{{ draft.http.auth.token }}</span>
                </template>
                <template v-else-if="draft.http.auth.kind === 'basic'">
                  <span class="muted">{{ t('workspace.auth.username') }}</span>
                  <span class="mono">{{ draft.http.auth.username }}</span>
                  <span class="muted">{{ t('workspace.auth.password') }}</span>
                  <span class="mono">{{ draft.http.auth.password }}</span>
                </template>
                <template v-else>
                  <span class="muted">{{ t('workspace.auth.customHeaderName') }}</span>
                  <span class="mono">{{ draft.http.auth.customHeaderName }}</span>
                  <span class="muted">{{ t('workspace.auth.customHeaderValue') }}</span>
                  <span class="mono">{{ draft.http.auth.customHeaderValue }}</span>
                </template>
              </div>
            </div>

            <div class="ws-hd-sub">
              <h4 class="ws-sub-title">{{ t('workspace.tabs.body') }} · {{ t(`workspace.body.kind${draft.http.body.kind === 'none' ? 'None' : draft.http.body.kind === 'json' ? 'Json' : draft.http.body.kind === 'raw' ? 'Raw' : 'Form'}`) }}</h4>
              <template v-if="draft.http.body.kind === 'none'">
                <p class="field-hint">{{ t('workspace.history.noBody') }}</p>
              </template>
              <template v-else-if="draft.http.body.kind === 'form'">
                <div class="ws-header-table">
                  <div v-for="row in draft.http.body.form" :key="row.id" class="ws-header-row" :class="{ 'is-off': !row.enabled }">
                    <span class="ws-header-name mono">{{ row.name || '—' }}</span>
                    <span class="ws-header-value mono">{{ row.value }}</span>
                  </div>
                </div>
              </template>
              <CodeBlock
                v-else
                :text="draft.http.body.text"
                :language="bodyLanguage()"
                :copyable="true"
                :empty="t('workspace.result.bodyEmpty')"
              />
            </div>

            <div v-if="draft.http.options.timeoutMs !== null || draft.http.options.proxy || draft.http.options.proxyAuthorization || draft.http.options.followRedirects !== null || draft.http.options.insecure !== null" class="ws-hd-sub">
              <h4 class="ws-sub-title">{{ t('workspace.tabs.options') }}</h4>
              <div class="ws-resolved-meta">
                <span v-if="draft.http.options.timeoutMs !== null" class="ws-meta-chip">{{ t('workspace.options.timeout') }}: {{ draft.http.options.timeoutMs }} ms</span>
                <span v-if="draft.http.options.proxy" class="ws-meta-chip">{{ t('workspace.options.proxy') }}: {{ draft.http.options.proxy }}</span>
                <span v-if="draft.http.options.proxyAuthorization" class="ws-meta-chip">{{ t('workspace.options.proxyAuth') }}: {{ t('workspace.result.set') }}</span>
                <span v-if="draft.http.options.followRedirects !== null" class="ws-meta-chip">{{ t('workspace.options.redirect') }}: {{ draft.http.options.followRedirects ? t('workspace.options.follow') : t('workspace.options.manual') }}</span>
                <span v-if="draft.http.options.insecure !== null" class="ws-meta-chip">{{ t('workspace.options.insecure') }}: {{ draft.http.options.insecure ? t('workspace.options.insecureOn') : t('workspace.options.insecureOff') }}</span>
              </div>
            </div>

            <div v-if="draft.http.variables.length > 0" class="ws-hd-sub">
              <h4 class="ws-sub-title">{{ t('workspace.tabs.variables') }} ({{ draft.http.variables.length }})</h4>
              <div class="ws-header-table">
                <div v-for="variable in draft.http.variables" :key="variable.id" class="ws-header-row" :class="{ 'is-off': !variable.enabled }">
                  <span class="ws-header-name mono">{{ variable.name || '—' }}<span v-if="!variable.enabled" class="ws-off-tag">{{ t('workspace.history.disabled') }}</span></span>
                  <span class="ws-header-value mono">{{ variable.value }} <span class="muted">({{ variable.type }})</span></span>
                </div>
              </div>
            </div>

            <p class="field-hint">
              <template v-if="draft.precheckEnabled">{{ t('workspace.history.precheckEnabled') }} · </template>
              <template v-if="draft.notifyEnabled">{{ t('workspace.history.notifyEnabled') }} · </template>
              <template v-if="draft.expectStatus || draft.expectBody || draft.expectExpr">{{ t('workspace.history.expectSet') }}</template>
            </p>
          </template>
          <p v-else class="field-hint">{{ t('workspace.history.noDraftData') }}</p>
        </details>

        <!-- 变量快照 -->
        <details class="ws-hd-section" open data-testid="ws-history-variables">
          <summary class="ws-hd-summary">
            {{ t('workspace.history.sectionVariables') }}
            <span v-if="detail.variableSnapshot" class="muted">({{ detail.variableSnapshot.entries.length }})</span>
          </summary>
          <template v-if="detail.variableSnapshot">
            <p class="field-hint">
              {{ t('workspace.history.snapshotEnvironment', { env: detail.variableSnapshot.environmentName || t('workspace.environment.globalOnly') }) }}
              <template v-if="detail.variableSnapshot.takenAt"> · {{ t('workspace.history.snapshotTakenAt', { time: formatTime(detail.variableSnapshot.takenAt) }) }}</template>
            </p>
            <div v-if="detail.variableSnapshot.entries.length > 0" class="ws-header-table">
              <div class="ws-header-row ws-var-head">
                <span>{{ t('workspace.variables.name') }}</span>
                <span>{{ t('workspace.variables.value') }}</span>
                <span>{{ t('workspace.variables.scope') }}</span>
              </div>
              <div v-for="(entry, index) in detail.variableSnapshot.entries" :key="`${entry.scope}-${entry.name}-${index}`" class="ws-header-row ws-var-row">
                <span class="ws-header-name mono">{{ entry.name }}</span>
                <span class="ws-header-value mono">{{ entry.value }} <span class="muted">({{ entry.type }})</span></span>
                <span class="ws-meta-chip">{{ scopeLabel(entry.scope) }}</span>
              </div>
            </div>
            <p v-else class="field-hint">{{ t('workspace.history.snapshotEmptyEntries') }}</p>
          </template>
          <p v-else class="field-hint">{{ t('workspace.history.snapshotMissing') }}</p>
        </details>

        <!-- 最终配置 + 响应 -->
        <section class="ws-hd-response">
          <h4 class="ws-hd-section-title">{{ t('workspace.history.sectionResult') }}</h4>
          <ResponseViewer :history="detail" :title="t('workspace.history.sectionResult')" />
        </section>
      </template>
    </div>
  </a-drawer>

  <SaveRequestDialog
    v-model:open="saveOpen"
    mode="history"
    :history-id="detail?.id ?? null"
    :initial-name="saveInitialName"
    @saved="saveOpen = false"
  />

  <ConfirmDialog
    v-model:open="deleteOpen"
    :title="t('workspace.history.deletePinnedTitle')"
    :content="t('workspace.history.deletePinnedContent')"
    :ok-text="t('workspace.history.deletePinnedOk')"
    danger
    :loading="deleting"
    @confirm="confirmPinnedDelete"
  />
</template>

<style scoped>
.ws-history-detail {
  display: flex;
  flex-direction: column;
  gap: 10px;
  min-width: 0;
}
.ws-history-loading {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 20px 0;
  color: var(--text-secondary);
  font-size: 12.5px;
}
.ws-spinner {
  width: 16px;
  height: 16px;
  flex: none;
  border: 2px solid var(--fill-strong);
  border-top-color: var(--accent);
  border-radius: 50%;
  animation: ws-spin 0.8s linear infinite;
}
.ws-hd-head {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 10px 12px;
  border: 1px solid var(--border);
  border-radius: var(--radius-md);
  background: var(--bg-secondary);
}
.ws-hd-title-row {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 5px;
}
.ws-hd-name {
  font-size: 13px;
  font-weight: 600;
  margin-left: 2px;
  overflow-wrap: anywhere;
}
.ws-hd-meta {
  display: flex;
  flex-wrap: wrap;
  gap: 4px;
}
.ws-hd-target {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
  padding: 5px 7px;
  border-radius: var(--radius-sm);
  background: var(--panel);
  border: 1px solid var(--border);
}
.ws-hd-url {
  flex: 1 1 auto;
  min-width: 0;
  font-size: 11.5px;
  overflow-wrap: anywhere;
}
.ws-hd-attempt {
  margin: 0;
  overflow-wrap: anywhere;
}
.ws-hd-actions {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}
.ws-hd-actions-hint {
  margin: -4px 0 0;
}
.ws-hd-section {
  border: 1px solid var(--border);
  border-radius: var(--radius-md);
  background: var(--panel);
  padding: 0 12px 10px;
}
.ws-hd-summary {
  cursor: pointer;
  padding: 9px 0;
  font-size: 12.5px;
  font-weight: 600;
  list-style-position: inside;
  user-select: none;
}
.ws-hd-summary:hover {
  color: var(--accent);
}
.ws-hd-section-title {
  margin: 0 0 6px;
  font-size: 12.5px;
  font-weight: 600;
}
.ws-hd-sub {
  margin-bottom: 10px;
  min-width: 0;
}
.ws-hd-line {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
}
.ws-hd-auth {
  display: grid;
  grid-template-columns: max-content minmax(0, 1fr);
  gap: 3px 10px;
  font-size: 11.5px;
  align-items: baseline;
}
.ws-hd-auth .mono {
  overflow-wrap: anywhere;
  white-space: pre-wrap;
}
.ws-hd-response {
  min-width: 0;
}
.ws-header-table :deep(.ws-header-row.is-off) {
  opacity: 0.6;
}
.ws-header-row.is-off .ws-header-value {
  text-decoration: line-through;
}
.ws-off-tag {
  margin-left: 5px;
  font-size: 9.5px;
  padding: 0 4px;
  border-radius: 4px;
  background: var(--fill);
  color: var(--text-tertiary);
  font-family: var(--font-sans);
  text-decoration: none;
  display: inline-block;
}
.ws-var-head {
  grid-template-columns: 120px minmax(0, 1fr) 84px;
  background: var(--bg-secondary);
  color: var(--text-tertiary);
  font-size: 10px;
  text-transform: uppercase;
  letter-spacing: 0.03em;
}
.ws-var-row {
  grid-template-columns: 120px minmax(0, 1fr) 84px;
  align-items: center;
}
.ws-var-row .ws-meta-chip {
  justify-self: start;
}
@media (max-width: 640px) {
  .ws-var-head,
  .ws-var-row {
    grid-template-columns: 90px minmax(0, 1fr) 68px;
  }
  .ws-hd-actions :deep(.ant-btn) {
    flex: 1 1 auto;
  }
}
</style>
