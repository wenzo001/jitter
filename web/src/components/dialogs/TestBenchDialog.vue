<script setup lang="ts">
import { computed, nextTick, ref } from 'vue'
import { useI18n } from 'vue-i18n'
import type { TestBenchConfig, TestBenchResponse, TestBenchResult, TestRunSummary } from '@/types/testbench'
import type { ConditionModel } from '@/types/form'
import { emptyCondition } from '@/types/form'
import type {
  HistoryDetail,
  HistorySummary,
  PreviewResponse,
  RequestDraft,
  RunDraftResponse,
} from '@/types/workspace'
import {
  cloneDraft,
  createEmptyDraft,
  createEmptyHttpDraft,
  createEmptyVariableSnapshot,
  newAttemptId,
  normalizeRequestDraft,
} from '@/types/workspace'
import { getTestRun, listTestRuns } from '@/api/testbench'
import {
  getHistoryDetail,
  getTaskDraft,
  listHistory,
  listTaskHistory,
  parseCurl,
  previewDraft,
  runDraft,
} from '@/api/workspace'
import { useAppStore } from '@/stores/app'
import { formatShortTime, formatTime } from '@/utils/format'
import { describeHostEnvironment, describeHostNetwork } from '@/utils/environment'
import ConditionFields from '@/components/task/ConditionFields.vue'
import RequestEditor from '@/components/workspace/RequestEditor.vue'
import ResponseViewer from '@/components/workspace/ResponseViewer.vue'

const props = defineProps<{ open: boolean }>()

const emit = defineEmits<{
  'update:open': [value: boolean]
  apply: [config: TestBenchConfig]
}>()

const { t } = useI18n()
const app = useAppStore()

const draft = ref<RequestDraft>(createEmptyDraft('debug'))
const preview = ref<PreviewResponse | null>(null)
const precheckEnabled = ref(false)
const conditions = ref<ConditionModel>(emptyCondition())
const expectStatus = ref('')
const expectBody = ref('')
const expectExpr = ref('')
const notifyEnabled = ref(false)
const notifyCurl = ref('')
const sendNotify = ref(false)
const taskId = ref<string | null>(null)
const taskName = ref('')
const source = ref('debug')

const running = ref(false)
const error = ref('')
const result = ref<TestBenchResult | null>(null)
const historyId = ref<string | null>(null)
const historySaved = ref(false)
const historyError = ref<string | null>(null)
const legacyNotice = ref(false)
const loadingDraft = ref(false)
/** cURL 视图里尚未「应用解析」的文本；与已生效 rawCurl 不同则禁止发送 / 带入表单。 */
const pendingCurlText = ref('')
/** 导入/任务草稿存在解析错误（被拒绝参数、坏 cURL）时禁止误发残缺配置。 */
const blockedReason = ref('')
/** 同一编辑器当前编辑的请求段：主请求 / 前置 / 通知（逐段共用 RequestEditor）。 */
const editorSection = ref<'main' | 'precheck' | 'notify'>('main')

const history = ref<HistorySummary[]>([])
const legacyRuns = ref<TestRunSummary[]>([])

const holidayReady = computed(() => app.holiday?.hasCurrentYear === true)
const envText = computed(() => describeHostEnvironment(app.environment, t))
const networkText = computed(() => describeHostNetwork(app.environment, t))

const summaryText = computed(() => {
  const summary = result.value?.summary
  if (!summary) return ''
  if (summary.skipped) return t('testbench.summarySkipped')
  if (summary.matched) return summary.notifySent ? t('testbench.summaryNotified') : t('testbench.summarySuccess')
  if (summary.error) return t('testbench.summaryFailed')
  return t('testbench.summaryNotMet')
})

/** ResponseViewer 使用与工作区一致的响应包；旧结果也包成同一形状。 */
const resultEnvelope = computed<RunDraftResponse | null>(() => {
  if (!result.value) return null
  return {
    result: result.value,
    test_run_id: null,
    history_id: historyId.value,
    history_saved: historySaved.value,
    history_error: historyError.value,
    historyId: historyId.value,
    historySaved: historySaved.value,
    historyError: historyError.value,
  }
})

