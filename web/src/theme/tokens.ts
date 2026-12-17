/**
 * Jitter · 设计令牌（Apple 风格）
 *
 * 为什么要单独一份：
 * 界面里有两套样式来源——antdv-next 组件（ConfigProvider 的 CSS-in-JS token）
 * 和我们自己的 CSS（`styles.css` + 组件里的 scoped 样式）。如果两边各写一套颜色，
 * 换主题时迟早对不上。这里把「Apple 系统色 + 材质 + 字阶 + 动效」收成唯一来源：
 *
 *   - `antThemeFor(mode)` → 交给 <a-config-provider :theme>，由组件库统一下发组件样式；
 *   - `cssTokensFor(mode)` → 同一份色板展开成 CSS 自定义属性，写在 <html> 上，
 *     供自定义 CSS 使用（也供组件里既有的 `var(--accent)` 之类的写法继续工作）。
 *
 * 颜色取自 Apple Human Interface Guidelines 的系统色（浅色 / 深色各一套），
 * 语义上遵循「背景分层 → 文本层级 → 强调色 → 状态色」，不直接把十六进制写进组件。
 */
import { theme as antTheme, type ThemeConfig } from 'antdv-next'

export type AppearanceMode = 'system' | 'light' | 'dark'
export type ResolvedAppearance = 'light' | 'dark'

/** 设计里通用的字体栈：Apple 平台用 SF，Windows 退到 Segoe UI Variable / 微软雅黑。 */
export const FONT_SANS =
  '-apple-system, BlinkMacSystemFont, "SF Pro Text", "SF Pro Display", "Helvetica Neue", "Segoe UI Variable Text", "Segoe UI", "PingFang SC", "Hiragino Sans GB", "Microsoft YaHei UI", "Microsoft YaHei", sans-serif'
export const FONT_MONO =
  '"SF Mono", "JetBrains Mono", ui-monospace, SFMono-Regular, Menlo, Consolas, "Liberation Mono", monospace'

interface Palette {
  /* 表面 */
  bg: string
  panel: string
  elevated: string
  secondary: string
  fill: string
  fillStrong: string
  /* 分隔与文本 */
  separator: string
  separatorStrong: string
  text: string
  textSecondary: string
  textTertiary: string
  /* 强调 */
  accent: string
  accentHover: string
  accentPress: string
  accentSoft: string
  accentContrast: string
  /* 状态 */
  success: string
  successSoft: string
  warning: string
  warningSoft: string
  error: string
  errorSoft: string
  purple: string
  purpleSoft: string
  /* 焦点 */
  focusRing: string
  errorRing: string
  /* 材质 */
  glassBg: string
  glassBorder: string
  glassHighlight: string
  scrim: string
  /* 投影 */
  shadowXs: string
  shadowSm: string
  shadowMd: string
  shadowLg: string
  /* 代码 */
  codeBg: string
  codeHeader: string
  codeBorder: string
  codeText: string
  codeKeyword: string
  codeString: string
  codeComment: string
  codeNumber: string
  codeBuiltin: string
  codeMeta: string
  /* 日历 */
  calHolidayBg: string
  calHolidayBorder: string
  calHolidayText: string
  calMakeupBg: string
  calMakeupBorder: string
  calMakeupText: string
  /* 终端 */
  terminalBg: string
  terminalText: string
  /* 杂项 */
  selectionBg: string
  scrollbar: string
  scrollbarHover: string
}

