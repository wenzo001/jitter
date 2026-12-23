<script setup lang="ts">
/**
 * Body 编辑器：无正文 / JSON（源码 + 树）/ 原始文本 / URL 编码表单。
 *
 * JSON 源码是唯一事实来源；树编辑把新 JSON 序列化（2 空格）写回源码；
 * 无效 JSON 保留原文并定位行列，不丢输入、不阻止继续编辑。
 */
import { computed, onBeforeUnmount, ref } from 'vue'
import { useI18n } from 'vue-i18n'
import Icon from '@/components/common/Icon.vue'
import KeyValueEditor from './KeyValueEditor.vue'
import JsonTreeEditor from './JsonTreeEditor.vue'
import {
  parseJsonText,
  prettyJsonText,
  type BodyDraft,
  type ExtractVariableRequest,
  type HttpTableKey,
  type KeyValueRow,
} from '@/types/workspace'

const props = withDefaults(
  defineProps<{
    body: BodyDraft
    disabled?: boolean
    formTestIdPrefix?: string
  }>(),
  { disabled: false, formTestIdPrefix: 'ws-form-row' },
)

const emit = defineEmits<{
  'update:body': [body: BodyDraft]
  extract: [request: ExtractVariableRequest]
}>()

const { t } = useI18n()

const jsonView = ref<'source' | 'tree'>('source')
/** 源码 / 原始文本中最近一次选中范围（用于「提取为变量」）。 */
const selectedRange = ref<{ start: number; end: number; text: string } | null>(null)
const noSelectionHint = ref(false)
let hintTimer: ReturnType<typeof setTimeout> | null = null

onBeforeUnmount(() => {
  if (hintTimer !== null) clearTimeout(hintTimer)
})

function onSourceSelect(event: Event): void {
  const el = event.target as HTMLTextAreaElement
  const start = el.selectionStart ?? 0
  const end = el.selectionEnd ?? 0
  if (end > start) {
    selectedRange.value = { start, end, text: el.value.slice(start, end) }
    noSelectionHint.value = false
  } else {
    selectedRange.value = null
  }
}

/** 把源码 / 原始文本中选中的一段提取为变量（只替换当前 Body 文本）。 */
function extractSelected(): void {
  const selection = selectedRange.value
  const current = props.body.text
  if (
    !selection ||
    selection.text.trim() === '' ||
    current.slice(selection.start, selection.end) !== selection.text
  ) {
    noSelectionHint.value = true
    if (hintTimer !== null) clearTimeout(hintTimer)
    hintTimer = setTimeout(() => {
      noSelectionHint.value = false
      hintTimer = null
    }, 2000)
    return
  }
  emit('extract', { literal: selection.text, source: 'body', path: 'bodyText' })
}

const kinds = computed<Array<{ value: BodyDraft['kind']; label: string }>>(() => [
  { value: 'none', label: t('workspace.body.kindNone') },
  { value: 'json', label: t('workspace.body.kindJson') },
  { value: 'raw', label: t('workspace.body.kindRaw') },
  { value: 'form', label: t('workspace.body.kindForm') },
])

const parsed = computed(() => parseJsonText(props.body.text))
const jsonInvalid = computed(() => props.body.kind === 'json' && props.body.text.trim() !== '' && !parsed.value.ok)
const emptyJson = computed(() => props.body.kind === 'json' && props.body.text.trim() === '')

function setKind(kind: BodyDraft['kind']): void {
  if (props.disabled || props.body.kind === kind) return
  if (kind !== 'json') jsonView.value = 'source'
  emit('update:body', { ...props.body, kind })
}

function setText(text: string): void {
  if (props.disabled) return
  selectedRange.value = null
  noSelectionHint.value = false
  emit('update:body', { ...props.body, text })
}

function setForm(rows: KeyValueRow[]): void {
  if (props.disabled) return
  emit('update:body', { ...props.body, form: rows })
}

function onTreeUpdate(next: unknown): void {
  if (props.disabled) return
  let text: string
  try {
    text = JSON.stringify(next, null, 2)
  } catch {
    text = props.body.text
  }
  emit('update:body', { ...props.body, text })
}

function formatJson(): void {
  if (props.disabled) return
  const text = prettyJsonText(props.body.text)
  if (text !== props.body.text) emit('update:body', { ...props.body, text })
}

function toggleJsonView(): void {
  if (jsonInvalid.value) {
    jsonView.value = 'source'
    return
  }
  jsonView.value = jsonView.value === 'source' ? 'tree' : 'source'
}