let historySeq = 0
let runSeq = 0
let applying = false

const sectionHttp = computed(() => {
  if (editorSection.value === 'precheck') {
    return draft.value.precheck ?? createEmptyHttpDraft({ source: draft.value.http.source })
  }
  if (editorSection.value === 'notify') {
    return draft.value.notify ?? createEmptyHttpDraft({ source: draft.value.http.source })
  }
  return draft.value.http
})
const sectionDraft = computed<RequestDraft>(() => ({ ...draft.value, http: sectionHttp.value }))
const sectionTabs = computed<Array<{ key: 'main' | 'precheck' | 'notify'; keyName: string }>>(
  () => [
    { key: 'main', keyName: 'testbench.sectionMain' },
    { key: 'precheck', keyName: 'testbench.sectionPrecheck' },
    { key: 'notify', keyName: 'testbench.sectionNotifyTab' },
  ],
)
const curlPending = computed(
  () =>
    sectionHttp.value.editorMode === 'curl' &&
    pendingCurlText.value !== (sectionHttp.value.rawCurl ?? ''),
)

function switchSection(next: 'main' | 'precheck' | 'notify'): void {
  if (next === editorSection.value || running.value) return
  if (curlPending.value) {
    error.value = t('workspace.curlApplyFirst')
    return
  }
  editorSection.value = next
  if (next === 'precheck') {
    precheckEnabled.value = true
    if (!draft.value.precheck) {
      draft.value.precheck = createEmptyHttpDraft({ source: draft.value.http.source })
    }
    void app.loadEnvironment(true)
  } else if (next === 'notify') {
    notifyEnabled.value = true
    if (!draft.value.notify) {
      draft.value.notify = createEmptyHttpDraft({ source: draft.value.http.source })
    }
  }
  pendingCurlText.value = sectionHttp.value.rawCurl ?? ''
  error.value = ''
}

function conditionsToDraft(): RequestDraft['conditions'] {
  const c = conditions.value
  return {
    weekdays: [...c.weekdays],
    timeStart: c.timeStart,
    timeEnd: c.timeEnd,
    requireAc: c.requireAc,
    requireNetwork: c.requireNetwork,
    ipPattern: c.ipPattern,
    dayType: c.dayType,
    expectStatus: c.expectStatus,
    expr: c.expr,
  }
}

function draftToLocals(value: RequestDraft): void {
  draft.value = cloneDraft(value)
  editorSection.value = 'main'
  pendingCurlText.value = value.http.rawCurl ?? ''
  precheckEnabled.value = value.precheckEnabled
  const cond = value.conditions
  conditions.value = {
    weekdays: [...cond.weekdays],
    timeStart: cond.timeStart,
    timeEnd: cond.timeEnd,
    requireAc: cond.requireAc,
    requireNetwork: cond.requireNetwork,
    ipPattern: cond.ipPattern,
    dayType: cond.dayType,
    curl: value.precheck?.rawCurl ?? '',
    expectStatus: cond.expectStatus,
    expr: cond.expr,
  }
  expectStatus.value = value.expectStatus
  expectBody.value = value.expectBody
  expectExpr.value = value.expectExpr
  notifyEnabled.value = value.notifyEnabled
  notifyCurl.value = value.notify?.rawCurl ?? ''
  sendNotify.value = false
}

function onDraftUpdate(next: RequestDraft): void {
  const normalized = normalizeRequestDraft(next)
  if (editorSection.value === 'precheck') {
    draft.value = { ...draft.value, precheckEnabled: true, precheck: normalized.http }
  } else if (editorSection.value === 'notify') {
    draft.value = { ...draft.value, notifyEnabled: true, notify: normalized.http }
  } else {
    draft.value = normalized
  }
  pendingCurlText.value = sectionHttp.value.rawCurl ?? ''
}