const light: Palette = {
  bg: '#F5F5F7',
  panel: '#FFFFFF',
  elevated: '#FFFFFF',
  secondary: '#F2F2F7',
  fill: 'rgba(118, 118, 128, 0.12)',
  fillStrong: 'rgba(118, 118, 128, 0.2)',
  separator: 'rgba(60, 60, 67, 0.12)',
  separatorStrong: 'rgba(60, 60, 67, 0.24)',
  text: '#1D1D1F',
  textSecondary: '#6E6E73',
  textTertiary: '#8E8E93',
  accent: '#0071E3',
  accentHover: '#0077ED',
  accentPress: '#006AD6',
  accentSoft: 'rgba(0, 113, 227, 0.1)',
  accentContrast: '#FFFFFF',
  success: '#248A3D',
  successSoft: 'rgba(52, 199, 89, 0.14)',
  warning: '#B25000',
  warningSoft: 'rgba(255, 159, 10, 0.16)',
  error: '#D70015',
  errorSoft: 'rgba(255, 59, 48, 0.12)',
  purple: '#8944AB',
  purpleSoft: 'rgba(175, 82, 222, 0.14)',
  focusRing: 'rgba(0, 113, 227, 0.28)',
  errorRing: 'rgba(215, 0, 21, 0.25)',
  glassBg: 'rgba(255, 255, 255, 0.72)',
  glassBorder: 'rgba(0, 0, 0, 0.08)',
  glassHighlight: 'rgba(255, 255, 255, 0.7)',
  scrim: 'rgba(0, 0, 0, 0.32)',
  shadowXs: '0 1px 2px rgba(0, 0, 0, 0.04)',
  shadowSm: '0 1px 2px rgba(0, 0, 0, 0.04), 0 2px 8px rgba(0, 0, 0, 0.04)',
  shadowMd: '0 1px 3px rgba(0, 0, 0, 0.04), 0 4px 16px rgba(0, 0, 0, 0.08)',
  shadowLg: '0 2px 8px rgba(0, 0, 0, 0.06), 0 24px 64px rgba(0, 0, 0, 0.16)',
  codeBg: '#F6F6F8',
  codeHeader: '#ECECF0',
  codeBorder: 'rgba(60, 60, 67, 0.14)',
  codeText: '#1D1D1F',
  codeKeyword: '#AD3DA4',
  codeString: '#C41A16',
  codeComment: '#6C6C70',
  codeNumber: '#1C00CF',
  codeBuiltin: '#326D74',
  codeMeta: '#6E6E73',
  calHolidayBg: '#FFF0EE',
  calHolidayBorder: 'rgba(255, 59, 48, 0.25)',
  calHolidayText: '#D70015',
  calMakeupBg: '#F5EFFF',
  calMakeupBorder: 'rgba(175, 82, 222, 0.25)',
  calMakeupText: '#8944AB',
  terminalBg: '#1C1C1E',
  terminalText: '#E5E5EA',
  selectionBg: 'rgba(0, 113, 227, 0.18)',
  scrollbar: 'rgba(60, 60, 67, 0.25)',
  scrollbarHover: 'rgba(60, 60, 67, 0.45)',
}

