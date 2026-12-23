<script setup lang="ts">
/**
 * 左栏 · 接口库：分组筛选 / 新建 / 改名 / 排序 / 删除；接口打开、改名备注、移动、复制、删除。
 * 打开接口经 store.requestOpenSaved（有未保存修改时由 ApiWorkspace 守卫确认）。
 * 保存模板保留禁用行、请求级变量与环境引用；删除接口后历史仍可恢复。
 */
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import Icon from '@/components/common/Icon.vue'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import { useWorkspaceStore } from '@/stores/workspace'
import { isVersionConflict, type Collection, type SavedRequestSummary } from '@/types/workspace'

const emit = defineEmits<{ opened: [] }>()

const { t } = useI18n()
const store = useWorkspaceStore()

const managerOpen = ref(false)
const newGroupName = ref('')
const managerError = ref('')
const managerBusy = ref(false)
const renamingId = ref<string | null>(null)
const renameText = ref('')
const pendingGroupDelete = ref<Collection | null>(null)

const editOpen = ref(false)
const editing = ref<SavedRequestSummary | null>(null)
const editName = ref('')
const editNotes = ref('')
const editCollection = ref('')
const editError = ref('')
const editBusy = ref(false)

const deleteOpen = ref(false)
const deleteTarget = ref<SavedRequestSummary | null>(null)
const deleteBusy = ref(false)

const filter = computed(() => store.savedFilter.collectionId)

const totalCount = computed(() =>
  store.collections.reduce((sum, item) => sum + item.requestCount, 0),
)

const ungroupedCount = computed(() => {
  if (filter.value !== null) return null
  return store.savedRequests.filter((item) => item.collectionId === null).length
})

const collectionOptions = computed(() => [
  { value: '', label: t('workspace.saved.ungrouped') },
  ...store.collections.map((item) => ({ value: item.id, label: item.name })),
])

function selectCollection(id: string | null): void {
  void store.setSavedCollection(id)
}

function openManager(): void {
  managerError.value = ''
  newGroupName.value = ''
  renamingId.value = null
  managerOpen.value = true
}

async function createGroup(): Promise<void> {
  if (managerBusy.value) return
  const name = newGroupName.value.trim()
  if (!name) {
    managerError.value = t('workspace.collections.nameRequired')
    return
  }
  if ([...name].length > 200) {
    managerError.value = t('workspace.collections.nameTooLong')
    return
  }
  if (store.collections.some((item) => item.name === name)) {
    managerError.value = t('workspace.collections.nameTaken')
    return
  }
  managerBusy.value = true
  managerError.value = ''
  try {
    await store.createCollection(name)
    newGroupName.value = ''
  } catch (error) {
    managerError.value = error instanceof Error ? error.message : String(error)
  } finally {
    managerBusy.value = false
  }
}

function startRename(group: Collection): void {
  renamingId.value = group.id
  renameText.value = group.name
  managerError.value = ''
}

function cancelRename(): void {
  renamingId.value = null
  renameText.value = ''
}

async function confirmRename(group: Collection): Promise<void> {
  const name = renameText.value.trim()
  if (!name) {
    managerError.value = t('workspace.collections.nameRequired')
    return
  }
  if (store.collections.some((item) => item.id !== group.id && item.name === name)) {
    managerError.value = t('workspace.collections.nameTaken')
    return
  }
  managerBusy.value = true
  managerError.value = ''
  try {
    await store.renameCollection(group.id, name)
    renamingId.value = null
    renameText.value = ''
  } catch (error) {
    managerError.value = error instanceof Error ? error.message : String(error)
  } finally {
    managerBusy.value = false
  }
}

async function moveGroup(group: Collection, direction: -1 | 1): Promise<void> {
  if (managerBusy.value) return
  managerBusy.value = true
  managerError.value = ''
  try {
    await store.moveCollection(group.id, direction)
  } catch (error) {
    managerError.value = error instanceof Error ? error.message : String(error)
  } finally {
    managerBusy.value = false
  }
}

