<script setup lang="ts">
/**
 * 看板块的通用渲染器。
 *
 * 所有取值与格式化都在 Rust 侧完成，这里只按 `kind` 摆版面：
 * kpi / fields / table / status / trend / text 六种。
 */
import { computed } from 'vue'
import type { ResolvedBlock, ResolvedItem, TableCell, TrendPoint } from '@/types/view'
import ViewSpark from './ViewSpark.vue'

const props = defineProps<{ block: ResolvedBlock }>()

/** 一切字段都做防御：后端/旧数据给的类型不对时也不许抛错。 */
function asArray(value: unknown): unknown[] {
  return Array.isArray(value) ? value : []
}
function isObject(value: unknown): value is Record<string, unknown> {
  return Boolean(value) && typeof value === 'object'
}

const body = computed(() => (isObject(props.block?.body) ? props.block.body : {}))
const items = computed(() =>
  asArray(body.value.items).filter(isObject) as unknown as ResolvedItem[],
)
const columns = computed(() => asArray(body.value.columns).map((value) => String(value)))
const rows = computed(() =>
  asArray(body.value.rows).map((row) =>
    asArray(row).map((cell) =>
      isObject(cell)
        ? (cell as unknown as TableCell)
        : ({ text: cell === null || cell === undefined ? '' : String(cell) } as TableCell),
    ),
  ),
)
const trendPoints = computed(() =>
  asArray(body.value.points).filter(
    (point): point is TrendPoint =>
      isObject(point) && Number.isFinite(point.x) && Number.isFinite(point.y),
  ),
)
const emptyText = computed(() => (typeof body.value.emptyText === 'string' && body.value.emptyText) || '—')
const textContent = computed(() => String(body.value.text ?? ''))
const statusItem = computed(() => (isObject(body.value.item) ? (body.value.item as ResolvedItem) : null))

function toneClass(tone?: string | null): string {
  return tone ? `tone-${tone}` : ''
}
</script>

<template>
  <section class="view-block">
    <h4 v-if="block.title" class="view-block-title">{{ block.title }}</h4>

    <!-- KPI：大号数字 -->
    <div v-if="block.kind === 'kpi'" class="view-kpi">
      <div v-for="item in items" :key="item.label" class="view-kpi-item" :class="toneClass(item.tone)" :title="item.full">
        <span class="view-kpi-label">{{ item.label }}</span>
        <span class="view-kpi-value">{{ item.text }}</span>
      </div>
    </div>

    <!-- 键值表 -->
    <div v-else-if="block.kind === 'fields'" class="view-fields">
      <div v-for="item in items" :key="item.label" class="view-field-row" :class="toneClass(item.tone)">
        <span class="view-field-label">{{ item.label }}</span>
        <span class="view-field-value" :title="item.full">
          <span class="cell-line" :title="item.full ?? undefined">
            <span v-if="item.percentText" class="cell-percent" :title="item.full ?? undefined">{{ item.percentText }}</span>
            <span class="cell-value">{{ item.text }}</span>
          </span>
          <span v-if="item.sub" class="cell-sub">{{ item.sub }}</span>
        </span>
      </div>
      <div v-if="items.length === 0" class="view-empty">{{ emptyText }}</div>
    </div>

    <!-- 表格 -->
    <div v-else-if="block.kind === 'table'" class="view-table-wrap">
      <table v-if="rows.length > 0" class="view-table">
        <thead>
          <tr>
            <th v-for="(column, index) in columns" :key="index">{{ column }}</th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="(row, rowIndex) in rows" :key="rowIndex">
            <td
              v-for="(cell, cellIndex) in row"
              :key="cellIndex"
              :class="[{ 'has-sub': cell.sub }, toneClass(cell.tone)]"
              :title="cell.full ?? undefined"
            >
              <div class="cell-line" :title="cell.full ?? undefined">
                <span v-if="cell.percentText" class="cell-percent" :title="cell.full ?? undefined">{{ cell.percentText }}</span>
                <span class="cell-value">{{ cell.text }}</span>
              </div>
              <div v-if="cell.sub" class="cell-sub">{{ cell.sub }}</div>
            </td>
          </tr>
        </tbody>
      </table>
      <div v-else class="view-empty">{{ emptyText }}</div>
    </div>

    <!-- 单个状态徽标 -->
    <div v-else-if="block.kind === 'status'" class="view-status" :class="toneClass(statusItem?.tone)" :title="statusItem?.full">
      <span v-if="body.label" class="view-status-label">{{ body.label }}</span>
      <span class="view-status-value">{{ statusItem?.text ?? '—' }}</span>
    </div>

    <!-- 趋势 -->
    <ViewSpark
      v-else-if="block.kind === 'trend'"
      :points="trendPoints"
      :min="body.min ?? null"
      :max="body.max ?? null"
      :unit="body.unit ?? null"
    />

    <!-- 纯文本 -->
    <p v-else-if="block.kind === 'text'" class="view-text">{{ textContent }}</p>
  </section>