function onCurlText(text: string): void {
  pendingCurlText.value = text
}

/** 把弹窗里旧式条件 / 通知输入同步回统一草稿（前置、通知仍走同一解析器）。 */
async function syncLegacySections(): Promise<void> {
  draft.value.conditions = conditionsToDraft()
  draft.value.expectStatus = expectStatus.value
  draft.value.expectBody = expectBody.value
  draft.value.expectExpr = expectExpr.value
  draft.value.precheckEnabled = precheckEnabled.value
  draft.value.notifyEnabled = notifyEnabled.value
  draft.value.http.environmentId = draft.value.http.environmentId ?? null

  // 前置 / 通知请求现在由统一编辑器直接写入 draft.precheck / draft.notify；
  // 只有从旧配置初始打开（draft 中还没有对应请求）时，才用旧 cURL 文本兜底解析。
  await hydrateLegacyRequests()
}

async function hydrateLegacyRequests(): Promise<void> {
  if (
    precheckEnabled.value &&
    !draft.value.precheck &&
    conditions.value.curl.trim()
  ) {
    const raw = conditions.value.curl.trim()
    const parsed = await parseCurl(raw)
    if (parsed.errors.length > 0) {
      blockedReason.value = parsed.errors.map((item) => item.message).join('；')
    }
    draft.value.precheck = { ...parsed.draft.http, rawCurl: raw }
  }
  if (notifyEnabled.value && !draft.value.notify && notifyCurl.value.trim()) {
    const raw = notifyCurl.value.trim()
    const parsed = await parseCurl(raw)
    if (parsed.errors.length > 0) {
      blockedReason.value = parsed.errors.map((item) => item.message).join('；')
    }
    draft.value.notify = { ...parsed.draft.http, rawCurl: raw }
  }
}

async function openWith(config?: Partial<TestBenchConfig>) {
  historySeq += 1
  runSeq += 1
  history.value = []
  legacyRuns.value = []
  result.value = null
  preview.value = null
  error.value = ''
  blockedReason.value = ''
  historyId.value = null
  historySaved.value = false
  historyError.value = null
  legacyNotice.value = false
  running.value = false
  taskId.value = config?.taskId ?? null
  taskName.value = config?.taskName ?? ''
  source.value = taskId.value ? 'task' : 'debug'
  sendNotify.value = false

  if (config?.draft) {
    draftToLocals(config.draft)
    preview.value = config.resolved ?? null
  } else {
    draftToLocals(createEmptyDraft(source.value === 'task' ? 'task' : 'debug'))
    if (config) {
      conditions.value = config.conditions
        ? (JSON.parse(JSON.stringify(config.conditions)) as ConditionModel)
        : emptyCondition()
      precheckEnabled.value = config.precheckEnabled ?? false
      expectStatus.value = config.expectStatus ?? ''
      expectBody.value = config.expectBody ?? ''
      expectExpr.value = config.expectExpr ?? ''
      notifyEnabled.value = config.notifyEnabled ?? false
      notifyCurl.value = config.notifyCurl ?? ''
    }
  }

  // 任务入口：优先取后端的无损草稿（含 cURL / 结构化字段 / 高级选项 / 条件 / 通知）。
  if (taskId.value && !config?.draft) {
    loadingDraft.value = true
    try {
      const data = await getTaskDraft(taskId.value)
      draftToLocals(data.draft)
      const blocking = (data.warnings ?? []).filter((item) => item.code === 'LEGACY_CURL_INVALID')
      if (blocking.length > 0) {
        blockedReason.value = blocking.map((item) => item.message).join('；')
        error.value = blockedReason.value
      }
      if (data.warnings?.length) {
        app.setStatus(data.warnings.map((item) => item.message).join('；'))
      }
    } catch {
      // 取不到无损草稿时回退到旧 cURL 文本，至少保留原试跑能力。
      if (config?.curl?.trim()) {
        const parsed = await parseCurl(config.curl)
        draft.value.http = { ...parsed.draft.http, source: 'task', rawCurl: config.curl, editorMode: 'curl' }
        if (parsed.errors.length > 0) {
          blockedReason.value = parsed.errors.map((item) => item.message).join('；')
          error.value = blockedReason.value
        }
      }
    } finally {
      loadingDraft.value = false
    }
  } else if (!config?.draft && config?.curl?.trim()) {
    try {
      const parsed = await parseCurl(config.curl)
      draft.value.http = {
        ...parsed.draft.http,
        source: source.value === 'task' ? 'task' : 'debug',
        rawCurl: config.curl,
        editorMode: 'curl',
      }
      if (parsed.errors.length > 0) {
        blockedReason.value = parsed.errors.map((item) => item.message).join('；')
        error.value = blockedReason.value
      }
    } catch {
      // 保留空草稿 + 错误，不误发旧配置。
    }
  }

  // 旧入口只带 precheck_curl / notify_curl 时，转成对应段的草稿后再进入统一编辑器。
  await hydrateLegacyRequests()
  if (blockedReason.value && !error.value) error.value = blockedReason.value
  draft.value.precheckEnabled = precheckEnabled.value
  draft.value.notifyEnabled = notifyEnabled.value

  if (precheckEnabled.value) void app.loadEnvironment(true)
  if (taskId.value) {
    void loadHistory()
    void loadLegacyRuns()
  } else {
    void loadHistory()
  }
}

