<script setup lang="ts">
/**
 * 「提取为变量」弹窗：名称 / 作用域 / 替换范围 / 实时匹配数。
 * 作用域：请求级（写草稿）、全局、当前环境（通过变量 API 保存）。
 */
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { useWorkspaceStore } from '@/stores/workspace'
import {
  extractLiteralToVariable,
  isValidVariableName,
  type ExtractScope,
  type ExtractTarget,
  type ExtractVariableRequest,
} from '@/types/workspace'

const props = defineProps<{
  open: boolean
  request: ExtractVariableRequest | null
}>()

const emit = defineEmits<{
  'update:open': [value: boolean]
  extracted: [count: number]
}>()

const { t } = useI18n()
const store = useWorkspaceStore()

const name = ref('')
const scope = ref<'request' | 'global' | 'environment'>('request')
const replaceScope = ref<ExtractScope>('field')
const submitting = ref(false)
const submitError = ref('')

watch(
  () => [props.open, props.request] as const,
  ([open, request]) => {
    if (!open || !request) return
    name.value = suggestName(request)
    scope.value = 'request'
    replaceScope.value = request.source === 'url' || request.source === 'body' ? 'field' : 'row'
    submitting.value = false
    submitError.value = ''
  },
  { immediate: true },
)

function suggestName(request: ExtractVariableRequest): string {
  const candidate = (request.suggestedName ?? request.literal ?? '').trim()
  const cleaned = candidate.replace(/[^A-Za-z0-9_.-]/g, '_').replace(/^_+|_+$/g, '')
  if (cleaned && /^[A-Za-z_]/.test(cleaned) && cleaned.length <= 40) return cleaned
  return 'value'
}

const isTextSource = computed(
  () => props.request?.source === 'url' || props.request?.source === 'body',
)

const scopeOptions = computed(() => [
  { value: 'request' as const, label: t('workspace.extract.scopeRequest') },
  { value: 'global' as const, label: t('workspace.extract.scopeGlobal') },
  {
    value: 'environment' as const,
    label: store.currentEnvironment
      ? t('workspace.extract.scopeEnvironmentNamed', { name: store.currentEnvironment.name })
      : t('workspace.extract.scopeEnvironmentMissing'),
    disabled: !store.currentEnvironment,
  },
])

const replaceOptions = computed(() => {
  if (isTextSource.value) {
    return [
      { value: 'field' as const, label: t('workspace.extract.replaceField') },
      { value: 'all' as const, label: t('workspace.extract.replaceAll') },
    ]
  }
  return [
    { value: 'row' as const, label: t('workspace.extract.replaceRow') },
    { value: 'table' as const, label: t('workspace.extract.replaceTable') },
    { value: 'all' as const, label: t('workspace.extract.replaceAll') },
  ]
})

const trimmedName = computed(() => name.value.trim())
/** 不能把 `{{ }}` 直接写进模板插值表达式，否则 Vue 模板编译器会提前截断。 */
const usageHint = computed(() => {
  const placeholder = `{{${trimmedName.value || 'name'}}}`
  return t('workspace.extract.usageHint', { placeholder })
})

const nameError = computed(() => {
  const value = trimmedName.value
  if (!value) return t('workspace.extract.nameRequired')
  if (!isValidVariableName(value)) return t('workspace.extract.nameInvalid')
  if (value.length > 100) return t('workspace.extract.nameTooLong')
  if (scope.value === 'global' && store.globalVariables.some((item) => item.name === value)) {
    return t('workspace.extract.nameTaken')
  }
  if (
    scope.value === 'environment' &&
    store.environmentVariables.some((item) => item.name === value)
  ) {
    return t('workspace.extract.nameTaken')
  }
  return ''
})

/** 请求级同名变量允许覆盖；给出明确提示而不是错误。 */
const overwriteHint = computed(
  () =>
    scope.value === 'request' &&
    trimmedName.value !== '' &&
    store.draft.http.variables.some((item) => item.name === trimmedName.value),
)

function targetFor(): ExtractTarget | null {
  const request = props.request
  if (!request) return null
  return {
    literal: request.literal,
    variableName: trimmedName.value || 'value',
    scope: replaceScope.value,
    table: request.table,
    rowId: request.rowId,
    rowField: request.rowField,
    path: request.path,
  }
}

/** 与 store.extractVariable 完全一致的纯函数试算，用于显示替换位置数。 */
const matchCount = computed(() => {
  const target = targetFor()
  if (!target || !props.request?.literal) return 0
  return extractLiteralToVariable(store.draft, target).count
})

const canSubmit = computed(
  () => !submitting.value && !nameError.value && matchCount.value > 0 && !!props.request,
)

function close(): void {
  if (submitting.value) return
  emit('update:open', false)
}

async function confirm(): Promise<void> {
  if (submitting.value || !props.request) return
  if (!canSubmit.value) {
    if (nameError.value) submitError.value = nameError.value
    else if (matchCount.value === 0) submitError.value = t('workspace.extract.noMatch')
    return
  }
  submitting.value = true
  submitError.value = ''
  try {
    const count = await store.extractVariable(props.request, {
      name: trimmedName.value,
      scope: scope.value,
      replaceScope: replaceScope.value,
      type: 'string',
    })
    if (count > 0) {
      emit('extracted', count)
      emit('update:open', false)
    } else {
      submitError.value = t('workspace.extract.noMatch')
    }
  } catch (error) {
    submitError.value = error instanceof Error ? error.message : String(error)
  } finally {
    submitting.value = false
  }
}

