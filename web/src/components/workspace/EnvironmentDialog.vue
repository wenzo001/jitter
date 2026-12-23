<script setup lang="ts">
/**
 * 环境与变量管理弹窗：
 * - 环境：新建 / 改名 / 删除（被引用时提示并二次确认强制删除）/ 切换查看；
 * - 变量：全局与当前环境的名称 / 值 / 类型（string/number/boolean/json）增删改；
 * - 「保存」按作用域事务替换并校验；未保存修改关闭前确认；切换环境不丢草稿。
 */
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import Icon from '@/components/common/Icon.vue'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import { useWorkspaceStore } from '@/stores/workspace'
import {
  isEnvironmentInUse,
  isValidVariableName,
  isValidVariableValue,
  VARIABLE_TYPES,
  type Environment,
  type VariableInput,
  type VariableType,
} from '@/types/workspace'

const props = defineProps<{ open: boolean }>()

const emit = defineEmits<{
  'update:open': [value: boolean]
}>()

const { t } = useI18n()
const store = useWorkspaceStore()

const selectedEnvId = ref<string | null>(null)
const activeTab = ref<'global' | 'environment'>('global')
const globalDraft = ref<VariableInput[]>([])
const envDrafts = ref<Record<string, VariableInput[]>>({})
const globalDirty = ref(false)
const envDirty = ref<Record<string, boolean>>({})
const loading = ref(false)
const saving = ref(false)
const error = ref('')
const savedHint = ref('')
const newEnvName = ref('')
const envBusy = ref(false)
const renamingEnvId = ref<string | null>(null)
const renameEnvText = ref('')
const forceDeleteTarget = ref<Environment | null>(null)
const discardOpen = ref(false)
const forceDeleteBusy = ref(false)
let seq = 0
let loadSeq = 0

const typeOptions = computed(() =>
  VARIABLE_TYPES.map((type) => ({ value: type, label: t(`workspace.variable.type.${type}`) })),
)

const selectedEnv = computed<Environment | null>(
  () => store.environments.find((item) => item.id === selectedEnvId.value) ?? null,
)

const activeRows = computed<VariableInput[]>(() => {
  if (activeTab.value === 'global') return globalDraft.value
  const id = selectedEnvId.value
  return id ? envDrafts.value[id] ?? [] : []
})

const activeDirty = computed(() => {
  if (activeTab.value === 'global') return globalDirty.value
  return selectedEnvId.value ? envDirty.value[selectedEnvId.value] === true : false
})

const anyDirty = computed(
  () => globalDirty.value || Object.values(envDirty.value).some(Boolean),
)

const activeScopeTitle = computed(() =>
  activeTab.value === 'global'
    ? t('workspace.env.globalVariables')
    : selectedEnv.value
      ? t('workspace.env.environmentVariablesNamed', { name: selectedEnv.value.name })
      : t('workspace.env.environmentVariables'),
)

function toInput(row: { id: string; name: string; value: string; type: VariableType }): VariableInput {
  return { id: row.id, name: row.name, value: row.value, type: row.type }
}

function resetDrafts(): void {
  globalDraft.value = store.globalVariables.map(toInput)
  globalDirty.value = false
  const drafts: Record<string, VariableInput[]> = {}
  const dirty: Record<string, boolean> = {}
  for (const [envId, rows] of Object.entries(store.variablesByEnv)) {
    drafts[envId] = rows.map(toInput)
    dirty[envId] = false
  }
  envDrafts.value = drafts
  envDirty.value = dirty
}

async function loadForEnv(envId: string | null): Promise<void> {
  const mySeq = ++loadSeq
  loading.value = true
  try {
    await store.loadVariablesFor(envId)
    if (mySeq !== loadSeq) return
    // 刷新全局草稿（未修改时）；环境草稿只在缺失时填充，避免覆盖未保存输入。
    if (!globalDirty.value) {
      globalDraft.value = store.globalVariables.map(toInput)
    }
    if (envId && !envDirty.value[envId]) {
      envDrafts.value = {
        ...envDrafts.value,
        [envId]: (store.variablesByEnv[envId] ?? []).map(toInput),
      }
      envDirty.value = { ...envDirty.value, [envId]: false }
    }
  } catch (err) {
    if (mySeq !== loadSeq) return
    error.value = err instanceof Error ? err.message : String(err)
  } finally {
    if (mySeq === loadSeq) loading.value = false
  }
}

