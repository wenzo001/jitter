<script setup lang="ts">
/**
 * 左栏 · 调试历史：置顶 / 按日期分组、筛选、分页加载、置顶、删除、清理入口。
 * 打开详情只回填抽屉，不改当前草稿；恢复 / 重跑在详情抽屉中由明确动作触发。
 */
import { computed, ref } from 'vue'
import { useI18n } from 'vue-i18n'
import Icon from '@/components/common/Icon.vue'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import HistoryCleanupDialog from './HistoryCleanupDialog.vue'
import { useWorkspaceStore } from '@/stores/workspace'
import {
  compareHistory,
  groupHistoryItems,
  type HistoryDateGroup,
  type HistorySummary,
} from '@/types/workspace'

const { t, locale } = useI18n()
const store = useWorkspaceStore()

const emit = defineEmits<{ opened: [] }>()

const cleanupOpen = ref(false)
const pendingDelete = ref<HistorySummary | null>(null)
const deleting = ref(false)

const groups = computed<HistoryDateGroup[]>(() => {
  const active = store.historyDetailId
  void active
  return groupHistoryItems(store.historyItems)
})

const pinnedOnly = computed({
  get: () => store.historyFilters.pinnedOnly,
  set: (value: boolean) => {
    void store.setHistoryFilters({ pinnedOnly: value })
  },
})

const statusFilter = computed({
  get: () => store.historyFilters.status,
  set: (value: string) => {
    void store.setHistoryFilters({ status: value })
  },
})

const statusOptions = computed(() => [
  { value: '', label: t('workspace.history.statusAll') },
  { value: 'success', label: t('workspace.result.outcomeSuccess') },
  { value: 'condition_miss', label: t('workspace.result.outcomeConditionMiss') },
  { value: 'failed', label: t('workspace.result.outcomeFailed') },
  { value: 'skipped', label: t('workspace.result.outcomeSkipped') },
  { value: 'interrupted', label: t('workspace.result.outcomeInterrupted') },
])

function groupLabel(group: HistoryDateGroup): string {
  if (group.kind === 'pinned') return t('workspace.history.groupPinned')
  if (group.kind === 'today') return t('workspace.history.groupToday')
  if (group.kind === 'yesterday') return t('workspace.history.groupYesterday')
  const key = group.dayKey ?? ''
  if (!key) return ''
  const date = new Date(`${key}T00:00:00`)
  if (Number.isNaN(date.getTime())) return key
  try {
    return date.toLocaleDateString(locale.value === 'en-US' ? 'en-US' : 'zh-CN', {
      year: 'numeric',
      month: 'short',
      day: 'numeric',
      weekday: 'short',
    })
  } catch {
    return key
  }
}

function timeOf(timestamp: number): string {
  const date = new Date(timestamp)
  const h = String(date.getHours()).padStart(2, '0')
  const m = String(date.getMinutes()).padStart(2, '0')
  return `${h}:${m}`
}

function outcomeKey(outcome: string): string {
  switch (outcome) {
    case 'success':
      return 'workspace.result.outcomeSuccess'
    case 'condition_miss':
      return 'workspace.result.outcomeConditionMiss'
    case 'skipped':
      return 'workspace.result.outcomeSkipped'
    case 'interrupted':
      return 'workspace.result.outcomeInterrupted'
    case 'pending':
      return 'workspace.result.outcomePending'
    default:
      return 'workspace.result.outcomeFailed'
  }
}

function outcomeTone(outcome: string): string {
  if (outcome === 'success') return 'is-ok'
  if (outcome === 'skipped') return 'is-warn'
  if (outcome === 'pending') return 'is-info'
  return 'is-err'
}

function openDetail(item: HistorySummary): void {
  emit('opened')
  void store.openHistoryDetail(item.id)
}

function onItemKeydown(item: HistorySummary, event: KeyboardEvent): void {
  // 只有焦点在行本身时才打开；行内按钮 / 链接的 Enter / Space 不能冒泡成「打开详情」。
  if (event.target !== event.currentTarget) return
  if (event.key === 'Enter' || event.key === ' ') {
    event.preventDefault()
    openDetail(item)
  }
}

