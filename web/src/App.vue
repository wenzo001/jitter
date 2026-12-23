<script setup lang="ts">
import { computed, h, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { useDocumentVisibility, useIntervalFn, useMediaQuery } from '@vueuse/core'
import type { MenuProps } from 'antdv-next'
import zhCN from 'antdv-next/locale/zh_CN'
import enUS from 'antdv-next/locale/en_US'
import { getTask, resumeTask, runTask, startTask, stopTask } from '@/api/tasks'
import { BACKEND_MARKERS, setUnauthorizedHandler } from '@/api/client'
import type { Task } from '@/types/task'
import type { TestBenchConfig } from '@/types/testbench'
import type { ResolvedTaskDraftPayload } from '@/types/workspace'
import { useAppStore } from '@/stores/app'
import { useAuthStore } from '@/stores/auth'
import { useDiagnosticsStore } from '@/stores/diagnostics'
import { useLogsStore } from '@/stores/logs'
import { useTasksStore } from '@/stores/tasks'
import { conditionFromTask } from '@/types/form'
import { curlOf } from '@/utils/curl'
import { describeRunNotify } from '@/utils/run-result'
import { formatDuration, formatRate, pauseStateOf } from '@/utils/format'
import { setLocale, type Locale } from '@/i18n'
import TaskList from '@/components/task/TaskList.vue'
import TaskForm from '@/components/task/TaskForm.vue'
import LogsPanel from '@/components/logs/LogsPanel.vue'
import TopClock from '@/components/common/TopClock.vue'
import TestBenchDialog from '@/components/dialogs/TestBenchDialog.vue'
import PauseDialog from '@/components/dialogs/PauseDialog.vue'
import DeleteTaskDialog from '@/components/dialogs/DeleteTaskDialog.vue'
import CleanupLogsDialog from '@/components/dialogs/CleanupLogsDialog.vue'
import StatsDialog from '@/components/dialogs/StatsDialog.vue'
import SettingsDialog from '@/components/dialogs/SettingsDialog.vue'
import CalendarDialog from '@/components/dialogs/CalendarDialog.vue'
import DatabaseDialog from '@/components/dialogs/DatabaseDialog.vue'
import DiagnosticsDialog from '@/components/dialogs/DiagnosticsDialog.vue'
import RuntimeLogsDialog from '@/components/dialogs/RuntimeLogsDialog.vue'
import DataViewPanel from '@/components/view/DataViewPanel.vue'
import TemplateManagerDialog from '@/components/view/TemplateManagerDialog.vue'
import ApiWorkspace from '@/components/workspace/ApiWorkspace.vue'
import { useViewStore } from '@/stores/view'
import ErrorBoundary from '@/components/common/ErrorBoundary.vue'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import LoginGate from '@/components/auth/LoginGate.vue'
import Icon from '@/components/common/Icon.vue'
import { useAppearance } from '@/theme/appearance'

const { t, locale } = useI18n()

const app = useAppStore()
const auth = useAuthStore()
// 会话失效（Cookie 过期 / 换了 IP / 被踢）时由接口层通知这里回登录页。
setUnauthorizedHandler(() => auth.onUnauthorized())
const diagnostics = useDiagnosticsStore()
const tasks = useTasksStore()
const logs = useLogsStore()
const viewStore = useViewStore()
const appearance = useAppearance()
const appTheme = appearance.theme

/**
 * 窄屏导航：<= 980px 时两栏改为一次只显示一栏（任务 / 执行记录），
 * 顶部用分段控件切换；选中任务后自动进入它的执行记录。
 * 桌面端由 CSS 隐藏切换条并同时展示两栏，不受影响。
 */
const compact = useMediaQuery('(max-width: 980px)')
const mobilePane = ref<'tasks' | 'logs'>('tasks')
const paneOptions = computed(() => [
  { label: t('task.panelTitle'), value: 'tasks' },
  { label: t('logs.panelTitle'), value: 'logs' },
])

function onPaneChange(value: unknown): void {
  if (value === 'tasks' || value === 'logs') mobilePane.value = value
}

const taskFormRef = ref<InstanceType<typeof TaskForm> | null>(null)
const testRef = ref<InstanceType<typeof TestBenchDialog> | null>(null)
const workspaceRef = ref<InstanceType<typeof ApiWorkspace> | null>(null)

/**
 * 一级页签：默认仍是「定时任务」首页；「接口调试」常驻挂载（v-show），
 * 切换页签不丢两边的草稿 / 响应 / 筛选与任务的选中 / 轮询状态。
 */
const activeTab = ref<'tasks' | 'api'>('tasks')

/** 供任务卡 / 任务表单等入口调用：切到接口调试页并从任务草稿载入。 */
async function openWorkspaceWithTask(taskId: string): Promise<void> {
  activeTab.value = 'api'
  await nextTick()
  await workspaceRef.value?.loadTaskDraft(taskId)
}

function openWorkspace(): void {
  activeTab.value = 'api'
}

/** 工作区「转为任务」：打开 TaskForm 并预填已解析的固定值；用户保存前零写入。 */
function onWorkspaceToTask(payload: ResolvedTaskDraftPayload): void {
  taskActionSeq += 1
  formMode.value = 'create'
  formTaskName.value = payload.name ?? ''
  void openFormAfterMount(() => {
    taskFormRef.value?.startCreate()
    taskFormRef.value?.applyResolvedTaskPayload?.(payload)
  })
}

/** 「同步到已有任务」成功：刷新任务列表（不触碰排期/日志，只同步界面数据）。 */
async function onWorkspaceSynced(_taskId: string, _taskName: string): Promise<void> {
  try {
    await tasks.load()
  } catch (error) {
    app.setStatus(error instanceof Error ? error.message : String(error), true)
  }
}

defineExpose({
  activeTab,
  workspaceRef,
  openWorkspace,
  openWorkspaceWithTask,
})

const statsOpen = ref(false)
const settingsOpen = ref(false)
const cleanupOpen = ref(false)
/** 清理范围：null = 全部任务，否则只清这个任务。 */
const cleanupTaskId = ref<string | null>(null)
const cleanupTaskName = ref('')
const globalTestOpen = ref(false)
const calendarOpen = ref(false)
const databaseOpen = ref(false)
const diagnosticsOpen = ref(false)
const runtimeLogsOpen = ref(false)
/** 模板管理器（看板右上角「管理模板」打开）。 */
const templatesOpen = ref(false)

const formOpen = ref(false)
/** 表单弹窗首次打开才挂载：TaskForm 是 force-render 的重组件，启动时不挂可省掉一批 DOM/样式生成。 */
const formMounted = ref(false)
/** 弹窗标题由「新建 / 复制 / 编辑」和任务名拼出来，随语言实时变化。 */
const formMode = ref<'create' | 'copy' | 'edit'>('create')
const formTaskName = ref('')
let taskActionSeq = 0

const pauseOpen = ref(false)
const pauseTarget = ref<Task | null>(null)
const deleteOpen = ref(false)
const deleteTarget = ref<Task | null>(null)

const runTarget = ref<Task | null>(null)
const stopTarget = ref<Task | null>(null)
const busyId = ref<string | null>(null)

/** antdv-next 组件自带的文案也跟着界面语言切换。 */
const antLocale = computed(() => (locale.value === 'en-US' ? enUS : zhCN))

function onLocaleChange(value: unknown): void {
  if (value === 'zh-CN' || value === 'en-US') setLocale(value as Locale)
}

/** 「更多」菜单：次要入口 + 语言切换。 */
function onMoreClick(info: { key: string | number }): void {
  const key = String(info.key)
  switch (key) {
    case 'statistics':
      statsOpen.value = true
      break
    case 'database':
      databaseOpen.value = true
      break
    case 'runtimeLogs':
      runtimeLogsOpen.value = true
      break
    case 'diagnostics':
      diagnosticsOpen.value = true
      break
    case 'settings':
      settingsOpen.value = true
      break
    case 'lang-zh':
      onLocaleChange('zh-CN')
      break
    case 'lang-en':
      onLocaleChange('en-US')
      break
    case 'theme-system':
      appearance.mode.value = 'system'
      break
    case 'theme-light':
      appearance.mode.value = 'light'
      break
    case 'theme-dark':
      appearance.mode.value = 'dark'
      break
  }
}

/** 选中的展示任务是否允许自动查询（停用 / 暂停中不自动跑，只能手动刷新）。 */
const selectedTaskAutoQuery = computed(() => {
  const task = tasks.selectedTask
  if (!task) return false
  return task.status === 'active' && !pauseStateOf(task, tasks.now)
})
const moreMenu = computed<MenuProps>(() => {
  // 语言项前面给当前语言打个勾：下拉里两项长得一样，不标记的话看不出当前是哪个。
  const check = (on: boolean) => (on ? '✓ ' : '')
  // 菜单项图标：SF Symbols 风格线性图标，和界面其它按钮保持同一套语言。
  const icon = (name: string) => () => h(Icon, { name, size: 14 })
  const items: NonNullable<MenuProps['items']> = [
    { key: 'statistics', label: t('topbar.statistics'), icon: icon('chart') },
    { key: 'database', label: t('topbar.database'), icon: icon('database') },
    { key: 'runtimeLogs', label: t('topbar.runtimeLogs'), icon: icon('terminal') },
    { key: 'diagnostics', label: t('topbar.diagnostics'), icon: icon('activity') },
    { key: 'settings', label: t('topbar.settings'), icon: icon('sliders') },
    { type: 'divider' },
    {
      type: 'group',
      key: 'appearance',
      label: t('topbar.appearance'),
      children: [
        {
          key: 'theme-system',
          label: check(appearance.mode.value === 'system') + t('topbar.appearanceSystem'),
          icon: icon('monitor'),
        },
        {
          key: 'theme-light',
          label: check(appearance.mode.value === 'light') + t('topbar.appearanceLight'),
          icon: icon('sun'),
        },
        {
          key: 'theme-dark',
          label: check(appearance.mode.value === 'dark') + t('topbar.appearanceDark'),
          icon: icon('moon'),
        },
      ],
    },
    { type: 'divider' },
    {
      key: 'lang-zh',
      label: check(locale.value === 'zh-CN') + t('topbar.languageZh'),
      icon: icon('globe'),
    },
    {
      key: 'lang-en',
      label: check(locale.value === 'en-US') + t('topbar.languageEn'),
      icon: icon('globe'),
    },
  ]
  return { items, onClick: onMoreClick }
})

const formTitle = computed(() => {
  if (formMode.value === 'edit') return t('task.editTitle', { name: formTaskName.value })
  if (formMode.value === 'copy') return t('task.copyTitle')
  return t('task.create')
})

const metricsText = computed(() => {
  const overview = app.metrics?.overview
  if (!overview) return ''
  const parts = [
    t('metrics.todayRuns', { count: overview.today_runs }),
    t('metrics.successRate', { value: formatRate(overview.success_rate_7d) }),
    t('metrics.avgDuration', { value: formatDuration(overview.avg_duration_ms_7d) }),
  ]
  if (overview.running > 0) parts.push(t('metrics.runningCount', { count: overview.running }))
  return parts.join(' · ')
})

const runContent = computed(() => {
  const task = runTarget.value
  if (!task) return ''
  return t('task.runContent', { name: task.name })
})

const stopContent = computed(() =>
  t('task.stopContent', { name: stopTarget.value?.name ?? '' }),
)

async function refreshLogs(reset = true) {
  // 轮询（reset=false）只增量拉最新一页并合并，避免筛选列表每 4 秒重拉几千条；
  // 用户手动刷新 / 切筛选 / 换任务仍走 reset=true 的全量拉取。
  await logs.load(tasks.selectedId, {
    reset,
    pageSize: app.config.logsPageSize,
    incremental: !reset,
  })
}

/** refreshAll 的 in-flight 合并：并发触发只跑一轮，晚到的触发复用当前轮。 */
let refreshAllPending: Promise<void> | null = null

function refreshAll(): Promise<void> {
  if (refreshAllPending) return refreshAllPending
  let pending!: Promise<void>
  pending = (async () => {
    try {
      await tasks.load()
      if (tasks.selectedId) await refreshLogs(false)
    } catch (error) {
      app.setStatus(error instanceof Error ? error.message : String(error), true)
    } finally {
      if (refreshAllPending === pending) refreshAllPending = null
    }
  })()
  refreshAllPending = pending
  return pending
}

function selectTask(id: string) {
  tasks.select(id)
  // 手机上列表 → 详情的导航习惯：选中任务后直接看它的执行记录。
  if (compact.value) mobilePane.value = 'logs'
}

function openCreate() {
  taskActionSeq += 1
  formMode.value = 'create'
  formTaskName.value = ''
  void openFormAfterMount(() => taskFormRef.value?.startCreate())
}

async function editTask(task: Task) {
  const seq = ++taskActionSeq
  try {
    const data = await getTask(task.id)
    if (!data?.task || seq !== taskActionSeq) return
    formMode.value = 'edit'
    formTaskName.value = data.task.name
    await openFormAfterMount(() => taskFormRef.value?.loadTask(data.task))
    if (seq !== taskActionSeq) return
    app.setStatus(t('task.editingStatus', { name: task.name }))
  } catch (error) {
    if (seq !== taskActionSeq) return
    app.setStatus(error instanceof Error ? error.message : String(error), true)
  }
}

/** 复制任务：把已有任务的整份配置复制一份，作为新任务创建。 */
async function copyTask(task: Task) {
  const seq = ++taskActionSeq
  try {
    const data = await getTask(task.id)
    if (!data?.task || seq !== taskActionSeq) return
    formMode.value = 'copy'
    formTaskName.value = ''
    await openFormAfterMount(() => taskFormRef.value?.loadDraft(data.task))
    if (seq !== taskActionSeq) return
    app.setStatus(t('task.copiedStatus', { name: task.name }))
  } catch (error) {
    if (seq !== taskActionSeq) return
    app.setStatus(error instanceof Error ? error.message : String(error), true)
  }
}

function closeFormPanel() {
  formOpen.value = false
  formMode.value = 'create'
  formTaskName.value = ''
}

/**
 * 首帧不挂 TaskForm；第一次打开时才挂载，等弹窗/子表单挂好后再回填数据，
 * 最后再打开，避免用户看到空表单闪一下，也避免启动时生成整套表单 DOM/样式。
 */
async function openFormAfterMount(prepare: () => void): Promise<void> {
  if (!formMounted.value) {
    formMounted.value = true
    await nextTick()
  }
  prepare()
  formOpen.value = true
}

async function testTask(task: Task) {
  const seq = ++taskActionSeq
  try {
    const data = await getTask(task.id)
    if (!data?.task || seq !== taskActionSeq) return
    const full = data.task
    const config: TestBenchConfig = {
      curl: curlOf(full),
      precheckEnabled: full.precheck_enabled === 1,
      conditions: conditionFromTask(full),
      expectStatus:
        full.expect_status === null || full.expect_status === undefined
          ? ''
          : String(full.expect_status),
      expectBody: full.expect_body ?? '',
      expectExpr: full.expect_expr ?? '',
      notifyEnabled: full.notify_enabled === 1,
      notifyCurl: full.notify_curl_command ?? '',
      taskId: full.id,
      taskName: full.name,
    }
    globalTestOpen.value = true
    testRef.value?.openWith(config)
  } catch (error) {
    if (seq !== taskActionSeq) return
    app.setStatus(error instanceof Error ? error.message : String(error), true)
  }
}

function openGlobalTest() {
  taskActionSeq += 1
  globalTestOpen.value = true
  testRef.value?.openWith()
}

function applyGlobalTest(config: TestBenchConfig) {
  taskActionSeq += 1
  formMode.value = 'create'
  formTaskName.value = ''
  void openFormAfterMount(() => {
    taskFormRef.value?.startCreate()
    taskFormRef.value?.applyTestConfig(config)
  })
}

async function onReorder(ids: string[]) {
  const previous = tasks.tasks.map((task) => task.id).join(',')
  if (previous === ids.join(',')) return
  try {
    await tasks.applyOrder(ids)
    app.setStatus(t('task.orderSaved'))
  } catch (error) {
    app.setStatus(error instanceof Error ? error.message : String(error), true)
    await tasks.load()
  }
}

/** 模板保存/另存为后：刷新看板与任务列表（模板的任务引用数会变）。 */
function onTemplateApplied(_templateId: string) {
  if (tasks.selectedId) void viewStore.load(tasks.selectedId, { silent: true })
  void tasks.load()
}

/** 任务保存成功：列表刷新 +（如果改的是选中的展示任务）看板跟着刷新。 */
async function onTaskSaved() {
  await refreshAll()
  const selected = tasks.selectedTask
  if (selected && selected.view_enabled === 1) {
    await viewStore.load(selected.id, { silent: true })
  }
}

async function onRun(task: Task) {
  // 数据展示任务：点「立即查询」直接跑，不弹二次确认；跑完由 executeTask 静默刷新看板。
  if (task.view_enabled === 1) {
    await executeTask(task)
    return
  }
  runTarget.value = task
}

async function runViewTask(taskId: string) {
  const task = tasks.tasks.find((item) => item.id === taskId)
  if (task) await executeTask(task)
}

function askStop(task: Task) {
  stopTarget.value = task
}

async function doStop() {
  const task = stopTarget.value
  if (!task) return
  stopTarget.value = null
  await action(task, 'stop')
}

async function doRun() {
  const task = runTarget.value
  if (!task) return
  runTarget.value = null
  await executeTask(task)
}

async function executeTask(task: Task) {
  busyId.value = task.id
  try {
    const data = await runTask(task.id)
    const parts = [
      data.skipped
        ? t('task.runSkipped', { name: task.name })
        : t('task.runDone', { name: task.name }),
    ]
    if (!data.skipped && data.status !== null) parts.push(`HTTP ${data.status}`)
    if (data.error) parts.push(data.error)
    else if (data.matched) parts.push(describeRunNotify(data, t))
    else parts.push(t('task.conditionNotMet'))
    if (!data.skipped) parts.push(`${data.durationMs} ms`)
    app.setStatus(parts.join(' · '), Boolean(data.error))
    await tasks.load()
    await refreshLogs(true)
    // 只有「当前选中的任务」才把看板 store 切过去：点别的卡片的「立即查询」不能把
    // 右栏看板换成那个任务的数据。
    if (task.view_enabled === 1 && task.id === tasks.selectedId) {
      await viewStore.load(task.id, { silent: true })
    }
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error)
    const timedOut = message.includes(BACKEND_MARKERS.timeout)
    app.setStatus(
      timedOut ? t('task.runTimeout', { name: task.name }) : message,
      true,
    )
    await tasks.load()
  } finally {
    busyId.value = null
  }
}