watch(
  () => props.open,
  async (open) => {
    if (!open) return
    const mySeq = ++seq
    error.value = ''
    savedHint.value = ''
    newEnvName.value = ''
    renamingEnvId.value = null
    forceDeleteTarget.value = null
    discardOpen.value = false
    selectedEnvId.value = store.environmentSelection
    activeTab.value = store.environmentSelection ? 'environment' : 'global'
    globalDraft.value = []
    envDrafts.value = {}
    globalDirty.value = false
    envDirty.value = {}
    loading.value = true
    try {
      await store.loadEnvironments()
      if (mySeq !== seq) return
      resetDrafts()
      if (selectedEnvId.value && !store.environments.some((item) => item.id === selectedEnvId.value)) {
        selectedEnvId.value = null
        activeTab.value = 'global'
      }
      await loadForEnv(selectedEnvId.value)
    } finally {
      if (mySeq === seq) loading.value = false
    }
  },
  { immediate: true },
)

/* ---------------- 环境列表操作 ---------------- */

async function createEnv(): Promise<void> {
  if (envBusy.value) return
  const name = newEnvName.value.trim()
  error.value = ''
  if (!name) {
    error.value = t('workspace.env.nameRequired')
    return
  }
  if ([...name].length > 200) {
    error.value = t('workspace.env.nameTooLong')
    return
  }
  if (store.environments.some((item) => item.name === name)) {
    error.value = t('workspace.env.nameTaken')
    return
  }
  envBusy.value = true
  try {
    const env = await store.createEnvironment(name)
    newEnvName.value = ''
    selectedEnvId.value = env.id
    activeTab.value = 'environment'
    envDrafts.value = { ...envDrafts.value, [env.id]: [] }
    envDirty.value = { ...envDirty.value, [env.id]: false }
    savedHint.value = t('workspace.env.createdHint', { name: env.name })
  } catch (err) {
    error.value = err instanceof Error ? err.message : String(err)
  } finally {
    envBusy.value = false
  }
}

function startRenameEnv(env: Environment): void {
  renamingEnvId.value = env.id
  renameEnvText.value = env.name
  error.value = ''
}

function cancelRenameEnv(): void {
  renamingEnvId.value = null
  renameEnvText.value = ''
}

async function confirmRenameEnv(env: Environment): Promise<void> {
  if (envBusy.value) return
  const name = renameEnvText.value.trim()
  error.value = ''
  if (!name) {
    error.value = t('workspace.env.nameRequired')
    return
  }
  if (store.environments.some((item) => item.id !== env.id && item.name === name)) {
    error.value = t('workspace.env.nameTaken')
    return
  }
  envBusy.value = true
  try {
    await store.renameEnvironment(env.id, name, env.version)
    renamingEnvId.value = null
    renameEnvText.value = ''
    savedHint.value = t('workspace.env.renamedHint', { name })
  } catch (err) {
    error.value = err instanceof Error ? err.message : String(err)
  } finally {
    envBusy.value = false
  }
}

async function requestDeleteEnv(env: Environment): Promise<void> {
  if (envBusy.value) return
  error.value = ''
  envBusy.value = true
  try {
    await store.deleteEnvironment(env.id, false)
    afterEnvDeleted(env.id)
  } catch (err) {
    if (isEnvironmentInUse(err)) {
      forceDeleteTarget.value = env
    } else {
      error.value = err instanceof Error ? err.message : String(err)
    }
  } finally {
    envBusy.value = false
  }
}

