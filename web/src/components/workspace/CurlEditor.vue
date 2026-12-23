<script setup lang="ts">
/**
 * cURL 原文编辑器（cURL 视图 / 导入弹窗共用）。
 *
 * 纯展示 + 事件：文本、解析状态、错误与参数来源全部来自 `state`；
 * 应用 / 还原由父级触发。失败时保留输入与上次可用草稿，发送按钮由 store 的 curlBlocked 禁用。
 */
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import Icon from '@/components/common/Icon.vue'
import type { CurlEditorState } from '@/types/workspace'

const props = withDefaults(
  defineProps<{
    state: CurlEditorState
    disabled?: boolean
    inputTestId?: string
    applyTestId?: string
    resetTestId?: string
    allowReset?: boolean
  }>(),
  {
    disabled: false,
    inputTestId: 'ws-curl-input',
    applyTestId: 'ws-curl-apply',
    resetTestId: 'ws-curl-reset',
    allowReset: true,
  },
)

const emit = defineEmits<{
  'update:text': [text: string]
  apply: []
  reset: []
}>()

const { t } = useI18n()

const hasErrors = computed(() => props.state.errors.length > 0)
const hasWarnings = computed(() => props.state.warnings.length > 0)
const canApply = computed(() => !props.disabled && !props.state.parsing)

const statusText = computed(() => {
  if (props.state.parsing) return t('workspace.curl.parsing')
  if (hasErrors.value) return t('workspace.curl.failed')
  if (props.state.unapplied) return t('workspace.curl.unapplied')
  if (props.state.params.length > 0 || props.state.text.trim() !== '') return t('workspace.curl.applied')
  return t('workspace.curl.idle')
})

function onInput(value: string): void {
  emit('update:text', value)
}

function kindLabel(kind: string): string {
  if (kind === 'ignored') return t('workspace.curl.kindIgnored')
  if (kind === 'rejected') return t('workspace.curl.kindRejected')
  return t('workspace.curl.kindApplied')
}

function onKeydown(event: KeyboardEvent): void {
  if ((event.ctrlKey || event.metaKey) && event.key === 'Enter') {
    event.preventDefault()
    if (canApply.value) emit('apply')
  }
}
</script>

<template>
  <div class="curl-editor" data-testid="ws-curl-editor">
    <div class="curl-head">
      <span class="curl-status" :class="{ 'is-error': hasErrors, 'is-warn': state.unapplied && !hasErrors }">
        <Icon
          :name="hasErrors ? 'warning' : state.parsing ? 'refresh' : state.unapplied ? 'info' : 'check'"
          :size="12"
          :class="{ 'ws-spin': state.parsing }"
        />
        {{ statusText }}
      </span>
      <span class="muted curl-hint">{{ t('workspace.curl.parseOnlyHint') }}</span>
    </div>

    <textarea
      class="ws-curl-textarea"
      :value="state.text"
      :disabled="disabled"
      :readonly="state.parsing"
      :placeholder="t('workspace.curl.placeholder')"
      spellcheck="false"
      autocomplete="off"
      autocapitalize="off"
      :aria-label="t('workspace.curl.inputAria')"
      :data-testid="inputTestId"
      rows="7"
      @input="onInput(($event.target as HTMLTextAreaElement).value)"
      @keydown="onKeydown"
    />

    <div class="curl-actions">
      <a-button
        size="small"
        type="primary"
        :loading="state.parsing"
        :disabled="!canApply || state.text.trim() === ''"
        :data-testid="applyTestId"
        @click="emit('apply')"
      >
        <Icon v-if="!state.parsing" name="play" :size="11" />
        {{ t('workspace.curl.apply') }}
      </a-button>
      <a-button
        v-if="allowReset && (state.unapplied || hasErrors)"
        size="small"
        :disabled="disabled || state.parsing"
        :data-testid="resetTestId"
        @click="emit('reset')"
      >
        {{ t('workspace.curl.reset') }}
      </a-button>
      <span class="muted curl-kbd-hint">{{ t('workspace.curl.applyShortcut') }}</span>
    </div>

    <div v-if="hasErrors" class="curl-errors" role="alert" data-testid="ws-curl-errors">
      <p class="curl-errors-title">
        <Icon name="warning" :size="13" />
        {{ t('workspace.curl.keepLastGood') }}
      </p>
      <ul class="curl-issue-list">
        <li v-for="(issue, index) in state.errors" :key="`${issue.code}-${index}`">
          <span v-if="issue.field" class="curl-issue-field">{{ issue.field }}</span>
          <span>{{ issue.message }}</span>
          <span v-if="issue.hint" class="muted"> · {{ issue.hint }}</span>
        </li>
      </ul>
    </div>

    <div v-else-if="state.unapplied" class="curl-unapplied" role="status" data-testid="ws-curl-unapplied">
      <Icon name="info" :size="13" />
      {{ t('workspace.curl.unappliedHint') }}
    </div>

    <div v-if="hasWarnings" class="curl-warnings" data-testid="ws-curl-warnings">
      <p class="curl-warnings-title">{{ t('workspace.curl.warningsTitle', { count: state.warnings.length }) }}</p>
      <ul class="curl-issue-list">
        <li v-for="(issue, index) in state.warnings" :key="`${issue.code}-${index}`">
          <span v-if="issue.field" class="curl-issue-field">{{ issue.field }}</span>
          <span>{{ issue.message }}</span>
        </li>
      </ul>
    </div>

    <div v-if="state.params.length > 0" class="curl-params" data-testid="ws-curl-params">
      <p class="curl-params-title">{{ t('workspace.curl.paramsTitle', { count: state.params.length }) }}</p>
      <ul class="curl-param-list">
        <li v-for="(param, index) in state.params" :key="`${param.flag}-${index}`" class="curl-param">
          <code class="curl-flag">{{ param.flag }}</code>
          <span class="curl-param-kind" :class="`is-${param.kind}`">{{ kindLabel(param.kind) }}</span>
          <span class="curl-param-detail muted">{{ param.detail }}</span>
        </li>
      </ul>
    </div>
  </div>