async function action(task: Task, kind: 'stop' | 'start' | 'resumePause') {
  busyId.value = task.id
  try {
    if (kind === 'stop') await stopTask(task.id)
    else if (kind === 'start') await startTask(task.id)
    else await resumeTask(task.id)
    app.setStatus(
      kind === 'stop'
        ? t('task.scheduleDisabled')
        : kind === 'resumePause'
          ? t('task.pauseCancelled')
          : t('task.scheduleEnabled'),
    )
    await tasks.load()
    await refreshLogs(true)
  } catch (error) {
    app.setStatus(error instanceof Error ? error.message : String(error), true)
  } finally {
    busyId.value = null
  }
}

function openPause(task: Task) {
  pauseTarget.value = task
  pauseOpen.value = true
}

function openDelete(task: Task) {
  deleteTarget.value = task
  deleteOpen.value = true
}

async function onPauseSaved() {
  await tasks.load()
  await refreshLogs(true)
}

async function onDeleted(id: string) {
  taskFormRef.value?.resetIfEditing(id)
  logs.clear()
  await tasks.load()
  if (tasks.selectedId) await refreshLogs(true)
}

async function onCleanupDone() {
  logs.clear()
  await tasks.load()
  if (tasks.selectedId) await refreshLogs(true)
}

/**
 * 从执行记录面板进来：默认只清理当前选中的任务。
 *
 * 没选中任务时不打开弹窗——「清理日志」是针对某个任务的操作，
 * 全部任务的清理由设置里的入口负责，避免误删。
 */
