<script setup lang="ts">
/**
 * 导入 cURL 弹窗：粘贴 / 编辑原文 → 明确「解析并应用」。
 * - 失败：保留输入、展示字段错误与参数来源；当前草稿不被修改，可继续修正后重试。
 * - 成功：以解析结果替换草稿并停留在 cURL 视图（应用后可查看参数来源与警告）。
 */
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import CurlEditor from './CurlEditor.vue'
import { useWorkspaceStore } from '@/stores/workspace'
import type { CurlEditorState } from '@/types/workspace'

const props = defineProps<{ open: boolean }>()

const emit = defineEmits<{
  'update:open': [value: boolean]
  applied: []
}>()

const { t } = useI18n()
const store = useWorkspaceStore()

const text = ref('')
const params = ref<CurlEditorState['params']>([])
const warnings = ref<CurlEditorState['warnings']>([])
const errors = ref<CurlEditorState['errors']>([])
const parsing = ref(false)
let seq = 0

const state = computed<CurlEditorState>(() => ({
  text: text.value,
  params: params.value,
  warnings: warnings.value,
  errors: errors.value,
  parsing: parsing.value,
  unapplied: text.value.trim() !== '' && errors.value.length === 0 && params.value.length === 0,
}))

const canApply = computed(() => !parsing.value && text.value.trim() !== '')

watch(
  () => props.open,
  (open) => {
    if (open) {
      errors.value = []
      parsing.value = false
    }
  },
)

function close(): void {
  if (parsing.value) return
  emit('update:open', false)
}

function onText(next: string): void {
  if (parsing.value) return
  text.value = next
  // 修改输入后旧解析结果作废，避免把旧参数误认为当前文本的结果。
  if (errors.value.length > 0 || params.value.length > 0 || warnings.value.length > 0) {
    errors.value = []
    params.value = []
    warnings.value = []
  }
}

function onReset(): void {
  if (parsing.value) return
  seq += 1
  text.value = ''
  params.value = []
  warnings.value = []
  errors.value = []
}

async function onApply(): Promise<void> {
  if (!canApply.value) return
  parsing.value = true
  errors.value = []
  const mySeq = ++seq
  try {
    const parsed = await store.parseCurlSource(text.value)
    if (mySeq !== seq) return
    params.value = parsed.params
    warnings.value = parsed.warnings
    if (parsed.errors.length > 0) {
      errors.value = parsed.errors
      parsing.value = false
      return
    }
    errors.value = []
    parsing.value = false
    store.applyImportedCurl(text.value, parsed)
    text.value = ''
    params.value = []
    warnings.value = []
    emit('applied')
    emit('update:open', false)
  } catch (error) {
    if (mySeq !== seq) return
    parsing.value = false
    errors.value = [
      {
        code: 'PARSE_FAILED',
        field: 'curl',
        message: error instanceof Error ? error.message : String(error),
      },
    ]
  }
}

const lastGood = computed(() => {
  const http = store.draft.http
  return `${http.method} ${http.url || '—'}`
})
</script>

<template>
  <a-modal
    :open="open"
    :title="t('workspace.curlDialog.title')"
    width="min(860px, 96vw)"
    wrap-class-name="ws-modal ws-curl-modal"
    :mask-closable="false"
    @cancel="close"
  >
    <div class="ws-curl-dialog" data-testid="ws-curl-dialog">
      <p class="field-hint">{{ t('workspace.curlDialog.intro') }}</p>
      <CurlEditor
        :state="state"
        :disabled="parsing"
        input-test-id="ws-curl-input"
        apply-test-id="ws-curl-apply"
        reset-test-id="ws-curl-reset"
        @update:text="onText"
        @apply="onApply"
        @reset="onReset"
      />
      <div class="ws-curl-dialog-note">
        <p class="field-hint">
          {{ t('workspace.curlDialog.keepDraftHint', { target: lastGood }) }}
        </p>
        <p class="field-hint warn">{{ t('workspace.curlDialog.safetyHint') }}</p>
      </div>
      <p v-if="parsing" class="field-hint">{{ t('workspace.curlDialog.parsing') }}</p>
    </div>
    <template #footer>
      <a-button :disabled="parsing" data-testid="ws-curl-cancel" @click="close">
        {{ t('common.cancel') }}
      </a-button>
      <a-button
        type="primary"
        :loading="parsing"
        :disabled="!canApply"
        data-testid="ws-curl-apply-footer"
        @click="onApply"
      >
        {{ t('workspace.curlDialog.applyAndClose') }}
      </a-button>
    </template>
  </a-modal>
</template>

<style scoped>
.ws-curl-dialog {
  display: flex;
  flex-direction: column;
  gap: 8px;
  min-width: 0;
}
.ws-curl-dialog-note {
  display: flex;
  flex-direction: column;
  gap: 3px;
  padding: 8px 10px;
  border: 1px solid var(--border);
  border-radius: var(--radius-sm);
  background: var(--bg-secondary);
}
.ws-curl-dialog-note .field-hint {
  margin: 0;
}
</style>
