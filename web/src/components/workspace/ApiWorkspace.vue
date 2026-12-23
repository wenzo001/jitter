<script setup lang="ts">
/**
 * 接口调试工作区主页面：左栏（新建 / 导入 / 搜索 / 接口库 / 历史）+ 右主区
 * （环境 / 方法 / URL / 发送 / 保存 / 转为任务 / 同步；统一编辑器；结果区）。
 *
 * 状态全部在 Pinia workspace store；App 用 v-show 常驻本组件，切换一级页签不丢状态。
 * - 发送冻结快照：由 store.send() 完成；本组件只负责触发与定位错误。
 * - 未保存修改替换 / 关闭前确认：通过 store.setReplaceGuard 注册（取消 / 丢弃 / 保存并继续）。
 * - 暴露 loadTaskDraft(taskId) / loadDraft(draft, opts) 供 App 的「在接口调试中打开」使用。
 */
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import Icon from '@/components/common/Icon.vue'
import RequestEditor from './RequestEditor.vue'
import ResponseViewer from './ResponseViewer.vue'
import HistoryPanel from './HistoryPanel.vue'
import HistoryDetailDrawer from './HistoryDetailDrawer.vue'
import SavedPanel from './SavedPanel.vue'
import CurlImportDialog from './CurlImportDialog.vue'
import EnvironmentDialog from './EnvironmentDialog.vue'
import TaskSyncDialog from './TaskSyncDialog.vue'
import ExtractVariableDialog from './ExtractVariableDialog.vue'
import SaveRequestDialog, { type SaveRequestMode } from './SaveRequestDialog.vue'
import { copyTextToClipboard } from './copy'
import { useWorkspaceStore, type LoadDraftOptions } from '@/stores/workspace'
import {
  buildResolvedTaskPayload,
  cloneDraft,
  HTTP_METHODS,
  isVersionConflict,
  type ExtractVariableRequest,
  type HttpDraft,
  type RequestDraft,
  type ResolvedTaskDraftPayload,
} from '@/types/workspace'
import { formatTime } from '@/utils/format'

const props = withDefaults(defineProps<{ active?: boolean }>(), { active: true })

const emit = defineEmits<{
  'to-task': [payload: ResolvedTaskDraftPayload]
  synced: [taskId: string, taskName: string]
}>()

const { t } = useI18n()
const store = useWorkspaceStore()

/* ============================================================
 * 生命周期 / 初始化
 * ============================================================ */

watch(
  () => props.active,
  (active) => {
    if (active) void store.ensureInit()
  },
  { immediate: true },
)

onMounted(() => {
  store.setReplaceGuard(dirtyGuard)
})

onBeforeUnmount(() => {
  store.setReplaceGuard(null)
  if (searchTimer !== null) clearTimeout(searchTimer)
})

/* ============================================================
 * 左栏：页签 / 搜索 / 抽屉
 * ============================================================ */

const sidebarOpen = ref(false)
const sideTab = ref<'history' | 'saved'>('history')
const searchText = ref('')
let searchTimer: ReturnType<typeof setTimeout> | null = null
let syncingSearch = false

watch(sideTab, (tab) => {
  syncingSearch = true
  searchText.value = tab === 'history' ? store.historyFilters.q : store.savedFilter.q
  void nextTick(() => {
    syncingSearch = false
  })
})

watch(searchText, (value) => {
  if (syncingSearch) return
  if (searchTimer !== null) clearTimeout(searchTimer)
  searchTimer = setTimeout(() => {
    searchTimer = null
    if (sideTab.value === 'history') void store.setHistoryFilters({ q: value })
    else void store.setSavedQuery(value)
  }, 320)
})

const searchPlaceholder = computed(() =>
  sideTab.value === 'history'
    ? t('workspace.search.historyPlaceholder')
    : t('workspace.search.savedPlaceholder'),
)

const sidebarTabOptions = computed(() => [
  { value: 'history' as const, label: t('workspace.side.history'), count: store.historyTotal },
  {
    value: 'saved' as const,
    label: t('workspace.side.saved'),
    count: store.collections.reduce((sum, item) => sum + item.requestCount, 0),
  },
])

function switchSideTab(tab: 'history' | 'saved'): void {
  sideTab.value = tab
}

function closeSidebar(): void {
  sidebarOpen.value = false
}

/* ============================================================
 * dirty 守卫：取消 / 丢弃 / 保存并继续
 * ============================================================ */

const dirtyOpen = ref(false)
const dirtySaving = ref(false)
let dirtyResolve: ((value: boolean) => void) | null = null
let continuationSave = false

function dirtyGuard(_action: () => void | Promise<void>): Promise<boolean> {
  dirtyOpen.value = true
  return new Promise<boolean>((resolve) => {
    dirtyResolve = resolve
  })
}

function resolveDirty(value: boolean): void {
  const resolve = dirtyResolve
  dirtyResolve = null
  dirtyOpen.value = false
  resolve?.(value)
}

function cancelDirty(): void {
  if (dirtySaving.value) return
  resolveDirty(false)
}

function discardDirty(): void {
  if (dirtySaving.value) return
  resolveDirty(true)
}

async function saveAndContinueDirty(): Promise<void> {
  if (dirtySaving.value) return
  if (store.currentSaved) {
    dirtySaving.value = true
    try {
      await store.saveCurrent()
      dirtySaving.value = false
      resolveDirty(true)
    } catch (error) {
      dirtySaving.value = false
      if (!isVersionConflict(error)) store.setNoticeError(error)
      // 版本冲突由冲突弹窗接手；不继续原替换动作。
      resolveDirty(false)
    }
    return
  }
  // 还没有已保存接口：先走「另存为」弹窗；保存成功后继续原动作。
  dirtyOpen.value = false
  continuationSave = true
  openSaveDialog('create', { name: defaultSaveName() })
}

/* ============================================================
 * 保存 / 另存为 / 冲突
 * ============================================================ */

const saveDialogOpen = ref(false)
const saveDialogMode = ref<SaveRequestMode>('create')
const saveDialogInitial = ref<{
  name?: string
  notes?: string
  collectionId?: string | null
}>({})

function openSaveDialog(
  mode: SaveRequestMode,
  initial: { name?: string; notes?: string; collectionId?: string | null } = {},
): void {
  saveDialogMode.value = mode
  saveDialogInitial.value = initial
  saveDialogOpen.value = true
}

function copySuffixName(name: string): string {
  const suffix = ` ${t('workspace.save.copySuffix')}`
  const chars = [...name.trim()]
  const room = Math.max(1, 200 - [...suffix].length)
  return `${chars.slice(0, room).join('')}${suffix}`
}

function defaultSaveName(): string {
  const base = store.currentSaved?.name || store.openedHistory?.name || store.taskOrigin?.name || ''
  return base ? copySuffixName(base) : ''
}

function onSaveDialogSaved(): void {
  saveDialogOpen.value = false
  if (continuationSave) {
    continuationSave = false
    const resolve = dirtyResolve
    dirtyResolve = null
    dirtyOpen.value = false
    resolve?.(true)
  }
}