async function confirmForceDelete(): Promise<void> {
  const env = forceDeleteTarget.value
  if (!env) return
  forceDeleteBusy.value = true
  error.value = ''
  try {
    await store.deleteEnvironment(env.id, true)
    forceDeleteTarget.value = null
    afterEnvDeleted(env.id)
    savedHint.value = t('workspace.env.forceDeletedHint', { name: env.name })
  } catch (err) {
    error.value = err instanceof Error ? err.message : String(err)
    forceDeleteTarget.value = null
  } finally {
    forceDeleteBusy.value = false
  }
}

function afterEnvDeleted(envId: string): void {
  if (selectedEnvId.value === envId) {
    selectedEnvId.value = store.environmentSelection ?? null
    activeTab.value = selectedEnvId.value ? 'environment' : 'global'
  }
  const drafts = { ...envDrafts.value }
  const dirty = { ...envDirty.value }
  delete drafts[envId]
  delete dirty[envId]
  envDrafts.value = drafts
  envDirty.value = dirty
  if (activeTab.value === 'environment' && selectedEnvId.value && !drafts[selectedEnvId.value]) {
    void loadForEnv(selectedEnvId.value)
  }
  if (!selectedEnvId.value) activeTab.value = 'global'
}

async function selectEnvForEdit(envId: string): Promise<void> {
  error.value = ''
  savedHint.value = ''
  selectedEnvId.value = envId
  activeTab.value = 'environment'
  if (!envDrafts.value[envId]) await loadForEnv(envId)
}

function switchTab(tab: 'global' | 'environment'): void {
  if (tab === 'environment' && !selectedEnvId.value) {
    error.value = t('workspace.env.selectEnvironmentFirst')
    return
  }
  activeTab.value = tab
  error.value = ''
  savedHint.value = ''
}

/** 环境行键盘选择：只有焦点在行本身时才响应；行内按钮 / 输入框的按键不能冒泡触发选择。 */
function onEnvKeydown(envId: string, event: KeyboardEvent): void {
  if (event.target !== event.currentTarget) return
  if (event.key === 'Enter' || event.key === ' ') {
    event.preventDefault()
    void selectEnvForEdit(envId)
  }
}

/* ---------------- 变量表 ---------------- */

function markDirty(): void {
  if (activeTab.value === 'global') globalDirty.value = true
  else if (selectedEnvId.value) {
    envDirty.value = { ...envDirty.value, [selectedEnvId.value]: true }
  }
  savedHint.value = ''
  error.value = ''
}

function patchRow(index: number, patch: Partial<VariableInput>): void {
  if (activeTab.value === 'global') {
    const next = [...globalDraft.value]
    next[index] = { ...next[index], ...patch }
    globalDraft.value = next
  } else {
    const id = selectedEnvId.value
    if (!id) return
    const next = [...(envDrafts.value[id] ?? [])]
    next[index] = { ...next[index], ...patch }
    envDrafts.value = { ...envDrafts.value, [id]: next }
  }
  markDirty()
}

function addRow(): void {
  const row: VariableInput = { name: '', value: '', type: 'string' }
  if (activeTab.value === 'global') {
    globalDraft.value = [...globalDraft.value, row]
  } else {
    const id = selectedEnvId.value
    if (!id) return
    envDrafts.value = { ...envDrafts.value, [id]: [...(envDrafts.value[id] ?? []), row] }
  }
  markDirty()
}

function removeRow(index: number): void {
  if (activeTab.value === 'global') {
    globalDraft.value = globalDraft.value.filter((_, i) => i !== index)
  } else {
    const id = selectedEnvId.value
    if (!id) return
    envDrafts.value = {
      ...envDrafts.value,
      [id]: (envDrafts.value[id] ?? []).filter((_, i) => i !== index),
    }
  }
  markDirty()
}