function close() {
  if (running.value) return
  emit('update:open', false)
}

async function loadHistory() {
  const seq = ++historySeq
  const id = taskId.value
  try {
    const data = id
      ? await listTaskHistory(id, { pageSize: 10 })
      : await listHistory({ source: source.value, pageSize: 10 })
    if (seq !== historySeq) return
    history.value = data.items ?? []
  } catch {
    if (seq !== historySeq) return
    history.value = []
  }
}

async function loadLegacyRuns() {
  const id = taskId.value
  if (!id) {
    legacyRuns.value = []
    return
  }
  try {
    const data = await listTestRuns(id)
    legacyRuns.value = data.runs ?? []
  } catch {
    legacyRuns.value = []
  }
}

function buildLegacyPayload(): Record<string, unknown> | null {
  // 旧链路已由 draft 模式取代；此函数仅在极旧后端不支持 draft 响应时不做回退，
  // 避免同一尝试落两份不同格式的历史。保留空实现以表明不会偷偷发旧协议。
  return null
}

async function send() {
  if (running.value || applying) return
  error.value = ''
  if (blockedReason.value) {
    error.value = blockedReason.value
    return
  }
  if (curlPending.value) {
    error.value = t('workspace.curlApplyFirst')
    return
  }
  const seq = ++runSeq
  running.value = true
  // 发送即冻结：本次预览、执行、留档与结果展示只认这份草稿；同时立刻关闭真实通知授权。
  const notifyForSend = sendNotify.value
  sendNotify.value = false
  result.value = null
  legacyNotice.value = false
  historySaved.value = false
  historyError.value = null
  try {
    await syncLegacySections()
    if (blockedReason.value) {
      error.value = blockedReason.value
      return
    }
    const snapshot = cloneDraft(draft.value)
    const checked = await previewDraft({ draft: snapshot })
    if (seq !== runSeq) return
    preview.value = checked
    if (!checked.ok) {
      error.value =
        checked.errors.map((item) => item.message).join('；') || t('testbench.errNoCurl')
      return
    }
    const data = await runDraft({
      mode: 'draft',
      draft: snapshot,
      attemptId: newAttemptId(),
      source: source.value,
      name: taskName.value,
      taskId: taskId.value,
      sendNotify: notifyForSend,
    })
    // 弹窗已被重新打开 / 切到别的内容：丢掉迟到结果，只保留后台已写入的历史。
    if (seq !== runSeq) return
    result.value = data.result
    historyId.value = data.historyId
    historySaved.value = data.historySaved
    historyError.value = data.historyError
    app.setStatus(t('testbench.statusDone', { summary: summaryText.value }))
    if (data.historySaved) {
      draft.value.notifyEnabled = notifyEnabled.value
      if (data.historyError) app.setStatus(data.historyError, true)
      void loadHistory()
    } else if (data.historyError) {
      error.value = data.historyError
      app.setStatus(data.historyError, true)
    }
  } catch (err) {
    if (seq !== runSeq) return
    error.value = err instanceof Error ? err.message : String(err)
  } finally {
    if (seq === runSeq) running.value = false
  }
}