const jsonErrorText = computed(() => {
  if (emptyJson.value || parsed.value.ok || !parsed.value.error) return ''
  return t('workspace.body.jsonInvalidAt', {
    line: parsed.value.error.line,
    column: parsed.value.error.column,
  })
})

const formTable = computed<HttpTableKey>(() => 'form')

function onExtract(request: ExtractVariableRequest): void {
  emit('extract', request)
}

const charCount = computed(() => props.body.text.length)
</script>

<template>
  <div class="body-editor" data-testid="ws-body-editor">
    <div class="body-kinds" role="tablist" :aria-label="t('workspace.body.kindLabel')" data-testid="ws-body-mode">
      <button
        v-for="item in kinds"
        :key="item.value"
        type="button"
        role="tab"
        class="body-kind-btn"
        :class="{ 'is-active': body.kind === item.value }"
        :aria-selected="body.kind === item.value"
        :disabled="disabled"
        :data-testid="`ws-body-mode-${item.value}`"
        :data-kind="item.value"
        @click="setKind(item.value)"
      >
        {{ item.label }}
      </button>
    </div>

    <!-- 无正文 -->
    <div v-if="body.kind === 'none'" class="body-none" data-testid="ws-body-empty">
      <p class="muted">{{ t('workspace.body.noneHint') }}</p>
    </div>

    <!-- JSON -->
    <template v-else-if="body.kind === 'json'">
      <div class="body-json-bar">
        <div class="body-json-status">
          <span v-if="emptyJson" class="muted">{{ t('workspace.body.jsonEmptyHint') }}</span>
          <span v-else-if="jsonInvalid" class="body-json-bad">
            <Icon name="warning" :size="12" />
            {{ jsonErrorText }}
          </span>
          <span v-else class="body-json-ok">
            <Icon name="check" :size="12" />
            {{ t('workspace.body.jsonValid') }}
          </span>
        </div>
        <div class="body-json-actions">
          <a-button
            size="small"
            type="text"
            :disabled="disabled || jsonInvalid || emptyJson"
            data-testid="ws-body-json-format"
            @click="formatJson"
          >
            {{ t('workspace.body.formatJson') }}
          </a-button>
          <a-button
            size="small"
            type="text"
            :disabled="disabled || jsonInvalid"
            data-testid="ws-body-json-view-toggle"
            @click="toggleJsonView"
          >
            <Icon :name="jsonView === 'source' ? 'activity' : 'terminal'" :size="12" />
            {{ jsonView === 'source' ? t('workspace.body.viewTree') : t('workspace.body.viewSource') }}
          </a-button>
          <button
            v-if="jsonView === 'source' || jsonInvalid"
            type="button"
            class="ws-ghost-btn is-compact"
            :disabled="disabled"
            :title="t('workspace.body.extractHint')"
            data-testid="ws-body-extract"
            @click="extractSelected"
          >
            {{ t('workspace.body.extractSelected') }}
          </button>
        </div>
      </div>
      <p v-if="noSelectionHint" class="field-hint warn" role="status">
        {{ t('workspace.body.selectHint') }}
      </p>

      <div v-if="jsonInvalid" class="body-json-warning">
        <p>{{ t('workspace.body.jsonInvalidHint') }}</p>
        <pre v-if="parsed.error" class="body-json-raw-error">{{ parsed.error.message }}</pre>
      </div>

      <!-- 源码编辑 -->
      <div
        v-show="jsonView === 'source' || jsonInvalid"
        class="body-source"
        data-testid="ws-body-json-source"
      >
        <a-textarea
          :value="body.text"
          :disabled="disabled"
          :auto-size="{ minRows: 8, maxRows: 22 }"
          :placeholder="t('workspace.body.jsonPlaceholder')"
          spellcheck="false"
          class="ws-code-textarea"
          :aria-label="t('workspace.body.jsonSourceAria')"
          @select="onSourceSelect"
          @update:value="setText(String($event ?? ''))"
        />
      </div>

      <!-- 树编辑 -->
      <div
        v-if="jsonView === 'tree' && !jsonInvalid"
        class="body-json-tree"
        data-testid="ws-body-json-tree"
      >
        <template v-if="!emptyJson && parsed.ok">
          <JsonTreeEditor :value="parsed.value" :disabled="disabled" @update:value="onTreeUpdate" />
        </template>
        <p v-else class="muted">{{ t('workspace.body.jsonTreeEmpty') }}</p>
      </div>
      <p v-if="jsonView === 'tree' && !jsonInvalid" class="field-hint">
        {{ t('workspace.body.jsonTreeHint') }}
      </p>
    </template>

    <!-- Raw -->
    <template v-else-if="body.kind === 'raw'">
      <div class="body-raw-actions">
        <button
          type="button"
          class="ws-ghost-btn is-compact"
          :disabled="disabled"
          :title="t('workspace.body.extractHint')"
          data-testid="ws-body-extract"
          @click="extractSelected"
        >
          {{ t('workspace.body.extractSelected') }}
        </button>
        <span v-if="noSelectionHint" class="field-hint warn" role="status">
          {{ t('workspace.body.selectHint') }}
        </span>
      </div>
      <div class="body-source" data-testid="ws-body-raw-source">
        <a-textarea
          :value="body.text"
          :disabled="disabled"
          :auto-size="{ minRows: 6, maxRows: 20 }"
          :placeholder="t('workspace.body.rawPlaceholder')"
          spellcheck="false"
          class="ws-code-textarea"
          :aria-label="t('workspace.body.rawAria')"
          @select="onSourceSelect"
          @update:value="setText(String($event ?? ''))"
        />
      </div>
      <p class="field-hint">{{ t('workspace.body.rawHint') }}</p>
    </template>

    <!-- URL 编码表单 -->
    <template v-else>
      <KeyValueEditor
        :rows="body.form"
        :table="formTable"
        :disabled="disabled"
        :add-label="t('workspace.body.formAdd')"
        :name-placeholder="t('workspace.body.formNamePlaceholder')"
        :value-placeholder="t('workspace.body.formValuePlaceholder')"
        :test-id-prefix="formTestIdPrefix"
        @update:rows="setForm"
        @extract="onExtract"
      />
      <p class="field-hint">{{ t('workspace.body.formHint') }}</p>
    </template>

    <p v-if="body.kind !== 'none'" class="body-char-count muted">
      {{ t('workspace.body.charCount', { count: charCount }) }}
    </p>
  </div>