function requestDeleteGroup(group: Collection): void {
  pendingGroupDelete.value = group
}

async function confirmDeleteGroup(): Promise<void> {
  const group = pendingGroupDelete.value
  if (!group) return
  managerBusy.value = true
  managerError.value = ''
  try {
    const moved = await store.deleteCollection(group.id)
    pendingGroupDelete.value = null
    store.setNotice('success', 'workspace.collections.deleted', { name: group.name, count: moved })
  } catch (error) {
    managerError.value = error instanceof Error ? error.message : String(error)
    pendingGroupDelete.value = null
  } finally {
    managerBusy.value = false
  }
}

function openItem(item: SavedRequestSummary): void {
  emit('opened')
  void store.requestOpenSaved(item.id)
}

function onItemKeydown(item: SavedRequestSummary, event: KeyboardEvent): void {
  // 只有焦点在行本身时才打开；行内按钮的 Enter / Space 不能冒泡成「打开接口」/ dirty 守卫。
  if (event.target !== event.currentTarget) return
  if (event.key === 'Enter' || event.key === ' ') {
    event.preventDefault()
    openItem(item)
  }
}

function openEdit(item: SavedRequestSummary, event: Event): void {
  event.stopPropagation()
  editing.value = item
  editName.value = item.name
  editNotes.value = item.notes
  editCollection.value = item.collectionId ?? ''
  editError.value = ''
  editOpen.value = true
}

const editNameError = computed(() => {
  const value = editName.value.trim()
  if (!value) return t('workspace.save.nameRequired')
  if ([...value].length > 200) return t('workspace.save.nameTooLong')
  return ''
})

async function saveEdit(): Promise<void> {
  const item = editing.value
  if (!item || editBusy.value) return
  if (editNameError.value) {
    editError.value = editNameError.value
    return
  }
  editBusy.value = true
  editError.value = ''
  try {
    await store.updateSavedMeta(item.id, {
      name: editName.value.trim(),
      notes: editNotes.value,
      collectionId: editCollection.value || null,
    })
    store.setNotice('success', 'workspace.savedMetaUpdated', { name: editName.value.trim() })
    editOpen.value = false
  } catch (error) {
    if (isVersionConflict(error)) {
      editOpen.value = false
      return
    }
    editError.value = error instanceof Error ? error.message : String(error)
  } finally {
    editBusy.value = false
  }
}

function copyNameOf(name: string): string {
  const suffix = ` ${t('workspace.save.copySuffix')}`
  const chars = [...name.trim()]
  const room = Math.max(1, 200 - [...suffix].length)
  return `${chars.slice(0, room).join('')}${suffix}`
}

async function duplicate(item: SavedRequestSummary, event: Event): Promise<void> {
  event.stopPropagation()
  try {
    const created = await store.duplicateSaved(item.id, copyNameOf(item.name))
    store.setNotice('success', 'workspace.savedDuplicated', { name: created.name })
  } catch (error) {
    store.setNoticeError(error)
  }
}

function requestDeleteItem(item: SavedRequestSummary, event: Event): void {
  event.stopPropagation()
  deleteTarget.value = item
  deleteOpen.value = true
}

async function confirmDeleteItem(): Promise<void> {
  const item = deleteTarget.value
  if (!item) return
  deleteBusy.value = true
  try {
    await store.deleteSaved(item.id)
    deleteOpen.value = false
    deleteTarget.value = null
  } catch (error) {
    store.setNoticeError(error)
  } finally {
    deleteBusy.value = false
  }
}

watch(
  () => store.savedFilter.q,
  () => {
    if (filter.value) {
      // 搜索与分组筛选同时生效；由 store 统一加载。
    }
  },
)
</script>

