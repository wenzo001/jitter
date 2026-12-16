/**
 * 可变量高度的虚拟列表窗口计算（只做算术，不碰 DOM，方便单测）。
 *
 * 执行记录一次可能加载 5000 条（筛选 / 时间范围检索）。如果一次把所有
 * LogRow + Ant Tag 全部挂载，实测能吃掉数百 MB 内存。这里只渲染视口附近
 * 的行；行高先用估算值，真实高度由 ResizeObserver 量到后覆盖。
 */

export interface VirtualRange {
  /** 第一个要渲染的行下标 */
  start: number
  /** 最后一个要渲染的行下标 + 1 */
  end: number
  /** window 顶部距离整个滚动内容顶部的像素 */
  top: number
  /** 全部行加起来的估算/实测总高度 */
  total: number
}

/** offsets 长度必须是 heights.length + 1，且非递减。 */
export function buildOffsets(heights: number[]): number[] {
  const offsets = new Array<number>(heights.length + 1)
  offsets[0] = 0
  for (let i = 0; i < heights.length; i++) {
    offsets[i + 1] = offsets[i] + Math.max(0, heights[i] || 0)
  }
  return offsets
}

function upperBound(values: number[], target: number): number {
  let lo = 0
  let hi = values.length
  while (lo < hi) {
    const mid = (lo + hi) >>> 1
    if (values[mid] <= target) lo = mid + 1
    else hi = mid
  }
  return lo
}

/**
 * 根据 offsets 与滚动位置算出需要渲染的行区间。
 *
 * 行高可能暂时是估算值（未测量），offsets 变化后调用方会重新计算；
 * 因此这个函数只依赖当前已知的 offsets，不保存状态。
 */
export function virtualRange(
  offsets: number[],
  scrollTop: number,
  viewportHeight: number,
  overscan = 6,
): VirtualRange {
  const count = offsets.length - 1
  if (count <= 0) return { start: 0, end: 0, top: 0, total: 0 }

  const total = offsets[count]
  const extra = Math.max(0, Math.floor(overscan))
  const top = Math.min(Math.max(0, scrollTop), total)
  const bottom = Math.min(total, top + Math.max(0, viewportHeight))

  // 第一行：最后一个 offset <= top 的行（top 恰好落在两行之间时也成立）。
  const first = Math.min(count - 1, Math.max(0, upperBound(offsets, top) - 1))
  // 最后一行：offset <= bottom 的行。bottom 恰好落在行边界时会多算该行；
  // 这是有意的保守渲染（最多多一行，落在 overscan 预算内），不会漏行。
  const afterLast = Math.min(count, Math.max(0, upperBound(offsets, bottom) - 1))
  const start = Math.max(0, first - extra)
  const end = Math.min(count, Math.max(start + 1, afterLast + 1 + extra))

  return { start, end, top: offsets[start] ?? 0, total }
}
