<script setup lang="ts">
import type { Task } from '@/types/task'
import type { TaskFormModel, FormErrors } from '@/types/form'
import type { TaskPayload, SchedulePreviewResponse } from '@/types/task'
import { emptyFormModel, formModelFromTask, copiedTaskName } from '@/types/form'
import { createTask, updateTask, previewSchedule } from '@/api/tasks'
import { isApiError, localizeBackendMessage } from '@/api/client'
import { useAppStore } from '@/stores/app'
import { useTasksStore } from '@/stores/tasks'
import { formatShortTime, formatClockSecond, hhmm } from '@/utils/format'
import { headersTextToJson, requestToCurl } from '@/utils/curl'
import { describeHostEnvironment, describeHostNetwork } from '@/utils/environment'
import {
  logRetentionOptions as logRetentionOptionsOf,
  logRetentionValue as logRetentionValueOf,
  parseLogRetention,
} from '@/utils/log-retention'
import ConditionFields from './ConditionFields.vue'
import TestBenchDialog from '@/components/dialogs/TestBenchDialog.vue'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import TemplateManagerDialog from '@/components/view/TemplateManagerDialog.vue'
import { listViewTemplates } from '@/api/view'
import type { ViewTemplateRow } from '@/types/view'
import { computed, nextTick, onMounted, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import type { TestBenchConfig } from '@/types/testbench'
import type { ResolvedTaskDraftPayload } from '@/types/workspace'
import {
  applyDraftToTaskForm,
  applyResolvedPayloadToTaskForm,
  draftFromTaskForm,
} from '@/utils/draftBridge'

const { t } = useI18n()

const app = useAppStore()
const tasksStore = useTasksStore()

const emit = defineEmits<{
  saved: [task: Task]
  close: []
}>()

const model = ref<TaskFormModel>(emptyFormModel())
const baseline = ref(JSON.stringify(model.value))
/** 打开/回填表单时的请求原文快照：用来判断用户是否改过 cURL，从而丢弃已过期的隐藏 options。 */
const initialCurl = ref('')
const initialPrecheckCurl = ref('')
const initialNotifyCurl = ref('')
const errors = ref<FormErrors>({})
const submitting = ref(false)
const editingId = ref<string | null>(null)
const editingName = ref('')
/** 保存请求失败时显示在对话框内的错误（不能只写全局状态行）。 */
const submitError = ref('')
/** 当前表单是从已有任务「复制」来的草稿：提交时默认停用。 */
const copyDraft = ref(false)

function captureInitialSources(): void {
  initialCurl.value = model.value.curl
  initialPrecheckCurl.value = model.value.conditions.curl
  initialNotifyCurl.value = model.value.notifyCurl
}

// 用户改了 cURL 原文，就说明新的 cURL 才是选项来源；否则旧的隐藏 options 会覆盖新加的 -k/代理。
watch(
  () => model.value.curl,
  (value) => {
    if (value !== initialCurl.value) model.value.requestOptions = ''
  },
)
watch(
  () => model.value.conditions.curl,
  (value) => {
    if (value !== initialPrecheckCurl.value) model.value.precheckOptions = ''
  },
)
watch(
  () => model.value.notifyCurl,
  (value) => {
    if (value !== initialNotifyCurl.value) model.value.notifyOptions = ''
  },
)

/* ---------------- 数据展示（看板） ---------------- */

const viewEnabled = ref(false)
/** 任务自带的模板 JSON：用户自己填，不依赖模板库。 */
const viewTemplateJson = ref('')
const viewTemplates = ref<ViewTemplateRow[]>([])
const viewTemplatesLoading = ref(false)
const viewManagerOpen = ref(false)
/** 编辑中的任务最近一次执行的日志 id（模板「自动推断」用）。 */
const viewLastLogId = ref<number | null>(null)
/** 「从模板库导入」的临时选中值（导入只是把 JSON 拷进文本框）。 */
const viewImportId = ref<string | null>(null)

/** 一键插入的示例模板：璇玑额度（含 deepseek-flash / v4-pro / glm-5.3-flash）。 */
const VIEW_EXAMPLE = `{
  "version": 1,
  "name": "璇玑额度",
  "models": ["deepseek-flash", "deepseek-v4-pro", "glm-5.3-flash"],
  "card": {
    "items": [
      { "label": "flash", "path": "$.models[model=deepseek-flash].windows.5h", "format": "used_of_limit" },
      { "label": "pro", "path": "$.models[model=deepseek-v4-pro].windows.5h", "format": "used_of_limit" },
      { "label": "glm", "path": "$.models[model=glm-5.3-flash].windows.5h", "format": "used_of_limit" }
    ]
  },
  "blocks": [
    { "type": "status", "label": "当前窗口", "path": "$.current_window", "format": "window" },
    {
      "type": "table",
      "title": "额度",
      "path": "$.models",
      "maxRows": 10,
      "columns": [
        { "label": "模型", "path": "model" },
        { "label": "5 小时", "path": "windows.5h", "format": "used_of_limit", "compare": "prev_success",
          "tones": [{ "gte": 80, "tone": "warn" }, { "gte": 100, "tone": "danger" }],
          "subPath": "windows.5h.reset_at", "subFormat": "datetime", "subPrefix": "重置 " },
        { "label": "本周", "path": "windows.week", "format": "used_of_limit",
          "tones": [{ "gte": 80, "tone": "warn" }, { "gte": 100, "tone": "danger" }],
          "subPath": "windows.week.reset_at", "subFormat": "datetime", "subPrefix": "重置 " },
        { "label": "本月", "path": "windows.month", "format": "used_of_limit",
          "tones": [{ "gte": 80, "tone": "warn" }, { "gte": 100, "tone": "danger" }],
          "subPath": "windows.month.reset_at", "subFormat": "datetime", "subPrefix": "重置 " }
      ]
    },
    { "type": "trend", "title": "flash 的 5h 用量", "format": "token", "limit": 10,
      "path": "$.models[model=deepseek-flash].windows.5h.used" }
  ]
}`

const viewImportOptions = computed(() =>
  viewTemplates.value.map((row) => ({
    value: row.id,
    label: row.builtin ? t('view.form.builtinSuffix', { name: row.name }) : row.name,
  })),
)

const viewSnapshot = computed(() =>
  JSON.stringify({ enabled: viewEnabled.value, template: viewTemplateJson.value }),
)
const baselineView = ref(viewSnapshot.value)

async function loadViewTemplates(force = false): Promise<void> {
  if (!force && viewTemplates.value.length > 0) return
  viewTemplatesLoading.value = true
  try {
    const data = await listViewTemplates()
    viewTemplates.value = data.templates
  } catch {
    // 模板库只是「导入片段」的来源，加载失败不影响手填 JSON。
  } finally {
    viewTemplatesLoading.value = false
  }
}

function applyViewFromTask(task: Task): void {
  viewEnabled.value = task.view_enabled === 1
  viewLastLogId.value = task.last_run?.id ?? null
  viewTemplateJson.value = task.view_template ?? ''
  viewImportId.value = null
  baselineView.value = JSON.stringify({
    enabled: viewEnabled.value,
    template: viewTemplateJson.value,
  })
  if (viewEnabled.value) void loadViewTemplates()
}

/** 从模板库导入：只把 JSON 拷进文本框，任务里保存的是这段 JSON 本身。 */
function importFromLibrary(value: unknown): void {
  const id = value === null || value === undefined ? '' : String(value)
  viewImportId.value = id === '' ? null : id
  const row = viewTemplates.value.find((item) => item.id === id)
  if (row) viewTemplateJson.value = row.template
}

function insertExample(): void {
  viewTemplateJson.value = VIEW_EXAMPLE
}

function onViewTemplateApplied(): void {
  void loadViewTemplates(true)
}

function resetViewForm(): void {
  viewEnabled.value = false
  viewTemplateJson.value = ''
  viewImportId.value = null
  viewLastLogId.value = null
  baselineView.value = viewSnapshot.value
}

watch(viewEnabled, (on) => {
  if (on) void loadViewTemplates()
})

const dirty = computed(
  () => JSON.stringify(model.value) !== baseline.value || viewSnapshot.value !== baselineView.value,
)

/** 弹窗底部左侧的提示文案。 */
const footerHint = computed(() => {
  if (dirty.value) return t('taskForm.footerDirty')
  if (editingId.value) return t('taskForm.footerEditing')
  return t('taskForm.footerDefault')
})

const modeOptions = computed(() => [
  { label: t('taskForm.modeCurl'), value: 'curl' },
  { label: t('taskForm.modeStructured'), value: 'structured' },
])
const scheduleOptions = computed(() => [
  { label: t('taskForm.scheduleDaily'), value: 'daily' },
  { label: t('taskForm.scheduleInterval'), value: 'interval' },
])
const dailyModeOptions = computed(() => [
  { label: t('taskForm.dailyRange'), value: 'range' },
  { label: t('taskForm.dailyExact'), value: 'exact' },
  { label: t('taskForm.dailyJitter'), value: 'jitter' },
])
const unitOptions = computed(() => [
  { label: t('taskForm.unitSecond'), value: 1 },
  { label: t('taskForm.unitMinute'), value: 60 },
  { label: t('taskForm.unitHour'), value: 3600 },
  { label: t('taskForm.unitDay'), value: 86400 },
])
const methodOptions = ['GET', 'POST', 'PUT', 'PATCH', 'DELETE', 'HEAD'].map((value) => ({
  label: value,
  value,
}))

const expectOpen = ref<string[]>([])
const precheckOn = ref(false)

const preview = ref<SchedulePreviewResponse | null>(null)
let previewTimer: number | undefined
let previewEpoch = 0

const testOpen = ref(false)
const testRef = ref<InstanceType<typeof TestBenchDialog> | null>(null)

const confirmOpen = ref(false)
const confirmTitle = ref('')
const confirmContent = ref('')
const confirmOkText = ref(t('common.ok'))
let confirmAction: (() => void) | null = null

const expectSummary = computed(() => {
  const parts: string[] = []
  if (model.value.expectStatus.trim()) {
    parts.push(t('taskForm.expectSummaryStatus', { value: model.value.expectStatus.trim() }))
  }
  if (model.value.expectBody.trim()) parts.push(t('taskForm.expectSummaryBody'))
  if (model.value.expectExpr.trim()) {
    parts.push(t('taskForm.expectSummaryExpr', { value: model.value.expectExpr.trim() }))
  }
  return parts.length
    ? t('taskForm.expectSummaryCustom', { items: parts.join(' + ') })
    : t('taskForm.expectSummaryDefault')
})

const envText = computed(() => describeHostEnvironment(app.environment, t))
const networkText = computed(() => describeHostNetwork(app.environment, t))

/**
 * 日志保留天数的可选项。
 *
 * 值用字符串 'inherit' 表示「跟随全局设置」，数字表示天数（0 = 永久保留）；
 * 表单模型里存的是 `number | null`（null = 跟随全局）。
 */
const logRetentionOptions = computed(() => logRetentionOptionsOf(t))

const logRetentionValue = computed(() => logRetentionValueOf(model.value.logRetentionDays))

function setLogRetention(value: unknown) {
  model.value.logRetentionDays = parseLogRetention(value)
}

/** 节假日数据就绪：当年数据存在，「仅工作日 / 仅休息日」选项才可选。 */
const holidayReady = computed(() => app.holiday?.hasCurrentYear === true)

const timeoutWarning = computed(() => {
  const timeout = Number(app.config.requestTimeoutMs)
  return !(Number.isFinite(timeout) && timeout > 0)
})

onMounted(() => {
  applyDefaultWindow()
  // 默认时间不算「未保存的修改」。
  baseline.value = JSON.stringify(model.value)
})

watch(
  () => app.config.defaultWindowMinutes,
  () => applyDefaultWindow(),
)

// 打开「执行条件」时拉一次主机环境，提示当前电源 / 网络 / 本机 IP。
watch(precheckOn, (on) => {
  if (on) void app.loadEnvironment(true)
})

function applyDefaultWindow() {
  if (model.value.scheduleKind !== 'daily') return
  if (model.value.windowStart || model.value.windowEnd) return
  const now = new Date()
  const minutes = Number(app.config.defaultWindowMinutes)
  const end = new Date(now.getTime() + (Number.isFinite(minutes) && minutes > 0 ? minutes : 5) * 60_000)
  model.value.windowStart = hhmm(now)
  model.value.windowEnd = hhmm(end)
  if (!model.value.exactTime) model.value.exactTime = hhmm(now)
}

/* ---------------- 编辑 / 重置 ---------------- */

function askThen(title: string, content: string, okText: string, action: () => void) {
  confirmTitle.value = title
  confirmContent.value = content
  confirmOkText.value = okText
  confirmAction = action
  confirmOpen.value = true
}

function onConfirm() {
  confirmOpen.value = false
  const action = confirmAction
  confirmAction = null
  action?.()
}

/** 从任务卡进入编辑：已有未保存修改时先确认。 */
function loadTask(task: Task) {
  const apply = () => {
    model.value = formModelFromTask(task)
    editingId.value = task.id
    editingName.value = task.name
    errors.value = {}
    submitError.value = ''
    copyDraft.value = false
    baseline.value = JSON.stringify(model.value)
    if (hasExpected(model.value)) expectOpen.value = ['expect']
    precheckOn.value = task.precheck_enabled === 1
    applyViewFromTask(task)
    captureInitialSources()
    schedulePreview()
  }
  if (dirty.value) {
    askThen(
      t('taskForm.switchTargetTitle'),
      t('taskForm.switchTargetContent'),
      t('taskForm.switchTargetOk'),
      apply,
    )
    return
  }
  apply()
}

/** 从任务卡「复制任务」进入：整份配置照搬，作为**新任务**创建。 */
function loadDraft(task: Task) {
  const apply = () => {
    const draft = formModelFromTask(task)
    draft.name = copiedTaskName(draft.name, t('taskForm.copySuffix'))
    model.value = draft
    // 新任务：不带 id，提交时走 create 而不是 update。
    editingId.value = null
    editingName.value = ''
    errors.value = {}
    submitError.value = ''
    copyDraft.value = true
    expectOpen.value = hasExpected(model.value) ? ['expect'] : []
    precheckOn.value = task.precheck_enabled === 1
    // 复制任务时看板配置一起带过来（模板引用仍然有效）。
    applyViewFromTask(task)
    // 复制来的内容就是这次的起点：不改动不算「有未保存的修改」。
    baseline.value = JSON.stringify(model.value)
    captureInitialSources()
    schedulePreview()
  }
  if (dirty.value) {
    askThen(
      t('taskForm.switchTargetTitle'),
      t('taskForm.switchTargetContent'),
      t('taskForm.switchTargetOk'),
      apply,
    )
    return
  }
  apply()
}

function resetForm(statusText?: string) {
  model.value = emptyFormModel()
  editingId.value = null
  editingName.value = ''
  errors.value = {}
  submitError.value = ''
  copyDraft.value = false
  expectOpen.value = []
  precheckOn.value = false
  resetViewForm()
  applyDefaultWindow()
  baseline.value = JSON.stringify(model.value)
  captureInitialSources()
  if (statusText) app.setStatus(statusText)
  schedulePreview()
}

function onCancel() {
  if (!dirty.value) {
    resetForm()
    emit('close')
    return
  }
  askThen(t('taskForm.discardTitle'), t('taskForm.discardContent'), t('taskForm.discardOk'), () => {
    resetForm()
    emit('close')
  })
}

/** 打开「新建任务」：清空上一次的编辑状态。 */
function startCreate() {
  resetForm()
}

function resetIfEditing(taskId: string) {
  if (editingId.value === taskId) resetForm(t('taskForm.taskDeleted'))
}

function hasExpected(value: TaskFormModel): boolean {
  return Boolean(value.expectStatus.trim() || value.expectBody.trim() || value.expectExpr.trim())
}

/* ---------------- 调度预览 ---------------- */

function previewPayload(): Record<string, unknown> | null {
  const value = model.value
  if (value.scheduleKind === 'daily') {
    if (value.dailyMode === 'range') {
      if (!value.windowStart || !value.windowEnd || value.windowStart === value.windowEnd) return null
      return {
        schedule_kind: 'daily',
        window_start: value.windowStart,
        window_end: value.windowEnd,
        count: 7,
      }
    }
    if (!value.exactTime) return null
    const payload: Record<string, unknown> = {
      schedule_kind: 'daily',
      window_start: value.exactTime,
      window_end: value.exactTime,
      count: 7,
    }
    if (value.dailyMode === 'jitter') {
      const jitter = Number(value.jitterMinutes)
      if (Number.isInteger(jitter) && jitter > 0) {
        payload.daily_jitter_minutes = Math.min(jitter, 60)
      }
    }
    return payload
  }
  const amount = Number(value.intervalValue)
  const unit = Number(value.intervalUnit)
  if (!Number.isInteger(amount) || amount < 1 || !unit) return null
  const seconds = amount * unit
  if (seconds > 30 * 24 * 3600) return null
  const jitterRaw = Number(value.intervalJitter)
  const jitter = Number.isInteger(jitterRaw) && jitterRaw >= 0 ? Math.min(jitterRaw, seconds) : 0
  const payload: Record<string, unknown> = {
    schedule_kind: 'interval',
    interval_seconds: seconds,
    interval_jitter_seconds: jitter,
    count: 7,
  }
  const startAt = value.intervalStart ? new Date(value.intervalStart).getTime() : NaN
  if (Number.isFinite(startAt)) payload.interval_start_at = startAt
  return payload
}

function schedulePreview() {
  window.clearTimeout(previewTimer)
  previewEpoch += 1
  preview.value = null
  if (!previewPayload()) return
  previewTimer = window.setTimeout(() => void refreshPreview(), 300)
}

async function refreshPreview() {
  const epoch = (previewEpoch += 1)
  const payload = previewPayload()
  if (!payload) {
    preview.value = null
    return
  }
  try {
    const data = await previewSchedule(payload as never)
    if (epoch === previewEpoch) preview.value = data
  } catch {
    if (epoch === previewEpoch) preview.value = null
  }
}

watch(
  () => [
    model.value.scheduleKind,
    model.value.dailyMode,
    model.value.windowStart,
    model.value.windowEnd,
    model.value.exactTime,
    model.value.jitterMinutes,
    model.value.intervalValue,
    model.value.intervalUnit,
    model.value.intervalJitter,
    model.value.intervalStart,
  ],
  schedulePreview,
)

function previewLabel(timestamp: number): string {
  const data = preview.value
  if (data && data.kind === 'daily' && data.window && !data.window.instant) {
    return `${formatShortTime(timestamp)}–${data.window.end}`
  }
  return data?.kind === 'daily' ? formatShortTime(timestamp) : formatClockSecond(timestamp)
}

const previewNote = computed(() => {
  const data = preview.value
  if (!data) return ''
  if (data.kind === 'daily') {
    if (data.window?.instant) return t('taskForm.previewNoteInstant')
    if ((data.jitter_minutes ?? 0) > 0) {
      return t('taskForm.previewNoteJitter', {
        time: model.value.exactTime,
        minutes: data.jitter_minutes,
      })
    }
    return t('taskForm.previewNoteWindow')
  }
  return (model.value.intervalJitter ?? 0) > 0
    ? t('taskForm.previewNoteIntervalJitter', { seconds: model.value.intervalJitter })
    : ''
})

/* ---------------- 校验 ---------------- */

function validate(): FormErrors {
  const value = model.value
  const result: FormErrors = {}

  if (!value.name.trim()) result.name = t('taskForm.errName')

  if (value.mode === 'curl') {
    if (!value.curl.trim()) result.curl = t('taskForm.errCurl')
  } else {
    const url = value.url.trim()
    if (!url) result.url = t('taskForm.errUrl')
    else if (!/^https?:\/\//i.test(url)) result.url = t('taskForm.errUrlScheme')
  }

  if (value.scheduleKind === 'daily') {
    if (value.dailyMode === 'range') {
      if (!value.windowStart || !value.windowEnd) {
        result.windowStart = t('taskForm.errWindow')
      } else if (value.windowStart === value.windowEnd) {
        result.windowStart = t('taskForm.errWindowSame')
      }
    } else {
      if (!value.exactTime) result.exactTime = t('taskForm.errExactTime')
      if (value.dailyMode === 'jitter') {
        const jitter = Number(value.jitterMinutes)
        if (!Number.isInteger(jitter) || jitter < 0 || jitter > 60) {
          result.jitterMinutes = t('taskForm.errJitterMinutes')
        }
      }
    }
  } else {
    const amount = Number(value.intervalValue)
    const unit = Number(value.intervalUnit)
    if (!Number.isInteger(amount) || amount < 1) {
      result.intervalValue = t('taskForm.errIntervalValue')
    } else if (amount * unit > 30 * 24 * 3600) {
      result.intervalValue = t('taskForm.errIntervalTooLong')
    }
    const jitter = Number(value.intervalJitter || 0)
    if (!Number.isInteger(jitter) || jitter < 0) {
      result.intervalJitter = t('taskForm.errIntervalJitter')
    } else if (amount * unit && jitter > amount * unit) {
      result.intervalJitter = t('taskForm.errJitterTooLarge')
    }
  }

  if (value.notifyEnabled && !value.notifyCurl.trim()) {
    result.notifyCurl = t('taskForm.errNotifyCurl')
  }

  const expectStatus = value.expectStatus.trim()
  if (expectStatus) {
    const status = Number(expectStatus)
    if (!Number.isInteger(status) || status < 100 || status > 599) {
      result.expectStatus = t('taskForm.errExpectStatus')
    }
  }

  const cond = value.conditions
  if (precheckOn.value) {
    validateConditions(cond, result)
  }

  if (viewEnabled.value) {
    const raw = viewTemplateJson.value.trim()
    if (!raw) {
      result.viewTemplate = t('view.form.errTemplateEmpty')
    } else {
      try {
        const parsed = JSON.parse(raw) as { version?: unknown }
        if (parsed.version !== 1) result.viewTemplate = t('view.form.errTemplateVersion')
      } catch (error) {
        result.viewTemplate = t('view.form.errTemplateJson', {
          message: error instanceof Error ? error.message : String(error),
        })
      }
    }
  }

  return result
}

/** 条件区校验，直接写入 result。 */
function validateConditions(cond: TaskFormModel['conditions'], result: FormErrors) {
  const hasTime = Boolean(cond.timeStart) || Boolean(cond.timeEnd)
  if (hasTime) {
    if (!cond.timeStart || !cond.timeEnd) {
      result.condTime = t('taskForm.errCondTime')
    } else if (cond.timeStart === cond.timeEnd) {
      result.condTime = t('taskForm.errCondTimeSame')
    }
  }
  const rawStatus = cond.expectStatus.trim()
  let status: number | null = null
  if (rawStatus) {
    status = Number(rawStatus)
    if (!Number.isInteger(status) || status < 100 || status > 599) {
      result.condStatus = t('taskForm.errCondStatus')
    }
  }
  const curl = cond.curl.trim()
  if (!curl && (status !== null || cond.expr.trim())) {
    result.condCurl = t('taskForm.errCondCurl')
  }
  const hasAny =
    cond.weekdays.length > 0 ||
    hasTime ||
    cond.requireAc ||
    cond.requireNetwork ||
    Boolean(cond.ipPattern.trim()) ||
    Boolean(cond.dayType) ||
    Boolean(curl)
  if (!hasAny) {
    result.condAny = t('taskForm.errCondAny')
  }
}

/* ---------------- 提交 ---------------- */

function buildPayload(): TaskPayload {
  const value = model.value
  const payload: TaskPayload = {
    name: value.name.trim(),
    schedule_kind: value.scheduleKind,
    mode: value.mode,
    notify_enabled: value.notifyEnabled,
    precheck_enabled: precheckOn.value,
    run_on_startup: value.runOnStartup,
  }

  if (value.scheduleKind === 'daily') {
    if (value.dailyMode === 'range') {
      payload.window_start = value.windowStart
      payload.window_end = value.windowEnd
    } else {
      payload.window_start = value.exactTime
      payload.window_end = value.exactTime
      if (value.dailyMode === 'jitter') {
        const jitter = Number(value.jitterMinutes)
        if (jitter > 0) payload.daily_jitter_minutes = jitter
      }
    }
  } else {
    payload.interval_seconds = Number(value.intervalValue) * Number(value.intervalUnit)
    payload.interval_jitter_seconds = Number(value.intervalJitter || 0)
    const startAt = value.intervalStart ? new Date(value.intervalStart).getTime() : NaN
    if (Number.isFinite(startAt)) payload.interval_start_at = startAt
  }

  if (value.mode === 'curl') {
    payload.curl = value.curl.trim()
  } else {
    payload.url = value.url.trim()
    payload.method = value.method
    payload.headers = value.headers
    if (value.body !== '') payload.body = value.body
  }
  // 高级选项（超时 / 代理 / 重定向 / TLS）不暴露为表单字段，但编辑任务时不能丢。
  // 只有非空对象才下发，旧后端不认识这些字段时也可安全忽略。
  const requestOptions = parseOptionsObject(value.requestOptions)
  if (requestOptions) payload.request_options = requestOptions

  const cond = value.conditions
  if (precheckOn.value) {
    if (cond.weekdays.length > 0) payload.precheck_weekdays = cond.weekdays
    if (cond.timeStart && cond.timeEnd) {
      payload.precheck_time_start = cond.timeStart
      payload.precheck_time_end = cond.timeEnd
    }
    if (cond.curl.trim()) payload.precheck_curl = cond.curl.trim()
    const precheckOptions = parseOptionsObject(value.precheckOptions)
    if (precheckOptions) payload.precheck_options = precheckOptions
    if (cond.ipPattern.trim()) payload.precheck_ip_pattern = cond.ipPattern.trim()
    if (cond.requireAc) payload.precheck_require_ac = true
    if (cond.requireNetwork) payload.precheck_require_network = true
    if (cond.dayType) payload.precheck_day_type = cond.dayType
    const status = cond.expectStatus.trim()
    if (status) payload.precheck_expect_status = Number(status)
    if (cond.expr.trim()) payload.precheck_expr = cond.expr.trim()
  }

  if (value.notifyEnabled) payload.notify_curl = value.notifyCurl.trim()
  if (value.notifyEnabled) {
    const notifyOptions = parseOptionsObject(value.notifyOptions)
    if (notifyOptions) payload.notify_options = notifyOptions
  }

  // 复制出来的新任务默认停用：确认无误后再手动启用，避免立刻产生真实请求。
  if (copyDraft.value && !editingId.value) payload.status = 'stopped'

  // null = 跟随全局设置；0 = 永久保留。
  payload.log_retention_days = value.logRetentionDays

  // 数据展示：模板 JSON 直接跟着任务保存（不再依赖模板库）。
  payload.view_enabled = viewEnabled.value
  if (viewEnabled.value) payload.view_template = viewTemplateJson.value.trim()

  if (value.expectStatus.trim()) payload.expect_status = Number(value.expectStatus.trim())
  if (value.expectBody !== '') payload.expect_body = value.expectBody
  if (value.expectExpr.trim() !== '') payload.expect_expr = value.expectExpr.trim()

  return payload
}

function parseOptionsObject(text: string): Record<string, unknown> | null {
  const trimmed = text.trim()
  if (!trimmed) return null
  try {
    const parsed = JSON.parse(trimmed) as unknown
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return null
    return Object.keys(parsed as Record<string, unknown>).length
      ? (parsed as Record<string, unknown>)
      : null
  } catch {
    return null
  }
}

async function submit() {
  if (submitting.value) return
  submitError.value = ''
  const found = validate()
  errors.value = found
  const keys = Object.keys(found)
  if (keys.length > 0) {
    app.setStatus(t('taskForm.needFix', { count: keys.length }), true)
    await nextTick()
    focusFirstError(keys[0])
    return
  }

  submitting.value = true
  const wasEditing = editingId.value
  let saved: Task | null = null
  try {
    const payload = buildPayload()
    const data = wasEditing
      ? await updateTask(wasEditing, payload)
      : await createTask(payload)
    saved = data.task
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error)
    const field = isApiError(error) ? error.field : undefined
    const fieldVisible = field ? document.querySelector(`[data-error-key="${field}"]`) !== null : false
    if (
      isApiError(error) &&
      error.code === 'TASK_CURL_INVALID' &&
      field &&
      fieldVisible &&
      ['curl', 'notifyCurl', 'condCurl'].includes(field)
    ) {
      errors.value = { ...errors.value, [field]: localizeBackendMessage(message) }
      submitError.value = ''
      app.setStatus(message, true)
      await nextTick()
      focusFirstError(field)
      return
    }
    // 错误必须留在对话框里：弹窗开着的时候全局状态行既看不见也来不及读。
    submitError.value = localizeBackendMessage(message)
    app.setStatus(message, true)
    await nextTick()
    focusSubmitError()
    return
  } finally {
    submitting.value = false
  }

  const task = saved as Task
  app.setStatus(
    !wasEditing
      ? t('taskForm.created', { name: task.name })
      : task.status === 'active'
        ? t('taskForm.savedActive', { name: task.name })
        : t('taskForm.savedInactive', { name: task.name }),
    false,
  )
  resetForm()
  // 保存已经成功，列表刷新失败不能伪装成「保存失败」把用户留在表单里诱导重复创建：
  // 用服务端返回的身份兜底更新本地列表，照常关闭对话框，只在状态行提示刷新失败。
  try {
    await tasksStore.load(true)
  } catch (error) {
    tasksStore.upsert(task)
    app.setStatus(error instanceof Error ? error.message : String(error), true)
  }
  tasksStore.select(task.id)
  emit('saved', task)
  emit('close')
}

function focusFirstError(key: string) {
  window.requestAnimationFrame(() => {
    const node = document.querySelector(`[data-error-key="${key}"]`)
    if (node instanceof HTMLElement) {
      node.scrollIntoView({ behavior: 'smooth', block: 'center' })
      const input = node.querySelector<HTMLElement>(
        'input:not([aria-hidden="true"]), textarea:not([aria-hidden="true"])',
      )
      const target = input ?? node.querySelector<HTMLElement>('button')
      target?.focus()
    }
  })
}

function focusSubmitError() {
  window.requestAnimationFrame(() => {
    const alert = document.querySelector<HTMLElement>('.form-submit-alert')
    alert?.scrollIntoView({ behavior: 'smooth', block: 'start' })
    alert?.focus({ preventScroll: true })
  })
}

/* ---------------- 试跑 ---------------- */

function currentCurl(): string {
  const value = model.value
  if (value.mode === 'curl') return value.curl.trim()
  const url = value.url.trim()
  if (!url) return ''
  return requestToCurl(value.method, url, headersTextToJson(value.headers), value.body || null)
}

async function openTest() {
  const value = model.value
  // 草稿是唯一执行依据：快捷试跑先按当前未保存表单构造独立草稿副本，
  // 传送给测试台后即使取消，也不会改动表单里的模式或调度设置。
  let draft: TestBenchConfig['draft']
  let parseErrors: Array<{ message: string }> = []
  try {
    const result = await draftFromTaskForm(value, precheckOn.value, Boolean(editingId.value))
    draft = result.draft
    parseErrors = result.parseErrors
  } catch (error) {
    // 解析器/网络失败一律不要把旧 cURL 当成可发送配置。
    app.setStatus(error instanceof Error ? error.message : String(error), true)
    return
  }
  if (parseErrors.length > 0) {
    // 被拒绝的参数 / 文件引用 / 坏 Header 等解析错误必须失败关闭，避免把残缺草稿真实发出。
    app.setStatus(parseErrors.map((item) => item.message).join('；'), true)
    return
  }
  const config: TestBenchConfig = {
    curl: currentCurl(),
    precheckEnabled: precheckOn.value,
    conditions: JSON.parse(JSON.stringify(value.conditions)),
    expectStatus: value.expectStatus,
    expectBody: value.expectBody,
    expectExpr: value.expectExpr,
    notifyEnabled: value.notifyEnabled,
    notifyCurl: value.notifyCurl,
    taskId: editingId.value,
    taskName: editingName.value,
    draft,
  }
  testOpen.value = true
  await nextTick()
  testRef.value?.openWith(config)
}

function applyTest(config: TestBenchConfig) {
  if (config.draft) {
    const result = applyDraftToTaskForm(model.value, config.draft, config.resolved)
    precheckOn.value = result.precheckOn
  } else {
    // 兼容旧调用方：仍在有草稿时优先草稿，不再把表单强制切回 cURL。
    model.value.mode = 'curl'
    model.value.curl = config.curl
    model.value.conditions = config.conditions
    model.value.expectStatus = config.expectStatus
    model.value.expectBody = config.expectBody
    model.value.expectExpr = config.expectExpr
    model.value.notifyEnabled = config.notifyEnabled
    model.value.notifyCurl = config.notifyCurl
    precheckOn.value = config.precheckEnabled
  }
  captureInitialSources()
  app.setStatus(t('taskForm.testConfigApplied'))
}

/** 接口调试工作区「转为任务」：填入解析后的固定值，默认不碰调度，由用户确认保存。 */
function applyResolvedTaskPayload(payload: ResolvedTaskDraftPayload): void {
  model.value.name = payload.name ?? ''
  model.value.curl = ''
  precheckOn.value = applyResolvedPayloadToTaskForm(model.value, payload)
  expectOpen.value = hasExpected(model.value) ? ['expect'] : []
  if (precheckOn.value) void app.loadEnvironment(true)
  // 预填内容就是新任务的起点；调度由用户接着填，默认窗口在 startCreate 时已生成。
  baseline.value = JSON.stringify(model.value)
  captureInitialSources()
  schedulePreview()
}

defineExpose({
  loadTask,
  loadDraft,
  resetIfEditing,
  isDirty: dirty,
  applyTestConfig: applyTest,
  applyResolvedTaskPayload,
  startCreate,
  requestClose: onCancel,
  submit,
  submitting,
  editingId,
  footerHint,
  model,
  precheckOn,
  copyDraft,
  submitError,
})
</script>

<template>
  <div class="task-form-shell">
    <form class="task-form" novalidate @submit.prevent="submit">
      <!-- 保存失败：错误留在对话框里（弹窗遮住顶栏时全局状态行看不到）。 -->
      <a-alert
        v-if="submitError"
        class="form-submit-alert"
        type="error"
        show-icon
        closable
        role="alert"
        tabindex="-1"
        style="margin-bottom: 12px"
        :message="submitError"
        @close="submitError = ''"
      />
      <!-- 复制任务：明确告知默认停用，确认后再启用。 -->
      <a-alert
        v-if="copyDraft"
        class="form-copy-alert"
        type="warning"
        show-icon
        style="margin-bottom: 12px"
        :message="$t('taskForm.copyHint')"
      />

      <!-- 1. 请求 -->
      <section class="form-section">
        <div class="section-head">
          <span class="section-step">1</span>
          <div>
            <h3>{{ $t('taskForm.sectionRequest') }}</h3>
            <p>{{ $t('taskForm.sectionRequestDesc') }}</p>
          </div>
        </div>

        <div class="field" data-error-key="name">
          <label class="field-label">{{ $t('taskForm.name') }} <span class="req">*</span></label>
          <a-input
            v-model:value="model.name"
            :status="errors.name ? 'error' : undefined"
            :placeholder="t('taskForm.namePlaceholder')"
            :maxlength="200"
            allow-clear
          />
          <div v-if="errors.name" class="field-error">{{ errors.name }}</div>
        </div>

        <div class="field">
          <label class="field-label">{{ $t('taskForm.modeLabel') }}</label>
          <a-segmented v-model:value="model.mode" :options="modeOptions" block />
        </div>

        <div v-if="model.mode === 'curl'" class="field" data-error-key="curl">
          <div class="field-label-row">
            <label class="field-label">{{ $t('taskForm.curlLabel') }} <span class="req">*</span></label>
            <a-button size="small" type="link" @click="openTest">{{ $t('taskForm.tryFirst') }}</a-button>
          </div>
          <a-textarea
            v-model:value="model.curl"
            :status="errors.curl ? 'error' : undefined"
            :auto-size="{ minRows: 5, maxRows: 12 }"
            class="mono"
            placeholder="curl -X POST 'https://example.com/api' -H 'Content-Type: application/json' -d '{&quot;ok&quot;:true}'"
          />
          <div v-if="errors.curl" class="field-error">{{ errors.curl }}</div>
        </div>

        <div v-else>
          <div class="field" data-error-key="url">
            <label class="field-label">{{ $t('taskForm.urlLabel') }} <span class="req">*</span></label>
            <a-input
              v-model:value="model.url"
              :status="errors.url ? 'error' : undefined"
              placeholder="https://example.com/api"
              allow-clear
            />
            <div v-if="errors.url" class="field-error">{{ errors.url }}</div>
          </div>

          <div class="form-grid-2">
            <div class="field">
              <label class="field-label">{{ $t('taskForm.methodLabel') }}</label>
              <a-select v-model:value="model.method" :options="methodOptions" style="width: 100%" />
            </div>
            <div class="field">
              <label class="field-label">{{ $t('taskForm.headersLabel') }}</label>
              <a-textarea
                v-model:value="model.headers"
                :auto-size="{ minRows: 2, maxRows: 5 }"
                placeholder="Content-Type: application/json&#10;Authorization: Bearer …"
                class="mono"
              />
            </div>
          </div>

          <div class="field">
            <label class="field-label">{{ $t('taskForm.bodyLabel') }}</label>
            <a-textarea
              v-model:value="model.body"
              :auto-size="{ minRows: 2, maxRows: 8 }"
              placeholder='{"hello":"world"}'
              class="mono"
            />
          </div>

          <div class="field">
            <a-button size="small" @click="openTest">{{ $t('taskForm.runWithConfig') }}</a-button>
          </div>
        </div>
      </section>

      <!-- 2. 执行时间 -->
      <section class="form-section">
        <div class="section-head">
          <span class="section-step">2</span>
          <div>
            <h3>{{ $t('taskForm.sectionSchedule') }}</h3>
            <p>{{ $t('taskForm.sectionScheduleDesc') }}</p>
          </div>
        </div>

        <div class="field">
          <label class="field-label">{{ $t('taskForm.scheduleKindLabel') }}</label>
          <a-segmented v-model:value="model.scheduleKind" :options="scheduleOptions" block />
        </div>

        <template v-if="model.scheduleKind === 'daily'">
          <div class="field">
            <a-segmented v-model:value="model.dailyMode" :options="dailyModeOptions" block />
          </div>

          <div v-if="model.dailyMode === 'range'" class="form-grid-2" data-error-key="windowStart">
            <div class="field">
              <label class="field-label">{{ $t('taskForm.windowStart') }} <span class="req">*</span></label>
              <a-time-picker
                v-model:value="model.windowStart"
                format="HH:mm"
                value-format="HH:mm"
                style="width: 100%"
                placeholder="09:00"
              />
            </div>
            <div class="field">
              <label class="field-label">{{ $t('taskForm.windowEnd') }} <span class="req">*</span></label>
              <a-time-picker
                v-model:value="model.windowEnd"
                format="HH:mm"
                value-format="HH:mm"
                style="width: 100%"
                placeholder="18:00"
              />
            </div>
            <div v-if="errors.windowStart" class="field-error" style="grid-column: 1 / -1">
              {{ errors.windowStart }}
            </div>
          </div>

          <div v-else data-error-key="exactTime">
            <div class="form-grid-2">
              <div class="field">
                <label class="field-label">{{ $t('taskForm.exactTime') }} <span class="req">*</span></label>
                <a-time-picker
                  v-model:value="model.exactTime"
                  format="HH:mm"
                  value-format="HH:mm"
                  style="width: 100%"
                  placeholder="18:00"
                />
              </div>
              <div v-if="model.dailyMode === 'jitter'" class="field">
                <label class="field-label">{{ $t('taskForm.jitterMinutes') }}</label>
                <a-input-number v-model:value="model.jitterMinutes" :min="0" :max="60" style="width: 100%" />
              </div>
            </div>
            <div v-if="errors.exactTime" class="field-error">{{ errors.exactTime }}</div>
            <div v-if="errors.jitterMinutes" class="field-error">{{ errors.jitterMinutes }}</div>
          </div>

          <p class="field-hint">
            {{
              model.dailyMode === 'range'
                ? $t('taskForm.dailyRangeHint')
                : model.dailyMode === 'exact'
                  ? $t('taskForm.dailyExactHint')
                  : $t('taskForm.dailyJitterHint')
            }}
          </p>
        </template>

        <template v-else>
          <div class="form-grid-2" data-error-key="intervalValue">
            <div class="field">
              <label class="field-label">{{ $t('taskForm.intervalEvery') }} <span class="req">*</span></label>
              <a-input-number v-model:value="model.intervalValue" :min="1" :step="1" style="width: 100%" />
            </div>
            <div class="field">
              <label class="field-label">{{ $t('taskForm.intervalUnit') }}</label>
              <a-select v-model:value="model.intervalUnit" :options="unitOptions" style="width: 100%" />
            </div>
            <div v-if="errors.intervalValue" class="field-error" style="grid-column: 1 / -1">
              {{ errors.intervalValue }}
            </div>
          </div>

          <div class="form-grid-2">
            <div class="field">
              <label class="field-label">{{ $t('taskForm.intervalStart') }}</label>
              <a-date-picker
                v-model:value="model.intervalStart"
                show-time
                format="YYYY-MM-DD HH:mm"
                value-format="YYYY-MM-DDTHH:mm"
                style="width: 100%"
                :placeholder="t('taskForm.intervalStartPlaceholder')"
              />
            </div>
            <div class="field" data-error-key="intervalJitter">
              <label class="field-label">{{ $t('taskForm.intervalJitter') }}</label>
              <a-input-number v-model:value="model.intervalJitter" :min="0" style="width: 100%" />
              <div v-if="errors.intervalJitter" class="field-error">{{ errors.intervalJitter }}</div>
            </div>
          </div>
          <p class="field-hint">
            {{ $t('taskForm.intervalHint') }}
          </p>
        </template>

        <div v-if="preview && preview.next.length" class="field">
          <div class="field-label-row">
            <span class="field-label">{{ $t('taskForm.previewNext') }}</span>
            <span class="muted" style="font-size: 11.5px">{{ previewNote }}</span>
          </div>
          <div class="preview-list">
            <span v-for="timestamp in preview.next" :key="timestamp" class="preview-chip">
              {{ previewLabel(timestamp) }}
            </span>
          </div>
        </div>

        <p v-if="timeoutWarning" class="field-hint warn">
          {{ $t('taskForm.timeoutWarning') }}
        </p>

        <div class="switch-field">
          <a-switch v-model:checked="model.runOnStartup" size="small" />
          <div>
            <div class="switch-field-label">{{ $t('taskForm.runOnStartup') }}</div>
            <p class="field-hint">{{ $t('taskForm.runOnStartupHint') }}</p>
          </div>
        </div>
      </section>

      <!-- 3. 成功与通知 -->
      <section class="form-section">
        <div class="section-head">
          <span class="section-step">3</span>
          <div>
            <h3>{{ $t('taskForm.sectionSuccess') }}</h3>
            <p>{{ $t('taskForm.sectionSuccessDesc') }}</p>
          </div>
        </div>

        <a-collapse v-model:active-key="expectOpen" ghost>
          <a-collapse-panel key="expect">
            <template #header>
              <span style="font-weight: 600; font-size: 13px">{{ $t('taskForm.successCondition') }}</span>
              <span class="muted" style="margin-left: 8px; font-size: 12px">{{ expectSummary }}</span>
            </template>
            <div class="form-grid-2">
              <div class="field" data-error-key="expectStatus">
                <label class="field-label">{{ $t('taskForm.expectStatus') }}</label>
                <a-input
                  v-model:value="model.expectStatus"
                  :placeholder="t('taskForm.expectStatusPlaceholder')"
                  :status="errors.expectStatus ? 'error' : undefined"
                />
                <div v-if="errors.expectStatus" class="field-error">{{ errors.expectStatus }}</div>
              </div>
              <div class="field">
                <label class="field-label">{{ $t('taskForm.expectBody') }}</label>
                <a-textarea
                  v-model:value="model.expectBody"
                  :auto-size="{ minRows: 2, maxRows: 4 }"
                  :placeholder="t('taskForm.expectBodyPlaceholder')"
                  class="mono"
                />
              </div>
            </div>
            <div class="field">
              <label class="field-label">{{ $t('taskForm.expectExpr') }}</label>
              <a-textarea
                v-model:value="model.expectExpr"
                :auto-size="{ minRows: 2, maxRows: 5 }"
                :placeholder="t('taskForm.expectExprPlaceholder')"
                class="mono"
              />
            </div>
            <p class="field-hint">
              {{ $t('taskForm.expectHint') }}
            </p>
          </a-collapse-panel>
        </a-collapse>

        <div class="switch-field" style="margin-top: 8px">
          <a-switch v-model:checked="model.notifyEnabled" size="small" />
          <div>
            <div class="switch-field-label">{{ $t('taskForm.notifyOn') }}</div>
            <p class="field-hint">{{ $t('taskForm.notifyHint') }}</p>
          </div>
        </div>

        <div v-if="model.notifyEnabled" class="field" data-error-key="notifyCurl">
          <label class="field-label">{{ $t('taskForm.notifyCurl') }} <span class="req">*</span></label>
          <a-textarea
            v-model:value="model.notifyCurl"
            :status="errors.notifyCurl ? 'error' : undefined"
            :auto-size="{ minRows: 3, maxRows: 8 }"
            class="mono"
            :placeholder="t('taskForm.notifyCurlPlaceholder')"
          />
          <div v-if="errors.notifyCurl" class="field-error">{{ errors.notifyCurl }}</div>
        </div>
      </section>

      <!-- 4. 执行条件 -->
      <section class="form-section">
        <div class="section-head">
          <span class="section-step">4</span>
          <div>
            <h3>{{ $t('taskForm.sectionCondition') }}</h3>
            <p>{{ $t('taskForm.sectionConditionDesc') }}</p>
          </div>
        </div>

        <div class="switch-field">
          <a-switch v-model:checked="precheckOn" size="small" />
          <div class="switch-field-label">{{ $t('taskForm.precheckOn') }}</div>
        </div>

        <ConditionFields
          v-if="precheckOn"
          v-model="model.conditions"
          :env-text="envText"
          :network-text="networkText"
          :holiday-ready="holidayReady"
          :errors="{
            timeStart: errors.condTime ?? '',
            timeEnd: errors.condTime ?? '',
            expectStatus: errors.condStatus ?? '',
            curl: errors.condCurl ?? '',
            any: errors.condAny ?? '',
          }"
        />
      </section>

      <!-- 5. 日志保留 -->
      <section class="form-section">
        <div class="section-head">
          <span class="section-step">5</span>
          <div>
            <h3>{{ $t('taskForm.sectionLogRetention') }}</h3>
            <p>{{ $t('taskForm.sectionLogRetentionDesc') }}</p>
          </div>
        </div>

        <div class="field">
          <label class="field-label">{{ $t('taskForm.logRetentionLabel') }}</label>
          <a-select
            :value="logRetentionValue"
            :options="logRetentionOptions"
            style="width: 260px"
            @update:value="setLogRetention"
          />
          <p class="field-hint">{{ $t('taskForm.logRetentionHint') }}</p>
        </div>
      </section>

      <!-- 6. 数据展示 -->
      <section class="form-section">
        <div class="section-head">
          <span class="section-step">6</span>
          <div>
            <h3>{{ $t('view.form.section') }}</h3>
            <p>{{ $t('view.form.sectionDesc') }}</p>
          </div>
        </div>

        <div class="switch-field">
          <a-switch v-model:checked="viewEnabled" size="small" />
          <div>
            <div class="switch-field-label">{{ $t('view.form.enable') }}</div>
            <p class="field-hint">{{ $t('view.form.enableHint') }}</p>
          </div>
        </div>

        <template v-if="viewEnabled">
          <div class="field">
            <label class="field-label">{{ $t('view.form.templateJson') }}</label>
            <a-textarea
              v-model:value="viewTemplateJson"
              :rows="12"
              spellcheck="false"
              class="view-json-input"
              :placeholder="$t('view.form.templatePlaceholder')"
              data-error-key="viewTemplate"
            />
            <div v-if="errors.viewTemplate" class="field-error">{{ errors.viewTemplate }}</div>
            <div class="view-json-actions">
              <a-button size="small" @click="insertExample">
                {{ $t('view.form.insertExample') }}
              </a-button>
              <a-select
                :value="viewImportId ?? undefined"
                :options="viewImportOptions"
                :loading="viewTemplatesLoading"
                :placeholder="$t('view.form.importFromLibrary')"
                style="width: 240px"
                allow-clear
                @update:value="importFromLibrary"
              />
              <a-button size="small" @click="viewManagerOpen = true">
                {{ $t('view.form.manageTemplates') }}
              </a-button>
            </div>
            <div class="view-help">
              <div class="view-help-title">{{ $t('view.form.helpTitle') }}</div>
              <ul>
                <li>{{ $t('view.form.help1') }}</li>
                <li>{{ $t('view.form.help2') }}</li>
                <li>{{ $t('view.form.help3') }}</li>
                <li>{{ $t('view.form.help4') }}</li>
                <li>{{ $t('view.form.help5') }}</li>
              </ul>
            </div>
          </div>
        </template>
      </section>
    </form>

    <TestBenchDialog ref="testRef" v-model:open="testOpen" @apply="applyTest" @saved-task="emit('saved', $event)" />
    <TemplateManagerDialog
      v-model:open="viewManagerOpen"
      :task-id="editingId"
      :last-log-id="viewLastLogId"
      @applied="onViewTemplateApplied"
    />
    <ConfirmDialog
      v-model:open="confirmOpen"
      :title="confirmTitle"
      :content="confirmContent"
      :ok-text="confirmOkText"
      danger
      @confirm="onConfirm"
    />
  </div>
</template>
