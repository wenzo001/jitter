<script setup lang="ts">
/**
 * 可编辑键值行表格：Query / Headers / Cookies / Form 共用。
 *
 * - 行操作：新增、删除、复制整行、启停、复制名称 / 值 / 整行、提取变量。
 * - 批量粘贴：按表类型识别 `name: value`（Headers）或 `name=value`（Query/Cookie/Form），保留原文 raw。
 * - 查找替换：对当前表所有行的名称与值替换（不破坏已有 {{变量}} 表达式），显示匹配数。
 * - 纯受控：只通过 `update:rows` 向外提交整份新行数组。
 */
import { computed, onBeforeUnmount, ref } from 'vue'
import { useI18n } from 'vue-i18n'
import Icon from '@/components/common/Icon.vue'
import {
  createKeyValueRow,
  replacePlainLiteralInText,
  type ExtractVariableRequest,
  type HttpTableKey,
  type KeyValueRow,
} from '@/types/workspace'
import { copyTextToClipboard } from './copy'

const props = withDefaults(
  defineProps<{
    rows: KeyValueRow[]
    table?: HttpTableKey
    disabled?: boolean
    allowExtract?: boolean
    addLabel?: string
    namePlaceholder?: string
    valuePlaceholder?: string
    testIdPrefix?: string
  }>(),
  {
    table: 'query',
    disabled: false,
    allowExtract: true,
    testIdPrefix: 'ws-row',
  },
)

const emit = defineEmits<{
  'update:rows': [rows: KeyValueRow[]]
  extract: [request: ExtractVariableRequest]
}>()

const { t } = useI18n()

const expandedRowId = ref<string | null>(null)
const showBulk = ref(false)
const bulkText = ref('')
const showFind = ref(false)
const findText = ref('')
const replaceText = ref('')
const flash = ref('')
let flashTimer: ReturnType<typeof setTimeout> | null = null

onBeforeUnmount(() => {
  if (flashTimer !== null) clearTimeout(flashTimer)
})

const isHeader = computed(() => props.table === 'headers')

const sectionLabel = computed(() => {
  switch (props.table) {
    case 'headers':
      return t('workspace.kv.sectionHeaders')
    case 'cookies':
      return t('workspace.kv.sectionCookies')
    case 'form':
      return t('workspace.kv.sectionForm')
    default:
      return t('workspace.kv.sectionQuery')
  }
})

/** 当前表内 find 文本的匹配数（名称 + 值）。 */
const matchCount = computed(() => {
  const needle = findText.value
  if (!needle) return 0
  let total = 0
  for (const row of props.rows) {
    // 与「全部替换」保持同一口径：已有 {{变量}} 表达式内部不计入 / 不替换。
    total += replacePlainLiteralInText(row.name, needle, '', { all: true }).count
    total += replacePlainLiteralInText(row.value, needle, '', { all: true }).count
  }
  return total
})

function flashMessage(message: string): void {
  flash.value = message
  if (flashTimer !== null) clearTimeout(flashTimer)
  flashTimer = setTimeout(() => {
    flash.value = ''
    flashTimer = null
  }, 1800)
}

function commit(next: KeyValueRow[]): void {
  emit('update:rows', next)
}

function patchRow(id: string, field: 'name' | 'value', value: string): void {
  commit(
    props.rows.map((row) =>
      row.id === id ? { ...row, [field]: value, raw: null } : row,
    ),
  )
}

function toggleRow(id: string, event: Event): void {
  const checked = (event.target as HTMLInputElement).checked
  commit(props.rows.map((row) => (row.id === id ? { ...row, enabled: checked } : row)))
}

function addRow(): void {
  if (props.disabled) return
  commit([...props.rows, createKeyValueRow()])
}

function duplicateRow(row: KeyValueRow): void {
  if (props.disabled) return
  const index = props.rows.findIndex((item) => item.id === row.id)
  const copy = createKeyValueRow({
    name: row.name,
    value: row.value,
    enabled: row.enabled,
    raw: row.raw,
    hasEquals: row.hasEquals ?? null,
    source: row.source ?? null,
  })
  const next = [...props.rows]
  next.splice(index + 1, 0, copy)
  commit(next)
  expandedRowId.value = null
}

