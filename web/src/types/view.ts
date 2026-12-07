/**
 * 数据展示（模板看板）的前端类型。
 *
 * 与后端 `GET /api/tasks/:id/view` 的返回一一对应；所有格式化都在 Rust 侧做完，
 * 这里只负责把字符串摆到界面上（前端不做取值/格式化，保证与单测口径一致）。
 */

export type ViewTone = 'ok' | 'warn' | 'danger' | 'muted' | 'brand' | string

export interface ResolvedItem {
  label: string
  text: string
  /** 悬停时显示的完整值（比如没缩写的数字）。 */
  full?: string
  percent?: number
  /** 已格式化好的百分比（`39.62%`），用粗体/主色展示。 */
  percentText?: string | null
  tone?: ViewTone
  /** 值下面那行小字（每个窗口列自己的「重置」时间等）。 */
  sub?: string | null
}

export type BlockKind = 'kpi' | 'fields' | 'table' | 'status' | 'trend' | 'text'

export interface TrendPoint {
  t: number
  v: number
  x: number
  y: number
}

export interface TableCell {
  text: string
  full?: string | null
  percent?: number | null
  /** 已格式化好的百分比（`39.62%`），用粗体/主色展示。 */
  percentText?: string | null
  tone?: ViewTone | null
  /** 值下面那行小字（每个窗口列自己的「重置」时间等）。 */
  sub?: string | null
}

export interface ResolvedBlock {
  kind: BlockKind
  title?: string | null
  body: {
    items?: ResolvedItem[]
    columns?: string[]
    rows?: TableCell[][]
    emptyText?: string
    item?: ResolvedItem
    label?: string | null
    points?: TrendPoint[]
    min?: number | null
    max?: number | null
    unit?: string | null
    text?: string
  }
}

export interface ViewSample {
  logId: number
  executedAt: number
  status: number | null
  durationMs: number | null
  ok: boolean
}

export interface TaskView {
  enabled: boolean
  template?: { id: string | null; name: string | null; builtin: boolean }
  sample?: ViewSample | null
  card: ResolvedItem[]
  blocks: ResolvedBlock[]
  warnings: string[]
  stale: boolean
}

export interface ViewTemplateRow {
  id: string
  name: string
  description: string | null
  builtin: boolean
  updatedAt: number
  taskCount: number
  /** 模板 JSON 全文（编辑器与卡片候选指标要用）。 */
  template: string
  /** 模板内容解析失败时的中文说明（正常为 null）。 */
  issue: string | null
}

export interface TemplateIssuesResponse {
  error: string
  issues: string[]
}
