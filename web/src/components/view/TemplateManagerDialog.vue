<script setup lang="ts">
/**
 * 模板管理器：列表 + JSON 编辑器 + 实时预览（不落库）。
 *
 * 预览走 `POST /api/tasks/:id/view/preview`，用当前选中的任务最近一次成功响应渲染；
 * 没有选中任务时只能编辑 JSON，不能预览。
 */
import { computed, onBeforeUnmount, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import {
  createViewTemplate,
  deleteViewTemplate,
  duplicateViewTemplate,
  inferViewTemplate,
  listViewTemplates,
  previewTaskView,
  resetViewTemplate,
  updateViewTemplate,
} from '@/api/view'
import type { TaskView, ViewTemplateRow } from '@/types/view'
import ViewBlock from './ViewBlock.vue'
import ViewBadges from './ViewBadges.vue'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'

const props = defineProps<{
  open: boolean
  taskId: string | null
  lastLogId?: number | null
}>()

const emit = defineEmits<{
  'update:open': [value: boolean]
  applied: [templateId: string]
}>()

const { t } = useI18n()

const templates = ref<ViewTemplateRow[]>([])
const selectedId = ref<string | null>(null)
const name = ref('')
const description = ref('')
const json = ref('')
const saving = ref(false)
const loading = ref(false)
const notice = ref('')
const preview = ref<TaskView | null>(null)
const previewError = ref('')
const deleteTarget = ref<ViewTemplateRow | null>(null)

const selected = computed(() => templates.value.find((item) => item.id === selectedId.value) ?? null)

const CURRENT_KEY = 'jitter.view.currentTemplate'

function applyTemplate(row: ViewTemplateRow): void {
  selectedId.value = row.id
  name.value = row.name
  description.value = row.description ?? ''
  json.value = row.template
  try {
    localStorage.setItem(CURRENT_KEY, row.id)
  } catch {
    // 隐私模式：忽略
  }
}

async function reload(keepId?: string | null): Promise<void> {
  loading.value = true
  try {
    const data = await listViewTemplates()
    templates.value = data.templates
    const wanted =
      keepId ?? selectedId.value ?? safeRead(CURRENT_KEY) ?? data.templates[0]?.id ?? null
    const found = data.templates.find((item) => item.id === wanted) ?? data.templates[0]
    if (found) applyTemplate(found)
  } catch (error) {
    notice.value = error instanceof Error ? error.message : String(error)
  } finally {
    loading.value = false
  }
}

function safeRead(key: string): string | null {
  try {
    return localStorage.getItem(key)
  } catch {
    return null
  }
}

function startNew(): void {
  selectedId.value = null
  name.value = t('view.manager.defaultName')
  description.value = ''
  json.value = JSON.stringify(
    { version: 1, name: t('view.manager.defaultName'), blocks: [{ type: 'fields', auto: true }] },
    null,
    2,
  )
  preview.value = null
  previewError.value = ''
  notice.value = ''
}

function select(row: ViewTemplateRow): void {
  applyTemplate(row)
  notice.value = ''
}

async function duplicate(): Promise<void> {
  if (!selected.value) return
  try {
    const data = await duplicateViewTemplate(selected.value.id)
    await reload(data.createdId ?? null)
    notice.value = t('view.manager.duplicated')
  } catch (error) {
    notice.value = error instanceof Error ? error.message : String(error)
  }
}

async function resetBuiltin(): Promise<void> {
  if (!selected.value) return
  try {
    const data = await resetViewTemplate(selected.value.id)
    templates.value = data.templates
    const found = data.templates.find((item) => item.id === selected.value?.id)
    if (found) applyTemplate(found)
    notice.value = t('view.manager.resetDone')
  } catch (error) {
    notice.value = error instanceof Error ? error.message : String(error)
  }
}

async function save(): Promise<void> {
  if (saving.value) return
  if (!name.value.trim()) {
    notice.value = t('view.manager.nameRequired')
    return
  }
  try {
    JSON.parse(json.value)
  } catch (error) {
    notice.value = t('view.manager.jsonInvalid', {
      message: error instanceof Error ? error.message : String(error),
    })
    return
  }
  saving.value = true
  notice.value = ''
  try {
    const body = {
      name: name.value.trim(),
      description: description.value.trim() || undefined,
      template: json.value,
    }
    // 内置模板不能直接改：保存时自动另存为一份自定义模板。
    const data =
      selected.value && !selected.value.builtin
        ? await updateViewTemplate(selected.value.id, body)
        : await createViewTemplate(body)
    templates.value = data.templates
    const created = data.createdId ?? selected.value?.id ?? null
    const found = data.templates.find((item) => item.id === created) ?? null
    if (found) {
      applyTemplate(found)
      emit('applied', found.id)
    }
    notice.value = t('view.manager.saved')
  } catch (error) {
    notice.value = error instanceof Error ? error.message : String(error)
  } finally {
    saving.value = false
  }
}

function askDelete(): void {
  if (!selected.value || selected.value.builtin) return
  deleteTarget.value = selected.value
}

async function doDelete(): Promise<void> {
  const target = deleteTarget.value
  deleteTarget.value = null
  if (!target) return
  try {
    const data = await deleteViewTemplate(target.id)
    const affected = data.affectedTasks ?? []
    await reload(null)
    notice.value = affected.length
      ? t('view.manager.deletedWithTasks', { count: affected.length, names: affected.join('、') })
      : t('view.manager.deleted')
  } catch (error) {
    notice.value = error instanceof Error ? error.message : String(error)
  }
}

async function infer(): Promise<void> {
  const logId = props.lastLogId
  if (!logId) return
  try {
    const data = await inferViewTemplate(logId)
    json.value = data.template
    notice.value = t('view.manager.inferred')
  } catch (error) {
    notice.value = error instanceof Error ? error.message : String(error)
  }
}

/* ---------------- 实时预览 ---------------- */

let previewTimer: number | undefined
let previewSeq = 0

function schedulePreview(): void {
  window.clearTimeout(previewTimer)
  previewTimer = window.setTimeout(() => void runPreview(), 300)
}

async function runPreview(): Promise<void> {
  const seq = ++previewSeq
  previewError.value = ''
  if (!props.taskId || !json.value.trim()) {
    preview.value = null
    return
  }
  try {
    const result = await previewTaskView(props.taskId, { template: json.value })
    if (seq !== previewSeq) return
    preview.value = result
  } catch (error) {
    if (seq !== previewSeq) return
    preview.value = null
    previewError.value = error instanceof Error ? error.message : String(error)
  }
}

watch(
  () => props.open,
  (open) => {
    if (open) {
      void reload()
    } else {
      window.clearTimeout(previewTimer)
      previewSeq += 1
    }
  },
)

onBeforeUnmount(() => {
  window.clearTimeout(previewTimer)
  previewSeq += 1
})

watch([json, () => props.taskId], () => {
  if (props.open) schedulePreview()
})
</script>

<template>
  <a-modal
    :open="open"
    :title="$t('view.manager.title')"
    width="min(1040px, 96vw)"
    :footer="null"
    wrap-class-name="jit-modal-sheet template-manager-modal"
    @update:open="emit('update:open', $event)"
  >
    <div class="tpl-layout">
      <aside class="tpl-list">
        <div class="tpl-list-head">
          <span class="tpl-list-title">{{ $t('view.manager.library') }}</span>
          <a-button size="small" @click="startNew">{{ $t('view.manager.new') }}</a-button>
        </div>
        <a-spin v-if="loading" size="small" />
        <button
          v-for="row in templates"
          :key="row.id"
          type="button"
          class="tpl-item"
          :class="{ 'is-selected': row.id === selectedId }"
          @click="select(row)"
        >
          <span class="tpl-item-name">{{ row.name }}</span>
          <span class="tpl-item-tags">
            <a-tag v-if="row.builtin" color="default" size="small">{{ $t('view.builtin') }}</a-tag>
            <span v-if="row.taskCount > 0" class="tpl-item-count">
              {{ $t('view.manager.usedBy', { count: row.taskCount }) }}
            </span>
          </span>
          <span v-if="row.issue" class="tpl-item-issue" :title="row.issue">⚠</span>
        </button>
      </aside>

      <div class="tpl-editor">
        <div class="tpl-row">
          <a-input
            v-model:value="name"
            :placeholder="$t('view.manager.name')"
            style="width: 240px"
            :maxlength="60"
          />
          <a-input v-model:value="description" :placeholder="$t('view.manager.description')" />
        </div>
        <a-textarea
          v-model:value="json"
          :rows="12"
          spellcheck="false"
          class="tpl-json"
          :placeholder="$t('view.manager.jsonPlaceholder')"
        />
        <div class="tpl-actions">
          <a-button size="small" @click="infer" :disabled="!lastLogId">
            {{ $t('view.manager.infer') }}
          </a-button>
          <a-button size="small" :disabled="!selected" @click="duplicate">
            {{ $t('view.manager.duplicate') }}
          </a-button>
          <a-button v-if="selected?.builtin" size="small" @click="resetBuiltin">
            {{ $t('view.manager.reset') }}
          </a-button>
          <a-button
            size="small"
            danger
            :disabled="!selected || selected?.builtin"
            @click="askDelete"
          >
            {{ $t('view.manager.delete') }}
          </a-button>
          <span class="tpl-spacer" />
          <a-button size="small" type="primary" :loading="saving" @click="save">
            {{ $t('view.manager.save') }}
          </a-button>
        </div>

        <div v-if="notice" class="tpl-notice">{{ notice }}</div>

        <div class="tpl-preview">
          <div class="tpl-preview-head">{{ $t('view.manager.preview') }}</div>
          <div v-if="!taskId" class="tpl-preview-empty">{{ $t('view.manager.previewNeedsTask') }}</div>
          <div v-else-if="previewError" class="tpl-preview-empty is-error">{{ previewError }}</div>
          <div v-else-if="!preview" class="tpl-preview-empty">{{ $t('view.manager.previewEmpty') }}</div>
          <template v-else>
            <div v-if="preview.warnings.length > 0" class="tpl-preview-warn">
              {{ preview.warnings.join('；') }}
            </div>
            <ViewBadges v-if="preview.card.length > 0" :items="preview.card" />
            <ViewBlock v-for="(block, index) in preview.blocks" :key="index" :block="block" />
          </template>
        </div>
      </div>
    </div>

    <ConfirmDialog
      :open="deleteTarget !== null"
      :title="$t('view.manager.deleteTitle')"
      :content="$t('view.manager.deleteContent', { name: deleteTarget?.name ?? '' })"
      :ok-text="$t('view.manager.delete')"
      danger
      @update:open="deleteTarget = null"
      @confirm="doDelete"
    />
  </a-modal>
</template>

<style scoped>
.tpl-layout {
  display: flex;
  gap: 14px;
  min-height: 0;
  height: 100%;
}
.tpl-list {
  flex: 0 0 220px;
  display: flex;
  flex-direction: column;
  gap: 4px;
  border-right: 1px solid var(--border);
  padding-right: 10px;
  min-height: 0;
  overflow-y: auto;
  overscroll-behavior: contain;
}
.tpl-list-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  margin-bottom: 6px;
}
.tpl-list-title {
  color: var(--muted);
  font-size: 12px;
}
.tpl-item {
  display: flex;
  flex-direction: column;
  align-items: flex-start;
  gap: 2px;
  padding: 6px 8px;
  border: 1px solid transparent;
  border-radius: 6px;
  background: transparent;
  cursor: pointer;
  text-align: left;
  font: inherit;
  color: inherit;
}
.tpl-item:hover {
  background: var(--fill);
}