</template>

<style scoped>
.view-block {
  margin-top: 14px;
}
.view-block-title {
  margin: 0 0 6px;
  font-size: 12px;
  font-weight: 600;
  color: var(--text-secondary);
}
.view-kpi {
  display: flex;
  flex-wrap: wrap;
  gap: 12px;
}
.view-kpi-item {
  display: flex;
  flex-direction: column;
  min-width: 96px;
  padding: 10px 14px;
  border: 1px solid var(--border);
  border-radius: 12px;
  background: var(--bg-secondary);
}
.view-kpi-label {
  color: var(--text-secondary);
  font-size: 11.5px;
}
.view-kpi-value {
  font-size: 22px;
  font-weight: 600;
  letter-spacing: -0.02em;
  line-height: 1.25;
  font-variant-numeric: tabular-nums;
}
.view-fields {
  display: flex;
  flex-direction: column;
}
.view-field-row {
  display: flex;
  justify-content: space-between;
  gap: 12px;
  padding: 6px 0;
  border-bottom: 1px solid var(--border);
  font-size: 12.5px;
}
.view-field-row:last-child {
  border-bottom: none;
}
.view-field-label {
  color: var(--text-secondary);
  flex: 0 0 auto;
}
.view-field-value {
  font-variant-numeric: tabular-nums;
  text-align: right;
  word-break: break-all;
  display: flex;
  flex-direction: column;
  align-items: flex-end;
  gap: 1px;
}
.view-table-wrap {
  overflow-x: auto;
}
.view-table {
  width: 100%;
  border-collapse: collapse;
  font-size: 12.5px;
  font-variant-numeric: tabular-nums;
}
.view-table th {
  text-align: left;
  font-weight: 500;
  color: var(--text-secondary);
  padding: 4px 10px;
  white-space: nowrap;
}
.view-table td {
  padding: 7px 10px;
  border-top: 1px solid var(--border);
  white-space: nowrap;
  vertical-align: top;
}
/* 百分比比数值更醒目：粗体 + 主色；数值降为次要小字。 */
.cell-line {
  display: flex;
  align-items: baseline;
  gap: 7px;
}
.cell-percent {
  font-size: 13.5px;
  font-weight: 600;
  color: var(--accent);
  font-variant-numeric: tabular-nums;
}
.cell-value {
  color: var(--text-secondary);
  font-size: 11.5px;
  font-variant-numeric: tabular-nums;
}
.cell-sub {
  margin-top: 1px;
  color: var(--text-tertiary);
  font-size: 10.5px;
  line-height: 1.4;
}
.view-status {
  display: flex;
  align-items: baseline;
  gap: 8px;
  padding: 8px 12px;
  border-radius: 10px;
  background: var(--bg-secondary);
}
.view-status-label {
  color: var(--text-secondary);
  font-size: 11.5px;
}
.view-status-value {
  font-size: 15px;
  font-weight: 600;
}
.view-text {
  margin: 0;
  font-size: 12.5px;
  white-space: pre-wrap;
}
.view-empty {
  color: var(--text-secondary);
  font-size: 12.5px;
  padding: 6px 0;
}
/* 色调：与后端 tones 的取值对应 */
.tone-warn {
  color: var(--warn);
}
.tone-danger {
  color: var(--err);
  font-weight: 600;
}
.tone-ok {
  color: var(--ok);
}
.tone-muted {
  color: var(--text-secondary);
}
/* 百分比自己带颜色，优先级要盖过默认主色。 */
.tone-warn .cell-percent {
  color: var(--warn);
}
.tone-danger .cell-percent {
  color: var(--err);
}
.tone-ok .cell-percent {
  color: var(--ok);
}
</style>