async function viewHistory(id: string) {
  if (running.value || applying) return
  const seq = ++runSeq
  try {
    const data = await getHistoryDetail(id)
    if (seq !== runSeq) return
    const item = data.item
    preview.value = null
    sendNotify.value = false
    legacyNotice.value = false
    if (item.draft) {
      draftToLocals(item.draft)
      sendNotify.value = false
    }
    if (item.steps?.length) {
      result.value = { steps: item.steps, summary: item.summary ?? emptySummary() }
    }
    historyId.value = item.id
    historySaved.value = true
    historyError.value = null
    app.setStatus(t('testbench.statusView', { time: formatTime(item.createdAt) }))
  } catch (err) {
    if (seq !== runSeq) return
    app.setStatus(err instanceof Error ? err.message : String(err), true)
  }
}

function emptySummary() {
  return {
    matched: false,
    skipped: false,
    status: null,
    error: null,
    totalMs: 0,
    notifySent: false,
    notifyFailed: false,
  }
}

async function showRun(id: number) {
  if (running.value || applying) return
  const seq = ++runSeq
  try {
    const data = await getTestRun(id)
    if (seq !== runSeq) return
    if (data.run) {
      preview.value = null
      result.value = { steps: data.run.steps, summary: data.run.summary }
      historyId.value = null
      historySaved.value = false
      legacyNotice.value = true
      sendNotify.value = false
      app.setStatus(t('testbench.statusView', { time: formatTime(data.run.created_at) }))
    }
  } catch (err) {
    if (seq !== runSeq) return
    app.setStatus(err instanceof Error ? err.message : String(err), true)
  }
}

async function apply() {
  if (running.value || applying) return
  applying = true
  error.value = ''
  if (blockedReason.value) {
    error.value = blockedReason.value
    applying = false
    return
  }
  if (curlPending.value) {
    error.value = t('workspace.curlApplyFirst')
    applying = false
    return
  }
  try {
    await syncLegacySections()
    const snapshot = cloneDraft(draft.value)
    const checked = await previewDraft({ draft: snapshot })
    preview.value = checked
    if (!checked.ok) {
      error.value = checked.errors.map((item) => item.message).join('；')
      return
    }
    const config: TestBenchConfig = {
      curl: checked.main?.actualCurl || '',
      precheckEnabled: precheckEnabled.value,
      conditions: JSON.parse(JSON.stringify(conditions.value)),
      expectStatus: expectStatus.value,
      expectBody: expectBody.value,
      expectExpr: expectExpr.value,
      notifyEnabled: notifyEnabled.value,
      notifyCurl: notifyCurl.value,
      taskId: taskId.value,
      taskName: taskName.value,
      draft: snapshot,
      resolved: checked,
    }
    emit('apply', config)
    emit('update:open', false)
  } catch (err) {
    error.value = err instanceof Error ? err.message : String(err)
  } finally {
    applying = false
  }
}

defineExpose({ openWith })
</script>