.tpl-item:active {
  transform: scale(0.995);
}

.tpl-item.is-selected {
  border-color: var(--accent);
  background: var(--accent-soft);
}
.tpl-item-name {
  font-size: 13px;
  font-weight: 500;
}
.tpl-item-tags {
  display: flex;
  align-items: center;
  gap: 6px;
  color: var(--muted);
  font-size: 11px;
}
.tpl-item-issue {
  color: var(--warn);
  font-size: 11px;
}
.tpl-editor {
  flex: 1 1 auto;
  min-width: 0;
  min-height: 0;
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding-right: 4px;
  overflow-y: auto;
  overscroll-behavior: contain;
}
.tpl-row {
  display: flex;
  gap: 8px;
}
.tpl-json {
  font-family: var(--font-mono);
  font-size: 12px;
}
.tpl-actions {
  display: flex;
  align-items: center;
  gap: 6px;
}
.tpl-spacer {
  flex: 1 1 auto;
}
.tpl-notice {
  font-size: 12px;
  color: var(--warn);
}
.tpl-preview {
  border-top: 1px solid var(--border);
  padding-top: 10px;
  overflow: visible;
}
.tpl-preview-head {
  color: var(--text-secondary);
  font-size: 11.5px;
  margin-bottom: 4px;
}
.tpl-preview-warn {
  color: var(--warn);
  font-size: 11.5px;
  margin-bottom: 4px;
}
.tpl-preview-empty {
  color: var(--text-secondary);
  font-size: 12px;
  padding: 8px 0;
}
.tpl-preview-empty.is-error {
  color: var(--err);
}

@media (max-width: 720px) {
  .tpl-layout {
    flex-direction: column;
    min-height: 0;
    height: auto;
  }

  .tpl-list {
    flex: none;
    padding-right: 0;
    padding-bottom: 8px;
    border-right: none;
    border-bottom: 1px solid var(--border);
    overflow: visible;
  }

  .tpl-row {
    flex-wrap: wrap;
  }

  .tpl-row .ant-input {
    width: 100% !important;
  }

  .tpl-actions {
    flex-wrap: wrap;
  }

  .tpl-editor {
    padding-right: 0;
    overflow: visible;
  }

  .tpl-preview {
    overflow: visible;
  }
}
</style>
