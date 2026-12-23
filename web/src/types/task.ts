import type { ResolvedItem } from './view'

export type ScheduleKind = 'daily' | 'interval'
export type TaskStatus = 'active' | 'stopped' | string

/** 上一次执行的结果归类。 */
export type RunOutcome = 'success' | 'failed' | 'condition_miss'

export interface TaskLastRun {
  id: number
  executedAt: number
  outcome: RunOutcome
  /** HTTP 状态码。 */
  status: number | null
  durationMs: number | null
  error: string | null
  /** 是否满足成功条件（1 = 满足）。 */
  matched: number | null
  /** 触发来源：scheduled / manual / startup。 */
  runSource: string | null
  kind: string
}

export interface Task {
  id: string
  name: string
  curl_command: string | null
  request_url: string
  request_method: string
  request_headers: string | null
  request_body: string | null
  request_options: string | null
  window_start: string
  window_end: string
  daily_jitter_minutes: number
  schedule_kind: ScheduleKind
  interval_seconds: number | null
  interval_jitter_seconds: number
  interval_start_at: number | null
  status: TaskStatus
  next_run_at: number | null
  paused_from: number | null
  paused_until: number | null
  created_at: number
  updated_at: number
  sort_order: number
  notify_enabled: number
  notify_curl_command: string | null
  notify_url: string | null
  notify_method: string | null
  notify_headers: string | null
  notify_body: string | null
  notify_options: string | null
  precheck_enabled: number
  precheck_curl_command: string | null
  precheck_url: string | null
  precheck_method: string | null
  precheck_headers: string | null
  precheck_body: string | null
  precheck_options: string | null
  precheck_expect_status: number | null
  precheck_expr: string | null
  precheck_weekdays: string | null
  precheck_time_start: string | null
  precheck_time_end: string | null
  precheck_require_ac: number
  /** 必须已连接网络（WiFi 或网线）才执行；0 = 不限制。 */
  precheck_require_network: number
  /** 这个任务自己的日志保留天数；null = 跟随全局设置，0 = 永久保留。 */
  log_retention_days: number | null
  precheck_ip_pattern: string | null
  /** 工作日 / 休息日条件：workday / offday；null 表示不限制。 */
  precheck_day_type: 'workday' | 'offday' | null
  run_on_startup: number
  expect_status: number | null
  expect_body: string | null
  expect_expr: string | null
  schedule_description: string
  running: boolean
  running_since: number | null
  schedule_error: string | null
  /** 上一次执行（没有执行过时为 null）。 */
  last_run: TaskLastRun | null
  /** 数据展示：1 = 开启（任务卡显示指标徽标、右栏显示看板）。 */
  view_enabled: number
  view_template_id: string | null
  view_template: string | null
  /** 任务卡上显示哪几个指标（JSON 数组字符串）。 */
  view_card_fields: string | null
  /** 后端算好的任务卡指标（仅列表接口返回；解析失败为 null）。 */
  view_card?: ResolvedItem[] | null
  view_card_error?: string | null
}

export interface TaskPayload {
  name: string
  schedule_kind: ScheduleKind
  mode: 'curl' | 'structured'
  notify_enabled: boolean
  precheck_enabled: boolean
  run_on_startup: boolean
  window_start?: string
  window_end?: string
  daily_jitter_minutes?: number
  interval_seconds?: number
  interval_jitter_seconds?: number
  interval_start_at?: number
  curl?: string
  url?: string
  method?: string
  headers?: string
  body?: string
  /** 主请求高级选项（camelCase RequestOptions）；旧后端忽略。 */
  request_options?: Record<string, unknown>
  /** 前置请求高级选项。 */
  precheck_options?: Record<string, unknown>
  /** 通知请求高级选项。 */
  notify_options?: Record<string, unknown>
  /** 更新任务时的乐观并发校验；与当前 updated_at 不同返回 409。 */
  expected_updated_at?: number
  notify_curl?: string
  expect_status?: number
  expect_body?: string
  expect_expr?: string
  precheck_weekdays?: number[]
  precheck_time_start?: string
  precheck_time_end?: string
  precheck_curl?: string
  precheck_ip_pattern?: string
  precheck_require_ac?: boolean
  /** 必须已连接网络（WiFi 或网线）才执行。 */
  precheck_require_network?: boolean
  /** 这个任务的日志保留天数；不传 / null = 跟随全局设置，0 = 永久保留。 */
  log_retention_days?: number | null
  /** 工作日 / 休息日条件（法定节假日数据判断）。 */
  precheck_day_type?: 'workday' | 'offday'
  /** 复制创建时初始状态；后端约定 'stopped' = 建好但不启用。 */
  status?: 'active' | 'stopped'
  precheck_expect_status?: number
  precheck_expr?: string
  /** 数据展示（看板）。 */
  view_enabled?: boolean
  /** 任务自带的模板 JSON（用户自己填）。 */
  view_template?: string
  view_template_id?: string | null
  view_card_fields?: string[]
}

export type LogKind = 'task' | 'notify' | 'missed' | 'skipped' | string

export interface LogSummary {
  id: number
  task_id: string
  executed_at: number
  request_url: string | null
  request_method: string | null
  response_status: number | null
  duration_ms: number | null
  error: string | null
  aborted: number
  kind: LogKind
  parent_log_id: number | null
  matched: number | null
  run_source: 'scheduled' | 'manual' | 'startup' | null
  /** 附属通知：API 聚合到父任务行，通知本身不再单独成行。列表给摘要，详情给完整行。 */
  notify?: LogSummary &
    Partial<Pick<LogDetail, 'request_headers' | 'request_body' | 'response_headers' | 'response_body'>>
}

export interface LogDetail extends LogSummary {
  request_headers: string | null
  request_body: string | null
  response_headers: string | null
  response_body: string | null
}

export interface LogsResponse {
  logs: LogSummary[]
  has_more: boolean
  retention_days: number
  /** 当前生效的结果筛选（all / success / failed / skipped）。 */
  outcome?: string
  /** 该筛选口径下、保留窗口内的匹配总数（不筛选时为 0）。 */
  matched_total?: number
}

export interface LogDetailResponse {
  log: LogDetail
}

export interface TaskResponse {
  task: Task
}

export interface TasksResponse {
  tasks: Task[]
}

export interface RunResult {
  ok: boolean
  status: number | null
  matched: boolean
  skipped: boolean
  error: string | null
  aborted: boolean
  durationMs: number | null
  /** 仅当通知请求真实拿到 HTTP 2xx 才为 true；旧响应可能缺省。 */
  notifySent?: boolean
  /** 通知请求的 HTTP 状态码（未发出通知时为 null）。 */
  notifyStatus?: number | null
  /** 通知失败原因（成功或未通知时为 null）。 */
  notifyError?: string | null
}

export interface SchedulePreviewRequest {
  schedule_kind: ScheduleKind
  window_start?: string
  window_end?: string
  daily_jitter_minutes?: number
  interval_seconds?: number
  interval_jitter_seconds?: number
  interval_start_at?: number
  count: number
}

export interface SchedulePreviewResponse {
  kind: ScheduleKind
  next: number[]
  window: { start: string; end: string; instant: boolean } | null
  jitter_minutes: number
  description: string
}
