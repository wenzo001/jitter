import { describe, expect, it } from 'vitest'
import { taskStatusKind } from '@/utils/taskStatus'

const base = {
  status: 'active' as const,
  running: false,
  paused_from: null as number | null,
  paused_until: null as number | null,
}

describe('任务卡状态判定', () => {
  it('停用优先：status=stopped 一律算已停止', () => {
    expect(taskStatusKind({ ...base, status: 'stopped' })).toBe('stopped')
    // 即使还挂着暂停区间，也按「已停止」展示。
    expect(
      taskStatusKind({ ...base, status: 'stopped', paused_from: 0, paused_until: 9_999_999_999_999 }),
    ).toBe('stopped')
  })

  it('执行中的任务不算暂停，哪怕暂停区间已开始', () => {
    expect(
      taskStatusKind({ ...base, running: true, paused_from: 0, paused_until: 9_999_999_999_999 }),
    ).toBe('running')
  })

  it('暂停区间已开始 → 暂停中', () => {
    expect(
      taskStatusKind({ ...base, paused_from: 1000, paused_until: 5000 }, 2000),
    ).toBe('paused')
  })

  it('暂停还没开始 / 已结束 → 仍是已启用', () => {
    expect(
      taskStatusKind({ ...base, paused_from: 3000, paused_until: 5000 }, 2000),
    ).toBe('active')
    expect(
      taskStatusKind({ ...base, paused_from: 1000, paused_until: 2000 }, 2001),
    ).toBe('active')
  })

  it('没有任何暂停区间 → 已启用', () => {
    expect(taskStatusKind(base)).toBe('active')
  })
})