function onSaveDialogOpen(value: boolean): void {
  saveDialogOpen.value = value
  if (!value && continuationSave) {
    continuationSave = false
    resolveDirty(false)
  }
}

async function onSaveClick(): Promise<void> {
  if (store.savingRequest) return
  if (store.currentSaved) {
    try {
      await store.saveCurrent()
    } catch (error) {
      if (!isVersionConflict(error)) store.setNoticeError(error)
    }
    return
  }
  openSaveDialog('create', { name: defaultSaveName() })
}

function onSaveAsClick(): void {
  openSaveDialog('create', { name: store.currentSaved ? copySuffixName(store.currentSaved.name) : defaultSaveName() })
}

const conflict = computed(() => store.savedConflict)
const conflictBusy = ref(false)

async function onConflictRefresh(): Promise<void> {
  const current = conflict.value
  if (!current || conflictBusy.value) return
  conflictBusy.value = true
  try {
    await store.refreshSavedAfterConflict(current.kind === 'draft')
  } finally {
    conflictBusy.value = false
  }
}

function onConflictCancel(): void {
  if (conflictBusy.value) return
  store.dismissSavedConflict()
}

function onConflictSaveAs(): void {
  const current = conflict.value
  if (!current) return
  const base = current.name || store.currentSaved?.name || ''
  store.dismissSavedConflict()
  openSaveDialog('create', { name: base ? copySuffixName(base) : '' })
}

/* ============================================================
 * 顶部工具栏：方法 / URL / 环境 / 发送 / 预览
 * ============================================================ */

const methodOptions = computed(() => HTTP_METHODS.map((method) => ({ value: method, label: method })))

const envSelectValue = computed(() => {
  if (store.draft.http.environmentId) return store.draft.http.environmentId
  return ''
})

const envOptions = computed(() => {
  const options: Array<{ value: string; label: string; disabled?: boolean }> = [
    { value: '', label: t('workspace.environment.globalOnly') },
    ...store.environments.map((env) => ({ value: env.id, label: env.name })),
  ]
  if (store.missingEnvironmentId) {
    options.push({
      value: store.missingEnvironmentId,
      label: t('workspace.environment.missingOption', { id: store.missingEnvironmentId }),
      disabled: true,
    })
  }
  return options
})

function patchHttp(patch: Partial<HttpDraft>): void {
  const next = cloneDraft(store.draft)
  next.http = { ...next.http, ...patch }
  store.draft = next
}

function onMethodChange(value: unknown): void {
  if (typeof value === 'string') patchHttp({ method: value })
}

function onUrlInput(event: Event): void {
  patchHttp({ url: (event.target as HTMLInputElement).value })
}

function onEnvChange(value: unknown): void {
  const id = typeof value === 'string' && value !== '' ? value : null
  void store.selectEnvironment(id)
}

function onDraftUpdate(next: RequestDraft): void {
  store.draft = next
}

function onSendNotify(value: boolean): void {
  store.sendNotify = value
}

const focusField = ref('')

function focusError(field?: string | null): void {
  if (!field) return
  focusField.value = ''
  void nextTick(() => {
    focusField.value = field
  })
}

const resultRef = ref<HTMLElement | null>(null)
const urlInputRef = ref<HTMLInputElement | null>(null)

/** 从 URL 输入框当前选中的一段文本提取变量；未选中时提示而不是猜测范围。 */
function extractUrlSelection(): void {
  const el = urlInputRef.value
  if (!el) return
  const literal = el.value.slice(el.selectionStart ?? 0, el.selectionEnd ?? 0)
  if (!literal.trim()) {
    store.setNotice('warning', 'workspace.extract.selectTextFirst')
    return
  }
  onExtract({ literal, source: 'url', path: 'url' })
}

async function onSend(): Promise<void> {
  if (store.sending) return
  const ok = await store.send()
  if (!ok) {
    const first = store.preview?.errors?.[0]
    if (first?.field) focusError(first.field)
    return
  }
  await nextTick()
  if (resultRef.value && typeof resultRef.value.scrollIntoView === 'function') {
    resultRef.value.scrollIntoView({ behavior: 'smooth', block: 'nearest' })
  }
}

async function onRerun(): Promise<void> {
  await onSend()
}

async function onPreview(): Promise<void> {
  const response = await store.runPreview()
  if (response && !response.ok && response.errors[0]?.field) {
    focusError(response.errors[0].field)
  }
}

async function onToTask(): Promise<void> {
  if (store.sending) return
  if (store.curlBlocked) {
    store.setNotice('warning', 'workspace.curlApplyFirst')
    return
  }
  const preview = await store.ensurePreview()
  if (!preview || !preview.ok || !preview.main) {
    if (preview?.errors?.length) {
      store.setNotice('error', 'workspace.previewFailed', { count: preview.errors.length })
      focusError(preview.errors[0]?.field)
    }
    return
  }
  const name = store.currentSaved?.name ?? store.openedHistory?.name ?? store.taskOrigin?.name ?? ''
  const payload = buildResolvedTaskPayload(store.draft, preview, name)
  if (!payload) {
    store.setNotice('error', 'workspace.toTaskFailed')
    return
  }
  emit('to-task', payload)
}

const syncOpen = ref(false)

async function onOpenSync(): Promise<void> {
  if (store.sending) return
  if (store.curlBlocked) {
    store.setNotice('warning', 'workspace.curlApplyFirst')
    return
  }
  const preview = await store.ensurePreview()
  if (!preview || !preview.ok || !preview.main) {
    if (preview?.errors?.length) {
      store.setNotice('error', 'workspace.previewFailed', { count: preview.errors.length })
      focusError(preview.errors[0]?.field)
    }
    return
  }
  syncOpen.value = true
}

function onSynced(taskId: string, taskName: string): void {
  syncOpen.value = false
  store.setNotice('success', 'workspace.sync.synced', { name: taskName })
  emit('synced', taskId, taskName)
}

/* ---------------- 三种复制 ---------------- */

const copyBusy = ref<'raw' | 'template' | 'actual' | null>(null)

async function copyCurl(kind: 'raw' | 'template' | 'actual'): Promise<void> {
  if (copyBusy.value) return
  let text = ''
  if (kind === 'raw') {
    text = store.draft.http.rawCurl ?? ''
    if (!text) {
      store.setNotice('warning', 'workspace.copy.noRaw')
      return
    }
  } else {
    copyBusy.value = kind
    try {
      const preview = await store.ensurePreview()
      if (!preview || !preview.ok || !preview.main) {
        store.setNotice('warning', 'workspace.copy.needPreview')
        if (preview?.errors?.[0]?.field) focusError(preview.errors[0].field)
        return
      }
      text = kind === 'template' ? preview.main.templateCurl : preview.main.actualCurl
    } finally {
      copyBusy.value = null
    }
  }
  if (!text) {
    store.setNotice('warning', 'workspace.copy.empty')
    return
  }
  const ok = await copyTextToClipboard(text)
  if (ok) {
    store.setNotice(
      'success',
      kind === 'raw'
        ? 'workspace.copy.rawDone'
        : kind === 'template'
          ? 'workspace.copy.templateDone'
          : 'workspace.copy.actualDone',
    )
  } else {
    store.setNotice('error', 'workspace.copy.failed')
  }
}