function rowError(row: VariableInput, index: number): string {
  const name = (row.name ?? '').trim()
  if (!name) return t('workspace.env.varNameRequired')
  if (!isValidVariableName(name)) return t('workspace.env.varNameInvalid')
  if (activeRows.value.some((item, i) => i !== index && (item.name ?? '').trim() === name)) {
    return t('workspace.env.varNameDuplicate')
  }
  const type = (row.type ?? 'string') as VariableType
  if (!isValidVariableValue(row.value ?? '', type)) {
    return t('workspace.env.varValueInvalid', { type: t(`workspace.variable.type.${type}`) })
  }
  return ''
}

const activeErrors = computed(() => activeRows.value.map((row, index) => rowError(row, index)))

const canSave = computed(
  () =>
    !saving.value &&
    !loading.value &&
    activeRows.value.every((_, index) => !activeErrors.value[index]) &&
    (activeTab.value === 'global' || selectedEnvId.value !== null),
)

async function saveActive(): Promise<void> {
  if (saving.value) return
  error.value = ''
  savedHint.value = ''
  if (activeTab.value === 'environment' && !selectedEnvId.value) {
    error.value = t('workspace.env.selectEnvironmentFirst')
    return
  }
  const invalidIndex = activeErrors.value.findIndex(Boolean)
  if (invalidIndex !== -1) {
    error.value = t('workspace.env.fixRows', { index: invalidIndex + 1, message: activeErrors.value[invalidIndex] })
    return
  }
  saving.value = true
  try {
    const scope = activeTab.value
    const envId = scope === 'environment' ? selectedEnvId.value : null
    const rows = activeRows.value.map((row) => ({
      ...(row.id ? { id: row.id } : {}),
      name: (row.name ?? '').trim(),
      value: row.value ?? '',
      type: (row.type ?? 'string') as VariableType,
    }))
    const saved = await store.saveVariables(scope, envId, rows)
    if (scope === 'global') {
      globalDraft.value = saved.map(toInput)
      globalDirty.value = false
    } else if (envId) {
      envDrafts.value = { ...envDrafts.value, [envId]: saved.map(toInput) }
      envDirty.value = { ...envDirty.value, [envId]: false }
    }
    await store.loadEnvironments()
    savedHint.value = t('workspace.env.savedHint', { count: saved.length })
  } catch (err) {
    error.value = err instanceof Error ? err.message : String(err)
  } finally {
    saving.value = false
  }
}

/* ---------------- 关闭保护 ---------------- */

function requestClose(): void {
  if (anyDirty.value) {
    discardOpen.value = true
    return
  }
  emit('update:open', false)
}

function confirmDiscard(): void {
  discardOpen.value = false
  emit('update:open', false)
}

function cancelDiscard(): void {
  discardOpen.value = false
}
</script>