const dark: Palette = {
  bg: '#000000',
  panel: '#1C1C1E',
  elevated: '#2C2C2E',
  secondary: '#2C2C2E',
  fill: 'rgba(120, 120, 128, 0.24)',
  fillStrong: 'rgba(120, 120, 128, 0.36)',
  separator: 'rgba(84, 84, 88, 0.55)',
  separatorStrong: 'rgba(120, 120, 128, 0.6)',
  text: '#F5F5F7',
  textSecondary: '#A1A1A6',
  textTertiary: '#8E8E93',
  accent: '#0A84FF',
  accentHover: '#409CFF',
  accentPress: '#0077ED',
  accentSoft: 'rgba(10, 132, 255, 0.18)',
  accentContrast: '#FFFFFF',
  success: '#30D158',
  successSoft: 'rgba(48, 209, 88, 0.18)',
  warning: '#FFD60A',
  warningSoft: 'rgba(255, 214, 10, 0.16)',
  error: '#FF453A',
  errorSoft: 'rgba(255, 69, 58, 0.18)',
  purple: '#BF5AF2',
  purpleSoft: 'rgba(191, 90, 242, 0.2)',
  focusRing: 'rgba(10, 132, 255, 0.4)',
  errorRing: 'rgba(255, 69, 58, 0.35)',
  glassBg: 'rgba(28, 28, 30, 0.72)',
  glassBorder: 'rgba(255, 255, 255, 0.1)',
  glassHighlight: 'rgba(255, 255, 255, 0.06)',
  scrim: 'rgba(0, 0, 0, 0.55)',
  shadowXs: '0 1px 2px rgba(0, 0, 0, 0.4)',
  shadowSm: '0 1px 2px rgba(0, 0, 0, 0.5), 0 2px 8px rgba(0, 0, 0, 0.3)',
  shadowMd: '0 1px 3px rgba(0, 0, 0, 0.5), 0 6px 20px rgba(0, 0, 0, 0.5)',
  shadowLg: '0 2px 8px rgba(0, 0, 0, 0.4), 0 24px 64px rgba(0, 0, 0, 0.7)',
  codeBg: '#141416',
  codeHeader: '#202023',
  codeBorder: 'rgba(255, 255, 255, 0.1)',
  codeText: '#E5E5EA',
  codeKeyword: '#FF7AB2',
  codeString: '#FF8170',
  codeComment: '#7F8C98',
  codeNumber: '#D9C97C',
  codeBuiltin: '#67B7A4',
  codeMeta: '#A1A1A6',
  calHolidayBg: 'rgba(255, 69, 58, 0.15)',
  calHolidayBorder: 'rgba(255, 69, 58, 0.35)',
  calHolidayText: '#FF6961',
  calMakeupBg: 'rgba(191, 90, 242, 0.15)',
  calMakeupBorder: 'rgba(191, 90, 242, 0.35)',
  calMakeupText: '#DA8FFF',
  terminalBg: '#0C0C0E',
  terminalText: '#E5E5EA',
  selectionBg: 'rgba(10, 132, 255, 0.35)',
  scrollbar: 'rgba(255, 255, 255, 0.2)',
  scrollbarHover: 'rgba(255, 255, 255, 0.35)',
}

function paletteFor(mode: ResolvedAppearance): Palette {
  return mode === 'dark' ? dark : light
}

export type CssTokens = Record<`--${string}`, string>

/** 间距 / 圆角 / 动效这类与明暗无关的令牌。 */
const staticTokens: CssTokens = {
  '--font-sans': FONT_SANS,
  '--font-mono': FONT_MONO,
  '--sans': FONT_SANS,
  '--mono': FONT_MONO,

  '--radius-xs': '6px',
  '--radius-sm': '8px',
  '--radius-md': '10px',
  '--radius-lg': '14px',
  '--radius-xl': '20px',
  '--radius-pill': '999px',
  /* 旧样式里 `--radius` 是面板圆角，保持语义，值按 Apple 的大圆角更新。 */
  '--radius': '16px',

  '--duration-fast': '120ms',
  '--duration-base': '200ms',
  '--duration-slow': '320ms',
  '--ease-out': 'cubic-bezier(0.22, 1, 0.36, 1)',
  '--ease-in-out': 'cubic-bezier(0.4, 0, 0.2, 1)',
  '--ease-spring': 'cubic-bezier(0.34, 1.56, 0.64, 1)',
}