<template>
  <div class="ws-saved-panel" data-testid="ws-saved-panel">
    <!-- 分组筛选 -->
    <div class="ws-collection-bar">
      <button
        type="button"
        class="ws-collection-chip"
        :class="{ 'is-active': filter === null }"
        data-testid="ws-collection-all"
        @click="selectCollection(null)"
      >
        {{ t('workspace.saved.all') }}
        <span class="ws-collection-count">{{ totalCount }}</span>
      </button>
      <button
        type="button"
        class="ws-collection-chip"
        :class="{ 'is-active': filter === 'none' }"
        data-testid="ws-collection-none"
        @click="selectCollection('none')"
      >
        {{ t('workspace.saved.ungrouped') }}
        <span v-if="ungroupedCount !== null" class="ws-collection-count">{{ ungroupedCount }}</span>
      </button>
      <button
        v-for="group in store.collections"
        :key="group.id"
        type="button"
        class="ws-collection-chip"
        :class="{ 'is-active': filter === group.id }"
        data-testid="ws-collection-item"
        :data-id="group.id"
        @click="selectCollection(group.id)"
      >
        {{ group.name }}
        <span class="ws-collection-count">{{ group.requestCount }}</span>
      </button>
      <span class="ws-collection-spacer" />
      <button
        type="button"
        class="ws-ghost-btn is-compact"
        data-testid="ws-collection-manage"
        @click="openManager"
      >
        <Icon name="grip" :size="12" />
        {{ t('workspace.collections.manage') }}
      </button>
      <button
        type="button"
        class="ws-ghost-btn is-compact"
        data-testid="ws-collection-add"
        @click="openManager"
      >
        <Icon name="plus" :size="12" />
        {{ t('workspace.collections.add') }}
      </button>
    </div>

    <!-- 列表状态 -->
    <div v-if="store.savedLoading && store.savedRequests.length === 0" class="ws-side-state" role="status">
      <span class="ws-spinner" aria-hidden="true" />
      {{ t('workspace.saved.loading') }}
    </div>
    <div v-else-if="store.savedError" class="ws-side-state is-error" role="alert">
      <p>{{ store.savedError }}</p>
      <a-button size="small" @click="store.loadSaved()">{{ t('common.retry') }}</a-button>
    </div>
    <div v-else-if="store.savedRequests.length === 0" class="ws-side-state" data-testid="ws-saved-empty">
      <Icon name="database" :size="20" />
      <p>{{ store.savedFilter.q || filter ? t('workspace.saved.emptyFiltered') : t('workspace.saved.empty') }}</p>
      <p class="field-hint">{{ t('workspace.saved.emptyHint') }}</p>
    </div>

    <div v-else class="ws-saved-list" data-testid="ws-saved-list">
      <div
        v-for="item in store.savedRequests"
        :key="item.id"
        class="ws-saved-item"
        :class="{ 'is-active': store.currentSaved?.id === item.id }"
        role="button"
        tabindex="0"
        :aria-label="t('workspace.saved.openItem', { name: item.name })"
        data-testid="ws-saved-item"
        :data-id="item.id"
        @click="openItem(item)"
        @keydown="onItemKeydown(item, $event)"
      >
        <div class="ws-saved-item-top">
          <span class="ws-badge ws-method-badge ws-method-sm" :class="`is-${item.method}`">{{ item.method || '—' }}</span>
          <span class="ws-saved-item-name">{{ item.name }}</span>
          <span v-if="store.currentSaved?.id === item.id" class="ws-badge ws-badge-sm is-info">{{ t('workspace.saved.current') }}</span>
        </div>
        <p class="ws-saved-item-url mono" :title="item.url">{{ item.url || '—' }}</p>
        <p v-if="item.notes" class="ws-saved-item-notes">{{ item.notes }}</p>
        <div class="ws-saved-item-bottom">
          <span class="ws-mini-meta">v{{ item.version }}</span>
          <span v-if="item.collectionId === null" class="ws-mini-meta">{{ t('workspace.saved.ungrouped') }}</span>
          <span v-else class="ws-mini-meta">{{ store.collections.find((g) => g.id === item.collectionId)?.name ?? '' }}</span>
          <span class="ws-history-item-spacer" />
          <button
            type="button"
            class="ws-icon-btn ws-saved-action-btn"
            :title="t('workspace.saved.edit')"
            :aria-label="t('workspace.saved.edit')"
            data-testid="ws-saved-edit"
            :data-id="item.id"
            @keydown.enter.stop
            @keydown.space.stop
            @click="openEdit(item, $event)"
          >
            <Icon name="pencil" :size="12" />
          </button>
          <button
            type="button"
            class="ws-icon-btn ws-saved-action-btn"
            :title="t('workspace.saved.duplicate')"
            :aria-label="t('workspace.saved.duplicate')"
            data-testid="ws-saved-duplicate"
            :data-id="item.id"
            @keydown.enter.stop
            @keydown.space.stop
            @click="duplicate(item, $event)"
          >
            <Icon name="copy" :size="12" />
          </button>
          <button
            type="button"
            class="ws-icon-btn is-danger ws-saved-action-btn"
            :title="t('common.delete')"
            :aria-label="t('common.delete')"
            data-testid="ws-saved-delete"
            :data-id="item.id"
            @keydown.enter.stop
            @keydown.space.stop
            @click="requestDeleteItem(item, $event)"
          >
            <Icon name="trash" :size="12" />
          </button>
        </div>
      </div>
    </div>

    <!-- 分组管理 -->
    <a-modal
      v-model:open="managerOpen"
      :title="t('workspace.collections.manageTitle')"
      width="min(520px, 96vw)"
      wrap-class-name="ws-modal"
    >
      <div class="ws-collection-manager" data-testid="ws-collection-manager">
        <p class="field-hint">{{ t('workspace.collections.intro') }}</p>
        <div class="ws-collection-add-row">
          <a-input
            v-model:value="newGroupName"
            :placeholder="t('workspace.collections.namePlaceholder')"
            :maxlength="200"
            :disabled="managerBusy"
            data-testid="ws-collection-name"
            @press-enter="createGroup"
          />
          <a-button
            type="primary"
            :loading="managerBusy"
            data-testid="ws-collection-create"
            @click="createGroup"
          >
            {{ t('workspace.collections.add') }}
          </a-button>
        </div>
        <div v-if="store.collections.length === 0" class="ws-collection-empty muted">
          {{ t('workspace.collections.empty') }}
        </div>
        <div v-else class="ws-collection-manager-list">
          <div
            v-for="(group, index) in store.collections"
            :key="group.id"
            class="ws-collection-manager-row"
            data-testid="ws-collection-manager-item"
            :data-id="group.id"
          >
            <template v-if="renamingId === group.id">
              <a-input
                v-model:value="renameText"
                size="small"
                :maxlength="200"
                :disabled="managerBusy"
                data-testid="ws-collection-rename-input"
                @press-enter="confirmRename(group)"
              />
              <button type="button" class="ws-icon-btn" :title="t('common.save')" :aria-label="t('common.save')" data-testid="ws-collection-rename-confirm" @click="confirmRename(group)">
                <Icon name="check" :size="13" />
              </button>
              <button type="button" class="ws-icon-btn" :title="t('common.cancel')" :aria-label="t('common.cancel')" @click="cancelRename">
                <Icon name="close" :size="13" />
              </button>
            </template>
            <template v-else>
              <span class="ws-collection-manager-name">{{ group.name }}</span>
              <span class="ws-collection-count">{{ group.requestCount }}</span>
              <span class="ws-history-item-spacer" />
              <button
                type="button"
                class="ws-icon-btn"
                :disabled="index === 0 || managerBusy"
                :title="t('workspace.collections.moveUp')"
                :aria-label="t('workspace.collections.moveUp')"
                data-testid="ws-collection-up"
                :data-id="group.id"
                @click="moveGroup(group, -1)"
              >
                <Icon name="chevron-left" :size="13" />
              </button>
              <button
                type="button"
                class="ws-icon-btn"
                :disabled="index === store.collections.length - 1 || managerBusy"
                :title="t('workspace.collections.moveDown')"
                :aria-label="t('workspace.collections.moveDown')"
                data-testid="ws-collection-down"
                :data-id="group.id"
                @click="moveGroup(group, 1)"
              >
                <Icon name="chevron-right" :size="13" />
              </button>
              <button
                type="button"
                class="ws-icon-btn"
                :title="t('workspace.saved.edit')"
                :aria-label="t('workspace.saved.edit')"
                data-testid="ws-collection-rename"
                :data-id="group.id"
                @click="startRename(group)"
              >
                <Icon name="pencil" :size="12" />
              </button>
              <button
                type="button"
                class="ws-icon-btn is-danger"
                :title="t('common.delete')"
                :aria-label="t('common.delete')"
                data-testid="ws-collection-delete"
                :data-id="group.id"
                @click="requestDeleteGroup(group)"
              >
                <Icon name="trash" :size="12" />
              </button>
            </template>
          </div>
        </div>
        <p v-if="managerError" class="field-error" role="alert">{{ managerError }}</p>
        <p class="field-hint">{{ t('workspace.collections.deleteHint') }}</p>
      </div>
    </a-modal>

    <!-- 编辑接口元信息（改名 / 备注 / 移动） -->
    <a-modal
      v-model:open="editOpen"
      :title="t('workspace.saved.editTitle')"
      width="min(520px, 96vw)"
      wrap-class-name="ws-modal"
      :mask-closable="false"
    >
      <div class="ws-saved-edit" data-testid="ws-saved-edit-dialog">
        <div class="field">
          <label class="field-label">{{ t('workspace.save.name') }}</label>
          <a-input
            v-model:value="editName"
            :status="editNameError ? 'error' : undefined"
            :maxlength="220"
            data-testid="ws-saved-edit-name"
            @press-enter="saveEdit"
          />
          <p v-if="editNameError" class="field-error">{{ editNameError }}</p>
        </div>
        <div class="field">
          <label class="field-label">{{ t('workspace.save.collection') }}</label>
          <a-select
            v-model:value="editCollection"
            :options="collectionOptions"
            style="width: 100%"
            data-testid="ws-saved-edit-collection"
          />
        </div>
        <div class="field">
          <label class="field-label">{{ t('workspace.save.notes') }}</label>
          <a-textarea
            v-model:value="editNotes"
            :auto-size="{ minRows: 2, maxRows: 6 }"
            :placeholder="t('workspace.save.notesPlaceholder')"
            data-testid="ws-saved-edit-notes"
          />
        </div>
        <p class="field-hint">{{ t('workspace.saved.editHint') }}</p>
        <div v-if="editError" class="field-error" role="alert">{{ editError }}</div>
      </div>
      <template #footer>
        <a-button :disabled="editBusy" @click="editOpen = false">{{ t('common.cancel') }}</a-button>
        <a-button type="primary" :loading="editBusy" data-testid="ws-saved-edit-save" @click="saveEdit">
          {{ t('common.save') }}
        </a-button>
      </template>
    </a-modal>

    <ConfirmDialog
      :open="deleteOpen"
      :title="t('workspace.saved.deleteTitle')"
      :content="t('workspace.saved.deleteContent', { name: deleteTarget?.name ?? '' })"
      :ok-text="t('common.delete')"
      danger
      :loading="deleteBusy"
      @update:open="deleteOpen = false"
      @confirm="confirmDeleteItem"
    />

    <ConfirmDialog
      :open="pendingGroupDelete !== null"
      :title="t('workspace.collections.deleteTitle')"
      :content="t('workspace.collections.deleteContent', { name: pendingGroupDelete?.name ?? '' })"
      :ok-text="t('common.delete')"
      danger
      :loading="managerBusy"
      @update:open="pendingGroupDelete = null"
      @confirm="confirmDeleteGroup"
    />
  </div>