const sourceLabel = computed(() => {
  const request = props.request
  if (!request) return ''
  if (request.source === 'url') return t('workspace.extract.sourceUrl')
  if (request.source === 'body') return t('workspace.extract.sourceBody')
  if (request.source === 'header') return t('workspace.extract.sourceHeader')
  if (request.source === 'cookie') return t('workspace.extract.sourceCookie')
  if (request.source === 'form') return t('workspace.extract.sourceForm')
  return t('workspace.extract.sourceQuery')
})
</script>

<template>
  <a-modal
    :open="open"
    :title="t('workspace.extract.title')"
    width="min(540px, 96vw)"
    wrap-class-name="ws-modal"
    :mask-closable="false"
    @cancel="close"
  >
    <div v-if="request" class="ws-extract" data-testid="ws-extract-dialog">
      <p class="field-hint">{{ t('workspace.extract.intro') }}</p>
      <div class="ws-extract-literal">
        <span class="muted">{{ sourceLabel }}</span>
        <code class="mono ws-extract-value">{{ request.literal }}</code>
      </div>

      <div class="field">
        <label class="field-label" for="ws-extract-name">{{ t('workspace.extract.nameLabel') }}</label>
        <a-input
          id="ws-extract-name"
          v-model:value="name"
          :status="nameError ? 'error' : undefined"
          :placeholder="t('workspace.extract.namePlaceholder')"
          spellcheck="false"
          autocomplete="off"
          data-testid="ws-extract-name"
          @press-enter="confirm"
        />
        <p v-if="nameError" class="field-error" data-testid="ws-extract-name-error">{{ nameError }}</p>
        <p v-else-if="overwriteHint" class="field-hint">
          {{ t('workspace.extract.overwriteHint', { name: trimmedName }) }}
        </p>
        <p v-else class="field-hint">{{ usageHint }}</p>
      </div>

      <div class="field">
        <label class="field-label">{{ t('workspace.extract.scopeLabel') }}</label>
        <div class="ws-extract-options" role="radiogroup" :aria-label="t('workspace.extract.scopeLabel')">
          <button
            v-for="option in scopeOptions"
            :key="option.value"
            type="button"
            role="radio"
            class="body-kind-btn"
            :class="{ 'is-active': scope === option.value }"
            :aria-checked="scope === option.value"
            :disabled="option.disabled || submitting"
            :data-testid="`ws-extract-scope-${option.value}`"
            @click="scope = option.value"
          >
            {{ option.label }}
          </button>
        </div>
        <p class="field-hint">{{ t('workspace.extract.scopeHint') }}</p>
      </div>

      <div class="field">
        <label class="field-label">{{ t('workspace.extract.replaceLabel') }}</label>
        <div class="ws-extract-options" role="radiogroup" :aria-label="t('workspace.extract.replaceLabel')">
          <button
            v-for="option in replaceOptions"
            :key="option.value"
            type="button"
            role="radio"
            class="body-kind-btn"
            :class="{ 'is-active': replaceScope === option.value }"
            :aria-checked="replaceScope === option.value"
            :disabled="submitting"
            :data-testid="`ws-extract-replace-${option.value}`"
            @click="replaceScope = option.value"
          >
            {{ option.label }}
          </button>
        </div>
        <p class="field-hint" data-testid="ws-extract-match-count">
          {{ t('workspace.extract.matchCount', { count: matchCount }) }}
        </p>
        <p v-if="matchCount === 0" class="field-hint warn">{{ t('workspace.extract.noMatchHint') }}</p>
      </div>

      <div v-if="submitError" class="field-error" role="alert">{{ submitError }}</div>
      <p class="field-hint ws-extract-note">{{ t('workspace.extract.note') }}</p>
    </div>
    <template #footer>
      <a-button :disabled="submitting" data-testid="ws-extract-cancel" @click="close">
        {{ t('common.cancel') }}
      </a-button>
      <a-button
        type="primary"
        :loading="submitting"
        :disabled="!canSubmit"
        data-testid="ws-extract-confirm"
        @click="confirm"
      >
        {{ t('workspace.extract.confirm') }}
      </a-button>
    </template>
  </a-modal>
</template>

<style scoped>
.ws-extract {
  display: flex;
  flex-direction: column;
  gap: 10px;
}
.ws-extract-literal {
  display: flex;
  align-items: baseline;
  gap: 8px;
  padding: 8px 10px;
  border: 1px solid var(--border);
  border-radius: var(--radius-sm);
  background: var(--bg-secondary);
  font-size: 11.5px;
  min-width: 0;
}
.ws-extract-value {
  flex: 1 1 auto;
  min-width: 0;
  overflow-wrap: anywhere;
  color: var(--text);
  font-size: 12px;
}
.ws-extract-options {
  display: flex;
  flex-wrap: wrap;
  gap: 2px;
  padding: 2px;
  border-radius: 9px;
  background: var(--fill);
  align-self: flex-start;
}
.ws-extract .field {
  margin: 0;
}
.ws-extract-note {
  margin: 0;
}
</style>