<template>
  <a-modal
    :open="open"
    :title="taskName ? $t('testbench.titleWithTask', { name: taskName }) : $t('testbench.title')"
    width="min(980px, 96vw)"
    :footer="null"
    wrap-class-name="jit-modal-sheet testbench-modal"
    @update:open="!$event && close()"
    @cancel="close"
  >
    <p class="field-hint" style="margin-top: 0">
      {{ $t('testbench.intro') }}
    </p>
    <p class="field-hint" data-testid="testbench-history-note">
      {{ $t('testbench.recordNote') }}
    </p>

    <div class="testbench-editor">
      <div class="testbench-section-tabs" role="tablist" :aria-label="$t('testbench.sectionTabsLabel')">
        <button
          v-for="tab in sectionTabs"
          :key="tab.key"
          type="button"
          role="tab"
          class="re-tab"
          :class="{ 'is-active': editorSection === tab.key }"
          :aria-selected="editorSection === tab.key"
          :data-testid="`testbench-section-${tab.key}`"
          :disabled="running"
          @click="switchSection(tab.key)"
        >
          {{ $t(tab.keyName) }}
          <span v-if="tab.key === 'precheck' && precheckEnabled" class="http-tab-count">●</span>
          <span v-if="tab.key === 'notify' && notifyEnabled" class="http-tab-count">●</span>
        </button>
      </div>
      <p class="field-hint testbench-section-hint">{{ $t('testbench.sectionHint') }}</p>
      <a-spin :spinning="loadingDraft">
        <RequestEditor
          :key="editorSection"
          :draft="sectionDraft"
          :show-conditions="false"
          :disabled="running"
          @update:draft="onDraftUpdate"
          @update:curl-text="onCurlText"
        />
      </a-spin>
    </div>

    <a-divider style="margin: 12px 0">{{ $t('testbench.sectionCondition') }}</a-divider>
    <div class="switch-field">
      <a-switch v-model:checked="precheckEnabled" size="small" data-testid="testbench-precheck-switch" />
      <div class="switch-field-label">{{ $t('testbench.simulateCondition') }}</div>
    </div>
    <ConditionFields
      v-if="precheckEnabled"
      v-model="conditions"
      :env-text="envText"
      :network-text="networkText"
      :holiday-ready="holidayReady"
      :hide-curl="true"
      style="margin-top: 10px"
    />

    <a-divider style="margin: 10px 0">{{ $t('testbench.sectionSuccess') }}</a-divider>
    <div class="form-grid-2">
      <div class="field">
        <label class="field-label">{{ $t('testbench.expectStatus') }}</label>
        <a-input v-model:value="expectStatus" :placeholder="t('testbench.expectStatusPlaceholder')" />
      </div>
      <div class="field">
        <label class="field-label">{{ $t('testbench.expectBody') }}</label>
        <a-textarea v-model:value="expectBody" :auto-size="{ minRows: 1, maxRows: 4 }" class="mono" />
      </div>
    </div>
    <div class="field">
      <label class="field-label">{{ $t('testbench.expectExpr') }}</label>
      <a-textarea v-model:value="expectExpr" :auto-size="{ minRows: 1, maxRows: 4 }" class="mono" />
    </div>

    <a-divider style="margin: 10px 0">{{ $t('testbench.sectionNotify') }}</a-divider>
    <div class="switch-field">
      <a-switch v-model:checked="notifyEnabled" size="small" />
      <div class="switch-field-label">{{ $t('testbench.notifyOnSuccess') }}</div>
    </div>
    <div v-if="notifyEnabled" style="margin-top: 8px">
      <a-checkbox v-model:checked="sendNotify" style="margin-top: 6px" data-testid="testbench-send-notify">
        {{ $t('testbench.notifyActuallySend') }}
      </a-checkbox>
    </div>

    <a-alert v-if="error" type="error" :message="error" show-icon style="margin-top: 12px" />

    <div class="test-actions">
      <a-button :disabled="running || applying || Boolean(blockedReason) || curlPending || (!draft.http.url?.trim?.() && !draft.http.rawCurl)" @click="apply">
        {{ $t('testbench.applyToForm') }}
      </a-button>
      <div class="test-actions-end">
        <a-button @click="close">{{ $t('testbench.close') }}</a-button>
        <a-button type="primary" :loading="running" :disabled="curlPending || Boolean(blockedReason)" data-testid="testbench-run" @click="send">
          {{ $t('testbench.start') }}
        </a-button>
      </div>
    </div>

    <div v-if="history.length || legacyRuns.length" style="margin-top: 14px">
      <div class="field-label">{{ $t('testbench.historyTitle') }}</div>
      <div class="test-history">
        <a-button
          v-for="item in history"
          :key="item.id"
          size="small"
          :disabled="running || applying"
          data-testid="testbench-history-item"
          @click="viewHistory(item.id)"
        >
          {{ formatShortTime(item.createdAt) }}
          {{ item.outcome === 'success' ? $t('testbench.historySuccess') : $t('testbench.historyFail') }}
          <template v-if="item.pinnedAt">· ★</template>
        </a-button>
        <a-button
          v-for="run in legacyRuns"
          :key="`legacy-${run.id}`"
          size="small"
          :disabled="running || applying"
          data-testid="testbench-legacy-run"
          @click="showRun(run.id)"
        >
          {{ formatShortTime(run.created_at) }}
          {{ run.ok ? $t('testbench.historySuccess') : $t('testbench.historyFail') }}
          · {{ $t('testbench.legacyTag') }}
        </a-button>
      </div>
    </div>

    <a-alert
      v-if="legacyNotice"
      type="warning"
      show-icon
      style="margin-top: 10px"
      :message="$t('testbench.legacyNotice')"
    />

    <template v-if="result">
      <a-divider style="margin: 16px 0 12px">{{ $t('testbench.resultTitle') }}</a-divider>
      <div class="test-result-meta">
        <a-tag :color="result.summary.skipped ? 'orange' : result.summary.matched ? 'success' : result.summary.error ? 'error' : 'orange'">
          {{ summaryText }}
        </a-tag>
        <span class="muted">{{ $t('testbench.totalDuration', { value: result.summary.totalMs ?? 0 }) }}</span>
        <span v-if="historySaved" class="muted">{{ $t('testbench.historyRecorded') }}</span>
        <span v-if="historyError" class="field-error">{{ historyError }}</span>
      </div>
      <ResponseViewer :result="resultEnvelope" :preview="preview" :draft="draft" />
    </template>
  </a-modal>