/* ============================================================
 * 预览条 / 上下文 / 提示
 * ============================================================ */

const previewErrors = computed(() => store.preview?.errors ?? [])
const previewWarnings = computed(() => store.preview?.warnings ?? [])
const previewValid = computed(() => Boolean(store.preview && !store.previewStale))
const previewMain = computed(() =>
  previewValid.value && store.preview?.ok ? store.preview.main : null,
)
const previewTarget = computed(() => previewMain.value?.url ?? '')
const previewTargetMethod = computed(() => previewMain.value?.method ?? store.draft.http.method)

const previewState = computed<'idle' | 'loading' | 'error' | 'stale' | 'invalid' | 'ok'>(() => {
  if (store.previewLoading) return 'loading'
  if (store.previewError) return 'error'
  if (!store.preview) return 'idle'
  if (store.previewStale) return 'stale'
  if (!store.preview.ok) return 'invalid'
  return 'ok'
})

const previewStateText = computed(() => {
  switch (previewState.value) {
    case 'loading':
      return t('workspace.preview.loading')
    case 'error':
      return t('workspace.preview.error', { message: store.previewError })
    case 'idle':
      return t('workspace.preview.idle')
    case 'stale':
      return t('workspace.preview.stale')
    case 'invalid':
      return t('workspace.preview.invalid', { count: previewErrors.value.length })
    default:
      return t('workspace.preview.ok')
  }
})

const sourceKey = computed(() => {
  const source = store.currentSaved ? 'saved' : store.openedHistory ? 'history' : store.currentSource
  switch (source) {
    case 'curl':
      return 'workspace.source.curl'
    case 'history':
      return 'workspace.source.history'
    case 'saved':
      return 'workspace.source.saved'
    case 'task':
      return 'workspace.source.task'
    case 'debug':
      return 'workspace.source.debug'
    default:
      return 'workspace.source.manual'
  }
})

const currentEnvName = computed(
  () => store.currentEnvironment?.name ?? t('workspace.environment.globalOnly'),
)

const replayEnvironmentName = computed(() => {
  const snap = store.replaySnapshot
  if (snap?.environmentName) return snap.environmentName
  if (snap?.environmentId) {
    return store.environments.find((env) => env.id === snap.environmentId)?.name ?? snap.environmentId
  }
  return t('workspace.environment.globalOnly')
})

const contextName = computed(
  () => store.currentSaved?.name || store.openedHistory?.name || store.taskOrigin?.name || '',
)

const hasReplayInfo = computed(() => Boolean(store.openedHistory && store.draft))

/* ============================================================
 * 新建 / 导入 / 从任务导入 / 环境管理
 * ============================================================ */

const curlDialogOpen = ref(false)
const envDialogOpen = ref(false)

async function onNewDraft(): Promise<void> {
  const ok = await store.requestNewDraft()
  if (ok) closeSidebar()
}

async function onOpenImportCurl(): Promise<void> {
  await store.guarded(() => {
    curlDialogOpen.value = true
  })
}

function onCurlApplied(): void {
  curlDialogOpen.value = false
  closeSidebar()
}

const taskImportOpen = ref(false)
const taskImportId = ref('')
const taskImportBusy = ref(false)

const taskImportOptions = computed(() =>
  store.tasksForImport.map((task) => ({ value: task.id, label: task.name })),
)

async function onOpenTaskImport(): Promise<void> {
  taskImportId.value = ''
  taskImportOpen.value = true
  await store.loadTasksForImport()
}

async function onConfirmTaskImport(): Promise<void> {
  if (!taskImportId.value || taskImportBusy.value) return
  taskImportBusy.value = true
  try {
    const loaded = await store.requestLoadTaskDraft(taskImportId.value)
    if (loaded) {
      taskImportOpen.value = false
      closeSidebar()
    }
  } finally {
    taskImportBusy.value = false
  }
}

const curlInputTestId = computed(() =>
  curlDialogOpen.value ? 'ws-curl-view-input' : 'ws-curl-input',
)
const curlApplyTestId = computed(() =>
  curlDialogOpen.value ? 'ws-curl-view-apply' : 'ws-curl-apply',
)

/* ============================================================
 * 提取变量
 * ============================================================ */

const extractOpen = ref(false)
const extractRequest = ref<ExtractVariableRequest | null>(null)

function onExtract(request: ExtractVariableRequest): void {
  extractRequest.value = request
  extractOpen.value = true
}

/* ============================================================
 * 暴露给 App
 * ============================================================ */

async function loadTaskDraft(taskId: string): Promise<boolean> {
  closeSidebar()
  if (!store.initialized) await store.ensureInit()
  return await store.requestLoadTaskDraft(taskId)
}

function loadDraft(input: RequestDraft, opts: LoadDraftOptions = {}): void {
  store.loadDraft(input, opts)
}

async function loadDraftGuarded(input: RequestDraft, opts: LoadDraftOptions = {}): Promise<boolean> {
  return await store.guarded(() => {
    store.loadDraft(input, opts)
  })
}

defineExpose({ loadTaskDraft, loadDraft, loadDraftGuarded })
</script>