</template>

<style scoped>
.body-editor {
  display: flex;
  flex-direction: column;
  gap: 8px;
  min-width: 0;
}
.body-kinds {
  display: inline-flex;
  flex-wrap: wrap;
  gap: 2px;
  padding: 2px;
  border-radius: 9px;
  background: var(--fill);
  align-self: flex-start;
}
.body-kind-btn {
  border: none;
  background: transparent;
  border-radius: 7px;
  padding: 4px 11px;
  font-size: 12px;
  color: var(--text-secondary);
  cursor: pointer;
  font-family: inherit;
  min-height: 26px;
}
.body-kind-btn:hover {
  color: var(--text);
}
.body-kind-btn.is-active {
  background: var(--panel);
  color: var(--text);
  box-shadow: var(--shadow-xs);
  font-weight: 550;
}
.body-kind-btn:disabled {
  opacity: 0.6;
  cursor: not-allowed;
}
.body-none {
  padding: 14px 12px;
  border: 1px dashed var(--border-strong);
  border-radius: var(--radius-md);
  font-size: 12px;
}
.body-none p {
  margin: 0;
}
.body-json-bar {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
}
.body-json-status {
  font-size: 11.5px;
  display: inline-flex;
  align-items: center;
  gap: 4px;
  min-width: 0;
}
.body-json-bad {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  color: var(--err);
}
.body-json-ok {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  color: var(--ok);
}
.body-json-actions {
  display: inline-flex;
  gap: 2px;
  flex-wrap: wrap;
}
.body-json-warning {
  padding: 8px 10px;
  border: 1px solid var(--err);
  border-radius: var(--radius-sm);
  background: var(--err-soft);
  font-size: 12px;
  color: var(--err);
}
.body-json-warning p {
  margin: 0 0 4px;
}
.body-json-raw-error {
  margin: 0;
  font-family: var(--font-mono);
  font-size: 11px;
  white-space: pre-wrap;
  overflow-wrap: anywhere;
  color: var(--err);
}
.body-json-tree {
  max-height: 360px;
  overflow: auto;
  padding: 10px;
  border: 1px solid var(--border);
  border-radius: var(--radius-md);
  background: var(--bg);
}
.body-source :deep(.ant-input) {
  font-family: var(--font-mono);
  font-size: 12px;
  line-height: 1.6;
}
.body-char-count {
  margin: 0;
  font-size: 11px;
  text-align: right;
  font-variant-numeric: tabular-nums;
}
.body-raw-actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 8px;
}
</style>
