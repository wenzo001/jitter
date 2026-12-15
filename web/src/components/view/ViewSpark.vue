<script setup lang="ts">
/**
 * 迷你趋势折线（纯 SVG，不引图表库）。
 *
 * 坐标由后端归一化到 0..1（x 是时间、y 是数值），这里只负责映射到 viewBox。
 */
import { computed } from 'vue'
import type { TrendPoint } from '@/types/view'

const props = defineProps<{
  points: TrendPoint[]
  min?: number | null
  max?: number | null
  unit?: string | null
}>()

const WIDTH = 100
const HEIGHT = 28
const PAD = 2

/** 点数据做防御：类型不对/非有限值的点直接丢掉，绝不抛错。 */
const points = computed(() =>
  (Array.isArray(props.points) ? props.points : []).filter(
    (point) =>
      Boolean(point) &&
      typeof point === 'object' &&
      Number.isFinite(point.x) &&
      Number.isFinite(point.y),
  ),
)

const path = computed(() => {
  if (points.value.length === 0) return ''
  return points.value
    .map((point, index) => {
      const x = PAD + point.x * (WIDTH - PAD * 2)
      const y = HEIGHT - PAD - point.y * (HEIGHT - PAD * 2)
      return `${index === 0 ? 'M' : 'L'}${x.toFixed(2)},${y.toFixed(2)}`
    })
    .join(' ')
})

const lastPoint = computed(() => points.value[points.value.length - 1] ?? null)

function formatValue(value: number | null | undefined): string {
  if (value === null || value === undefined || !Number.isFinite(value)) return '—'
  const abs = Math.abs(value)
  if (abs >= 1_000_000_000) return `${(value / 1_000_000_000).toFixed(2)}B`
  if (abs >= 1_000_000) return `${(value / 1_000_000).toFixed(2)}M`
  if (abs >= 1_000) return `${(value / 1_000).toFixed(2)}K`
  return Number.isInteger(value) ? String(value) : value.toFixed(2)
}

const lastY = computed(() => {
  const point = lastPoint.value
  if (!point) return 0
  return HEIGHT - PAD - point.y * (HEIGHT - PAD * 2)
})
</script>

<template>
  <div class="view-spark">
    <svg :viewBox="`0 0 ${WIDTH} ${HEIGHT}`" preserveAspectRatio="none" role="img">
      <path :d="path" class="view-spark-line" />
      <circle v-if="lastPoint" :cx="PAD + lastPoint.x * (WIDTH - PAD * 2)" :cy="lastY" r="1.4" class="view-spark-dot" />
    </svg>
    <div class="view-spark-axis">
      <span>{{ formatValue(min) }}{{ unit ? ` ${unit}` : '' }}</span>
      <span>{{ formatValue(max) }}{{ unit ? ` ${unit}` : '' }}</span>
    </div>
  </div>
</template>

<style scoped>
.view-spark {
  display: flex;
  flex-direction: column;
  gap: 2px;
  width: 100%;
}
svg {
  width: 100%;
  height: 34px;
  display: block;
}
.view-spark-line {
  fill: none;
  stroke: var(--accent);
  stroke-width: 1.4;
  stroke-linecap: round;
  stroke-linejoin: round;
  vector-effect: non-scaling-stroke;
}
.view-spark-dot {
  fill: var(--accent);
}
.view-spark-axis {
  display: flex;
  justify-content: space-between;
  color: var(--text-tertiary);
  font-size: 11px;
  font-variant-numeric: tabular-nums;
}
</style>