</template>

<style scoped>
.ws-saved-panel {
  display: flex;
  flex-direction: column;
  gap: 8px;
  min-height: 0;
  min-width: 0;
}
.ws-collection-bar {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 4px;
}
.ws-collection-chip {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 2px 8px;
  min-height: 24px;
  border: 1px solid var(--border);
  border-radius: 999px;
  background: transparent;
  color: var(--text-secondary);
  font-family: inherit;
  font-size: 11px;
  cursor: pointer;
}
.ws-collection-chip:hover {
  background: var(--fill);
  color: var(--text);
}
.ws-collection-chip.is-active {
  border-color: var(--accent);
  background: var(--accent-soft);
  color: var(--accent);
  font-weight: 550;
}
.ws-collection-count {
  font-size: 9.5px;
  min-width: 14px;
  padding: 0 4px;
  border-radius: 999px;
  background: var(--fill);
  color: var(--text-tertiary);
  font-variant-numeric: tabular-nums;
  text-align: center;
}
.ws-collection-chip.is-active .ws-collection-count {
  background: var(--panel);
  color: var(--accent);
}
.ws-collection-spacer {
  flex: 1;
}
.ws-saved-list {
  display: flex;
  flex-direction: column;
  gap: 5px;
  min-height: 0;
}
.ws-saved-item {
  border: 1px solid var(--border);
  border-radius: var(--radius-md);
  background: var(--panel);
  padding: 7px 9px;
  cursor: pointer;
  display: flex;
  flex-direction: column;
  gap: 3px;
  min-width: 0;
  transition:
    border-color var(--duration-fast) var(--ease-out),
    background var(--duration-fast) var(--ease-out);
}
.ws-saved-item:hover {
  border-color: var(--border-strong);
  background: var(--bg-secondary);
}
.ws-saved-item:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: 1px;
}
.ws-saved-item.is-active {
  border-color: var(--accent);
  box-shadow: 0 0 0 2px var(--focus-ring);
}
.ws-saved-item-top {
  display: flex;
  align-items: center;
  gap: 5px;
  min-width: 0;
}
.ws-saved-item-name {
  flex: 1 1 auto;
  min-width: 0;
  font-size: 12.5px;
  font-weight: 600;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.ws-saved-item-url {
  margin: 0;
  font-size: 10.5px;
  color: var(--text-secondary);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.ws-saved-item-notes {
  margin: 0;
  font-size: 11px;
  color: var(--text-tertiary);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.ws-saved-item-bottom {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 4px;
  min-height: 24px;
}
.ws-saved-action-btn {
  opacity: 0.5;
}
.ws-saved-item:hover .ws-saved-action-btn {
  opacity: 1;
}
.ws-collection-manager,
.ws-saved-edit {
  display: flex;
  flex-direction: column;
  gap: 9px;
}
.ws-collection-add-row {
  display: flex;
  gap: 6px;
}
.ws-collection-manager-list {
  display: flex;
  flex-direction: column;
  gap: 4px;
  max-height: 280px;
  overflow: auto;
}
.ws-collection-manager-row {
  display: flex;
  align-items: center;
  gap: 4px;
  padding: 4px 6px;
  border: 1px solid var(--border);
  border-radius: var(--radius-sm);
  background: var(--bg-secondary);
  min-height: 34px;
}
.ws-collection-manager-row :deep(.ant-input) {
  flex: 1 1 auto;
}
.ws-collection-manager-name {
  font-size: 12px;
  flex: 1 1 auto;
  min-width: 0;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.ws-collection-empty {
  font-size: 12px;
  padding: 10px;
  text-align: center;
  border: 1px dashed var(--border-strong);
  border-radius: var(--radius-sm);
}
.ws-saved-edit .field {
  margin: 0;
}
</style>