function deleteRow(row: KeyValueRow): void {
  if (props.disabled) return
  commit(props.rows.filter((item) => item.id !== row.id))
  if (expandedRowId.value === row.id) expandedRowId.value = null
}

async function copyValue(kind: 'name' | 'value' | 'row', row: KeyValueRow): Promise<void> {
  const text =
    kind === 'name'
      ? row.name
      : kind === 'value'
        ? row.value
        : isHeader.value
          ? `${row.name}: ${row.value}`
          : `${row.name}=${row.value}`
  const ok = await copyTextToClipboard(text)
  if (!ok) {
    flashMessage(t('workspace.kv.copyFailed'))
    return
  }
  flashMessage(
    kind === 'name'
      ? t('workspace.kv.copiedName')
      : kind === 'value'
        ? t('workspace.kv.copiedValue')
        : t('workspace.kv.copiedRow'),
  )
  expandedRowId.value = null
}

function emitExtract(row: KeyValueRow): void {
  const literal = row.value !== '' ? row.value : row.name
  if (!literal) {
    flashMessage(t('workspace.kv.nothingToExtract'))
    return
  }
  emit('extract', {
    literal,
    source:
      props.table === 'headers'
        ? 'header'
        : props.table === 'cookies'
          ? 'cookie'
          : props.table === 'form'
            ? 'form'
            : 'query',
    table: props.table,
    rowId: row.id,
    rowField: row.value !== '' ? 'value' : 'name',
  })
}

function toggleMore(row: KeyValueRow): void {
  expandedRowId.value = expandedRowId.value === row.id ? null : row.id
}

/** 批量粘贴解析。 */
function parseBulk(text: string): KeyValueRow[] {
  const out: KeyValueRow[] = []
  for (const rawLine of text.split(/\r?\n/)) {
    const line = rawLine.trim()
    if (!line) continue
    if (isHeader.value) {
      const index = line.indexOf(':')
      if (index === -1) {
        out.push(createKeyValueRow({ name: line, value: '', raw: rawLine, source: 'paste' }))
      } else {
        out.push(
          createKeyValueRow({
            name: line.slice(0, index).trim(),
            value: line.slice(index + 1).trim(),
            raw: rawLine,
            source: 'paste',
          }),
        )
      }
    } else {
      const index = line.indexOf('=')
      if (index === -1) {
        out.push(
          createKeyValueRow({
            name: line,
            value: '',
            hasEquals: false,
            raw: rawLine,
            source: 'paste',
          }),
        )
      } else {
        out.push(
          createKeyValueRow({
            name: line.slice(0, index).trim(),
            value: line.slice(index + 1).trim(),
            hasEquals: true,
            raw: rawLine,
            source: 'paste',
          }),
        )
      }
    }
  }
  return out
}

const bulkPreviewCount = computed(() => parseBulk(bulkText.value).length)

function applyBulk(): void {
  if (props.disabled) return
  const parsed = parseBulk(bulkText.value)
  if (parsed.length === 0) return
  commit([...props.rows, ...parsed])
  bulkText.value = ''
  showBulk.value = false
  flashMessage(t('workspace.kv.bulkAdded', { count: parsed.length }))
}

/** 查找替换（全部替换）：跳过已有 {{变量}} 表达式，并清空行 raw。 */
function replaceAll(): void {
  if (props.disabled) return
  const needle = findText.value
  if (!needle) return
  let changed = 0
  const next = props.rows.map((row) => {
    const nameResult = replacePlainLiteralInText(row.name, needle, replaceText.value)
    const valueResult = replacePlainLiteralInText(row.value, needle, replaceText.value)
    changed += nameResult.count + valueResult.count
    if (nameResult.count + valueResult.count === 0) return row
    return {
      ...row,
      name: nameResult.text,
      value: valueResult.text,
      raw: null,
    }
  })
  if (changed > 0) commit(next)
  flashMessage(t('workspace.kv.replaced', { count: changed }))
}

function handleFindKeydown(event: KeyboardEvent): void {
  if (event.key === 'Enter') {
    event.preventDefault()
    replaceAll()
  }
}

const rowLabel = computed(() => sectionLabel.value)
</script>