<template>
  <a-modal
    :open="open"
    :title="t('workspace.env.title')"
    width="min(860px, 96vw)"
    wrap-class-name="ws-modal ws-env-modal"
    :mask-closable="false"
    @cancel="requestClose"
  >
    <div class="ws-env-dialog" data-testid="ws-env-dialog">
      <p class="field-hint">{{ t('workspace.env.intro') }}</p>
      <div class="ws-env-layout">
        <!-- 环境列表 -->
        <aside class="ws-env-side">
          <div class="ws-env-side-head">
            <span>{{ t('workspace.env.environments') }}</span>
            <span class="ws-env-count">{{ store.environments.length }}</span>
          </div>
          <div class="ws-env-add-row">
            <a-input
              v-model:value="newEnvName"
              size="small"
              :placeholder="t('workspace.env.newPlaceholder')"
              :maxlength="200"
              :disabled="envBusy"
              data-testid="ws-env-new-name"
              @press-enter="createEnv"
            />
            <a-button
              size="small"
              type="primary"
              :loading="envBusy"
              data-testid="ws-env-add"
              @click="createEnv"
            >
              <Icon name="plus" :size="12" />
            </a-button>
          </div>
          <div v-if="store.environments.length === 0" class="ws-env-empty muted">
            {{ t('workspace.env.noEnvironments') }}
          </div>
          <div v-else class="ws-env-list">
            <div
              v-for="env in store.environments"
              :key="env.id"
              class="ws-env-item"
              :class="{ 'is-active': selectedEnvId === env.id, 'is-selected': store.environmentSelection === env.id }"
              role="button"
              tabindex="0"
              :data-testid="'ws-env-item'"
              :data-id="env.id"
              @click="selectEnvForEdit(env.id)"
              @keydown="onEnvKeydown(env.id, $event)"
            >
              <template v-if="renamingEnvId === env.id">
                <a-input
                  v-model:value="renameEnvText"
                  size="small"
                  :maxlength="200"
                  :disabled="envBusy"
                  data-testid="ws-env-rename-input"
                  @click.stop
                  @press-enter="confirmRenameEnv(env)"
                />
                <button type="button" class="ws-icon-btn" :title="t('common.save')" :aria-label="t('common.save')" data-testid="ws-env-rename-confirm" @keydown.enter.stop @keydown.space.stop @click.stop="confirmRenameEnv(env)">
                  <Icon name="check" :size="13" />
                </button>
                <button type="button" class="ws-icon-btn" :title="t('common.cancel')" :aria-label="t('common.cancel')" @keydown.enter.stop @keydown.space.stop @click.stop="cancelRenameEnv">
                  <Icon name="close" :size="13" />
                </button>
              </template>
              <template v-else>
                <span class="ws-env-name">
                  {{ env.name }}
                  <span v-if="store.environmentSelection === env.id" class="ws-env-current-tag">{{ t('workspace.env.current') }}</span>
                </span>
                <span class="ws-env-meta" :title="t('workspace.env.countsTitle')">{{ env.variableCount }} / {{ env.savedRequestCount }}</span>
                <span class="ws-history-item-spacer" />
                <button
                  type="button"
                  class="ws-icon-btn"
                  :title="t('workspace.env.rename')"
                  :aria-label="t('workspace.env.rename')"
                  data-testid="ws-env-rename"
                  :data-id="env.id"
                  @keydown.enter.stop
                  @keydown.space.stop
                  @click.stop="startRenameEnv(env)"
                >
                  <Icon name="pencil" :size="12" />
                </button>
                <button
                  type="button"
                  class="ws-icon-btn is-danger"
                  :title="t('common.delete')"
                  :aria-label="t('common.delete')"
                  data-testid="ws-env-delete"
                  :data-id="env.id"
                  @keydown.enter.stop
                  @keydown.space.stop
                  @click.stop="requestDeleteEnv(env)"
                >
                  <Icon name="trash" :size="12" />
                </button>
              </template>
            </div>
          </div>
          <p class="field-hint ws-env-side-hint">{{ t('workspace.env.sideHint') }}</p>
        </aside>

        <!-- 变量表 -->
        <section class="ws-env-main">
          <div class="ws-env-tabs" role="tablist" :aria-label="t('workspace.env.variables')">
            <button
              type="button"
              role="tab"
              class="re-tab"
              :class="{ 'is-active': activeTab === 'global' }"
              :aria-selected="activeTab === 'global'"
              data-testid="ws-variable-tab-global"
              @click="switchTab('global')"
            >
              {{ t('workspace.env.globalVariables') }}
              <span class="http-tab-count">{{ globalDraft.length }}</span>
              <span v-if="globalDirty" class="ws-dirty-dot" :title="t('workspace.env.unsaved')" />
            </button>
            <button
              type="button"
              role="tab"
              class="re-tab"
              :class="{ 'is-active': activeTab === 'environment' }"
              :aria-selected="activeTab === 'environment'"
              :disabled="!selectedEnvId"
              data-testid="ws-variable-tab-environment"
              @click="switchTab('environment')"
            >
              {{ t('workspace.env.environmentVariables') }}
              <span v-if="selectedEnvId" class="http-tab-count">{{ envDrafts[selectedEnvId]?.length ?? 0 }}</span>
              <span v-if="selectedEnvId && envDirty[selectedEnvId]" class="ws-dirty-dot" :title="t('workspace.env.unsaved')" />
            </button>
          </div>

          <div class="ws-env-main-head">
            <div>
              <h4 class="ws-env-panel-title">{{ activeScopeTitle }}</h4>
              <p class="field-hint">{{ t('workspace.env.variablesHint') }}</p>
            </div>
            <button
              type="button"
              class="ws-ghost-btn is-compact"
              :disabled="saving"
              data-testid="ws-variable-add"
              @click="addRow"
            >
              <Icon name="plus" :size="12" />
              {{ t('workspace.variables.add') }}
            </button>
          </div>

          <div v-if="loading" class="ws-side-state">
            <span class="ws-spinner" aria-hidden="true" />
            {{ t('workspace.env.loading') }}
          </div>
          <div v-else-if="activeRows.length === 0" class="ws-env-var-empty" data-testid="ws-variable-empty">
            <p class="muted">{{ t('workspace.env.noVariables') }}</p>
            <button type="button" class="ws-ghost-btn is-compact" :disabled="saving" @click="addRow">
              <Icon name="plus" :size="12" />
              {{ t('workspace.env.addFirstVariable') }}
            </button>
          </div>
          <div v-else class="ws-env-var-table">
            <div class="ws-env-var-head">
              <span>{{ t('workspace.variables.name') }}</span>
              <span>{{ t('workspace.variables.value') }}</span>
              <span>{{ t('workspace.variables.type') }}</span>
              <span />
            </div>
            <template v-for="(row, index) in activeRows" :key="row.id ?? `new-${index}`">
              <div class="ws-env-var-row" :class="{ 'has-error': Boolean(rowError(row, index)) }" :data-index="index" data-testid="ws-variable-row">
                <a-input
                  :value="row.name"
                  size="small"
                  :status="rowError(row, index) ? 'error' : undefined"
                  :placeholder="t('workspace.variables.namePlaceholder')"
                  :disabled="saving"
                  spellcheck="false"
                  autocomplete="off"
                  :aria-label="t('workspace.variables.name')"
                  data-testid="ws-variable-name"
                  @update:value="patchRow(index, { name: String($event ?? '') })"
                />
                <a-input
                  :value="row.value"
                  size="small"
                  :status="rowError(row, index) ? 'error' : undefined"
                  :placeholder="t('workspace.variables.valuePlaceholder')"
                  :disabled="saving"
                  spellcheck="false"
                  autocomplete="off"
                  :aria-label="t('workspace.variables.value')"
                  data-testid="ws-variable-value"
                  @update:value="patchRow(index, { value: String($event ?? '') })"
                />
                <a-select
                  :value="row.type ?? 'string'"
                  size="small"
                  :options="typeOptions"
                  :disabled="saving"
                  :aria-label="t('workspace.variables.type')"
                  data-testid="ws-variable-type"
                  @update:value="patchRow(index, { type: ($event as VariableType) ?? 'string' })"
                />
                <button
                  type="button"
                  class="ws-icon-btn is-danger"
                  :disabled="saving"
                  :title="t('workspace.variables.remove')"
                  :aria-label="t('workspace.variables.remove')"
                  data-testid="ws-variable-delete"
                  @click="removeRow(index)"
                >
                  <Icon name="trash" :size="12" />
                </button>
                <p v-if="rowError(row, index)" class="field-error ws-env-var-error" role="alert">
                  {{ rowError(row, index) }}
                </p>
              </div>
            </template>
          </div>

          <p class="field-hint">{{ t('workspace.env.variableScopeHint') }}</p>

          <div class="ws-env-save-row">
            <span v-if="activeDirty" class="ws-env-unsaved">
              <span class="ws-dirty-dot" />
              {{ t('workspace.env.unsaved') }}
            </span>
            <span v-else-if="savedHint" class="ws-env-saved" role="status" data-testid="ws-variable-saved">
              <Icon name="check" :size="12" />
              {{ savedHint }}
            </span>
            <span class="ws-history-item-spacer" />
            <a-button
              size="small"
              :loading="saving"
              :disabled="!canSave || !activeDirty"
              data-testid="ws-variable-save"
              @click="saveActive"
            >
              {{ t('workspace.env.saveVariables') }}
            </a-button>
          </div>
          <p v-if="error" class="field-error ws-env-error" role="alert" data-testid="ws-env-error">{{ error }}</p>
        </section>
      </div>
      <p class="field-hint">{{ t('workspace.env.secretHint') }}</p>
    </div>

    <template #footer>
      <a-button :disabled="saving" data-testid="ws-env-close" @click="requestClose">
        {{ t('common.close') }}
      </a-button>
    </template>
  </a-modal>

  <ConfirmDialog
    :open="forceDeleteTarget !== null"
    :title="t('workspace.env.deleteTitle', { name: forceDeleteTarget?.name ?? '' })"
    :content="t('workspace.env.deleteContent', {
      name: forceDeleteTarget?.name ?? '',
      count: forceDeleteTarget?.savedRequestCount ?? 0,
    })"
    :ok-text="t('workspace.env.forceDelete')"
    danger
    :loading="forceDeleteBusy"
    @update:open="forceDeleteTarget = null"
    @confirm="confirmForceDelete"
  />

  <ConfirmDialog
    :open="discardOpen"
    :title="t('workspace.env.discardTitle')"
    :content="t('workspace.env.discardContent')"
    :ok-text="t('workspace.env.discardOk')"
    danger
    @update:open="cancelDiscard"
    @confirm="confirmDiscard"
  />