<template>
  <section class="ws-root" :class="{ 'is-sidebar-open': sidebarOpen }" data-testid="api-workspace">
    <div class="ws-layout">
      <!-- 左栏：新建 / 导入 / 搜索 / 接口库 / 历史 -->
      <aside class="ws-sidebar" :class="{ 'is-open': sidebarOpen }" aria-label="workspace sidebar">
        <div class="ws-sidebar-head">
          <div class="ws-sidebar-title-row">
            <h2 class="ws-sidebar-title">
              <Icon name="globe" :size="15" />
              {{ t('workspace.side.title') }}
            </h2>
            <button
              type="button"
              class="ws-icon-btn ws-sidebar-close"
              :aria-label="t('common.close')"
              @click="closeSidebar"
            >
              <Icon name="close" :size="14" />
            </button>
          </div>
          <div class="ws-sidebar-actions">
            <a-button size="small" type="primary" data-testid="ws-new" @click="onNewDraft">
              <Icon name="plus" :size="13" />
              {{ t('workspace.side.new') }}
            </a-button>
            <a-button size="small" data-testid="ws-import-curl" @click="onOpenImportCurl">
              <Icon name="upload" :size="12" />
              {{ t('workspace.side.importCurl') }}
            </a-button>
            <a-button size="small" data-testid="ws-import-task" @click="onOpenTaskImport">
              <Icon name="calendar" :size="12" />
              {{ t('workspace.side.importTask') }}
            </a-button>
          </div>
          <div class="ws-search-row">
            <a-input
              v-model:value="searchText"
              size="small"
              allow-clear
              :placeholder="searchPlaceholder"
              :aria-label="searchPlaceholder"
              data-testid="ws-search"
            >
              <template #prefix><Icon name="search" :size="12" /></template>
            </a-input>
          </div>
          <div class="ws-side-tabs" role="tablist" :aria-label="t('workspace.side.tabsLabel')">
            <button
              v-for="item in sidebarTabOptions"
              :key="item.value"
              type="button"
              role="tab"
              class="ws-side-tab"
              :class="{ 'is-active': sideTab === item.value }"
              :aria-selected="sideTab === item.value"
              :data-testid="`ws-side-tab-${item.value}`"
              @click="switchSideTab(item.value)"
            >
              <Icon :name="item.value === 'history' ? 'clock' : 'database'" :size="12" />
              {{ item.label }}
              <span class="http-tab-count">{{ item.count }}</span>
            </button>
          </div>
        </div>
        <div class="ws-sidebar-body">
          <HistoryPanel v-if="sideTab === 'history'" @opened="closeSidebar" />
          <SavedPanel v-else @opened="closeSidebar" />
        </div>
      </aside>

      <div v-if="sidebarOpen" class="ws-scrim" aria-hidden="true" @click="closeSidebar" />

      <!-- 主区 -->
      <main class="ws-main">
        <!-- 顶部工具条 -->
        <div class="ws-toolbar">
          <div class="ws-toolbar-row ws-toolbar-main">
            <button
              type="button"
              class="ws-icon-btn ws-sidebar-toggle"
              :aria-label="t('workspace.side.open')"
              :aria-expanded="sidebarOpen"
              data-testid="ws-sidebar-toggle"
              @click="sidebarOpen = !sidebarOpen"
            >
              <Icon name="grip" :size="16" />
            </button>
            <a-select
              :value="envSelectValue"
              :options="envOptions"
              class="ws-env-select"
              :aria-label="t('workspace.environment.label')"
              :disabled="store.sending"
              data-testid="ws-env-select"
              @update:value="onEnvChange"
            />
            <button
              type="button"
              class="ws-icon-btn ws-env-manage-btn"
              :title="t('workspace.environment.manage')"
              :aria-label="t('workspace.environment.manage')"
              data-testid="ws-env-manage"
              @click="envDialogOpen = true"
            >
              <Icon name="sliders" :size="15" />
            </button>
            <a-select
              :value="store.draft.http.method"
              :options="methodOptions"
              class="ws-method-select"
              :aria-label="t('workspace.request.method')"
              :disabled="store.sending"
              data-testid="ws-method"
              @update:value="onMethodChange"
            />
            <input
              ref="urlInputRef"
              class="ws-url-input"
              :value="store.draft.http.url"
              :placeholder="t('workspace.request.urlPlaceholder')"
              :aria-label="t('workspace.request.url')"
              spellcheck="false"
              autocomplete="off"
              :disabled="store.sending"
              data-testid="ws-url"
              @input="onUrlInput"
            />
            <button
              type="button"
              class="ws-ghost-btn is-compact ws-url-extract-btn"
              :disabled="store.sending"
              :title="t('workspace.request.extractUrl')"
              data-testid="ws-url-extract"
              @click="extractUrlSelection"
            >
              {{ t('workspace.request.extract') }}
            </button>
            <a-button
              type="primary"
              class="ws-send-btn"
              :loading="store.sending"
              :disabled="!store.canSend"
              data-testid="ws-send"
              @click="onSend"
            >
              <Icon v-if="!store.sending" name="play" :size="12" />
              {{ store.sending ? t('workspace.request.sending') : t('workspace.request.send') }}
            </a-button>
            <a-button
              size="small"
              :loading="store.previewLoading"
              :disabled="store.sending"
              data-testid="ws-preview"
              @click="onPreview"
            >
              <Icon v-if="!store.previewLoading" name="eye" :size="13" />
              {{ t('workspace.request.preview') }}
            </a-button>
          </div>

          <div class="ws-toolbar-row ws-toolbar-actions">
            <a-button
              size="small"
              :loading="store.savingRequest"
              :disabled="store.sending"
              data-testid="ws-save-request"
              @click="onSaveClick"
            >
              <Icon name="download" :size="12" />
              {{ store.currentSaved ? t('workspace.request.save') : t('workspace.request.saveAs') }}
            </a-button>
            <a-button
              v-if="store.currentSaved"
              size="small"
              type="text"
              :disabled="store.sending"
              data-testid="ws-save-as"
              @click="onSaveAsClick"
            >
              {{ t('workspace.request.saveAs') }}
            </a-button>
            <a-button
              size="small"
              :disabled="store.sending"
              data-testid="ws-to-task"
              @click="onToTask"
            >
              <Icon name="calendar" :size="12" />
              {{ t('workspace.request.toTask') }}
            </a-button>
            <a-button
              size="small"
              :disabled="store.sending"
              data-testid="ws-sync-task"
              @click="onOpenSync"
            >
              <Icon name="refresh" :size="12" />
              {{ t('workspace.request.syncTask') }}
            </a-button>
            <span class="ws-toolbar-spacer" />
            <span class="ws-copy-group" role="group" :aria-label="t('workspace.copy.groupLabel')">
              <button
                type="button"
                class="ws-ghost-btn is-compact"
                :disabled="!store.draft.http.rawCurl || copyBusy !== null"
                :title="t('workspace.copy.rawHint')"
                data-testid="ws-copy-raw-curl"
                @click="copyCurl('raw')"
              >
                <Icon name="copy" :size="11" />
                {{ t('workspace.copy.rawShort') }}
              </button>
              <button
                type="button"
                class="ws-ghost-btn is-compact"
                :disabled="copyBusy !== null"
                :title="t('workspace.copy.templateHint')"
                data-testid="ws-copy-template-curl"
                @click="copyCurl('template')"
              >
                <Icon name="copy" :size="11" />
                {{ t('workspace.copy.templateShort') }}
              </button>
              <button
                type="button"
                class="ws-ghost-btn is-compact"
                :disabled="copyBusy !== null"
                :title="t('workspace.copy.actualHint')"
                data-testid="ws-copy-actual-curl"
                @click="copyCurl('actual')"
              >
                <Icon name="copy" :size="11" />
                {{ t('workspace.copy.actualShort') }}
              </button>
            </span>
          </div>
        </div>

        <!-- 预览状态条 -->
        <div
          class="ws-preview-strip"
          :class="`is-${previewState}`"
          data-testid="ws-preview-panel"
          aria-live="polite"
        >
          <div class="ws-preview-line">
            <span class="ws-preview-icon" aria-hidden="true">
              <Icon
                :name="
                  previewState === 'ok'
                    ? 'check'
                    : previewState === 'loading'
                      ? 'refresh'
                      : previewState === 'idle'
                        ? 'info'
                        : 'warning'
                "
                :size="13"
                :class="{ 'ws-spin': previewState === 'loading' }"
              />
            </span>
            <span class="ws-preview-text" data-testid="ws-preview-status">{{ previewStateText }}</span>
            <template v-if="previewValid && previewMain">
              <span class="ws-preview-target-method ws-badge ws-method-badge" :class="`is-${previewTargetMethod}`">{{ previewTargetMethod }}</span>
              <span class="mono ws-preview-target" :title="previewTarget" data-testid="ws-preview-target">{{ previewTarget }}</span>
            </template>
            <span v-if="previewValid && store.preview" class="ws-preview-meta muted">
              <template v-if="store.preview.variables.length > 0">{{ t('workspace.preview.variablesCount', { count: store.preview.variables.length }) }} · </template>
              <template v-if="store.replaySnapshot">{{ t('workspace.preview.modeSnapshot') }}</template>
              <template v-else>{{ t('workspace.preview.modeCurrent') }}</template>
              <template v-if="previewWarnings.length > 0"> · {{ t('workspace.preview.warningsCount', { count: previewWarnings.length }) }}</template>
            </span>
            <span class="ws-toolbar-spacer" />
            <span v-if="previewWarnings.length > 0" class="ws-preview-warn" :title="previewWarnings.map((w) => w.message).join('\n')">
              <Icon name="info" :size="11" />
              {{ t('workspace.preview.warningsCount', { count: previewWarnings.length }) }}
            </span>
          </div>
          <ul
            v-if="previewErrors.length > 0"
            class="ws-preview-errors"
            role="alert"
            data-testid="ws-preview-errors"
          >
            <li v-for="(issue, index) in previewErrors" :key="`${issue.code}-${index}`">
              <code v-if="issue.field" class="ws-preview-field">{{ issue.field }}</code>
              <span class="ws-preview-msg">{{ issue.message }}</span>
              <span v-if="issue.hint" class="muted"> · {{ issue.hint }}</span>
              <button
                v-if="issue.field"
                type="button"
                class="ws-link-btn"
                data-testid="ws-preview-locate"
                @click="focusError(issue.field)"
              >
                {{ t('workspace.preview.locate') }}
              </button>
            </li>
          </ul>
        </div>

        <!-- 编辑器卡片 -->
        <div class="ws-editor-card">
          <div class="ws-context">
            <span class="ws-source-chip" :data-source="store.currentSource">
              <Icon name="terminal" :size="11" />
              {{ t(sourceKey) }}
            </span>
            <span v-if="contextName" class="ws-context-name" :title="contextName">{{ contextName }}</span>
            <span v-if="store.currentSaved" class="ws-context-version muted">v{{ store.currentSaved.version }}</span>
            <span v-if="store.dirty" class="ws-dirty-badge" data-testid="ws-dirty-badge">
              <span class="ws-dirty-dot" />
              {{ t('workspace.context.unsaved') }}
            </span>
            <span v-else-if="store.currentSaved" class="ws-saved-badge" data-testid="ws-saved-badge">
              <Icon name="check" :size="11" />
              {{ t('workspace.context.saved') }}
            </span>
            <span v-else class="ws-saved-badge is-neutral" data-testid="ws-clean-badge">
              {{ t('workspace.context.clean') }}
            </span>
            <span class="ws-toolbar-spacer" />
            <button
              type="button"
              class="ws-link-btn"
              :disabled="store.sending"
              data-testid="ws-env-manage-link"
              @click="envDialogOpen = true"
            >
              <Icon name="sliders" :size="11" />
              {{ t('workspace.environment.manage') }}
            </button>
          </div>

          <!-- 历史回放说明 -->
          <div v-if="hasReplayInfo" class="ws-replay-banner" data-testid="ws-replay-banner">
            <Icon name="clock" :size="14" />
            <div class="ws-replay-text">
              <strong>{{ t('workspace.replay.title', { name: store.openedHistory?.name || t('workspace.history.unnamed') }) }}</strong>
              <span v-if="store.replaySnapshot">
                {{ t('workspace.replay.snapshotInfo', {
                  env: replayEnvironmentName,
                  count: store.replaySnapshot.entries.length,
                  time: store.replaySnapshot.takenAt ? formatTime(store.replaySnapshot.takenAt) : '—',
                }) }}
              </span>
              <span v-else>
                {{ t('workspace.replay.currentInfo', { env: currentEnvName }) }}
              </span>
            </div>
            <button
              v-if="store.replaySnapshot"
              type="button"
              class="ws-ghost-btn is-compact"
              :disabled="store.sending"
              data-testid="ws-use-current-env"
              @click="store.useCurrentEnvironment()"
            >
              <Icon name="refresh" :size="12" />
              {{ t('workspace.replay.useCurrent', { env: currentEnvName }) }}
            </button>
          </div>

          <!-- 环境已删除提示 -->
          <div v-if="store.missingEnvironmentId" class="ws-inline-warning" role="status" data-testid="ws-missing-env">
            <Icon name="warning" :size="13" />
            <span>{{ t('workspace.environment.missing', { id: store.missingEnvironmentId }) }}</span>
            <button
              v-if="store.replaySnapshot"
              type="button"
              class="ws-link-btn"
              @click="store.useCurrentEnvironment()"
            >
              {{ t('workspace.replay.useCurrent', { env: currentEnvName }) }}
            </button>
          </div>

          <!-- 任务导入警告 -->
          <div v-if="store.taskWarnings.length > 0" class="ws-inline-warning is-soft" role="status" data-testid="ws-task-warnings">
            <Icon name="info" :size="13" />
            <div class="ws-task-warnings-body">
              <strong>{{ t('workspace.task.warningsTitle', { count: store.taskWarnings.length }) }}</strong>
              <ul>
                <li v-for="(warning, index) in store.taskWarnings" :key="`${warning.code}-${index}`">
                  <code v-if="warning.field">{{ warning.field }}</code>
                  {{ warning.message }}
                </li>
              </ul>
            </div>
          </div>

          <!-- 通知条 -->
          <div
            v-if="store.notice"
            class="ws-notice"
            :class="`is-${store.notice.kind}`"
            role="status"
            data-testid="ws-notice"
          >
            <Icon
              :name="store.notice.kind === 'error' ? 'warning' : store.notice.kind === 'success' ? 'check' : 'info'"
              :size="13"
            />
            <span class="ws-notice-text">
              {{ store.notice.key ? $t(store.notice.key, store.notice.params ?? {}) : store.notice.text }}
              <span v-if="store.notice.hint" class="ws-notice-hint">— {{ store.notice.hint }}</span>
            </span>
            <button
              type="button"
              class="ws-icon-btn"
              :aria-label="t('common.close')"
              data-testid="ws-notice-close"
              @click="store.clearNotice()"
            >
              <Icon name="close" :size="12" />
            </button>
          </div>

          <!-- 统一编辑器 -->
          <RequestEditor
            :draft="store.draft"
            :environments="store.environments"
            :environment-variables="store.environmentVariables"
            :curl-state="store.curl"
            :show-conditions="true"
            :disabled="store.sending"
            :send-notify="store.sendNotify"
            :curl-input-test-id="curlInputTestId"
            :curl-apply-test-id="curlApplyTestId"
            :focus-field="focusField"
            @update:draft="onDraftUpdate"
            @update:curl-text="store.setCurlText"
            @update:send-notify="onSendNotify"
            @set-mode="store.setEditorMode"
            @apply-curl="store.applyCurl()"
            @reset-curl="store.resetCurlText()"
            @extract="onExtract"
          />
        </div>

        <!-- 结果区 -->
        <div ref="resultRef" class="ws-result-card" data-testid="ws-result">
          <div class="ws-result-head">
            <h3 class="ws-result-title">
              <Icon name="activity" :size="14" />
              {{ t('workspace.result.title') }}
            </h3>
            <span v-if="store.attemptId" class="ws-result-attempt muted mono" :title="store.attemptId">
              {{ t('workspace.result.attempt', { id: store.attemptId.slice(0, 8) }) }}
            </span>
            <span class="ws-toolbar-spacer" />
            <a-button
              v-if="store.result || store.resultError"
              size="small"
              :disabled="!store.canSend"
              data-testid="ws-rerun"
              @click="onRerun"
            >
              <Icon name="refresh" :size="12" />
              {{ t('workspace.result.rerun') }}
            </a-button>
          </div>
          <ResponseViewer
            :result="store.result"
            :preview="store.result ? store.resultPreview : store.preview"
            :draft="store.draft"
            :sending="store.sending"
            :error="store.resultError"
            :result-outdated="store.resultOutdated"
          />
        </div>
      </main>
    </div>

    <!-- 未保存修改守卫 -->
    <a-modal
      :open="dirtyOpen"
      :title="t('workspace.dirty.title')"
      width="min(480px, 96vw)"
      wrap-class-name="ws-modal"
      :mask-closable="false"
      :closable="false"
      @cancel="cancelDirty"
    >
      <div class="ws-dirty-dialog" data-testid="ws-dirty-dialog">
        <p class="ws-dirty-text">{{ t('workspace.dirty.content') }}</p>
        <p class="field-hint">{{ t('workspace.dirty.hint') }}</p>
      </div>
      <template #footer>
        <a-button :disabled="dirtySaving" data-testid="ws-dirty-cancel" @click="cancelDirty">
          {{ t('common.cancel') }}
        </a-button>
        <a-button danger :disabled="dirtySaving" data-testid="ws-dirty-discard" @click="discardDirty">
          {{ t('workspace.dirty.discard') }}
        </a-button>
        <a-button type="primary" :loading="dirtySaving" data-testid="ws-dirty-save" @click="saveAndContinueDirty">
          {{ t('workspace.dirty.saveAndContinue') }}
        </a-button>
      </template>
    </a-modal>

    <!-- 版本冲突 -->
    <a-modal
      :open="conflict !== null"
      :title="t('workspace.conflict.title')"
      width="min(500px, 96vw)"
      wrap-class-name="ws-modal"
      :mask-closable="false"
      @cancel="onConflictCancel"
    >
      <div v-if="conflict" class="ws-conflict" data-testid="ws-conflict-dialog">
        <p class="ws-conflict-lead">
          <Icon name="warning" :size="14" />
          <strong>{{ t('workspace.conflict.lead', { name: conflict.name || t('workspace.saved.unnamed') }) }}</strong>
        </p>
        <p class="field-hint">{{ t('workspace.conflict.explain', { message: conflict.message }) }}</p>
        <p class="field-hint">{{ conflict.kind === 'draft' ? t('workspace.conflict.refreshDraftHint') : t('workspace.conflict.refreshMetaHint') }}</p>
        <p class="field-hint">{{ t('workspace.conflict.saveAsHint') }}</p>
      </div>
      <template #footer>
        <a-button :disabled="conflictBusy" data-testid="ws-conflict-cancel" @click="onConflictCancel">
          {{ t('common.cancel') }}
        </a-button>
        <a-button :loading="conflictBusy" data-testid="ws-conflict-refresh" @click="onConflictRefresh">
          <Icon v-if="!conflictBusy" name="refresh" :size="12" />
          {{ t('workspace.conflict.refresh') }}
        </a-button>
        <a-button type="primary" :disabled="conflictBusy" data-testid="ws-conflict-save-as" @click="onConflictSaveAs">
          {{ t('workspace.conflict.saveAs') }}
        </a-button>
      </template>
    </a-modal>

    <!-- 从任务导入 -->
    <a-modal
      :open="taskImportOpen"
      :title="t('workspace.task.importTitle')"
      width="min(520px, 96vw)"
      wrap-class-name="ws-modal"
      @cancel="taskImportOpen = false"
    >
      <div class="ws-task-import" data-testid="ws-task-import-dialog">
        <p class="field-hint">{{ t('workspace.task.importIntro') }}</p>
        <div class="field">
          <label class="field-label">{{ t('workspace.task.selectLabel') }}</label>
          <a-select
            v-model:value="taskImportId"
            :options="taskImportOptions"
            :loading="store.tasksImportLoading"
            show-search
            option-filter-prop="label"
            :placeholder="taskImportOptions.length ? t('workspace.task.selectPlaceholder') : t('workspace.task.noTasks')"
            :not-found-content="store.tasksImportLoading ? t('workspace.task.loadingTasks') : t('workspace.task.noTasks')"
            style="width: 100%"
            data-testid="ws-task-import-select"
          />
          <p class="field-hint">{{ t('workspace.task.importHint') }}</p>
        </div>
        <div class="ws-task-import-actions">
          <a-button size="small" text :loading="store.tasksImportLoading" @click="store.loadTasksForImport()">
            <Icon name="refresh" :size="12" />
            {{ t('common.refresh') }}
          </a-button>
        </div>
      </div>
      <template #footer>
        <a-button @click="taskImportOpen = false">{{ t('common.cancel') }}</a-button>
        <a-button
          type="primary"
          :loading="taskImportBusy"
          :disabled="!taskImportId || taskImportBusy"
          data-testid="ws-task-import-confirm"
          @click="onConfirmTaskImport"
        >
          {{ t('workspace.task.importConfirm') }}
        </a-button>
      </template>
    </a-modal>

    <!-- 提取变量 -->
    <ExtractVariableDialog v-model:open="extractOpen" :request="extractRequest" />

    <!-- 历史详情（只读回看；恢复 / 重跑 / 另存 / 转任务等动作在抽屉内显式触发） -->
    <HistoryDetailDrawer />

    <!-- 导入 cURL -->
    <CurlImportDialog v-model:open="curlDialogOpen" @applied="onCurlApplied" />

    <!-- 保存 / 另存为 -->
    <SaveRequestDialog
      :open="saveDialogOpen"
      :mode="saveDialogMode"
      :initial-name="saveDialogInitial.name"
      :initial-notes="saveDialogInitial.notes"
      :initial-collection-id="saveDialogInitial.collectionId"
      @update:open="onSaveDialogOpen"
      @saved="onSaveDialogSaved"
      @conflict="onSaveDialogOpen(false)"
    />

    <!-- 环境管理 -->
    <EnvironmentDialog v-model:open="envDialogOpen" />

    <!-- 同步到已有任务 -->
    <TaskSyncDialog v-model:open="syncOpen" @synced="onSynced" />
  </section>