/** 同一份色板 → 自定义 CSS 变量（写到 <html style> 上）。 */
export function cssTokensFor(mode: ResolvedAppearance): CssTokens {
  const p = paletteFor(mode)
  return {
    ...staticTokens,
    '--bg': p.bg,
    '--bg-secondary': p.secondary,
    '--bg-elevated': p.elevated,
    '--bg-subtle': p.secondary,
    '--panel': p.panel,
    '--fill': p.fill,
    '--fill-strong': p.fillStrong,
    '--border': p.separator,
    '--border-strong': p.separatorStrong,
    '--text': p.text,
    '--text-secondary': p.textSecondary,
    '--text-tertiary': p.textTertiary,
    '--text-inverse': p.accentContrast,
    '--muted': p.textSecondary,
    '--accent': p.accent,
    '--accent-hover': p.accentHover,
    '--accent-press': p.accentPress,
    '--accent-soft': p.accentSoft,
    '--accent-contrast': p.accentContrast,
    '--ok': p.success,
    '--ok-soft': p.successSoft,
    '--warn': p.warning,
    '--warn-soft': p.warningSoft,
    '--err': p.error,
    '--err-soft': p.errorSoft,
    '--danger': p.error,
    '--purple': p.purple,
    '--purple-soft': p.purpleSoft,
    '--focus-ring': p.focusRing,
    '--error-ring': p.errorRing,
    '--glass-bg': p.glassBg,
    '--glass-border': p.glassBorder,
    '--glass-highlight': p.glassHighlight,
    '--scrim': p.scrim,
    '--shadow-xs': p.shadowXs,
    '--shadow-sm': p.shadowSm,
    '--shadow-md': p.shadowMd,
    '--shadow-lg': p.shadowLg,
    '--code-bg': p.codeBg,
    '--code-header': p.codeHeader,
    '--code-border': p.codeBorder,
    '--code-text': p.codeText,
    '--code-keyword': p.codeKeyword,
    '--code-string': p.codeString,
    '--code-comment': p.codeComment,
    '--code-number': p.codeNumber,
    '--code-builtin': p.codeBuiltin,
    '--code-meta': p.codeMeta,
    '--cal-holiday-bg': p.calHolidayBg,
    '--cal-holiday-border': p.calHolidayBorder,
    '--cal-holiday-text': p.calHolidayText,
    '--cal-makeup-bg': p.calMakeupBg,
    '--cal-makeup-border': p.calMakeupBorder,
    '--cal-makeup-text': p.calMakeupText,
    '--terminal-bg': p.terminalBg,
    '--terminal-text': p.terminalText,
    '--selection-bg': p.selectionBg,
    '--scrollbar': p.scrollbar,
    '--scrollbar-hover': p.scrollbarHover,
  }
}

/** 把一份令牌写到根元素上，并标记当前明暗（给 CSS 的 color-scheme 与后代选择器用）。 */
export function applyCssTokens(
  mode: ResolvedAppearance,
  root: HTMLElement | null = typeof document === 'undefined'
    ? null
    : document.documentElement,
): void {
  if (!root) return
  const tokens = cssTokensFor(mode)
  for (const [name, value] of Object.entries(tokens)) {
    root.style.setProperty(name, value)
  }
  root.dataset.theme = mode
  root.style.colorScheme = mode
}

/**
 * 把同一套色板交给 antdv-next 的 ConfigProvider。
 *
 * 组件库里的圆角、控件高度、字号、强调色、遮罩、玻璃浮层、动效曲线都在这里定；
 * 组件内部如果还需要局部微调，用 `components.<Name>` 覆盖对应 token。
 * 我们自己的 CSS 不再重复定义 antd 的主题色。
 */