function openCleanupForTask() {
  const task = tasks.selectedTask
  if (!task) {
    app.setStatus(t('logs.cleanupNeedSelect'), true)
    return
  }
  cleanupTaskId.value = task.id
  cleanupTaskName.value = task.name
  cleanupOpen.value = true
}

/** 从设置进来：默认清理全部任务的日志。 */
function openCleanupAll() {
  cleanupTaskId.value = null
  cleanupTaskName.value = ''
  cleanupOpen.value = true
}

// 轮询与可见性交给 vueuse：定时器随组件卸载自动清理，
// 页面切到后台时自动跳过轮询，回到前台立刻补一次刷新。
const { pause: pauseTick, resume: resumeTick } = useIntervalFn(() => tasks.tick(), 1000, {
  immediate: false,
})
const { pause: pausePoll, resume: resumePoll } = useIntervalFn(
  () => void refreshAll(),
  () => Math.max(500, Number(app.config.pollIntervalMs) || 4000),
  { immediate: false },
)
const { pause: pauseMetrics, resume: resumeMetrics } = useIntervalFn(
  () => void app.refreshMetrics(),
  15_000,
  { immediate: false },
)

const visibility = useDocumentVisibility()

watch(visibility, (state) => {
  if (state === 'hidden') {
    pauseTick()
    pausePoll()
    pauseMetrics()
    return
  }
  // 登录门盖着时（会话过期后切回前台等）不能恢复轮询，否则会持续发 401。
  if (auth.gateOpen) {
    pauseTick()
    pausePoll()
    pauseMetrics()
    diagnostics.stopHealthPolling()
    return
  }
  resumeTick()
  resumePoll()
  resumeMetrics()
  // 回到前台：立刻同步一次，别让用户盯着旧数据。
  tasks.tick()
  void refreshAll()
  void app.refreshMetrics()
  // 跨天后顶栏的「今天 / 工作日」标签要跟着变。
  void app.loadHoliday()
})