</template>

<style scoped>
.ws-root {
  flex: 1 1 auto;
  min-height: 0;
  min-width: 0;
  display: flex;
}
.ws-layout {
  flex: 1 1 auto;
  min-height: 0;
  min-width: 0;
  display: grid;
  grid-template-columns: 316px minmax(0, 1fr);
  gap: 12px;
}
.ws-sidebar {
  display: flex;
  flex-direction: column;
  min-height: 0;
  min-width: 0;
  border: 1px solid var(--border);
  border-radius: var(--radius-lg);
  background: var(--panel);
  box-shadow: var(--shadow-sm);
  overflow: hidden;
}
.ws-sidebar-head {
  flex: none;
  display: flex;
  flex-direction: column;
  gap: 7px;
  padding: 10px 10px 8px;
  border-bottom: 1px solid var(--border);
}
.ws-sidebar-title-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
}
.ws-sidebar-title {
  margin: 0;
  display: inline-flex;
  align-items: center;
  gap: 5px;
  font-size: 13px;
  font-weight: 650;
  letter-spacing: -0.01em;
}
.ws-sidebar-close {
  display: none;
}
.ws-sidebar-actions {
  display: flex;
  flex-wrap: wrap;
  gap: 4px;
}
.ws-search-row :deep(.ant-input-affix-wrapper) {
  width: 100%;
}
.ws-side-tabs {
  display: flex;
  gap: 2px;
  padding: 2px;
  border-radius: 9px;
  background: var(--fill);
}
.ws-side-tab {
  flex: 1 1 0;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 4px;
  min-height: 28px;
  padding: 3px 6px;
  border: none;
  border-radius: 7px;
  background: transparent;
  color: var(--text-secondary);
  font-family: inherit;
  font-size: 12px;
  cursor: pointer;
}
.ws-side-tab:hover {
  color: var(--text);
}
.ws-side-tab.is-active {
  background: var(--panel);
  color: var(--text);
  font-weight: 600;
  box-shadow: var(--shadow-xs);
}
.ws-sidebar-body {
  flex: 1 1 auto;
  min-height: 0;
  overflow: auto;
  padding: 8px 9px 10px;
}
.ws-sidebar-body :deep(.ws-history-panel),
.ws-sidebar-body :deep(.ws-saved-panel) {
  min-height: 0;
}
.ws-scrim {
  display: none;
}
.ws-main {
  display: flex;
  flex-direction: column;
  gap: 8px;
  min-height: 0;
  min-width: 0;
}
.ws-toolbar {
  flex: none;
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 8px 10px;
  border: 1px solid var(--border);
  border-radius: var(--radius-lg);
  background: var(--panel);
  box-shadow: var(--shadow-sm);
}
.ws-toolbar-row {
  display: flex;
  align-items: center;
  gap: 5px;
  flex-wrap: wrap;
  min-width: 0;
}
.ws-toolbar-main {
  flex-wrap: nowrap;
}
.ws-env-select {
  flex: 0 0 126px;
  width: 126px;
}
.ws-method-select {
  flex: 0 0 92px;
  width: 92px;
}
.ws-url-input {
  flex: 1 1 160px;
  min-width: 80px;
  height: 32px;
  padding: 0 10px;
  border: 1px solid var(--border);
  border-radius: var(--radius-sm);
  background: var(--bg);
  color: var(--text);
  font-family: var(--font-mono);
  font-size: 12px;
  outline: none;
}
.ws-url-input:focus {
  border-color: var(--accent);
  box-shadow: 0 0 0 3px var(--focus-ring);
}
.ws-url-input:disabled {
  opacity: 0.65;
}
.ws-send-btn {
  flex: none;
  min-width: 74px;
}
.ws-toolbar-actions {
  gap: 3px 4px;
}
.ws-toolbar-spacer {
  flex: 1 1 auto;
}
.ws-copy-group {
  display: inline-flex;
  flex-wrap: wrap;
  gap: 2px;
}
.ws-sidebar-toggle {
  display: none;
  flex: none;
}
.ws-preview-strip {
  flex: none;
  display: flex;
  flex-direction: column;
  gap: 4px;
  padding: 6px 10px;
  border: 1px solid var(--border);
  border-radius: var(--radius-md);
  background: var(--bg-secondary);
  font-size: 11.5px;
  min-width: 0;
}
.ws-preview-strip.is-ok {
  border-color: color-mix(in srgb, var(--ok) 35%, var(--border));
}
.ws-preview-strip.is-invalid,
.ws-preview-strip.is-error {
  border-color: color-mix(in srgb, var(--err) 45%, var(--border));
  background: var(--err-soft);
}
.ws-preview-strip.is-stale,
.ws-preview-strip.is-loading {
  border-color: color-mix(in srgb, var(--warn) 40%, var(--border));
}
.ws-preview-line {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 4px 7px;
  min-width: 0;
}
.ws-preview-icon {
  display: inline-flex;
  color: var(--text-secondary);
}
.ws-preview-strip.is-ok .ws-preview-icon {
  color: var(--ok);
}
.ws-preview-strip.is-invalid .ws-preview-icon,
.ws-preview-strip.is-error .ws-preview-icon {
  color: var(--err);
}
.ws-preview-strip.is-stale .ws-preview-icon,
.ws-preview-strip.is-loading .ws-preview-icon {
  color: var(--warn);
}
.ws-preview-text {
  font-weight: 550;
  min-width: 0;
  overflow-wrap: anywhere;
}
.ws-preview-target {
  flex: 1 1 180px;
  min-width: 0;
  font-size: 11px;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.ws-preview-meta {
  font-size: 10.5px;
}
.ws-preview-warn {
  display: inline-flex;
  align-items: center;
  gap: 3px;
  color: var(--warn);
  font-size: 10.5px;
}
.ws-preview-errors {
  margin: 0;
  padding: 0 0 0 2px;
  list-style: none;
  display: flex;
  flex-direction: column;
  gap: 3px;
  color: var(--err);
  max-height: 110px;
  overflow: auto;
}
.ws-preview-errors li {
  display: flex;
  flex-wrap: wrap;
  align-items: baseline;
  gap: 3px 6px;
  line-height: 1.5;
}
.ws-preview-field {
  font-family: var(--font-mono);
  font-size: 10px;
  padding: 0 4px;
  border-radius: 4px;
  background: var(--panel);
  border: 1px solid var(--border);
  color: var(--text-secondary);
}
.ws-preview-msg {
  overflow-wrap: anywhere;
}
.ws-editor-card {
  flex: 1 1 0;
  min-height: 0;
  overflow: auto;
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding: 9px 11px 12px;
  border: 1px solid var(--border);
  border-radius: var(--radius-lg);
  background: var(--panel);
  box-shadow: var(--shadow-sm);
  min-width: 0;
}
.ws-result-card {
  flex: 0 0 auto;
  max-height: 46%;
  overflow: auto;
  padding: 9px 11px 12px;
  border: 1px solid var(--border);
  border-radius: var(--radius-lg);
  background: var(--panel);
  box-shadow: var(--shadow-sm);
  min-width: 0;
}
.ws-result-head {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
  margin-bottom: 6px;
}
.ws-result-title {
  margin: 0;
  display: inline-flex;
  align-items: center;
  gap: 5px;
  font-size: 12.5px;
  font-weight: 650;
}
.ws-result-attempt {
  font-size: 10.5px;
}
.ws-context {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 4px 6px;
  min-height: 24px;
  font-size: 11.5px;
}
.ws-source-chip {
  display: inline-flex;
  align-items: center;
  gap: 3px;
  padding: 1px 7px;
  border-radius: 999px;
  background: var(--fill);
  color: var(--text-secondary);
  font-size: 10.5px;
}
.ws-context-name {
  font-weight: 600;
  min-width: 0;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
  max-width: 42ch;
}
.ws-context-version {
  font-size: 10.5px;
  font-variant-numeric: tabular-nums;
}
.ws-dirty-badge {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  font-size: 10.5px;
  color: var(--warn);
}
.ws-dirty-dot {
  display: inline-block;
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: var(--warn);
  flex: none;
}
.ws-saved-badge {
  display: inline-flex;
  align-items: center;
  gap: 3px;
  font-size: 10.5px;
  color: var(--ok);
}
.ws-saved-badge.is-neutral {
  color: var(--text-tertiary);
}
.ws-replay-banner {
  display: flex;
  flex-wrap: wrap;
  align-items: flex-start;
  gap: 6px;
  padding: 7px 9px;
  border: 1px solid color-mix(in srgb, var(--accent) 38%, var(--border));
  border-radius: var(--radius-md);
  background: var(--accent-soft);
  color: var(--text);
  font-size: 11.5px;
}
.ws-replay-banner > :first-child {
  margin-top: 2px;
  color: var(--accent);
}
.ws-replay-text {
  flex: 1 1 200px;
  display: flex;
  flex-direction: column;
  gap: 1px;
  min-width: 0;
  line-height: 1.5;
}
.ws-replay-text strong {
  font-size: 11.5px;
  overflow-wrap: anywhere;
}
.ws-task-warnings-body {
  flex: 1 1 auto;
  min-width: 0;
}
.ws-task-warnings-body ul {
  margin: 3px 0 0;
  padding-left: 16px;
  display: flex;
  flex-direction: column;
  gap: 2px;
  color: var(--text-secondary);
}
.ws-task-warnings-body code {
  font-family: var(--font-mono);
  font-size: 10px;
  margin-right: 4px;
}
.ws-notice {
  display: flex;
  align-items: flex-start;
  gap: 6px;
  padding: 6px 8px;
  border-radius: var(--radius-sm);
  border: 1px solid var(--border);
  background: var(--bg-secondary);
  font-size: 11.5px;
  line-height: 1.5;
}
.ws-notice > :first-child {
  margin-top: 2px;
  flex: none;
}
.ws-notice.is-success {
  border-color: color-mix(in srgb, var(--ok) 35%, var(--border));
}
.ws-notice.is-success > :first-child {
  color: var(--ok);
}
.ws-notice.is-warning {
  border-color: color-mix(in srgb, var(--warn) 45%, var(--border));
  background: var(--warn-soft);
}
.ws-notice.is-warning > :first-child {
  color: var(--warn);
}
.ws-notice.is-error {
  border-color: color-mix(in srgb, var(--err) 45%, var(--border));
  background: var(--err-soft);
}
.ws-notice.is-error > :first-child {
  color: var(--err);
}
.ws-notice-text {
  flex: 1 1 auto;
  min-width: 0;
  overflow-wrap: anywhere;
}
.ws-notice-hint {
  color: var(--text-secondary);
}
.ws-dirty-dialog,
.ws-conflict {
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.ws-dirty-text {
  margin: 0;
  font-size: 12.5px;
  line-height: 1.65;
}
.ws-conflict-lead {
  display: flex;
  align-items: center;
  gap: 5px;
  margin: 0;
  font-size: 12.5px;
  color: var(--warn);
}
.ws-conflict .field-hint {
  margin: 0;
}
.ws-task-import {
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.ws-task-import .field {
  margin: 0;
}
.ws-task-import-actions {
  display: flex;
  justify-content: flex-end;
}
@media (max-width: 1180px) {
  .ws-layout {
    grid-template-columns: 276px minmax(0, 1fr);
  }
}
@media (max-width: 980px) {
  .ws-layout {
    grid-template-columns: minmax(0, 1fr);
    gap: 0;
  }
  .ws-sidebar {
    position: fixed;
    top: 0;
    left: 0;
    bottom: 0;
    z-index: 60;
    width: min(336px, 88vw);
    max-width: 88vw;
    border-radius: 0 var(--radius-lg) var(--radius-lg) 0;
    box-shadow: var(--shadow-lg);
    transform: translateX(-104%);
    transition: transform var(--duration-base) var(--ease-out);
    padding-top: env(safe-area-inset-top);
  }
  .ws-sidebar.is-open {
    transform: translateX(0);
  }
  .ws-sidebar-close {
    display: inline-flex;
  }
  .ws-scrim {
    display: block;
    position: fixed;
    inset: 0;
    z-index: 55;
    background: var(--scrim);
    -webkit-backdrop-filter: blur(2px);
    backdrop-filter: blur(2px);
  }
  .ws-sidebar-toggle {
    display: inline-flex;
  }
  .ws-main {
    overflow-y: auto;
    padding-bottom: 4px;
  }
  .ws-toolbar {
    position: sticky;
    top: 0;
    z-index: 20;
  }
  .ws-editor-card {
    flex: none;
    overflow: visible;
  }
  .ws-result-card {
    flex: none;
    max-height: none;
    overflow: visible;
  }
  .ws-preview-strip {
    position: sticky;
    top: 0;
  }
}
@media (max-width: 640px) {
  .ws-toolbar {
    padding: 7px 8px;
  }
  .ws-toolbar-main {
    flex-wrap: wrap;
  }
  .ws-env-select {
    flex: 1 1 100px;
    width: auto;
  }
  .ws-method-select {
    flex: 0 0 84px;
    width: 84px;
  }
  .ws-url-input {
    flex: 1 1 100%;
    order: 5;
    height: 34px;
  }
  .ws-send-btn {
    flex: 1 1 auto;
    margin-left: auto;
  }
  .ws-copy-group {
    width: 100%;
    order: 9;
    padding-top: 2px;
    border-top: 1px dashed var(--border);
  }
  .ws-toolbar-actions :deep(.ant-btn) {
    flex: 1 1 auto;
  }
  .ws-editor-card,
  .ws-result-card {
    padding: 8px 9px 10px;
    border-radius: var(--radius-md);
  }
  .ws-sidebar-actions :deep(.ant-btn) {
    flex: 1 1 auto;
  }
  .ws-result-card {
    min-height: 180px;
  }
}
@media (prefers-reduced-motion: reduce) {
  .ws-sidebar {
    transition: none;
  }
}
</style>