</template>

<style scoped>
.testbench-section-tabs {
  display: flex;
  flex-wrap: wrap;
  gap: 2px;
  border-bottom: 1px solid var(--border);
  padding-bottom: 2px;
  margin-bottom: 4px;
}

.testbench-section-tabs .re-tab {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 5px 10px;
  min-height: 30px;
  border: none;
  border-bottom: 2px solid transparent;
  border-radius: 6px 6px 0 0;
  background: transparent;
  color: var(--text-secondary);
  font-size: 12.5px;
  cursor: pointer;
}

.testbench-section-tabs .re-tab:hover {
  background: var(--fill);
  color: var(--text);
}

.testbench-section-tabs .re-tab.is-active {
  color: var(--accent);
  border-bottom-color: var(--accent);
  font-weight: 550;
}

.testbench-section-tabs .re-tab:disabled {
  opacity: 0.55;
  cursor: not-allowed;
}

.testbench-section-tabs .http-tab-count {
  color: var(--accent);
  font-size: 9px;
  line-height: 1;
}

.testbench-section-hint {
  margin: 0 0 6px;
}

.test-actions {
  display: flex;
  justify-content: space-between;
  gap: 8px;
  margin-top: 14px;
  flex-wrap: wrap;
}

.test-actions-end {
  display: flex;
  gap: 8px;
}

.test-history {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  margin-top: 8px;
}

.test-result-meta {
  display: flex;
  align-items: center;
  gap: 10px;
  margin-bottom: 10px;
  flex-wrap: wrap;
}

@media (max-width: 720px) {
  .test-actions {
    align-items: stretch;
  }

  .test-actions-end {
    width: 100%;
  }

  .test-actions-end .ant-btn {
    flex: 1 1 0;
  }
}
</style>
