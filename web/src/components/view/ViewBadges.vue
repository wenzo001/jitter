<script setup lang="ts">
/** 任务卡上的指标徽标（最多 3 个，由后端截好）。 */
import { computed } from 'vue'
import type { ResolvedItem } from '@/types/view'

const props = defineProps<{
  items: ResolvedItem[] | null | undefined
  error?: string | null
}>()

const list = computed(() => (props.items ?? []).slice(0, 3))
</script>

<template>
  <div v-if="error" class="view-badges is-error" :title="error">
    <span class="view-badge-text">看板数据不可用</span>
  </div>
  <div v-else-if="list.length > 0" class="view-badges">
    <span
      v-for="item in list"
      :key="item.label"
      class="view-badge"
      :class="item.tone ? `tone-${item.tone}` : ''"
      :title="item.full ? `${item.label}：${item.full}` : `${item.label}：${item.text}`"
    >
      <span class="view-badge-label">{{ item.label }}</span>
      <span class="view-badge-value">{{ item.text }}</span>
    </span>
  </div>
</template>

<style scoped>
.view-badges {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  margin-bottom: 8px;
}
.view-badge {
  display: inline-flex;
  align-items: baseline;
  gap: 4px;
  padding: 2px 9px;
  border-radius: 999px;
  background: var(--accent-soft);
  color: var(--accent);
  font-size: 11.5px;
  font-variant-numeric: tabular-nums;
  max-width: 100%;
}
.view-badge-label {
  color: var(--text-secondary);
}
.view-badge-value {
  font-weight: 600;
}
.view-badges.is-error {
  color: var(--err);
}
</style>