/** 首屏数据加载：只有过了登录门才执行（未登录时一个业务请求都不发）。 */
async function bootstrap(): Promise<void> {
  if (auth.gateOpen) return
  await app.loadConfig()
  if (auth.gateOpen) return
  try {
    await tasks.load()
  } catch (error) {
    app.setStatus(error instanceof Error ? error.message : String(error), true)
    diagnostics.reportError(t('diagnostics.sourceTaskListFailed'), error)
  }
  await app.loadSystem()
  if (auth.gateOpen) {
    pauseTick()
    pausePoll()
    pauseMetrics()
    diagnostics.stopHealthPolling()
    return
  }
  void app.refreshMetrics()
  void app.loadHoliday()
  if (visibility.value !== 'hidden') {
    resumeTick()
    resumePoll()
    resumeMetrics()
  }
  diagnostics.startHealthPolling()
}

onMounted(async () => {
  // 先问一次「有没有开访问密码、这个浏览器登录了没有」；
  // 门没开就什么都不加载：未登录的人拿不到任何业务数据，界面也不会闪一下再跳走。
  await auth.load()
  if (auth.gateOpen) return
  await bootstrap()
})

// 会话在使用中途失效（过期 / 换 IP / 被踢）：登录门会盖上，这里顺手停掉轮询，
// 免得后台继续对着 401 空转。登录成功后由 LoginGate 的 @authenticated 重新 bootstrap。
watch(
  () => auth.gateOpen,
  (open) => {
    if (!open) return
    pauseTick()
    pausePoll()
    pauseMetrics()
    diagnostics.stopHealthPolling()
  },
)