async function togglePin(item: HistorySummary, event: Event): Promise<void> {
  event.stopPropagation()
  await store.togglePin(item)
}

async function requestDelete(item: HistorySummary, event: Event): Promise<void> {
  event.stopPropagation()
  if (item.pinnedAt !== null) {
    pendingDelete.value = item
    return
  }
  const result = await store.deleteHistory(item.id)
  if (result.needsConfirm) pendingDelete.value = item
}

async function confirmDelete(): Promise<void> {
  const item = pendingDelete.value
  if (!item) return
  deleting.value = true
  try {
    await store.deleteHistory(item.id, { confirmPinned: true })
    pendingDelete.value = null
  } finally {
    deleting.value = false
  }
}

function onCleanupDone(): void {
  cleanupOpen.value = false
  if (store.historyDetailId && !store.historyItems.some((item) => item.id === store.historyDetailId)) {
    store.closeHistoryDetail()
  }
}

const pinnedCount = computed(() => store.historyItems.filter((item) => item.pinnedAt !== null).length)
void compareHistory
</script>

<template>
  <div class="ws-history-panel" data-testid="ws-history-panel">
    <div class="ws-side-toolbar">
      <div class="ws-side-filters">
        <label class="ws-filter-check">
          <input
            v-model="pinnedOnly"
            type="checkbox"
            class="ws-check"
            data-testid="ws-history-pinned-filter"
          />
          <span>{{ t('workspace.history.onlyPinned') }}</span>
        </label>
        <a-select
          v-model:value="statusFilter"
          size="small"
          class="ws-status-filter"
          :options="statusOptions"
          :aria-label="t('workspace.history.statusFilter')"
          data-testid="ws-history-status-filter"
        />
      </div>
      <button
        type="button"
        class="ws-ghost-btn is-compact"
        :disabled="store.historyLoading || store.historyItems.length === 0"
        data-testid="ws-history-cleanup"
        @click="cleanupOpen = true"
      >
        <Icon name="trash" :size="12" />
        {{ t('workspace.history.cleanup') }}
      </button>
    </div>

    <div class="ws-list-meta">
      <span class="muted">
        {{ t('workspace.history.countInfo', { shown: store.historyItems.length, total: store.historyTotal }) }}
      </span>
      <span v-if="pinnedCount > 0" class="muted">· {{ t('workspace.history.pinnedCount', { count: pinnedCount }) }}</span>
    </div>

    <!-- 加载中（首次） -->
    <div v-if="store.historyLoading && store.historyItems.length === 0" class="ws-side-state" role="status">
      <span class="ws-spinner" aria-hidden="true" />
      {{ t('workspace.history.loading') }}
    </div>

    <!-- 错误（无数据时） -->
    <div v-else-if="store.historyError && store.historyItems.length === 0" class="ws-side-state is-error" role="alert">
      <p>{{ store.historyError }}</p>
      <a-button size="small" @click="store.loadHistory({ reset: true })">{{ t('common.retry') }}</a-button>
    </div>

    <!-- 空 -->
    <div v-else-if="store.historyLoaded && store.historyItems.length === 0" class="ws-side-state" data-testid="ws-history-empty">
      <Icon name="archive" :size="20" />
      <p>{{ store.historyFilters.q || store.historyFilters.pinnedOnly || store.historyFilters.status ? t('workspace.history.emptyFiltered') : t('workspace.history.empty') }}</p>
      <p class="field-hint">{{ t('workspace.history.emptyHint') }}</p>
    </div>

    <!-- 分组列表 -->
    <div v-else class="ws-history-list" data-testid="ws-history-list">
      <div v-for="group in groups" :key="group.key" class="ws-history-group" :data-group="group.kind">
        <div class="ws-group-head">
          <span class="ws-group-title">
            <Icon v-if="group.kind === 'pinned'" name="archive" :size="11" />
            {{ groupLabel(group) }}
          </span>
          <span class="ws-group-count">{{ group.items.length }}</span>
        </div>
        <div
          v-for="item in group.items"
          :key="item.id"
          class="ws-history-item"
          :class="{
            'is-active': store.historyDetailId === item.id,
            'is-pinned': item.pinnedAt !== null,
            'is-selected': store.openedHistory?.id === item.id,
          }"
          role="button"
          tabindex="0"
          :aria-label="t('workspace.history.openItem', { name: item.name || item.url || item.id })"
          data-testid="ws-history-item"
          :data-id="item.id"
          :data-pinned="item.pinnedAt !== null ? 'true' : 'false'"
          @click="openDetail(item)"
          @keydown="onItemKeydown(item, $event)"
        >
          <div class="ws-history-item-main">
            <div class="ws-history-item-top">
              <span class="ws-badge ws-method-badge ws-method-sm" :class="`is-${item.method}`">{{ item.method || '—' }}</span>
              <span class="ws-history-item-name">{{ item.name || item.url || t('workspace.history.unnamed') }}</span>
              <span class="ws-history-time">{{ timeOf(item.createdAt) }}</span>
            </div>
            <p class="ws-history-url mono" :title="item.url">{{ item.url || '—' }}</p>
            <div class="ws-history-item-bottom">
              <span class="ws-badge ws-badge-sm" :class="outcomeTone(item.outcome)">{{ t(outcomeKey(item.outcome)) }}</span>
              <span v-if="item.status !== null" class="ws-mini-meta">HTTP {{ item.status }}</span>
              <span v-if="item.durationMs !== null" class="ws-mini-meta">{{ item.durationMs }} ms</span>
              <span v-if="item.sent === false" class="ws-mini-meta">{{ t('workspace.result.notSent') }}</span>
              <span v-if="item.truncated" class="ws-badge ws-badge-sm is-warn">{{ t('workspace.result.truncated') }}</span>
              <span class="ws-history-item-spacer" />
              <button
                type="button"
                class="ws-icon-btn ws-history-pin-btn"
                :class="{ 'is-on': item.pinnedAt !== null }"
                :title="item.pinnedAt !== null ? t('workspace.history.unpin') : t('workspace.history.pin')"
                :aria-label="item.pinnedAt !== null ? t('workspace.history.unpin') : t('workspace.history.pin')"
                :aria-pressed="item.pinnedAt !== null"
                data-testid="ws-history-pin"
                :data-id="item.id"
                @keydown.enter.stop
                @keydown.space.stop
                @click="togglePin(item, $event)"
              >
                <Icon name="archive" :size="13" />
              </button>
              <button
                type="button"
                class="ws-icon-btn is-danger ws-history-del-btn"
                :title="t('common.delete')"
                :aria-label="t('common.delete')"
                data-testid="ws-history-item-delete"
                :data-id="item.id"
                @keydown.enter.stop
                @keydown.space.stop
                @click="requestDelete(item, $event)"
              >
                <Icon name="trash" :size="12" />
              </button>
            </div>
          </div>
        </div>
      </div>

      <div class="ws-load-more">
        <a-button
          v-if="store.historyHasMore"
          size="small"
          :loading="store.historyLoading"
          data-testid="ws-history-load-more"
          @click="store.loadMoreHistory()"
        >
          {{ t('workspace.history.loadMore') }}
        </a-button>
        <span v-else class="muted ws-load-end">{{ t('workspace.history.allLoaded') }}</span>
      </div>
    </div>

    <HistoryCleanupDialog v-model:open="cleanupOpen" @done="onCleanupDone" />

    <ConfirmDialog
      :open="pendingDelete !== null"
      :title="t('workspace.history.deletePinnedTitle')"
      :content="t('workspace.history.deletePinnedContent')"
      :ok-text="t('workspace.history.deletePinnedOk')"
      danger
      :loading="deleting"
      @update:open="pendingDelete = null"
      @confirm="confirmDelete"
    />
  </div>
