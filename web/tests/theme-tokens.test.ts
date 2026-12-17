import { describe, expect, it } from 'vitest'
import { theme as antTheme } from 'antdv-next'
import { antThemeFor, applyCssTokens, cssTokensFor } from '@/theme/tokens'

describe('Apple 风格设计令牌', () => {
  it('浅色 / 深色暴露同一套 CSS 变量（防止换主题时漏掉某个变量）', () => {
    const light = Object.keys(cssTokensFor('light')).sort()
    const dark = Object.keys(cssTokensFor('dark')).sort()
    expect(dark).toEqual(light)
  })

  it('系统色分层：浅色 / 深色都有背景、表面、文本与强调色', () => {
    const light = cssTokensFor('light')
    const dark = cssTokensFor('dark')

    expect(light['--bg']).toBe('#F5F5F7')
    expect(light['--panel']).toBe('#FFFFFF')
    expect(light['--text']).toBe('#1D1D1F')
    expect(light['--accent']).toBe('#0071E3')

    expect(dark['--bg']).toBe('#000000')
    expect(dark['--panel']).toBe('#1C1C1E')
    expect(dark['--text']).toBe('#F5F5F7')
    expect(dark['--accent']).toBe('#0A84FF')

    // 背景不能等于表面，否则面板会「糊」在页面里。
    expect(light['--bg']).not.toBe(light['--panel'])
    expect(dark['--bg']).not.toBe(dark['--panel'])
  })

  it('ConfigProvider 主题用同一份色板（组件库统一下发）', () => {
    const light = antThemeFor('light')
    const dark = antThemeFor('dark')

    expect(light.algorithm).toBe(antTheme.defaultAlgorithm)
    expect(dark.algorithm).toBe(antTheme.darkAlgorithm)

    expect(light.token?.colorPrimary).toBe('#0071E3')
    expect(dark.token?.colorPrimary).toBe('#0A84FF')
    expect(light.token?.fontSize).toBe(13)
    expect(light.token?.borderRadius).toBe(10)
    expect(light.token?.controlHeight).toBe(34)

    expect(light.components?.Modal?.borderRadiusLG).toBe(20)
    expect(light.components?.Segmented?.trackBg).toBe(cssTokensFor('light')['--fill'])
    expect(dark.components?.Button?.defaultBg).toBe('#1C1C1E')
  })

  it('开关滑块在大小两种轨道里都严格上下居中', () => {
    const sw = antThemeFor('light').components?.Switch
    expect(sw).toBeTruthy()
    const padding = Number(sw?.trackPadding)
    expect(Number(sw?.trackHeight) - Number(sw?.handleSize)).toBe(padding * 2)
    expect(Number(sw?.trackHeightSM) - Number(sw?.handleSizeSM)).toBe(padding * 2)
  })

  it('减少动态效果时关闭组件库内置动画', () => {
    expect(antThemeFor('light').token?.motion).toBe(true)
    expect(antThemeFor('light', { reducedMotion: true }).token?.motion).toBe(false)
  })

  it('applyCssTokens 写到根元素并标记 data-theme', () => {
    const root = document.createElement('div')
    applyCssTokens('dark', root)
    expect(root.dataset.theme).toBe('dark')
    expect(root.style.getPropertyValue('--accent')).toBe('#0A84FF')
    expect(root.style.getPropertyValue('--panel')).toBe('#1C1C1E')
  })
})

/**
 * 源码里所有 `var(--name)` 都必须真能拿到值。
 * 以前这类问题只能靠视觉回归发现（变量拼错 → 颜色/圆角静默失效）。
 */
const styleSources = import.meta.glob('../src/**/*.{vue,css}', {
  query: '?raw',
  import: 'default',
  eager: true,
}) as Record<string, string>

describe('CSS 变量覆盖', () => {
  it('页面用到的每个 var(--...) 都在设计令牌里定义', () => {
    const defined = new Set(Object.keys(cssTokensFor('light')))
    const missing: string[] = []
    for (const [file, source] of Object.entries(styleSources)) {
      for (const match of source.matchAll(/var\((--[a-z0-9-]+)/gi)) {
        if (!defined.has(match[1])) missing.push(`${file}: ${match[1]}`)
      }
    }
    expect([...new Set(missing)]).toEqual([])
  })
})