<template>
  <div class="kv-editor" :data-section="table" :data-testid="`${testIdPrefix}-table`">
    <div class="kv-toolbar">
      <button
        type="button"
        class="ws-ghost-btn"
        :disabled="disabled"
        :data-testid="`${testIdPrefix}-add`"
        :data-section="table"
        @click="addRow"
      >
        <Icon name="plus" :size="13" />
        {{ addLabel || t('workspace.kv.add') }}
      </button>
      <button
        type="button"
        class="ws-ghost-btn"
        :class="{ 'is-active': showBulk }"
        :disabled="disabled"
        data-testid="ws-kv-bulk-toggle"
        :aria-expanded="showBulk"
        @click="showBulk = !showBulk"
      >
        <Icon name="upload" :size="12" />
        {{ t('workspace.kv.bulkPaste') }}
      </button>
      <button
        type="button"
        class="ws-ghost-btn"
        :class="{ 'is-active': showFind }"
        :disabled="disabled"
        data-testid="ws-kv-find-toggle"
        :aria-expanded="showFind"
        @click="showFind = !showFind"
      >
        <Icon name="search" :size="12" />
        {{ t('workspace.kv.findReplace') }}
      </button>
      <span v-if="flash" class="kv-flash" role="status">{{ flash }}</span>
    </div>

    <!-- 批量粘贴 -->
    <div v-if="showBulk" class="kv-panel" data-testid="ws-kv-bulk-panel">
      <label class="kv-panel-label" for="kv-bulk-textarea">{{ t('workspace.kv.bulkLabel') }}</label>
      <a-textarea
        id="kv-bulk-textarea"
        v-model:value="bulkText"
        :auto-size="{ minRows: 3, maxRows: 8 }"
        :placeholder="t('workspace.kv.bulkPlaceholder')"
        :disabled="disabled"
        data-testid="ws-kv-bulk-input"
        spellcheck="false"
      />
      <div class="kv-panel-foot">
        <span class="muted">{{ t('workspace.kv.bulkCount', { count: bulkPreviewCount }) }}</span>
        <span class="kv-panel-actions">
          <a-button size="small" :disabled="disabled || bulkPreviewCount === 0" data-testid="ws-kv-bulk-apply" @click="applyBulk">
            {{ t('workspace.kv.bulkAppend') }}
          </a-button>
          <a-button size="small" type="text" @click="showBulk = false">{{ t('common.cancel') }}</a-button>
        </span>
      </div>
    </div>

    <!-- 查找替换 -->
    <div v-if="showFind" class="kv-panel" data-testid="ws-kv-find-panel">
      <div class="kv-find-row">
        <a-input
          v-model:value="findText"
          size="small"
          :placeholder="t('workspace.kv.findPlaceholder')"
          :disabled="disabled"
          data-testid="ws-kv-find"
          @press-enter="replaceAll"
        />
        <a-input
          v-model:value="replaceText"
          size="small"
          :placeholder="t('workspace.kv.replacePlaceholder')"
          :disabled="disabled"
          data-testid="ws-kv-replace"
          @press-enter="replaceAll"
        />
        <a-button
          size="small"
          :disabled="disabled || matchCount === 0"
          data-testid="ws-kv-replace-all"
          @click="replaceAll"
        >
          {{ t('workspace.kv.replaceAll') }}
        </a-button>
      </div>
      <p class="kv-panel-foot muted" data-testid="ws-kv-match-count">
        {{ t('workspace.kv.matchCount', { count: matchCount }) }}
      </p>
    </div>

    <!-- 行列表 -->
    <div v-if="rows.length > 0" class="kv-rows" role="table" :aria-label="rowLabel">
      <div class="kv-row kv-row-head" role="row">
        <span class="kv-col-enabled" role="columnheader">{{ t('workspace.kv.enabled') }}</span>
        <span class="kv-col-name" role="columnheader">{{ t('workspace.kv.name') }}</span>
        <span class="kv-col-value" role="columnheader">{{ t('workspace.kv.value') }}</span>
        <span class="kv-col-actions" role="columnheader">{{ t('workspace.kv.actions') }}</span>
      </div>
      <template v-for="(row, index) in rows" :key="row.id">
        <div
          class="kv-row"
          :class="{ 'is-disabled-row': !row.enabled, 'is-expanded': expandedRowId === row.id }"
          role="row"
          :data-row-id="row.id"
          :data-testid="`${testIdPrefix}-item`"
        >
          <span class="kv-col-enabled">
            <input
              type="checkbox"
              class="ws-check"
              :checked="row.enabled"
              :disabled="disabled"
              :aria-label="t('workspace.kv.toggleRow', { index: index + 1 })"
              :data-testid="`${testIdPrefix}-enabled`"
              :data-id="row.id"
              @change="toggleRow(row.id, $event)"
            />
          </span>
          <span class="kv-col-name">
            <input
              class="ws-inline-input"
              :value="row.name"
              :disabled="disabled"
              :placeholder="namePlaceholder || t('workspace.kv.namePlaceholder')"
              :aria-label="t('workspace.kv.nameAria', { index: index + 1 })"
              spellcheck="false"
              autocomplete="off"
              :data-testid="`${testIdPrefix}-name`"
              :data-id="row.id"
              @input="patchRow(row.id, 'name', ($event.target as HTMLInputElement).value)"
            />
          </span>
          <span class="kv-col-value">
            <input
              class="ws-inline-input is-mono"
              :value="row.value"
              :disabled="disabled"
              :placeholder="valuePlaceholder || t('workspace.kv.valuePlaceholder')"
              :aria-label="t('workspace.kv.valueAria', { index: index + 1 })"
              spellcheck="false"
              autocomplete="off"
              :data-testid="`${testIdPrefix}-value`"
              :data-id="row.id"
              @input="patchRow(row.id, 'value', ($event.target as HTMLInputElement).value)"
            />
          </span>
          <span class="kv-col-actions">
            <button
              v-if="allowExtract"
              type="button"
              class="ws-ghost-btn is-compact kv-extract-btn"
              :disabled="disabled || (!row.name && !row.value)"
              :title="t('workspace.kv.extractTitle')"
              :data-testid="`${testIdPrefix}-extract`"
              :data-id="row.id"
              @click="emitExtract(row)"
            >
              <span aria-hidden="true" v-text="'{{ }}'" />
            </button>
            <button
              type="button"
              class="ws-icon-btn"
              :aria-expanded="expandedRowId === row.id"
              :aria-label="t('workspace.kv.moreActions')"
              :title="t('workspace.kv.moreActions')"
              :data-testid="`${testIdPrefix}-more`"
              :data-id="row.id"
              @click="toggleMore(row)"
            >
              <Icon name="ellipsis" :size="14" />
            </button>
          </span>
        </div>
        <div v-if="expandedRowId === row.id" class="kv-row-extra" :data-row-id="row.id">
          <button
            type="button"
            class="ws-ghost-btn is-compact"
            :disabled="disabled || !row.name"
            :data-testid="`${testIdPrefix}-copy-name`"
            :data-id="row.id"
            @click="copyValue('name', row)"
          >
            {{ t('workspace.kv.copyName') }}
          </button>
          <button
            type="button"
            class="ws-ghost-btn is-compact"
            :disabled="disabled || !row.value"
            :data-testid="`${testIdPrefix}-copy-value`"
            :data-id="row.id"
            @click="copyValue('value', row)"
          >
            {{ t('workspace.kv.copyValue') }}
          </button>
          <button
            type="button"
            class="ws-ghost-btn is-compact"
            :disabled="disabled || (!row.name && !row.value)"
            :data-testid="`${testIdPrefix}-copy-row`"
            :data-id="row.id"
            @click="copyValue('row', row)"
          >
            {{ t('workspace.kv.copyRow') }}
          </button>
          <button
            type="button"
            class="ws-ghost-btn is-compact"
            :disabled="disabled"
            :data-testid="`${testIdPrefix}-duplicate`"
            :data-id="row.id"
            @click="duplicateRow(row)"
          >
            <Icon name="copy" :size="12" />
            {{ t('workspace.kv.duplicate') }}
          </button>
          <button
            type="button"
            class="ws-ghost-btn is-compact is-danger"
            :disabled="disabled"
            :data-testid="`${testIdPrefix}-delete`"
            :data-id="row.id"
            @click="deleteRow(row)"
          >
            <Icon name="trash" :size="12" />
            {{ t('common.delete') }}
          </button>
        </div>
      </template>
    </div>
    <div v-else class="kv-empty" data-testid="ws-kv-empty">
      <p class="muted">{{ t('workspace.kv.empty') }}</p>
      <button type="button" class="ws-ghost-btn" :disabled="disabled" @click="addRow">
        <Icon name="plus" :size="13" />
        {{ addLabel || t('workspace.kv.addFirst') }}
      </button>
    </div>
  </div>
