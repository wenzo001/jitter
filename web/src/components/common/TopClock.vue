<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import type { DayInfo } from '@/types/system'
import { pad } from '@/utils/format'
import Icon from './Icon.vue'

const props = defineProps<{
  /** 每秒推进的时间戳。 */
  now: number
  /** 今天（或服务端当前时刻）的归类。 */
  today: DayInfo | null
}>()

const emit = defineEmits<{ openCalendar: [] }>()

const { t } = useI18n()

/** 星期几：按当前语言取。 */
const WEEKDAY_KEYS = [
  'clock.sunday',
  'clock.monday',
  'clock.tuesday',
  'clock.wednesday',
  'clock.thursday',
  'clock.friday',
  'clock.saturday',
] as const

const clock = computed(() => {
  const date = new Date(props.now)
  return {
    time: `${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`,
    date: `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`,
    weekday: t(WEEKDAY_KEYS[date.getDay()]),
  }
})

/** 顶栏的今日标签：法定节假日 / 调休上班 / 休息日 / 工作日。 */
const dayTag = computed(() => {
  const today = props.today
  if (!today) return null
  switch (today.dayType) {
    case 'holiday':
      return {
        color: 'red',
        text: today.name ? t('clock.holidayNamed', { name: today.name }) : t('clock.holiday'),
        title: today.name ? t('clock.holidayTitle', { name: today.name }) : t('clock.holiday'),
      }
    case 'makeup':
      return {
        color: 'purple',
        text: today.name ? t('clock.makeupNamed', { name: today.name }) : t('clock.makeup'),
        title: today.name ? t('clock.makeupTitle', { name: today.name }) : t('clock.makeup'),
      }
    case 'weekend':
      return { color: 'blue', text: t('clock.weekend'), title: t('clock.weekendTitle') }
    default:
      return { color: 'success', text: t('clock.workday'), title: t('clock.workday') }
  }
})

const dayTitle = computed(() => {
  if (!props.today) return ''
  return props.today.authoritative ? '' : t('clock.uncertain')
})
</script>

<template>
  <button
    type="button"
    class="top-clock"
    :title="t('clock.title')"
    @click="emit('openCalendar')"
  >
    <span class="top-clock-time">{{ clock.time }}</span>
    <span class="top-clock-date">{{ clock.date }}</span>
    <span class="top-clock-weekday">{{ clock.weekday }}</span>
    <a-tag v-if="dayTag" :color="dayTag.color" class="top-clock-tag">
      {{ dayTag.text }}{{ dayTitle }}
    </a-tag>
    <Icon name="chevron-down" :size="12" class="top-clock-chevron" />
  </button>
</template>

<style scoped>
.top-clock {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  min-height: 32px;
  padding: 4px 12px;
  border: 1px solid transparent;
  border-radius: 999px;
  background: var(--fill);
  color: var(--text);
  cursor: pointer;
  font-family: inherit;
  line-height: 1.4;
  transition:
    background-color var(--duration-fast) var(--ease-out),
    transform 100ms ease-out;
}

.top-clock:hover {
  background: var(--fill-strong);
}

.top-clock:active {
  transform: scale(0.97);
}

.top-clock-time {
  font-family: var(--font-mono);
  font-size: 13.5px;
  font-weight: 600;
  font-variant-numeric: tabular-nums;
  letter-spacing: 0.01em;
}

.top-clock-date {
  font-size: 11.5px;
  color: var(--text-secondary);
  font-variant-numeric: tabular-nums;
}

.top-clock-weekday {
  font-size: 11.5px;
  color: var(--text-secondary);
}

.top-clock-tag {
  margin-inline-end: 0;
}

.top-clock-chevron {
  color: var(--text-tertiary);
}
</style>