</template>

<style scoped>
.ws-history-panel {
  display: flex;
  flex-direction: column;
  gap: 8px;
  min-height: 0;
  min-width: 0;
}
.ws-side-toolbar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
  flex-wrap: wrap;
}
.ws-side-filters {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
  min-width: 0;
}
.ws-filter-check {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  font-size: 11.5px;
  cursor: pointer;
  white-space: nowrap;
}
.ws-status-filter {
  width: 128px;
}
.ws-list-meta {
  display: flex;
  gap: 5px;
  font-size: 11px;
  flex-wrap: wrap;
}
.ws-side-state {
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 5px;
  text-align: center;
  padding: 22px 12px;
  color: var(--text-secondary);
  font-size: 12px;
  border: 1px dashed var(--border-strong);
  border-radius: var(--radius-md);
}
.ws-side-state p {
  margin: 0;
}
.ws-side-state.is-error {
  color: var(--err);
  border-color: var(--err);
  background: var(--err-soft);
}
.ws-side-state .field-hint {
  margin: 0;
}
.ws-spinner {
  width: 15px;
  height: 15px;
  border: 2px solid var(--fill-strong);
  border-top-color: var(--accent);
  border-radius: 50%;
  animation: ws-spin 0.8s linear infinite;
}
.ws-history-list {
  display: flex;
  flex-direction: column;
  gap: 10px;
  min-height: 0;
}
.ws-history-group {
  display: flex;
  flex-direction: column;
  gap: 4px;
}
.ws-group-head {
  display: flex;
  align-items: center;
  gap: 5px;
  padding: 2px 2px 1px;
  position: sticky;
  top: 0;
  z-index: 1;
  background: var(--panel);
}
.ws-group-title {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  font-size: 11px;
  font-weight: 600;
  color: var(--text-secondary);
  letter-spacing: 0.02em;
}
.ws-group-count {
  font-size: 10px;
  min-width: 16px;
  padding: 0 5px;
  border-radius: 999px;
  background: var(--fill);
  color: var(--text-tertiary);
  font-variant-numeric: tabular-nums;
}
.ws-history-item {
  border: 1px solid var(--border);
  border-radius: var(--radius-md);
  background: var(--panel);
  padding: 7px 9px;
  cursor: pointer;
  transition:
    border-color var(--duration-fast) var(--ease-out),
    background var(--duration-fast) var(--ease-out);
  min-width: 0;
}
.ws-history-item:hover {
  border-color: var(--border-strong);
  background: var(--bg-secondary);
}
.ws-history-item:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: 1px;
}
.ws-history-item.is-active {
  border-color: var(--accent);
  box-shadow: 0 0 0 2px var(--focus-ring);
}
.ws-history-item.is-pinned {
  background: color-mix(in srgb, var(--accent-soft) 45%, var(--panel));
}
.ws-history-item-main {
  display: flex;
  flex-direction: column;
  gap: 3px;
  min-width: 0;
}
.ws-history-item-top {
  display: flex;
  align-items: center;
  gap: 5px;
  min-width: 0;
}
.ws-method-sm {
  font-size: 9px;
  padding: 0 5px;
  line-height: 16px;
  min-width: 34px;
  text-align: center;
}
.ws-history-item-name {
  flex: 1 1 auto;
  min-width: 0;
  font-size: 12.5px;
  font-weight: 600;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.ws-history-time {
  flex: none;
  font-size: 10.5px;
  color: var(--text-tertiary);
  font-variant-numeric: tabular-nums;
}
.ws-history-url {
  margin: 0;
  font-size: 10.5px;
  color: var(--text-secondary);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.ws-history-item-bottom {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 4px;
  min-height: 24px;
}
.ws-badge-sm {
  font-size: 9.5px;
  padding: 0 5px;
  line-height: 16px;
  min-height: 16px;
}
.ws-mini-meta {
  font-size: 10px;
  color: var(--text-tertiary);
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
}
.ws-history-item-spacer {
  flex: 1;
}
.ws-history-pin-btn,
.ws-history-del-btn {
  opacity: 0.55;
}
.ws-history-item:hover .ws-history-pin-btn,
.ws-history-item:hover .ws-history-del-btn,
.ws-history-pin-btn.is-on {
  opacity: 1;
}
.ws-history-pin-btn.is-on {
  color: var(--accent);
}
.ws-load-more {
  display: flex;
  justify-content: center;
  padding: 4px 0 8px;
}
.ws-load-end {
  font-size: 10.5px;
}
.ws-history-del-btn:hover {
  color: var(--err);
}
</style>
