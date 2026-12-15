/**
 * 外观（浅色 / 深色 / 跟随系统）的单一状态。
 *
 * - 用户选择存在 localStorage（`jitter.appearance`），默认跟随系统；
 * - 系统切换明暗、切换「减少动态效果」时实时跟随；
 * - 解析后的明暗同时驱动两件事：
 *     1. ConfigProvider 的 antdv-next 主题（组件样式由组件库下发）；
 *     2. <html> 上的 CSS 自定义属性（自定义 CSS 用同一份色板）。
 *
 * 做成模块级单例：顶栏菜单、设置页、登录页读到的必须是同一份状态。
 */
import { computed, watch } from 'vue'
import { useMediaQuery, usePreferredDark, useStorage } from '@vueuse/core'
import {
  antThemeFor,
  applyCssTokens,
  type AppearanceMode,
  type ResolvedAppearance,
} from './tokens'

export type { AppearanceMode, ResolvedAppearance }

export const APPEARANCE_STORAGE_KEY = 'jitter.appearance'
export const APPEARANCE_MODES: readonly AppearanceMode[] = ['system', 'light', 'dark']

function normalizeMode(value: unknown): AppearanceMode {
  return value === 'light' || value === 'dark' || value === 'system' ? value : 'system'
}

/** 原始存储值（字符串，不套 JSON，和语言设置的存法一致）。 */
const storedMode = useStorage<string>(APPEARANCE_STORAGE_KEY, 'system')
const preferredDark = usePreferredDark()
const reducedMotion = useMediaQuery('(prefers-reduced-motion: reduce)')

/** 用户的选择：system / light / dark。 */
const mode = computed<AppearanceMode>({
  get: () => normalizeMode(storedMode.value),
  set: (value) => {
    storedMode.value = normalizeMode(value)
  },
})

/** 最终生效的明暗（把 system 解析成 light / dark）。 */
export const resolvedAppearance = computed<ResolvedAppearance>(() =>
  mode.value === 'system' ? (preferredDark.value ? 'dark' : 'light') : mode.value,
)

/** 交给 ConfigProvider 的 antdv-next 主题；减少动态效果时一并关闭组件内动画。 */
export const appTheme = computed(() =>
  antThemeFor(resolvedAppearance.value, { reducedMotion: reducedMotion.value }),
)

watch(
  resolvedAppearance,
  (value) => applyCssTokens(value),
  { immediate: true },
)

/** 组件里用：读当前选择 / 生效明暗 / 主题配置，并切换模式。 */
export function useAppearance() {
  return {
    mode,
    resolved: resolvedAppearance,
    theme: appTheme,
    reducedMotion,
    modes: APPEARANCE_MODES,
    setMode(value: AppearanceMode): void {
      mode.value = value
    },
  }
}