export function antThemeFor(
  mode: ResolvedAppearance,
  options: { reducedMotion?: boolean } = {},
): ThemeConfig {
  const p = paletteFor(mode)
  const isDark = mode === 'dark'

  return {
    algorithm: isDark ? antTheme.darkAlgorithm : antTheme.defaultAlgorithm,
    token: {
      // 种子色
      colorPrimary: p.accent,
      colorInfo: p.accent,
      colorSuccess: p.success,
      colorWarning: p.warning,
      colorError: p.error,
      colorLink: p.accent,
      colorBgBase: p.panel,
      colorTextBase: p.text,
      fontFamily: FONT_SANS,
      fontFamilyCode: FONT_MONO,
      fontSize: 13,
      fontSizeSM: 12,
      fontSizeLG: 15,
      fontSizeXL: 17,
      fontSizeHeading1: 28,
      fontSizeHeading2: 22,
      fontSizeHeading3: 18,
      fontSizeHeading4: 15,
      fontSizeHeading5: 14,
      lineHeight: 1.5,
      controlHeight: 34,
      controlHeightSM: 28,
      controlHeightLG: 40,
      borderRadius: 10,
      borderRadiusSM: 8,
      borderRadiusLG: 14,
      borderRadiusXS: 6,
      wireframe: false,
      motion: !options.reducedMotion,
      motionEaseOut: 'cubic-bezier(0.22, 1, 0.36, 1)',
      motionEaseInOut: 'cubic-bezier(0.4, 0, 0.2, 1)',
      motionDurationFast: '0.12s',
      motionDurationMid: '0.2s',
      motionDurationSlow: '0.3s',

      // 表面 / 文本 / 分隔
      colorBgLayout: p.bg,
      colorBgContainer: p.panel,
      colorBgElevated: p.elevated,
      colorBgSpotlight: isDark ? '#48484A' : '#1D1D1F',
      colorBgMask: p.scrim,
      colorBgContainerDisabled: p.secondary,
      colorFill: p.fillStrong,
      colorFillSecondary: p.fill,
      colorFillTertiary: p.fill,
      colorFillQuaternary: p.fill,
      colorFillAlter: p.secondary,
      colorFillContent: p.fill,
      colorFillContentHover: p.fillStrong,
      colorBorder: p.separatorStrong,
      colorBorderSecondary: p.separator,
      colorSplit: p.separator,
      colorText: p.text,
      colorTextSecondary: p.textSecondary,
      colorTextTertiary: p.textTertiary,
      colorTextQuaternary: p.textTertiary,
      colorTextHeading: p.text,
      colorTextLabel: p.textSecondary,
      colorTextDescription: p.textSecondary,
      colorTextPlaceholder: p.textTertiary,
      colorTextDisabled: p.textTertiary,
      colorIcon: p.textSecondary,
      colorIconHover: p.text,
      colorBgTextHover: p.fill,
      colorBgTextActive: p.fillStrong,
      controlItemBgHover: p.fill,
      controlItemBgActive: p.accentSoft,
      controlItemBgActiveHover: p.accentSoft,
      controlItemBgActiveDisabled: p.fill,
      colorHighlight: p.accentSoft,

      // 焦点环
      controlOutline: p.focusRing,
      colorWarningOutline: p.warningSoft,
      colorErrorOutline: p.errorRing,
      controlOutlineWidth: 3,
      lineWidthFocus: 3,

      // 阴影：用 Apple 的分层投影替换默认的硬阴影
      boxShadow: p.shadowMd,
      boxShadowSecondary: p.shadowMd,
      boxShadowTertiary: p.shadowSm,
      boxShadowPopoverArrow: p.shadowSm,
      dropShadowPopover: `drop-shadow(0 8px 24px ${isDark ? 'rgba(0,0,0,0.6)' : 'rgba(0,0,0,0.14)'})`,
    },
    components: {
      Button: {
        fontWeight: 500,
        contentFontSize: 13,
        contentFontSizeSM: 12,
        contentFontSizeLG: 15,
        controlHeight: 34,
        controlHeightSM: 28,
        controlHeightLG: 40,
        borderRadius: 10,
        borderRadiusSM: 8,
        borderRadiusLG: 12,
        paddingInline: 14,
        paddingInlineSM: 10,
        paddingInlineLG: 18,
        primaryShadow: 'none',
        defaultShadow: 'none',
        dangerShadow: 'none',
        defaultBg: p.panel,
        defaultColor: p.text,
        defaultBorderColor: p.separatorStrong,
        defaultHoverBg: p.fill,
        defaultHoverColor: p.text,
        defaultHoverBorderColor: p.separatorStrong,
        defaultActiveBg: p.fillStrong,
        defaultActiveColor: p.text,
        defaultActiveBorderColor: p.separatorStrong,
        borderColorDisabled: p.separator,
        textHoverBg: p.fill,
        textTextColor: p.textSecondary,
        textTextHoverColor: p.text,
        textTextActiveColor: p.text,
        linkHoverBg: 'transparent',
        ghostBg: 'transparent',
        defaultGhostColor: p.accent,
        defaultGhostBorderColor: p.separatorStrong,
      },
      Input: {
        controlHeight: 34,
        controlHeightSM: 28,
        controlHeightLG: 40,
        borderRadius: 10,
        borderRadiusSM: 8,
        borderRadiusLG: 12,
        paddingInline: 11,
        paddingInlineSM: 9,
        paddingInlineLG: 13,
        paddingBlock: 5,
        paddingBlockSM: 3,
        paddingBlockLG: 7,
        inputFontSize: 13,
        inputFontSizeSM: 12,
        inputFontSizeLG: 15,
        hoverBorderColor: p.separatorStrong,
        activeBorderColor: p.accent,
        activeShadow: `0 0 0 3px ${p.focusRing}`,
        errorActiveShadow: `0 0 0 3px ${p.errorRing}`,
        warningActiveShadow: `0 0 0 3px ${p.warningSoft}`,
        hoverBg: p.panel,
        activeBg: p.panel,
        addonBg: p.secondary,
      },
      InputNumber: {
        controlHeight: 34,
        controlHeightSM: 28,
        controlHeightLG: 40,
        borderRadius: 10,
        borderRadiusSM: 8,
        hoverBorderColor: p.separatorStrong,
        activeBorderColor: p.accent,
        activeShadow: `0 0 0 3px ${p.focusRing}`,
      },
      Select: {
        controlHeight: 34,
        controlHeightSM: 28,
        controlHeightLG: 40,
        borderRadius: 10,
        borderRadiusSM: 8,
        borderRadiusLG: 12,
        optionSelectedBg: p.accentSoft,
        optionSelectedColor: p.text,
        optionSelectedFontWeight: 500,
        optionActiveBg: p.fill,
        optionHeight: 32,
        optionFontSize: 13,
        optionPadding: '6px 10px',
        selectorBg: p.panel,
        hoverBorderColor: p.separatorStrong,
        activeBorderColor: p.accent,
        activeOutlineColor: p.focusRing,
        multipleItemBg: p.fill,
        multipleItemBorderColor: 'transparent',
        multipleItemHeight: 22,
        multipleItemHeightSM: 20,
        multipleItemHeightLG: 26,
      },
      Segmented: {
        trackBg: p.fill,
        trackPadding: 2,
        itemColor: p.textSecondary,
        itemHoverColor: p.text,
        itemHoverBg: 'transparent',
        itemActiveBg: 'transparent',
        itemSelectedBg: p.panel,
        itemSelectedColor: p.text,
        borderRadius: 9,
        borderRadiusSM: 8,
        borderRadiusLG: 11,
      },
      Tag: {
        defaultBg: p.fill,
        defaultColor: p.textSecondary,
        solidTextColor: p.accentContrast,
      },
      Switch: {
        trackHeight: 24,
        trackHeightSM: 20,
        trackMinWidth: 42,
        trackMinWidthSM: 36,
        handleSize: 18,
        // 小开关轨道高 20、上下 padding 各 3，滑块需要 14 才能严格上下居中（15 会偏下 1px）。
        handleSizeSM: 14,
        trackPadding: 3,
        handleBg: '#FFFFFF',
        handleShadow: '0 1px 3px rgba(0, 0, 0, 0.25)',
      },
      Modal: {
        contentBg: p.panel,
        headerBg: p.panel,
        footerBg: p.panel,
        titleColor: p.text,
        titleFontSize: 17,
        titleLineHeight: 1.35,
        contentPadding: 24,
        headerPadding: '18px 24px 0',
        headerBorderBottom: 'none',
        headerMarginBottom: 10,
        bodyPadding: 24,
        footerPadding: '0 24px 20px',
        footerBorderTop: 'none',
        footerBorderRadius: 0,
        footerMarginTop: 0,
        borderRadiusLG: 20,
      },
      Drawer: {
        colorBgElevated: p.elevated,
      },
      Alert: {
        defaultPadding: '10px 14px',
        withDescriptionPadding: '12px 14px',
        withDescriptionIconSize: 18,
        containerBorderRadius: 12,
      },
      Table: {
        headerBg: p.secondary,
        headerColor: p.textSecondary,
        borderColor: p.separator,
        rowHoverBg: p.fill,
        cellPaddingBlock: 10,
        cellPaddingInline: 12,
        cellPaddingBlockSM: 8,
        cellPaddingInlineSM: 10,
        cellFontSize: 13,
        cellFontSizeSM: 12,
        headerBorderRadius: 12,
      },
      Tabs: {
        titleFontSize: 13,
        titleFontSizeSM: 12,
        titleFontSizeLG: 15,
        horizontalItemGutter: 24,
        horizontalItemPadding: '8px 0',
        horizontalMargin: '0 0 18px 0',
        itemColor: p.textSecondary,
        itemHoverColor: p.text,
        itemSelectedColor: p.text,
        itemActiveColor: p.accent,
        inkBarColor: p.accent,
        cardBg: p.secondary,
        cardHeight: 34,
        cardPadding: '6px 14px',
      },
      Menu: {
        itemBorderRadius: 8,
        subMenuItemBorderRadius: 8,
        itemHeight: 32,
        itemColor: p.text,
        itemHoverColor: p.text,
        itemSelectedColor: p.accent,
        itemHoverBg: p.fill,
        itemSelectedBg: p.accentSoft,
        itemDisabledColor: p.textTertiary,
        dangerItemColor: p.error,
        dangerItemHoverColor: p.error,
        dangerItemActiveBg: p.errorSoft,
        dangerItemSelectedBg: p.errorSoft,
        dangerItemSelectedColor: p.error,
        groupTitleColor: p.textSecondary,
        groupTitleFontSize: 11.5,
        subMenuItemBg: 'transparent',
        activeBarBorderWidth: 0,
        activeBarWidth: 0,
        dropdownWidth: 180,
        fontSize: 13,
      },
      Dropdown: {
        paddingBlock: 6,
      },
      Popover: {
        innerPadding: 12,
        titlePadding: 10,
        titleMarginBottom: 6,
        titleBorderBottom: 'none',
        borderRadiusLG: 14,
        boxShadowSecondary: p.shadowMd,
      },
      Tooltip: {
        maxWidth: 320,
        colorBgSpotlight: isDark ? '#48484A' : '#1D1D1F',
        borderRadius: 8,
      },
      Collapse: {
        headerBg: 'transparent',
        contentBg: 'transparent',
        borderlessContentBg: 'transparent',
        headerPadding: '8px 0',
        contentPadding: '0',
        borderlessContentPadding: '0',
      },
      Descriptions: {
        labelBg: p.secondary,
        labelColor: p.textSecondary,
        contentColor: p.text,
        titleColor: p.text,
        itemPaddingBottom: 8,
        itemPaddingEnd: 12,
      },
      Pagination: {
        itemSize: 32,
        itemSizeSM: 28,
        borderRadius: 8,
        itemActiveBg: p.fill,
        itemBg: 'transparent',
        itemLinkBg: 'transparent',
      },
      Result: {
        titleFontSize: 20,
        subtitleFontSize: 13,
      },
      Calendar: {
        fullBg: p.panel,
        fullPanelBg: p.panel,
        itemActiveBg: p.accentSoft,
      },
      DatePicker: {
        cellHoverBg: p.fill,
        cellActiveWithRangeBg: p.accentSoft,
        cellHoverWithRangeBg: p.accentSoft,
        cellBgDisabled: p.secondary,
        cellRangeBorderColor: p.accent,
        borderRadius: 10,
        borderRadiusSM: 8,
        controlHeight: 34,
        controlHeightSM: 28,
      },
      Radio: {
        radioSize: 16,
        dotSize: 7,
        radioColor: p.accent,
        buttonBg: p.panel,
        buttonCheckedBg: p.accentSoft,
        buttonColor: p.text,
        wrapperMarginInlineEnd: 14,
      },
      Spin: {
        dotSize: 20,
        dotSizeSM: 14,
        dotSizeLG: 26,
      },
    },
  }
}