</template>

<style scoped>
.ws-env-dialog {
  display: flex;
  flex-direction: column;
  gap: 10px;
  min-width: 0;
}
.ws-env-layout {
  display: grid;
  grid-template-columns: minmax(190px, 0.72fr) minmax(0, 1.6fr);
  gap: 12px;
  min-width: 0;
}
.ws-env-side {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 9px;
  border: 1px solid var(--border);
  border-radius: var(--radius-md);
  background: var(--bg-secondary);
  min-width: 0;
  align-self: start;
}
.ws-env-side-head {
  display: flex;
  align-items: center;
  gap: 5px;
  font-size: 12px;
  font-weight: 600;
}
.ws-env-count {
  font-size: 10px;
  min-width: 16px;
  text-align: center;
  padding: 0 4px;
  border-radius: 999px;
  background: var(--fill);
  color: var(--text-tertiary);
}
.ws-env-add-row {
  display: flex;
  gap: 4px;
}
.ws-env-add-row :deep(.ant-input) {
  flex: 1 1 auto;
  min-width: 0;
}
.ws-env-list {
  display: flex;
  flex-direction: column;
  gap: 3px;
  max-height: 310px;
  overflow: auto;
}
.ws-env-item {
  display: flex;
  align-items: center;
  gap: 4px;
  min-height: 32px;
  padding: 3px 5px 3px 8px;
  border: 1px solid transparent;
  border-radius: var(--radius-sm);
  cursor: pointer;
  min-width: 0;
  font-size: 12px;
}
.ws-env-item:hover {
  background: var(--fill);
}
.ws-env-item.is-active {
  background: var(--panel);
  border-color: var(--accent);
  box-shadow: 0 0 0 2px var(--focus-ring);
}
.ws-env-item:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: 1px;
}
.ws-env-name {
  flex: 1 1 auto;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  display: inline-flex;
  align-items: center;
  gap: 4px;
}
.ws-env-current-tag {
  flex: none;
  font-size: 9px;
  padding: 0 4px;
  line-height: 15px;
  border-radius: 999px;
  background: var(--accent-soft);
  color: var(--accent);
}
.ws-env-meta {
  flex: none;
  font-size: 10px;
  color: var(--text-tertiary);
  font-variant-numeric: tabular-nums;
}
.ws-env-empty {
  font-size: 11.5px;
  padding: 8px 4px;
}
.ws-env-side-hint {
  margin: 0;
  font-size: 10.5px;
}
.ws-env-main {
  display: flex;
  flex-direction: column;
  gap: 7px;
  min-width: 0;
}
.ws-env-tabs {
  display: flex;
  flex-wrap: wrap;
  gap: 2px;
  border-bottom: 1px solid var(--border);
  padding-bottom: 2px;
}
.re-tab {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 5px 9px;
  min-height: 30px;
  border: none;
  border-bottom: 2px solid transparent;
  border-radius: 7px 7px 0 0;
  background: transparent;
  color: var(--text-secondary);
  font-family: inherit;
  font-size: 12px;
  cursor: pointer;
}
.re-tab:hover {
  background: var(--fill);
  color: var(--text);
}
.re-tab.is-active {
  color: var(--accent);
  border-bottom-color: var(--accent);
  font-weight: 550;
}
.re-tab:disabled {
  opacity: 0.5;
  cursor: not-allowed;
}
.ws-dirty-dot {
  display: inline-block;
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: var(--warn);
  flex: none;
}
.ws-env-main-head {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 8px;
  flex-wrap: wrap;
}
.ws-env-panel-title {
  margin: 0 0 1px;
  font-size: 12.5px;
  font-weight: 600;
}
.ws-env-main-head .field-hint {
  margin: 0;
}
.ws-env-var-empty {
  display: flex;
  flex-direction: column;
  align-items: flex-start;
  gap: 6px;
  padding: 12px;
  border: 1px dashed var(--border-strong);
  border-radius: var(--radius-md);
  font-size: 12px;
}
.ws-env-var-empty p {
  margin: 0;
}
.ws-env-var-table {
  display: flex;
  flex-direction: column;
  gap: 3px;
  max-height: 300px;
  overflow: auto;
  padding-right: 2px;
}
.ws-env-var-head {
  display: grid;
  grid-template-columns: minmax(100px, 0.8fr) minmax(120px, 1.3fr) 88px 26px;
  gap: 5px;
  padding: 0 2px 2px;
  font-size: 10px;
  color: var(--text-tertiary);
  text-transform: uppercase;
  letter-spacing: 0.04em;
}
.ws-env-var-row {
  display: grid;
  grid-template-columns: minmax(100px, 0.8fr) minmax(120px, 1.3fr) 88px 26px;
  gap: 5px;
  align-items: center;
  min-width: 0;
  padding: 2px;
  border-radius: var(--radius-sm);
}
.ws-env-var-row.has-error {
  background: var(--err-soft);
}
.ws-env-var-row > *:nth-child(3) {
  width: 88px;
}
.ws-env-var-error {
  grid-column: 1 / -1;
  margin: 0 4px 2px;
  font-size: 10.5px;
}
.ws-env-save-row {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
  min-height: 30px;
}
.ws-env-unsaved {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  font-size: 11px;
  color: var(--warn);
}
.ws-env-saved {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  font-size: 11px;
  color: var(--ok);
}
.ws-env-error {
  margin: 0;
}
@media (max-width: 720px) {
  .ws-env-layout {
    grid-template-columns: 1fr;
  }
  .ws-env-side {
    align-self: stretch;
  }
  .ws-env-list {
    max-height: 170px;
  }
  .ws-env-var-head {
    display: none;
  }
  .ws-env-var-row {
    grid-template-columns: minmax(0, 1fr) 86px 26px;
    grid-template-areas:
      'name type delete'
      'value value delete';
    row-gap: 4px;
    padding: 5px 2px;
    border-bottom: 1px solid var(--border);
  }
  .ws-env-var-row > *:nth-child(1) {
    grid-area: name;
  }
  .ws-env-var-row > *:nth-child(2) {
    grid-area: value;
  }
  .ws-env-var-row > *:nth-child(3) {
    grid-area: type;
  }
  .ws-env-var-row > *:nth-child(4) {
    grid-area: delete;
  }
}
</style>
