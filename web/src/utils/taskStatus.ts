import type { Task } from '@/types/task'
import { pauseStateOf } from './format'

export type TaskStatusKind = 'running' | 'paused' | 'stopped' | 'active'

/**
 * 任务卡要表达的状态：执行中 > 暂停中 > 已停止 > 已启用。
 *
 * 复制出来的新任务默认是 `stopped`（`TaskForm` 的 copyDraft 分支），
 * 这个判定直接决定卡片是否灰化，所以单独抽出来并加测试。
 */
export function taskStatusKind(
  task: Pick<Task, 'status' | 'running' | 'paused_from' | 'paused_until'>,
  now = Date.now(),
): TaskStatusKind {
  if (task.status !== 'active') return 'stopped'
  if (task.running) return 'running'
  const pause = pauseStateOf(task, now)
  if (pause?.started) return 'paused'
  return 'active'
}