onBeforeUnmount(() => {
  // 卸载即清场：三个定时器 + health 轮询（含可见性监听）全部停掉，不留悬垂回调。
  pauseTick()
  pausePoll()
  pauseMetrics()
  diagnostics.stopHealthPolling()
  setUnauthorizedHandler(null)
})
</script>

<template>
  <a-config-provider
    :locale="antLocale"
    :theme="appTheme"
    :button="{ autoInsertSpace: false }"
  >
    <!-- 开了访问密码且当前浏览器没登录：只渲染登录页，不渲染主界面。 -->
    <LoginGate v-if="auth.gateOpen" @authenticated="bootstrap" />
    <div v-else class="app-shell">
      <header class="app-topbar">
        <div class="topbar-inner">
          <div class="brand">
            <span class="brand-mark" />
            <span class="brand-name">Jitter</span>
            <span v-if="app.version" class="muted brand-version">v{{ app.version }}</span>
            <span
              v-if="!app.isDefaultInstance"
              class="brand-instance"
              :title="$t('topbar.instanceDevHint')"
            >
              {{ $t('topbar.instanceBadge', { name: app.instance }) }}
            </span>
            <span class="brand-sub">{{ $t('topbar.subtitle') }}</span>
          </div>
          <nav class="topbar-nav" role="tablist" :aria-label="$t('topbar.navLabel')">
            <button
              type="button"
              role="tab"
              class="topbar-nav-btn"
              :class="{ 'is-active': activeTab === 'tasks' }"
              :aria-selected="activeTab === 'tasks'"
              data-testid="nav-tasks"
              @click="activeTab = 'tasks'"
            >
              <Icon name="calendar" :size="13" />
              {{ $t('topbar.navTasks') }}
            </button>
            <button
              type="button"
              role="tab"
              class="topbar-nav-btn"
              :class="{ 'is-active': activeTab === 'api' }"
              :aria-selected="activeTab === 'api'"
              data-testid="nav-workspace"
              @click="openWorkspace"
            >
              <Icon name="terminal" :size="13" />
              {{ $t('topbar.navWorkspace') }}
            </button>
          </nav>
          <div class="topbar-status">
            <span class="status-line" :class="{ 'is-error': app.status.error }" role="status" aria-live="polite">
              {{ app.status.text }}
            </span>
          </div>
          <div class="topbar-clock">
            <TopClock
              :now="tasks.now"
              :today="app.holiday?.today ?? null"
              @open-calendar="calendarOpen = true"
            />
          </div>
          <div class="topbar-actions">
            <span v-if="metricsText" class="metrics-strip">{{ metricsText }}</span>
            <a-button size="small" type="primary" ghost @click="openGlobalTest">
              <Icon name="play" :size="12" />
              {{ $t('topbar.testCurl') }}
            </a-button>
            <!-- 次要入口收进「更多」：电脑端顶栏只留品牌、时钟和一个主操作。鼠标移上去就展开，点击也保留（触屏用）。 -->
            <a-dropdown :trigger="['hover', 'click']" :menu="moreMenu" placement="bottomRight">
              <a-button size="small">
                <Icon name="ellipsis" :size="14" />
                {{ $t('topbar.more') }}
              </a-button>
            </a-dropdown>
          </div>
        </div>
      </header>

      <a-alert
        v-if="app.banner"
        :type="app.banner.kind === 'success' ? 'success' : 'error'"
        :message="app.banner.text"
        banner
        closable
        @close="app.dismissBanner()"
      />

      <!-- 后台没响应时，必须明确告诉用户发生了什么、下一步该做什么。 -->
      <a-alert
        v-if="diagnostics.serviceState === 'down'"
        type="error"
        show-icon
        banner
      >
        <template #message>
          <strong>{{ $t('alert.backendDown') }}</strong>
          —— {{ diagnostics.guidance }}
        </template>
        <template #action>
          <a-button size="small" :loading="diagnostics.checking" @click="diagnostics.checkHealth()">
            {{ $t('common.recheck') }}
          </a-button>
          <a-button size="small" @click="runtimeLogsOpen = true">
            {{ $t('common.viewRuntimeLogs') }}
          </a-button>
        </template>
      </a-alert>
      <a-alert
        v-else-if="diagnostics.serviceState === 'degraded' && diagnostics.health?.lastError"
        type="warning"
        show-icon
        banner
      >
        <template #message>
          <strong>{{ $t('alert.backendDegraded') }}</strong>
          —— {{ diagnostics.health.lastError.message }}
        </template>
        <template #action>
          <a-button size="small" @click="diagnosticsOpen = true">{{ $t('common.viewDetails') }}</a-button>
        </template>
      </a-alert>

      <main class="page">
        <ErrorBoundary :label="$t('app.mainArea')" @open-diagnostics="diagnosticsOpen = true">
          <!-- 定时任务页：保持原有布局 / 轮询 / 弹窗行为，仅用 v-show 常驻。 -->
          <div v-show="activeTab === 'tasks'" class="page-pane">
            <!-- 窄屏：一次只看一栏，顶部切换；桌面端 CSS 隐藏本切换条并两栏同时显示。 -->
            <div class="mobile-pane-switch">
              <a-segmented
                block
                :value="mobilePane"
                :options="paneOptions"
                @change="onPaneChange"
              />
            </div>
            <div class="layout" :data-pane="mobilePane">
              <section class="column column-tasks">
                <div class="panel">
                  <div class="panel-head">
                    <h2 class="panel-title">
                      {{ $t('task.panelTitle') }}
                      <small>{{ $t('task.panelCount', { count: tasks.tasks.length }) }}</small>
                    </h2>
                    <div class="panel-actions">
                      <a-button size="small" type="primary" @click="openCreate">
                        <Icon name="plus" :size="14" />
                        {{ $t('task.create') }}
                      </a-button>
                      <a-button
                        size="small"
                        type="text"
                        class="refresh-btn"
                        :disabled="tasks.loading"
                        :aria-busy="tasks.loading"
                        @click="refreshAll"
                      >
                        <Icon name="refresh" :size="13" :class="{ spinning: tasks.loading }" />
                        {{ $t('common.refresh') }}
                      </a-button>
                    </div>
                  </div>
                  <TaskList
                    :tasks="tasks.tasks"
                    :selected-id="tasks.selectedId"
                    :now="tasks.now"
                    :busy-id="busyId"
                    @select="selectTask"
                    @run="onRun"
                    @edit="editTask"
                    @copy="copyTask"
                    @test="testTask"
                    @pause="openPause"
                    @resume-pause="action($event, 'resumePause')"
                    @stop="askStop"
                    @start="action($event, 'start')"
                    @remove="openDelete"
                    @reorder="onReorder"
                  />
                </div>
              </section>

              <section class="column column-detail">
                <DataViewPanel
                  v-if="tasks.selectedTask && tasks.selectedTask.view_enabled === 1"
                  :task-id="tasks.selectedId"
                  :task-name="tasks.selectedTask?.name"
                  :auto-query="selectedTaskAutoQuery"
                  @run="runViewTask"
                  @manage-templates="templatesOpen = true"
                />
                <LogsPanel @cleanup="openCleanupForTask" />
              </section>
            </div>
          </div>

          <!-- 接口调试页：v-show 常驻，切页不丢草稿 / 响应 / 历史筛选。 -->
          <ApiWorkspace
            v-show="activeTab === 'api'"
            ref="workspaceRef"
            :active="activeTab === 'api'"
            @to-task="onWorkspaceToTask"
            @synced="onWorkspaceSynced"
          />
        </ErrorBoundary>
      </main>
    </div>

    <a-modal
      v-if="formMounted"
      :open="formOpen"
      :title="formTitle"
      width="min(920px, 96vw)"
      :mask-closable="false"
      wrap-class-name="task-form-modal"
      force-render
      @cancel="taskFormRef?.requestClose()"
    >
      <TaskForm ref="taskFormRef" @saved="onTaskSaved" @close="closeFormPanel" />
      <template #footer>
        <div class="task-form-footer">
          <span class="task-form-footer-hint">{{ taskFormRef?.footerHint }}</span>
          <div class="task-form-footer-actions">
            <a-button @click="taskFormRef?.requestClose()">{{ $t('common.cancel') }}</a-button>
            <a-button
              type="primary"
              :loading="taskFormRef?.submitting"
              @click="taskFormRef?.submit()"
            >
              {{ taskFormRef?.editingId ? $t('taskForm.saveChanges') : $t('taskForm.createTask') }}
            </a-button>
          </div>
        </div>
      </template>
    </a-modal>

    <PauseDialog v-model:open="pauseOpen" :task="pauseTarget" @saved="onPauseSaved" />
    <DeleteTaskDialog v-model:open="deleteOpen" :task="deleteTarget" @deleted="onDeleted" />
    <CleanupLogsDialog
      v-model:open="cleanupOpen"
      :task-id="cleanupTaskId"
      :task-name="cleanupTaskName"
      @done="onCleanupDone"
    />
    <StatsDialog v-model:open="statsOpen" />
    <CalendarDialog v-model:open="calendarOpen" />
    <DatabaseDialog v-model:open="databaseOpen" />
    <RuntimeLogsDialog v-model:open="runtimeLogsOpen" />
    <DiagnosticsDialog v-model:open="diagnosticsOpen" @open-logs="runtimeLogsOpen = true" />
    <SettingsDialog v-model:open="settingsOpen" @cleanup="openCleanupAll" />
    <TemplateManagerDialog
      v-model:open="templatesOpen"
      :task-id="tasks.selectedId"
      :last-log-id="tasks.selectedTask?.last_run?.id ?? null"
      @applied="onTemplateApplied"
    />
    <TestBenchDialog v-model:open="globalTestOpen" ref="testRef" @apply="applyGlobalTest" />

    <ConfirmDialog
      :open="runTarget !== null"
      :title="$t('task.runTitle')"
      :content="runContent"
      :ok-text="$t('task.runOkText')"
      @update:open="runTarget = null"
      @confirm="doRun"
    />

    <ConfirmDialog
      :open="stopTarget !== null"
      :title="$t('task.menuStop')"
      :content="stopContent"
      :ok-text="$t('task.menuStop')"
      danger
      @update:open="stopTarget = null"
      @confirm="doStop"
    />
  </a-config-provider>
</template>

<style scoped>
/* 顶栏的次要入口都收在「更多」下拉里，这里没有额外样式。 */

/* 刷新按钮：图标和文字始终占位，加载时只转图标并禁用，避免按钮宽度跳动。 */
.refresh-btn:disabled {
  color: var(--text-secondary);
}
.refresh-btn :deep(.spinning) {
  animation: refresh-spin 0.8s linear infinite;
}
@keyframes refresh-spin {
  to {
    transform: rotate(360deg);
  }
}
</style>
