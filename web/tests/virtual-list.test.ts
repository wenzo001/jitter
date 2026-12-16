import { describe, expect, it } from 'vitest'
import { buildOffsets, virtualRange } from '@/utils/virtual-list'

describe('virtualRange', () => {
  const offsets = buildOffsets([50, 70, 30])

  it('buildOffsets 生成前缀和且保持非递减', () => {
    expect(offsets).toEqual([0, 50, 120, 150])
    expect(buildOffsets([])).toEqual([0])
    expect(buildOffsets([0, 20, -5])).toEqual([0, 0, 20, 20])
  })

  it('视口在顶部时只覆盖可见行', () => {
    expect(virtualRange(offsets, 0, 60, 0)).toEqual({
      start: 0,
      end: 2,
      top: 0,
      total: 150,
    })
  })

  it('滚动到中间时按前缀和找到对应行', () => {
    expect(virtualRange(offsets, 60, 80, 0)).toEqual({
      start: 1,
      end: 3,
      top: 50,
      total: 150,
    })
  })

  it('滚动到最底部时仍包含最后一行', () => {
    expect(virtualRange(offsets, 100, 50, 0)).toEqual({
      start: 1,
      end: 3,
      top: 50,
      total: 150,
    })
  })

  it('overscan 向两侧扩展到相邻行', () => {
    expect(virtualRange(offsets, 60, 80, 1)).toEqual({
      start: 0,
      end: 3,
      top: 0,
      total: 150,
    })
  })

  it('视口下边界恰好落在行边界时，多包含下一行（保守渲染，不漏行）', () => {
    const fourRows = buildOffsets([50, 70, 30, 40])
    expect(virtualRange(fourRows, 100, 20, 0)).toEqual({
      start: 1,
      end: 3,
      top: 50,
      total: 190,
    })
  })

  it('空列表返回空窗口', () => {
    expect(virtualRange([0], 0, 800)).toEqual({ start: 0, end: 0, top: 0, total: 0 })
  })

  it('5000 行时窗口行数有界，不随列表长度增长', () => {
    const big = buildOffsets(Array.from({ length: 5000 }, () => 46))
    const range = virtualRange(big, 46 * 2000, 900, 6)
    expect(range.start).toBeGreaterThan(1900)
    expect(range.end).toBeLessThan(2150)
    expect(range.end - range.start).toBeLessThan(60)
    expect(range.total).toBe(5000 * 46)
  })
})