</template>

<style scoped>
.curl-editor {
  display: flex;
  flex-direction: column;
  gap: 8px;
  min-width: 0;
}
.curl-head {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 4px 10px;
}
.curl-status {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  font-size: 11.5px;
  color: var(--ok);
  font-weight: 550;
}
.curl-status.is-error {
  color: var(--err);
}
.curl-status.is-warn {
  color: var(--warn);
}
.curl-hint {
  font-size: 11.5px;
}
.ws-curl-textarea {
  width: 100%;
  min-height: 128px;
  resize: vertical;
  padding: 10px 12px;
  border: 1px solid var(--border-strong);
  border-radius: var(--radius-md);
  background: var(--code-bg);
  color: var(--code-text);
  font-family: var(--font-mono);
  font-size: 12px;
  line-height: 1.6;
  outline: none;
  tab-size: 2;
}
.ws-curl-textarea:focus {
  border-color: var(--accent);
  box-shadow: 0 0 0 3px var(--focus-ring);
}
.ws-curl-textarea:disabled {
  opacity: 0.65;
}
.curl-actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px;
}
.curl-kbd-hint {
  font-size: 11px;
}
.curl-errors,
.curl-unapplied,
.curl-warnings {
  padding: 8px 10px;
  border-radius: var(--radius-sm);
  font-size: 12px;
}
.curl-errors {
  border: 1px solid var(--err);
  background: var(--err-soft);
  color: var(--err);
}
.curl-unapplied {
  display: flex;
  gap: 5px;
  align-items: flex-start;
  border: 1px solid var(--warn);
  background: var(--warn-soft);
  color: var(--warn);
}
.curl-warnings {
  border: 1px solid var(--warn);
  background: var(--warn-soft);
  color: var(--warn);
}
.curl-errors-title,
.curl-warnings-title {
  margin: 0 0 4px;
  display: flex;
  align-items: center;
  gap: 4px;
  font-weight: 550;
}
.curl-issue-list {
  margin: 0;
  padding-left: 16px;
  display: flex;
  flex-direction: column;
  gap: 3px;
  line-height: 1.55;
}
.curl-issue-field {
  font-family: var(--font-mono);
  font-size: 10.5px;
  opacity: 0.8;
  margin-right: 4px;
}
.curl-params {
  padding: 8px 10px;
  border: 1px solid var(--border);
  border-radius: var(--radius-sm);
  background: var(--bg-secondary);
}
.curl-params-title {
  margin: 0 0 4px;
  font-size: 11.5px;
  color: var(--text-secondary);
}
.curl-param-list {
  list-style: none;
  margin: 0;
  padding: 0;
  display: flex;
  flex-direction: column;
  gap: 4px;
  max-height: 150px;
  overflow: auto;
}
.curl-param {
  display: flex;
  flex-wrap: wrap;
  align-items: baseline;
  gap: 6px;
  font-size: 11.5px;
}
.curl-flag {
  font-family: var(--font-mono);
  font-size: 11px;
  color: var(--text);
}
.curl-param-kind {
  font-size: 10px;
  padding: 0 5px;
  border-radius: 999px;
  line-height: 16px;
  background: var(--ok-soft);
  color: var(--ok);
  flex: none;
}
.curl-param-kind.is-ignored {
  background: var(--warn-soft);
  color: var(--warn);
}
.curl-param-kind.is-rejected {
  background: var(--err-soft);
  color: var(--err);
}
.curl-param-detail {
  min-width: 0;
  overflow-wrap: anywhere;
}
</style>
