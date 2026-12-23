<script setup lang="ts">
/**
 * 保存 / 另存为 / 历史另存为接口弹窗。
 * 名称非空且 ≤200；分组可选（未分组 / 已有分组）。
 * 版本冲突时交给 ApiWorkspace 的冲突弹窗（刷新 / 另存为）；本弹窗关闭、不覆盖。
 */
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { useWorkspaceStore } from '@/stores/workspace'
import { isVersionConflict } from '@/types/workspace'

export type SaveRequestMode = 'create' | 'update' | 'history'

const props = withDefaults(
  defineProps<{
    open: boolean
    mode?: SaveRequestMode
    historyId?: string | null
    initialName?: string
    initialNotes?: string
    initialCollectionId?: string | null
  }>(),
  {
    mode: 'create',
    historyId: null,
    initialName: undefined,
    initialNotes: undefined,
    initialCollectionId: undefined,
  },
)

const emit = defineEmits<{
  'update:open': [value: boolean]
  saved: []
  conflict: []
}>()

const { t } = useI18n()
const store = useWorkspaceStore()

const name = ref('')
const notes = ref('')
const collectionId = ref('')
const error = ref('')
const submitting = ref(false)

const title = computed(() => {
  if (props.mode === 'update') return t('workspace.save.titleUpdate')
  if (props.mode === 'history') return t('workspace.save.titleHistory')
  return t('workspace.save.titleCreate')
})

const collectionOptions = computed(() => [
  { value: '', label: t('workspace.saved.ungrouped') },
  ...store.collections.map((item) => ({ value: item.id, label: item.name })),
])

watch(
  () => props.open,
  (open) => {
    if (!open) return
    error.value = ''
    submitting.value = false
    if (props.mode === 'update' && store.currentSaved) {
      name.value = props.initialName ?? store.currentSaved.name
      notes.value = props.initialNotes ?? store.currentSaved.notes
      collectionId.value =
        props.initialCollectionId !== undefined
          ? props.initialCollectionId ?? ''
          : store.currentSaved.collectionId ?? ''
    } else {
      name.value = props.initialName ?? ''
      notes.value = props.initialNotes ?? ''
      collectionId.value = props.initialCollectionId ?? ''
    }
  },
  { immediate: true },
)

const nameError = computed(() => {
  const value = name.value.trim()
  if (!value) return t('workspace.save.nameRequired')
  if ([...value].length > 200) return t('workspace.save.nameTooLong')
  return ''
})

const canSubmit = computed(() => !submitting.value && !nameError.value)

function close(): void {
  if (submitting.value) return
  emit('update:open', false)
}

async function submit(): Promise<void> {
  if (submitting.value) return
  if (nameError.value) {
    error.value = nameError.value
    return
  }
  submitting.value = true
  error.value = ''
  const payload = {
    name: name.value.trim(),
    notes: notes.value,
    collectionId: collectionId.value || null,
  }
  try {
    if (props.mode === 'update' && store.currentSaved) {
      await store.saveCurrent(payload)
    } else if (props.mode === 'history') {
      if (!props.historyId) throw new Error('NO_HISTORY')
      await store.saveHistoryAsNew(props.historyId, payload)
    } else {
      await store.createSaved(payload)
    }
    emit('saved')
    emit('update:open', false)
  } catch (err) {
    if (isVersionConflict(err)) {
      emit('conflict')
      emit('update:open', false)
      return
    }
    error.value = err instanceof Error ? err.message : String(err)
  } finally {
    submitting.value = false
  }
}
</script>

<template>
  <a-modal
    :open="open"
    :title="title"
    width="min(520px, 96vw)"
    wrap-class-name="ws-modal"
    :mask-closable="false"
    @cancel="close"
  >
    <div class="ws-save-dialog" data-testid="ws-save-dialog">
      <div class="field">
        <label class="field-label" for="ws-save-name">{{ t('workspace.save.name') }}</label>
        <a-input
          id="ws-save-name"
          v-model:value="name"
          :status="nameError ? 'error' : undefined"
          :placeholder="t('workspace.save.namePlaceholder')"
          :maxlength="220"
          data-testid="ws-save-name"
          @press-enter="submit"
        />
        <p v-if="nameError" class="field-error">{{ nameError }}</p>
      </div>
      <div class="field">
        <label class="field-label" for="ws-save-collection">{{ t('workspace.save.collection') }}</label>
        <a-select
          id="ws-save-collection"
          v-model:value="collectionId"
          :options="collectionOptions"
          style="width: 100%"
          data-testid="ws-save-collection"
        />
      </div>
      <div class="field">
        <label class="field-label" for="ws-save-notes">{{ t('workspace.save.notes') }}</label>
        <a-textarea
          id="ws-save-notes"
          v-model:value="notes"
          :auto-size="{ minRows: 2, maxRows: 6 }"
          :placeholder="t('workspace.save.notesPlaceholder')"
          data-testid="ws-save-notes"
        />
      </div>
      <p class="field-hint">{{ t('workspace.save.templateHint') }}</p>
      <div v-if="error" class="field-error" role="alert" data-testid="ws-save-error">{{ error }}</div>
    </div>
    <template #footer>
      <a-button :disabled="submitting" data-testid="ws-save-cancel" @click="close">
        {{ t('common.cancel') }}
      </a-button>
      <a-button
        type="primary"
        :loading="submitting"
        :disabled="!canSubmit"
        data-testid="ws-saved-save"
        @click="submit"
      >
        {{ t('workspace.save.confirm') }}
      </a-button>
    </template>
  </a-modal>
</template>

<style scoped>
.ws-save-dialog {
  display: flex;
  flex-direction: column;
  gap: 10px;
}
.ws-save-dialog .field {
  margin: 0;
}
</style>