</template>

<style scoped>
.kv-editor {
  display: flex;
  flex-direction: column;
  gap: 8px;
  min-width: 0;
}
.kv-toolbar {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 4px;
  min-height: 28px;
}
.kv-flash {
  font-size: 11.5px;
  color: var(--ok);
  margin-left: 4px;
}
.kv-panel {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 10px;
  border: 1px solid var(--border);
  border-radius: var(--radius-md);
  background: var(--bg-secondary);
}
.kv-panel-label {
  font-size: 11.5px;
  color: var(--text-secondary);
}
.kv-panel-foot {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  margin: 0;
  font-size: 11.5px;
}
.kv-panel-actions {
  display: inline-flex;
  gap: 6px;
}
.kv-find-row {
  display: grid;
  grid-template-columns: minmax(0, 1fr) minmax(0, 1fr) auto;
  gap: 6px;
  align-items: center;
}
.kv-rows {
  display: flex;
  flex-direction: column;
  border: 1px solid var(--border);
  border-radius: var(--radius-md);
  overflow: hidden;
  background: var(--panel);
}
.kv-row {
  display: grid;
  grid-template-columns: 34px minmax(110px, 0.8fr) minmax(140px, 1.4fr) 72px;
  align-items: center;
  gap: 6px;
  padding: 4px 8px;
  border-bottom: 1px solid var(--border);
  min-width: 0;
}
.kv-row:last-of-type {
  border-bottom: none;
}
.kv-row-head {
  background: var(--bg-secondary);
  font-size: 11px;
  color: var(--text-tertiary);
  text-transform: uppercase;
  letter-spacing: 0.04em;
  padding: 4px 8px;
  min-height: 26px;
}
.kv-row.is-disabled-row .kv-col-name,
.kv-row.is-disabled-row .kv-col-value {
  opacity: 0.55;
}
.kv-row.is-disabled-row .ws-inline-input {
  text-decoration: line-through;
}
.kv-col-enabled {
  display: flex;
  align-items: center;
  justify-content: center;
}
.kv-col-name,
.kv-col-value {
  min-width: 0;
  display: flex;
}
.kv-col-actions {
  display: flex;
  align-items: center;
  justify-content: flex-end;
  gap: 2px;
}
.kv-extract-btn {
  font-family: var(--font-mono);
  font-size: 10px;
  padding: 0 5px;
  height: 24px;
  color: var(--text-secondary);
}
.kv-row-extra {
  display: flex;
  flex-wrap: wrap;
  gap: 4px;
  padding: 6px 8px 8px 44px;
  background: var(--bg-secondary);
  border-bottom: 1px solid var(--border);
}
.kv-empty {
  display: flex;
  flex-direction: column;
  align-items: flex-start;
  gap: 6px;
  padding: 10px 12px;
  border: 1px dashed var(--border-strong);
  border-radius: var(--radius-md);
  font-size: 12px;
}
.kv-empty p {
  margin: 0;
}
@media (max-width: 640px) {
  .kv-row {
    grid-template-columns: 28px minmax(0, 1fr) 60px;
    grid-template-areas:
      'enabled name actions'
      'enabled value actions';
    row-gap: 4px;
  }
  .kv-row-head {
    display: none;
  }
  .kv-col-enabled {
    grid-area: enabled;
  }
  .kv-col-name {
    grid-area: name;
  }
  .kv-col-value {
    grid-area: value;
  }
  .kv-col-actions {
    grid-area: actions;
    flex-direction: column;
  }
  .kv-row-extra {
    padding-left: 8px;
  }
  .kv-find-row {
    grid-template-columns: 1fr;
  }
}
</style>
