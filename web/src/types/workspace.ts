/**
 * 接口调试工作区 · 数据模型与纯函数辅助。
 *
 * 字段名与 JSON 形状以 `.tmp/workspace-contract.md` 第 1/5 节为准（全部 camelCase）。
 * 本文件不依赖任何组件 / store，便于单元测试；只有 `httpDraftFromCurl` 会调用解析 API。
 */
import type { Task } from './task'
import type { TestBenchResult, TestSummary, TestStep } from './testbench'
import { parseCurl as parseCurlApi } from '@/api/workspace'

/* ============================================================
 * 1. 核心模型（契约第 1 节）
 * ============================================================ */

export type DraftSource = 'curl' | 'manual' | 'history' | 'saved' | 'task' | 'debug'
export type VariableType = 'string' | 'number' | 'boolean' | 'json'

export interface KeyValueRow {
  id: string
  name: string
  value: string
  enabled: boolean
  /** 导入时的原始 name=value / name:value / raw 片段；用户编辑后必须清空。 */
  raw: string | null
  /** Cookie/表单行原始是否有等号；null = 由 value 是否非空/默认 true 推导。 */
  hasEquals?: boolean | null
  source?: string | null
}

export interface AuthDraft {
  kind: 'none' | 'bearer' | 'basic' | 'custom'
  token: string
  username: string
  password: string
  customHeaderName: string
  customHeaderValue: string
}

export type BodyKind = 'none' | 'json' | 'raw' | 'form'

export interface BodyDraft {
  kind: BodyKind
  /** json / raw 的文本；form 模式为表格，不使用该字段。 */
  text: string
  form: KeyValueRow[]
}

export interface OptionsDraft {
  /** null = 继承全局；true/false = 显式。 */
  timeoutMs: number | null
  proxy: string
  proxyAuthorization: string
  followRedirects: boolean | null
  insecure: boolean | null
}

export interface DraftVariable {
  id: string
  name: string
  value: string
  type: VariableType
  enabled: boolean
}

export interface HttpDraft {
  schemaVersion: 1
  source: DraftSource
  /** 导入时的原始 cURL 原文，只在重新导入时替换；导出模板/实际 cURL 不修改它。 */
  rawCurl: string | null
  editorMode: 'params' | 'curl'
  method: string
  /** 不含查询串的 URL 基址（可含协议、主机、路径、片段）；Query 行独立保存。 */
  url: string
  query: KeyValueRow[]
  headers: KeyValueRow[]
  cookies: KeyValueRow[]
  auth: AuthDraft
  body: BodyDraft
  options: OptionsDraft
  /** 请求级变量，优先级最高。 */
  variables: DraftVariable[]
  environmentId: string | null
}

export interface ConditionDraft {
  weekdays: number[]
  timeStart: string
  timeEnd: string
  requireAc: boolean
  requireNetwork: boolean
  ipPattern: string
  dayType: '' | 'workday' | 'offday'
  expectStatus: string
  expr: string
}

/** 一次试跑的完整草稿：主请求、可选前置、可选通知、成功判定与执行条件。 */
export interface RequestDraft {
  schemaVersion: 1
  http: HttpDraft
  precheckEnabled: boolean
  /** 前置请求：启用时可为 null（仅有本地/主机条件）。 */
  precheck: HttpDraft | null
  conditions: ConditionDraft
  expectStatus: string
  expectBody: string
  expectExpr: string
  notifyEnabled: boolean
  /** 通知请求；启用时必须有值。sendNotify 永不持久化在草稿中。 */
  notify: HttpDraft | null
}

/* ---------------- 变量上下文 ---------------- */

export interface VariableEntry {
  scope: 'global' | 'environment' | 'request'
  scopeId: string | null
  name: string
  value: string
  type: VariableType
}

export interface VariableSnapshot {
  environmentId: string | null
  environmentName: string | null
  entries: VariableEntry[]
  takenAt: number
}

/* ---------------- 解析 / 预览 / 历史输出 ---------------- */

export interface FieldIssue {
  code: string
  field: string
  message: string
  hint?: string | null
  rowId?: string | null
}

export interface CurlParamInfo {
  flag: string
  kind: 'applied' | 'ignored' | 'rejected'
  detail: string
}

export interface HeaderPlanRow {
  rowId: string | null
  name: string
  value: string
  action: 'sent' | 'merged' | 'overridden' | 'ignored' | 'implicit'
  reason: string
}

export interface ResolvedRequest {
  method: string
  url: string
  headers: Array<{ name: string; value: string }>
  body: string | null
  options: {
    insecure: boolean | null
    redirect: 'follow' | 'manual' | null
    timeoutMs: number | null
    proxy: string | null
    proxyAuthorization: string | null
  }
  headerPlan: HeaderPlanRow[]
  /** 应用侧最终配置（已展开变量）的 Bash cURL；不可无损表达项写入 warnings。 */
  actualCurl: string
  /** 保留变量占位符的模板 cURL（只含启用项）。 */
  templateCurl: string
}

export interface PreviewResponse {
  ok: boolean
  main: ResolvedRequest | null
  precheck: ResolvedRequest | null
  notify: ResolvedRequest | null
  /** 实际参与本次解析的变量及其来源。 */
  variables: VariableEntry[]
  warnings: FieldIssue[]
  errors: FieldIssue[]
  /** 本次解析使用的变量快照（current 模式也返回，发送/保存历史时可直接存）。 */
  variableSnapshot: VariableSnapshot
}

export interface ParseDraftResult {
  draft: RequestDraft
  params: CurlParamInfo[]
  warnings: FieldIssue[]
  errors: FieldIssue[]
}

export interface PreviewRequest {
  draft: RequestDraft
  variableMode?: 'current' | 'snapshot'
  variableSnapshot?: VariableSnapshot
}

export interface TaskDraftInfo {
  id: string
  name: string
  updatedAt: number
}

export interface TaskDraftResponse {
  draft: RequestDraft
  warnings: FieldIssue[]
  task: TaskDraftInfo
}

/* ---------------- 历史 ---------------- */

export type HistoryOutcome =
  | 'pending'
  | 'success'
  | 'condition_miss'
  | 'failed'
  | 'skipped'
  | 'interrupted'

export interface HistorySummary {
  id: string
  attemptId: string
  createdAt: number
  finishedAt: number | null
  source: string
  taskId: string | null
  savedRequestId: string | null
  name: string
  method: string
  url: string
  status: number | null
  durationMs: number | null
  sent: boolean
  matched: boolean | null
  skipped: boolean
  outcome: HistoryOutcome | string
  error: string | null
  pinnedAt: number | null
  truncated: boolean
  bodyBytes: number
}

export interface HistoryResolved {
  main: ResolvedRequest | null
  precheck: ResolvedRequest | null
  notify: ResolvedRequest | null
  warnings: FieldIssue[]
  errors: FieldIssue[]
  variables: VariableEntry[]
}

export interface HistoryDetail extends HistorySummary {
  draft: RequestDraft | null
  variableSnapshot: VariableSnapshot | null
  resolved: HistoryResolved | null
  summary: TestSummary | null
  steps: TestStep[]
  responseBody: string | null
  responseHeaders: Record<string, string> | null
  requestHeaders: Record<string, string> | null
  requestBody: string | null
}

export interface HistoryListResponse {
  items: HistorySummary[]
  total: number
  page: number
  pageSize: number
  hasMore: boolean
}

export interface HistoryQuery {
  page?: number
  pageSize?: number
  q?: string
  method?: string
  taskId?: string
  savedRequestId?: string
  source?: string
  status?: string
  outcome?: string
  pinned?: boolean
  sort?: 'time' | 'pinned'
  from?: number
  to?: number
}

export interface HistoryPatch {
  pinned: boolean
}

export interface CleanupScope {
  keepDays?: number | null
  before?: number
  all?: boolean
  source?: string
  taskId?: string
  savedRequestId?: string
  includePinned?: boolean
}

export interface CleanupPreview {
  count: number
  bytes: number
  pinnedExcluded: number
  oldestCreatedAt: number | null
  newestCreatedAt: number | null
  scope: CleanupScope | null
}

export interface CleanupResult {
  deleted: number
  bytes: number
  pinnedExcluded: number
}

/* ---------------- 接口库 / 分组 ---------------- */

export interface Collection {
  id: string
  name: string
  sortOrder: number
  requestCount: number
  createdAt: number
  updatedAt: number
}

export interface SavedRequestSummary {
  id: string
  collectionId: string | null
  name: string
  notes: string
  method: string
  url: string
  version: number
  createdAt: number
  updatedAt: number
}

export interface SavedRequest extends SavedRequestSummary {
  draft: RequestDraft
}

export interface SavedRequestCreatePayload {
  name: string
  notes?: string
  collectionId?: string | null
  draft: RequestDraft
}

export interface SavedRequestUpdatePayload {
  name?: string
  notes?: string
  collectionId?: string | null
  draft?: RequestDraft
  version: number
}

export interface SavedRequestQuery {
  q?: string
  collectionId?: string | null
}

/* ---------------- 环境 / 变量 ---------------- */

export interface Environment {
  id: string
  name: string
  version: number
  createdAt: number
  updatedAt: number
  variableCount: number
  savedRequestCount: number
}

export interface VariableRow {
  id: string
  scope: 'global' | 'environment'
  environmentId: string | null
  name: string
  value: string
  type: VariableType
  sortOrder: number
}

export interface VariableInput {
  id?: string
  name: string
  value: string
  type?: VariableType
}

export interface SaveVariablesPayload {
  scope: 'global' | 'environment'
  environmentId?: string | null
  variables: VariableInput[]
}

export interface SaveVariablesResponse {
  variables?: VariableRow[]
  global?: VariableRow[]
  environment?: VariableRow[]
}

export interface DeleteEnvironmentResult {
  ok: boolean
  affectedRequests?: number
}

/* ---------------- 试跑（draft 模式） ---------------- */

export interface RunDraftPayload {
  mode: 'draft'
  draft: RequestDraft
  attemptId: string
  source?: string
  name?: string
  taskId?: string | null
  savedRequestId?: string | null
  variableMode?: 'current' | 'snapshot'
  variableSnapshot?: VariableSnapshot
  sendNotify?: boolean
}

/** `/api/test/run` 的 draft 模式响应；同时带 snake_case 与 camelCase 别名。 */
export interface RunDraftResponse {
  result: TestBenchResult
  test_run_id: number | null
  history_id: string | null
  history_saved: boolean
  history_error: string | null
  duplicate?: boolean
  sent?: boolean
  /** camelCase 别名（由 normalizeRunDraftResponse 保证总是有值）。 */
  historyId: string | null
  historySaved: boolean
  historyError: string | null
}

/** `/api/tasks/:id/request-history` 的响应形状同 HistoryListResponse。 */
export type TaskHistoryResponse = HistoryListResponse

/** 转换 / 同步到任务时交给 TaskForm / 同步器的固定值负载（与 lead 约定）。 */
export interface ResolvedTaskDraftPayload {
  name?: string
  main: ResolvedRequest
  precheck?: ResolvedRequest | null
  notify?: ResolvedRequest | null
  conditions: ConditionDraft
  expectStatus: string
  expectBody: string
  expectExpr: string
  precheckEnabled: boolean
  notifyEnabled: boolean
}

export interface TaskSyncSelection {
  main: boolean
  precheck: boolean
  judgment: boolean
  notify: boolean
}

export interface TaskSyncChange {
  group: 'main' | 'precheck' | 'judgment' | 'notify'
  field: string
  before: string
  after: string
  changed: boolean
}

export interface TaskSyncPlan {
  payload: Record<string, unknown>
  changes: TaskSyncChange[]
}

export type TaskSyncErrorKey =
  | 'main-missing'
  | 'precheck-missing'
  | 'precheck-conditions-empty'
  | 'precheck-expect-without-request'
  | 'notify-missing'
  | 'expect-status-invalid'
  | 'precheck-expect-status-invalid'

export interface RequestOptionsInput {
  insecure?: boolean | null
  redirect?: 'follow' | 'manual' | null
  timeoutMs?: number | null
  proxy?: string | null
  proxyAuthorization?: string | null
}

/* ============================================================
 * 2. 常量与默认构造
 * ============================================================ */

export const DRAFT_SCHEMA_VERSION = 1 as const
export const HTTP_METHODS = ['GET', 'POST', 'PUT', 'PATCH', 'DELETE', 'HEAD', 'OPTIONS'] as const
export const VARIABLE_TYPES: VariableType[] = ['string', 'number', 'boolean', 'json']
export const DRAFT_SOURCES: DraftSource[] = ['curl', 'manual', 'history', 'saved', 'task', 'debug']

let fallbackIdSeq = 0

/** 生成稳定唯一 ID；优先 crypto.randomUUID，降级到时间戳 + 计数器。 */
export function newRowId(prefix = 'row'): string {
  const cryptoObj = (globalThis as { crypto?: Crypto }).crypto
  if (cryptoObj && typeof cryptoObj.randomUUID === 'function') {
    return `${prefix}_${cryptoObj.randomUUID()}`
  }
  fallbackIdSeq += 1
  return `${prefix}_${Date.now().toString(36)}_${fallbackIdSeq.toString(36)}`
}

/** 每次发送 / 重跑都必须生成新的 attemptId。 */
export function newAttemptId(): string {
  const cryptoObj = (globalThis as { crypto?: Crypto }).crypto
  if (cryptoObj && typeof cryptoObj.randomUUID === 'function') return cryptoObj.randomUUID()
  return `att_${Date.now().toString(36)}_${newRowId('a')}`
}

export function createKeyValueRow(partial: Partial<KeyValueRow> = {}): KeyValueRow {
  const row: KeyValueRow = {
    id: partial.id ?? newRowId('row'),
    name: partial.name ?? '',
    value: partial.value ?? '',
    enabled: partial.enabled ?? true,
    raw: partial.raw ?? null,
    hasEquals: partial.hasEquals ?? null,
    source: partial.source ?? null,
  }
  return row
}

export function createEmptyAuthDraft(): AuthDraft {
  return {
    kind: 'none',
    token: '',
    username: '',
    password: '',
    customHeaderName: '',
    customHeaderValue: '',
  }
}

export function createEmptyBodyDraft(): BodyDraft {
  return { kind: 'none', text: '', form: [] }
}

export function createEmptyOptionsDraft(): OptionsDraft {
  return {
    timeoutMs: null,
    proxy: '',
    proxyAuthorization: '',
    followRedirects: null,
    insecure: null,
  }
}

export function createDraftVariable(partial: Partial<DraftVariable> = {}): DraftVariable {
  return {
    id: partial.id ?? newRowId('var'),
    name: partial.name ?? '',
    value: partial.value ?? '',
    type: partial.type ?? 'string',
    enabled: partial.enabled ?? true,
  }
}

export function createEmptyHttpDraft(partial: Partial<HttpDraft> = {}): HttpDraft {
  return normalizeHttpDraft(partial)
}

export function createEmptyConditionDraft(): ConditionDraft {
  return {
    weekdays: [],
    timeStart: '',
    timeEnd: '',
    requireAc: false,
    requireNetwork: false,
    ipPattern: '',
    dayType: '',
    expectStatus: '',
    expr: '',
  }
}

export function createEmptyDraft(source: DraftSource = 'manual'): RequestDraft {
  return {
    schemaVersion: DRAFT_SCHEMA_VERSION,
    http: createEmptyHttpDraft({ source }),
    precheckEnabled: false,
    precheck: null,
    conditions: createEmptyConditionDraft(),
    expectStatus: '',
    expectBody: '',
    expectExpr: '',
    notifyEnabled: false,
    notify: null,
  }
}

export function createEmptyVariableSnapshot(): VariableSnapshot {
  return { environmentId: null, environmentName: null, entries: [], takenAt: Date.now() }
}

/* ============================================================
 * 3. normalize / 克隆 / 等价
 * ============================================================ */

type Rec = Record<string, unknown>

function asRecord(value: unknown): Rec {
  return value && typeof value === 'object' && !Array.isArray(value) ? (value as Rec) : {}
}

function asString(value: unknown, fallback = ''): string {
  return typeof value === 'string' ? value : fallback
}

function asStringOrNull(value: unknown): string | null {
  return typeof value === 'string' ? value : null
}

/** 宽容字符串化：后端 / 历史数据里状态码等字段可能是数字。 */
function asScalarString(value: unknown, fallback = ''): string {
  if (typeof value === 'string') return value
  if (typeof value === 'number' && Number.isFinite(value)) return String(value)
  return fallback
}

function asBoolean(value: unknown, fallback: boolean): boolean {
  return typeof value === 'boolean' ? value : fallback
}

function asBoolOrNull(value: unknown): boolean | null {
  return typeof value === 'boolean' ? value : null
}

function asNumberOrNull(value: unknown): number | null {
  if (typeof value === 'number' && Number.isFinite(value)) return value
  if (typeof value === 'string' && value.trim() !== '') {
    const parsed = Number(value)
    if (Number.isFinite(parsed)) return parsed
  }
  return null
}

function asNumber(value: unknown, fallback = 0): number {
  return asNumberOrNull(value) ?? fallback
}

function isDraftSource(value: unknown): value is DraftSource {
  return typeof value === 'string' && (DRAFT_SOURCES as string[]).includes(value)
}

function isVariableType(value: unknown): value is VariableType {
  return value === 'string' || value === 'number' || value === 'boolean' || value === 'json'
}

function isAuthKind(value: unknown): value is AuthDraft['kind'] {
  return value === 'none' || value === 'bearer' || value === 'basic' || value === 'custom'
}

function isBodyKind(value: unknown): value is BodyKind {
  return value === 'none' || value === 'json' || value === 'raw' || value === 'form'
}

function normalizeRow(value: unknown, prefix = 'row'): KeyValueRow {
  const raw = asRecord(value)
  const out: KeyValueRow = {
    id: asString(raw.id) || newRowId(prefix),
    name: asString(raw.name),
    value: asString(raw.value),
    enabled: asBoolean(raw.enabled, true),
    raw: asStringOrNull(raw.raw),
    hasEquals: raw.hasEquals === true || raw.hasEquals === false ? raw.hasEquals : null,
    source: asStringOrNull(raw.source),
  }
  return out
}

export function normalizeRows(value: unknown): KeyValueRow[] {
  return Array.isArray(value) ? value.map((row) => normalizeRow(row)) : []
}

export function normalizeAuthDraft(value: unknown): AuthDraft {
  const raw = asRecord(value)
  return {
    kind: isAuthKind(raw.kind) ? raw.kind : 'none',
    token: asString(raw.token),
    username: asString(raw.username),
    password: asString(raw.password),
    customHeaderName: asString(raw.customHeaderName),
    customHeaderValue: asString(raw.customHeaderValue),
  }
}

export function normalizeBodyDraft(value: unknown): BodyDraft {
  const raw = asRecord(value)
  return {
    kind: isBodyKind(raw.kind) ? raw.kind : 'none',
    text: asString(raw.text),
    form: normalizeRows(raw.form),
  }
}

export function normalizeOptionsDraft(value: unknown): OptionsDraft {
  const raw = asRecord(value)
  let timeoutMs = asNumberOrNull(raw.timeoutMs)
  if (timeoutMs !== null) {
    timeoutMs = Math.max(1, Math.round(timeoutMs))
  }
  return {
    timeoutMs,
    proxy: asString(raw.proxy),
    proxyAuthorization: asString(raw.proxyAuthorization),
    followRedirects: asBoolOrNull(raw.followRedirects),
    insecure: asBoolOrNull(raw.insecure),
  }
}

export function normalizeDraftVariables(value: unknown): DraftVariable[] {
  if (!Array.isArray(value)) return []
  return value.map((item) => {
    const raw = asRecord(item)
    return createDraftVariable({
      id: asString(raw.id) || undefined,
      name: asString(raw.name),
      value: asString(raw.value),
      type: isVariableType(raw.type) ? raw.type : 'string',
      enabled: asBoolean(raw.enabled, true),
    })
  })
}

export function normalizeHttpDraft(value: unknown): HttpDraft {
  const raw = asRecord(value)
  const environmentId = asStringOrNull(raw.environmentId)
  return {
    schemaVersion: DRAFT_SCHEMA_VERSION,
    source: isDraftSource(raw.source) ? raw.source : 'manual',
    rawCurl: asStringOrNull(raw.rawCurl),
    editorMode: raw.editorMode === 'curl' ? 'curl' : 'params',
    method: (asString(raw.method, 'GET').trim() || 'GET').toUpperCase(),
    url: asString(raw.url),
    query: normalizeRows(raw.query),
    headers: normalizeRows(raw.headers),
    cookies: normalizeRows(raw.cookies),
    auth: normalizeAuthDraft(raw.auth),
    body: normalizeBodyDraft(raw.body),
    options: normalizeOptionsDraft(raw.options),
    variables: normalizeDraftVariables(raw.variables),
    environmentId: environmentId && environmentId.trim() !== '' ? environmentId : null,
  }
}

export function normalizeConditionDraft(value: unknown): ConditionDraft {
  const raw = asRecord(value)
  const weekdays = Array.isArray(raw.weekdays)
    ? raw.weekdays
        .map((day) => Number(day))
        .filter((day) => Number.isInteger(day) && day >= 0 && day <= 6)
    : []
  const dayType = raw.dayType === 'workday' || raw.dayType === 'offday' ? raw.dayType : ''
  return {
    weekdays: Array.from(new Set(weekdays)),
    timeStart: asString(raw.timeStart),
    timeEnd: asString(raw.timeEnd),
    requireAc: asBoolean(raw.requireAc, false),
    requireNetwork: asBoolean(raw.requireNetwork, false),
    ipPattern: asString(raw.ipPattern),
    dayType,
    expectStatus: asScalarString(raw.expectStatus),
    expr: asString(raw.expr),
  }
}

export function normalizeRequestDraft(value: unknown): RequestDraft {
  const raw = asRecord(value)
  const precheckRaw = raw.precheck
  const notifyRaw = raw.notify
  return {
    schemaVersion: DRAFT_SCHEMA_VERSION,
    http: normalizeHttpDraft(raw.http),
    precheckEnabled: asBoolean(raw.precheckEnabled, false),
    precheck:
      precheckRaw === null || precheckRaw === undefined ? null : normalizeHttpDraft(precheckRaw),
    conditions: normalizeConditionDraft(raw.conditions),
    expectStatus: asScalarString(raw.expectStatus),
    expectBody: asString(raw.expectBody),
    expectExpr: asString(raw.expectExpr),
    notifyEnabled: asBoolean(raw.notifyEnabled, false),
    notify: notifyRaw === null || notifyRaw === undefined ? null : normalizeHttpDraft(notifyRaw),
  }
}

/** 深拷贝草稿（草稿是纯 JSON，不保留函数 / 响应式代理）。 */
export function cloneDraft<T = RequestDraft>(draft: T): T {
  return JSON.parse(JSON.stringify(draft)) as T
}

/** 键排序后的稳定 JSON，用于比较「是否有未保存修改」与预览版本。 */
export function stableStringify(value: unknown): string {
  if (value === undefined) return 'null'
  if (value === null || typeof value !== 'object') return JSON.stringify(value) ?? 'null'
  if (Array.isArray(value)) return `[${value.map((item) => stableStringify(item)).join(',')}]`
  const record = value as Rec
  const keys = Object.keys(record)
    .filter((key) => record[key] !== undefined)
    .sort()
  return `{${keys.map((key) => `${JSON.stringify(key)}:${stableStringify(record[key])}`).join(',')}}`
}

/** 草稿规范化后的指纹（用于 baseline / 预览失效）。 */
export function draftFingerprint(draft: RequestDraft): string {
  return stableStringify(normalizeRequestDraft(draft))
}

/** 两个草稿在语义上是否等价（忽略对象键顺序，补齐默认值）。 */
export function isDraftEqual(a: unknown, b: unknown): boolean {
  return draftFingerprint(normalizeRequestDraft(a)) === draftFingerprint(normalizeRequestDraft(b))
}

export function cloneHttpDraft(http: HttpDraft): HttpDraft {
  return cloneDraft(http)
}

/* ============================================================
 * 4. 变量：解析引用 / 校验 / 提取替换
 * ============================================================ */

/** 匹配 `{{name}}` 引用（不匹配 `\{{` 转义）。 */
const VARIABLE_REF_RE = /\{\{\s*([^{}\s]+)\s*\}\}/g

export interface VariableRef {
  name: string
  start: number
  end: number
}

/** 列出文本中的变量引用（不识别转义 `\{{`：其后的 `{{` 被 `\` 转义，不应计入）。 */
export function variableRefs(text: string): VariableRef[] {
  const refs: VariableRef[] = []
  if (!text) return refs
  VARIABLE_REF_RE.lastIndex = 0
  let match: RegExpExecArray | null
  while ((match = VARIABLE_REF_RE.exec(text)) !== null) {
    const start = match.index
    // 奇数个反斜杠紧邻 `{{` 表示被转义的字面量。
    let backslashes = 0
    for (let i = start - 1; i >= 0 && text[i] === '\\'; i -= 1) backslashes += 1
    if (backslashes % 2 === 1) continue
    refs.push({ name: match[1], start, end: start + match[0].length })
  }
  return refs
}

/** 文本中引用的变量名（按出现顺序去重）。 */
export function collectVariableNames(text: string): string[] {
  const seen = new Set<string>()
  const names: string[] = []
  for (const ref of variableRefs(text)) {
    if (!seen.has(ref.name)) {
      seen.add(ref.name)
      names.push(ref.name)
    }
  }
  return names
}

/** 草稿中所有请求字段引用到的变量名（含启用项 + 请求级变量值中的引用）。 */
export function collectDraftVariableNames(draft: RequestDraft): string[] {
  const text: string[] = []
  const pushHttp = (http: HttpDraft | null) => {
    if (!http) return
    text.push(http.url)
    for (const row of http.query) if (row.enabled) text.push(row.name, row.value)
    for (const row of http.headers) if (row.enabled) text.push(row.name, row.value)
    for (const row of http.cookies) if (row.enabled) text.push(row.name, row.value)
    const auth = http.auth
    if (auth.kind === 'bearer') text.push(auth.token)
    else if (auth.kind === 'basic') text.push(auth.username, auth.password)
    else if (auth.kind === 'custom') {
      text.push(auth.customHeaderName, auth.customHeaderValue)
    }
    if (http.body.kind === 'json' || http.body.kind === 'raw') text.push(http.body.text)
    if (http.body.kind === 'form') {
      for (const row of http.body.form) if (row.enabled) text.push(row.name, row.value)
    }
    for (const variable of http.variables) if (variable.enabled) text.push(variable.value)
  }
  pushHttp(draft.http)
  if (draft.precheckEnabled) pushHttp(draft.precheck)
  if (draft.notifyEnabled) pushHttp(draft.notify)
  const seen = new Set<string>()
  const out: string[] = []
  for (const name of text.flatMap((item) => collectVariableNames(item))) {
    if (!seen.has(name)) {
      seen.add(name)
      out.push(name)
    }
  }
  return out
}

/** 变量名合法性：非空、不含空白与花括号。 */
export function isValidVariableName(name: string): boolean {
  return name.length > 0 && name.length <= 100 && !/[\s{}]/.test(name)
}

export function isValidVariableValue(value: string, type: VariableType): boolean {
  if (type === 'string') return true
  if (type === 'number') {
    return value.trim() !== '' && Number.isFinite(Number(value.trim()))
  }
  if (type === 'boolean') return value === 'true' || value === 'false'
  if (type === 'json') {
    if (value.trim() === '') return false
    try {
      JSON.parse(value)
      return true
    } catch {
      return false
    }
  }
  return false
}

export function countLiteralOccurrences(text: string, literal: string): number {
  if (!text || !literal) return 0
  let count = 0
  let from = 0
  for (;;) {
    const index = text.indexOf(literal, from)
    if (index === -1) break
    count += 1
    from = index + literal.length
  }
  return count
}

export interface ReplaceLiteralOptions {
  /** 默认 true：替换全部匹配；false：只替换第一处。 */
  all?: boolean
}

export interface ReplaceLiteralResult {
  text: string
  count: number
}

/**
 * 把文本中的字面量替换为 `{{variableName}}`。
 * 已有 `{{...}}` 变量表达式的内部不会被替换（避免 `{{{{x}}}}` 这类破坏）。
 * 返回实际替换次数，供「提取变量」展示匹配数。
 */
function replaceLiteralCore(
  text: string,
  literal: string,
  placeholder: string,
  all: boolean,
): ReplaceLiteralResult {
  if (!text || !literal) return { text, count: 0 }
  let result = ''
  let cursor = 0
  let count = 0
  let match: RegExpExecArray | null
  VARIABLE_REF_RE.lastIndex = 0
  const replaceSegment = (segment: string): string => {
    if (!segment || count > 0 && !all) return segment
    let out = ''
    let from = 0
    for (;;) {
      const index = segment.indexOf(literal, from)
      if (index === -1) {
        out += segment.slice(from)
        break
      }
      out += segment.slice(from, index) + placeholder
      count += 1
      from = index + literal.length
      if (!all) {
        out += segment.slice(from)
        break
      }
    }
    return out
  }
  while ((match = VARIABLE_REF_RE.exec(text)) !== null) {
    let backslashes = 0
    for (let i = match.index - 1; i >= 0 && text[i] === '\\'; i -= 1) backslashes += 1
    if (backslashes % 2 === 1) continue
    result += replaceSegment(text.slice(cursor, match.index))
    result += match[0]
    cursor = match.index + match[0].length
  }
  result += replaceSegment(text.slice(cursor))
  return { text: result, count }
}

/**
 * 把文本中的字面量替换为 `{{variableName}}`（用于「提取为变量」）。
 * 已有 `{{...}}` 变量表达式的内部不会被替换（避免 `{{{{x}}}}` 这类破坏）。
 */
export function replaceLiteralInText(
  text: string,
  literal: string,
  variableName: string,
  options: ReplaceLiteralOptions = {},
): ReplaceLiteralResult {
  return replaceLiteralCore(text, literal, `{{${variableName}}}`, options.all !== false)
}

/**
 * 普通查找替换：同样的变量表达式保护规则，但替换成字面文本（不包 `{{}}`）。
 * KeyValueEditor 的「查找替换」使用它，避免把替换词误当成变量名。
 */
export function replacePlainLiteralInText(
  text: string,
  literal: string,
  replacement: string,
  options: ReplaceLiteralOptions = {},
): ReplaceLiteralResult {
  return replaceLiteralCore(text, literal, replacement, options.all !== false)
}

export type ExtractFieldPath = 'url' | 'bodyText' | 'authToken' | 'authUsername' | 'authPassword'

export type HttpTableKey = 'query' | 'headers' | 'cookies' | 'form'

/** 提取变量的替换范围：当前字段 / 当前行 / 当前表全部行 / 整个主请求。 */
export type ExtractScope = 'field' | 'row' | 'table' | 'all'

export interface ExtractTarget {
  literal: string
  variableName: string
  scope: ExtractScope
  /** 当前操作的表格（form 表示 body.form）。 */
  table?: HttpTableKey
  rowId?: string
  /** 行内字段；默认 both（名称和值都替换）。 */
  rowField?: 'name' | 'value' | 'both'
  /** 文本型字段路径（URL / JSON / raw 正文 / 认证字段）。 */
  path?: ExtractFieldPath
}

export interface ExtractResult {
  draft: RequestDraft
  count: number
}

/** 编辑器发出「提取变量」请求：只描述来源，名称/作用域/范围由弹窗选择。 */
export interface ExtractVariableRequest {
  literal: string
  source: 'url' | 'body' | 'row' | 'header' | 'cookie' | 'query' | 'form'
  table?: HttpTableKey
  rowId?: string
  rowField?: 'name' | 'value' | 'both'
  path?: ExtractFieldPath
  suggestedName?: string
}

/** cURL 视图的编辑会话（由 store 持有，跨页签保留输入与错误）。 */
export interface CurlEditorState {
  /** 当前 cURL 源码（用户正在编辑的文本）。 */
  text: string
  params: CurlParamInfo[]
  warnings: FieldIssue[]
  errors: FieldIssue[]
  parsing: boolean
  /** 当前文本与已应用草稿的 rawCurl 不同（未应用或解析失败）。 */
  unapplied: boolean
}

function replaceRowField(
  row: KeyValueRow,
  literal: string,
  variableName: string,
  field: 'name' | 'value' | 'both',
): number {
  let count = 0
  if (field === 'name' || field === 'both') {
    const replaced = replaceLiteralInText(row.name, literal, variableName)
    row.name = replaced.text
    count += replaced.count
  }
  if (field === 'value' || field === 'both') {
    const replaced = replaceLiteralInText(row.value, literal, variableName)
    row.value = replaced.text
    count += replaced.count
  }
  // 用户编辑后必须清空导入原始片段，保证未编辑原样输出。
  if (count > 0) row.raw = null
  return count
}

function replaceRows(
  rows: KeyValueRow[],
  literal: string,
  variableName: string,
  onlyRowId?: string,
): number {
  let count = 0
  for (const row of rows) {
    if (onlyRowId !== undefined && row.id !== onlyRowId) continue
    count += replaceRowField(row, literal, variableName, 'both')
  }
  return count
}

/**
 * 把草稿中指定范围内的字面量替换为 `{{variableName}}`。
 * 纯函数：不添加变量定义（调用方决定把变量放请求级还是保存到全局/环境）。
 */
export function extractLiteralToVariable(draft: RequestDraft, target: ExtractTarget): ExtractResult {
  const next = cloneDraft(draft)
  const { literal, variableName, scope } = target
  if (!literal || !isValidVariableName(variableName)) return { draft: next, count: 0 }
  let count = 0
  const http = next.http

  const replaceScalar = (value: string): string => {
    const replaced = replaceLiteralInText(value, literal, variableName)
    count += replaced.count
    return replaced.text
  }

  const replaceTextPaths = (paths: ExtractFieldPath[]): void => {
    for (const path of paths) {
      if (path === 'url') http.url = replaceScalar(http.url)
      else if (path === 'bodyText') http.body.text = replaceScalar(http.body.text)
      else if (path === 'authToken') http.auth.token = replaceScalar(http.auth.token)
      else if (path === 'authUsername') http.auth.username = replaceScalar(http.auth.username)
      else if (path === 'authPassword') http.auth.password = replaceScalar(http.auth.password)
    }
  }

  if (scope === 'all') {
    http.url = replaceScalar(http.url)
    count += replaceRows(http.query, literal, variableName)
    count += replaceRows(http.headers, literal, variableName)
    count += replaceRows(http.cookies, literal, variableName)
    if (http.body.kind === 'form') {
      count += replaceRows(http.body.form, literal, variableName)
    } else {
      http.body.text = replaceScalar(http.body.text)
    }
    if (http.auth.kind === 'bearer' || http.auth.kind === 'custom') {
      http.auth.token = replaceScalar(http.auth.token)
      http.auth.customHeaderValue = replaceScalar(http.auth.customHeaderValue)
    } else if (http.auth.kind === 'basic') {
      http.auth.username = replaceScalar(http.auth.username)
      http.auth.password = replaceScalar(http.auth.password)
    }
    return { draft: next, count }
  }

  if (scope === 'table') {
    const table = target.table
    if (!table) return { draft: next, count: 0 }
    if (table === 'query') count += replaceRows(http.query, literal, variableName)
    else if (table === 'headers') count += replaceRows(http.headers, literal, variableName)
    else if (table === 'cookies') count += replaceRows(http.cookies, literal, variableName)
    else if (table === 'form') count += replaceRows(http.body.form, literal, variableName)
    return { draft: next, count }
  }

  if (scope === 'row') {
    const table = target.table
    if (!table || !target.rowId) return { draft: next, count: 0 }
    const rows =
      table === 'query'
        ? http.query
        : table === 'headers'
          ? http.headers
          : table === 'cookies'
            ? http.cookies
            : http.body.form
    count += replaceRows(rows, literal, variableName, target.rowId)
    return { draft: next, count }
  }

  // scope === 'field'
  if (target.table && target.rowId) {
    const rows =
      target.table === 'query'
        ? http.query
        : target.table === 'headers'
          ? http.headers
          : target.table === 'cookies'
            ? http.cookies
            : http.body.form
    const row = rows.find((item) => item.id === target.rowId)
    if (row) {
      count += replaceRowField(
        row,
        literal,
        variableName,
        target.rowField && target.rowField !== 'both'
          ? target.rowField
          : target.rowField === 'both'
            ? 'both'
            : 'value',
      )
    }
    return { draft: next, count }
  }
  if (target.path) replaceTextPaths([target.path])
  return { draft: next, count }
}

/** 向草稿添加（或覆盖同名）请求级变量。 */
export function upsertDraftVariable(
  draft: RequestDraft,
  input: { name: string; value: string; type?: VariableType },
): RequestDraft {
  const next = cloneDraft(draft)
  const name = input.name.trim()
  if (!isValidVariableName(name)) return next
  const existing = next.http.variables.find((variable) => variable.name === name)
  if (existing) {
    existing.value = input.value
    existing.type = input.type ?? existing.type
    existing.enabled = true
  } else {
    next.http.variables.push(
      createDraftVariable({ name, value: input.value, type: input.type ?? 'string' }),
    )
  }
  return next
}

/* ============================================================
 * 5. JSON 树编辑辅助
 * ============================================================ */

export type JsonPath = Array<string | number>

export interface JsonErrorInfo {
  message: string
  line: number
  column: number
  position: number
}

export interface JsonParseOutcome {
  ok: boolean
  value?: unknown
  error?: JsonErrorInfo
}

function positionToLineColumn(text: string, position: number): { line: number; column: number } {
  const clamped = Math.max(0, Math.min(position, text.length))
  let line = 1
  let lineStart = 0
  for (let i = 0; i < clamped; i += 1) {
    if (text[i] === '\n') {
      line += 1
      lineStart = i + 1
    }
  }
  return { line, column: clamped - lineStart + 1 }
}

/** 解析 JSON；失败时尽量给出可读的行列位置（用于源码定位）。 */
export function parseJsonText(text: string): JsonParseOutcome {
  if (text.trim() === '') return { ok: false, error: { message: 'empty', line: 1, column: 1, position: 0 } }
  try {
    return { ok: true, value: JSON.parse(text) }
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error)
    const posMatch = /position\s+(\d+)/i.exec(message)
    let position = posMatch ? Number(posMatch[1]) : -1
    let line = 0
    let column = 0
    // 新版 V8 的报错同时带 (line X column Y)，优先采用它（position 有时指向末尾括号）。
    const lineMatch = /line\s+(\d+)\s+column\s+(\d+)/i.exec(message)
    if (lineMatch) {
      line = Number(lineMatch[1])
      column = Number(lineMatch[2])
    }
    // 部分 V8 版本只给 "Unexpected token '}' ... is not valid JSON"（没有 position/line）。
    // 兜底用出错 token 的首次出现位置定位，比直接指向文本末尾更有用。
    if (position < 0 && !lineMatch) {
      const tokenMatch =
        /Unexpected token '([^']+)'/.exec(message) ?? /Unexpected token (\S+)/.exec(message)
      if (tokenMatch) {
        const tokenIndex = text.indexOf(tokenMatch[1])
        if (tokenIndex >= 0) position = tokenIndex
      }
    }
    if (position < 0) position = Math.max(0, text.length)
    if (position < 0) position = Math.max(0, text.length)
    if (!line) {
      const computed = positionToLineColumn(text, position)
      line = computed.line
      column = computed.column
    }
    return { ok: false, error: { message, line, column, position } }
  }
}

export function isValidJsonText(text: string): boolean {
  return parseJsonText(text).ok
}

/** 尽力把 JSON 排版为 2 空格缩进；失败返回原文本。 */
export function prettyJsonText(text: string): string {
  const parsed = parseJsonText(text)
  if (!parsed.ok) return text
  try {
    return JSON.stringify(parsed.value, null, 2)
  } catch {
    return text
  }
}

export function jsonValueType(value: unknown): 'object' | 'array' | 'string' | 'number' | 'boolean' | 'null' {
  if (value === null) return 'null'
  if (Array.isArray(value)) return 'array'
  const kind = typeof value
  if (kind === 'object') return 'object'
  if (kind === 'string') return 'string'
  if (kind === 'number') return 'number'
  if (kind === 'boolean') return 'boolean'
  return 'null'
}

export function isJsonContainer(value: unknown): value is Record<string, unknown> | unknown[] {
  return value !== null && typeof value === 'object'
}

export function getJsonPath(root: unknown, path: JsonPath): unknown {
  let current: unknown = root
  for (const key of path) {
    if (current === null || typeof current !== 'object') return undefined
    if (Array.isArray(current)) current = current[Number(key)]
    else current = (current as Rec)[String(key)]
  }
  return current
}

function deepCloneJson<T>(value: T): T {
  if (value === undefined) return value
  return JSON.parse(JSON.stringify(value)) as T
}

/** 不可变地设置树上的值（对象新增键 / 数组替换元素）；路径不存在时自动补容器。 */
export function setJsonPath(root: unknown, path: JsonPath, value: unknown): unknown {
  if (path.length === 0) return deepCloneJson(value)
  const clone: unknown = deepCloneJson(root)
  let current: unknown = clone
  for (let i = 0; i < path.length - 1; i += 1) {
    const key = path[i]
    if (current === null || typeof current !== 'object') {
      current = typeof path[i + 1] === 'number' ? [] : {}
    }
    const container = current as Rec | unknown[]
    if (Array.isArray(container)) {
      const index = Number(key)
      if (container[index] === undefined || container[index] === null || typeof container[index] !== 'object') {
        container[index] = typeof path[i + 1] === 'number' ? [] : {}
      }
      current = container[index]
    } else {
      const prop = String(key)
      if (container[prop] === undefined || container[prop] === null || typeof container[prop] !== 'object') {
        container[prop] = typeof path[i + 1] === 'number' ? [] : {}
      }
      current = container[prop]
    }
  }
  const last = path[path.length - 1]
  if (Array.isArray(current)) current[Number(last)] = value
  else if (current && typeof current === 'object') (current as Rec)[String(last)] = value
  return clone
}

/** 不可变地删除树上的键 / 数组元素。 */
export function removeJsonPath(root: unknown, path: JsonPath): unknown {
  if (path.length === 0) return root
  const clone: unknown = deepCloneJson(root)
  let parent: unknown = clone
  for (let i = 0; i < path.length - 1; i += 1) {
    if (parent === null || typeof parent !== 'object') return clone
    parent = Array.isArray(parent) ? parent[Number(path[i])] : (parent as Rec)[String(path[i])]
  }
  if (parent === null || typeof parent !== 'object') return clone
  const last = path[path.length - 1]
  if (Array.isArray(parent)) parent.splice(Number(last), 1)
  else delete (parent as Rec)[String(last)]
  return clone
}

/** 在数组路径末尾追加一个元素；对象路径追加 key。 */
export function appendJsonValue(root: unknown, path: JsonPath, value: unknown): unknown {
  const target = getJsonPath(root, path)
  if (Array.isArray(target)) {
    return setJsonPath(root, [...path, target.length], value)
  }
  const nextPath = [...path, typeof value === 'number' ? 'value' : 'value']
  return setJsonPath(root, nextPath, value)
}

/* ============================================================
 * 6. 历史分组 / 排序
 * ============================================================ */

export interface HistoryDateGroup {
  key: string
  kind: 'pinned' | 'today' | 'yesterday' | 'earlier'
  /** 本地日期 YYYY-MM-DD；置顶分组为 null。 */
  dayKey: string | null
  items: HistorySummary[]
}

export function localDayKey(timestamp: number): string {
  const date = new Date(timestamp)
  const y = date.getFullYear()
  const m = String(date.getMonth() + 1).padStart(2, '0')
  const d = String(date.getDate()).padStart(2, '0')
  return `${y}-${m}-${d}`
}

/** 返回 'pinned' | 'today' | 'yesterday' | 'YYYY-MM-DD'。 */
export function historyDayKey(timestamp: number, now = Date.now()): string {
  const today = localDayKey(now)
  const day = localDayKey(timestamp)
  if (day === today) return 'today'
  const yesterday = localDayKey(now - 24 * 60 * 60 * 1000)
  if (day === yesterday) return 'yesterday'
  return day
}

/** 置顶优先（置顶时间倒序），其余按创建时间倒序；同时间按 ID 倒序，保证稳定。 */
export function compareHistory(a: HistorySummary, b: HistorySummary): number {
  if (a.pinnedAt !== null && b.pinnedAt === null) return -1
  if (a.pinnedAt === null && b.pinnedAt !== null) return 1
  if (a.pinnedAt !== null && b.pinnedAt !== null && a.pinnedAt !== b.pinnedAt) {
    return b.pinnedAt - a.pinnedAt
  }
  if (a.createdAt !== b.createdAt) return b.createdAt - a.createdAt
  return String(b.id).localeCompare(String(a.id))
}

/**
 * 把历史列表分成「置顶」+ 按本地日期分组（今天 / 昨天 / 更早的 YYYY-MM-DD）。
 * 置顶项只出现在置顶分组，不重复出现在日期分组。
 */
export function groupHistoryItems(items: HistorySummary[], now = Date.now()): HistoryDateGroup[] {
  const pinned = items.filter((item) => item.pinnedAt !== null).sort(compareHistory)
  const rest = items.filter((item) => item.pinnedAt === null)
  const groups: HistoryDateGroup[] = []
  if (pinned.length > 0) {
    groups.push({ key: 'pinned', kind: 'pinned', dayKey: null, items: pinned })
  }
  const byDay = new Map<string, HistorySummary[]>()
  for (const item of rest) {
    const day = localDayKey(item.createdAt)
    const bucket = byDay.get(day)
    if (bucket) bucket.push(item)
    else byDay.set(day, [item])
  }
  const days = Array.from(byDay.keys()).sort((a, b) => (a < b ? 1 : a > b ? -1 : 0))
  for (const day of days) {
    const bucket = byDay.get(day) ?? []
    const kind = historyDayKey(bucket[0].createdAt, now)
    groups.push({
      key: `day:${day}`,
      kind: kind === 'today' ? 'today' : kind === 'yesterday' ? 'yesterday' : 'earlier',
      dayKey: day,
      items: bucket.sort((a, b) => b.createdAt - a.createdAt || String(b.id).localeCompare(String(a.id))),
    })
  }
  return groups
}

/* ============================================================
 * 7. 历史 / 预览 / 任务草稿的容错规范化
 * ============================================================ */

function parseMaybeJson(value: unknown): unknown {
  if (typeof value !== 'string') return value
  const text = value.trim()
  if (!text) return null
  if (text[0] !== '{' && text[0] !== '[') return value
  try {
    return JSON.parse(text)
  } catch {
    return value
  }
}

function normalizeFieldIssue(value: unknown): FieldIssue {
  const raw = asRecord(value)
  return {
    code: asString(raw.code),
    field: asString(raw.field),
    message: asString(raw.message),
    hint: asStringOrNull(raw.hint) ?? undefined,
    rowId: asStringOrNull(raw.rowId) ?? undefined,
  }
}

function normalizeFieldIssues(value: unknown): FieldIssue[] {
  return Array.isArray(value) ? value.map(normalizeFieldIssue) : []
}

export function normalizeVariableEntry(value: unknown): VariableEntry {
  const raw = asRecord(value)
  const scope: VariableEntry['scope'] =
    raw.scope === 'global' || raw.scope === 'environment' || raw.scope === 'request'
      ? raw.scope
      : 'request'
  return {
    scope,
    scopeId: asStringOrNull(raw.scopeId),
    name: asString(raw.name),
    value: asString(raw.value),
    type: isVariableType(raw.type) ? raw.type : 'string',
  }
}

export function normalizeVariableSnapshot(value: unknown): VariableSnapshot {
  const raw = asRecord(value)
  const takenRaw = asNumberOrNull(raw.takenAt)
  return {
    environmentId: asStringOrNull(raw.environmentId),
    environmentName: asStringOrNull(raw.environmentName),
    entries: Array.isArray(raw.entries) ? raw.entries.map(normalizeVariableEntry) : [],
    takenAt: takenRaw ?? 0,
  }
}

export function normalizeResolvedRequest(value: unknown): ResolvedRequest | null {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return null
  const raw = asRecord(value)
  if (typeof raw.url !== 'string' && typeof raw.method !== 'string') return null
  const optionsRaw = asRecord(raw.options)
  const redirectRaw = optionsRaw.redirect
  const headers = Array.isArray(raw.headers)
    ? raw.headers.map((item) => {
        const header = asRecord(item)
        return { name: asString(header.name), value: asString(header.value) }
      })
    : []
  const headerPlan: HeaderPlanRow[] = Array.isArray(raw.headerPlan)
    ? raw.headerPlan.map((item) => {
        const plan = asRecord(item)
        const action = plan.action
        return {
          rowId: asStringOrNull(plan.rowId),
          name: asString(plan.name),
          value: asString(plan.value),
          action:
            action === 'sent' ||
            action === 'merged' ||
            action === 'overridden' ||
            action === 'ignored' ||
            action === 'implicit'
              ? action
              : 'sent',
          reason: asString(plan.reason),
        }
      })
    : []
  return {
    method: asString(raw.method, 'GET') || 'GET',
    url: asString(raw.url),
    headers,
    body: asStringOrNull(raw.body),
    options: {
      insecure: asBoolOrNull(optionsRaw.insecure),
      redirect: redirectRaw === 'follow' || redirectRaw === 'manual' ? redirectRaw : null,
      timeoutMs: asNumberOrNull(optionsRaw.timeoutMs),
      proxy: asStringOrNull(optionsRaw.proxy),
      proxyAuthorization: asStringOrNull(optionsRaw.proxyAuthorization),
    },
    headerPlan,
    actualCurl: asString(raw.actualCurl),
    templateCurl: asString(raw.templateCurl),
  }
}

export function normalizePreviewResponse(value: unknown): PreviewResponse {
  const raw = asRecord(value)
  return {
    ok: raw.ok === true,
    main: normalizeResolvedRequest(raw.main),
    precheck: normalizeResolvedRequest(raw.precheck),
    notify: normalizeResolvedRequest(raw.notify),
    variables: Array.isArray(raw.variables) ? raw.variables.map(normalizeVariableEntry) : [],
    warnings: normalizeFieldIssues(raw.warnings),
    errors: normalizeFieldIssues(raw.errors),
    variableSnapshot: normalizeVariableSnapshot(raw.variableSnapshot),
  }
}

export function normalizeParseDraftResult(value: unknown): ParseDraftResult {
  const raw = asRecord(value)
  return {
    draft: normalizeRequestDraft(parseMaybeJson(raw.draft) ?? raw.draft),
    params: Array.isArray(raw.params)
      ? raw.params.map((item) => {
          const param = asRecord(item)
          const kind = param.kind
          return {
            flag: asString(param.flag),
            kind: kind === 'ignored' || kind === 'rejected' ? kind : 'applied',
            detail: asString(param.detail),
          }
        })
      : [],
    warnings: normalizeFieldIssues(raw.warnings),
    errors: normalizeFieldIssues(raw.errors),
  }
}

export function normalizeTaskDraftResponse(value: unknown): TaskDraftResponse {
  const raw = asRecord(value)
  const task = asRecord(raw.task)
  return {
    draft: normalizeRequestDraft(parseMaybeJson(raw.draft) ?? raw.draft),
    warnings: normalizeFieldIssues(raw.warnings),
    task: {
      id: asString(task.id),
      name: asString(task.name),
      updatedAt: asNumberOrNull(task.updatedAt ?? task.updated_at) ?? 0,
    },
  }
}

export function normalizeRunDraftResponse(value: unknown): RunDraftResponse {
  const raw = asRecord(value)
  const result = asRecord(raw.result)
  const historyIdRaw = raw.historyId ?? raw.history_id
  const historyId = typeof historyIdRaw === 'string' && historyIdRaw !== '' ? historyIdRaw : null
  const historySavedRaw = raw.historySaved ?? raw.history_saved
  const historySaved = historySavedRaw === true
  const historyErrorRaw = raw.historyError ?? raw.history_error
  const historyError = typeof historyErrorRaw === 'string' ? historyErrorRaw : null
  return {
    result: {
      steps: Array.isArray(result.steps) ? (result.steps as TestStep[]) : [],
      summary: (result.summary && typeof result.summary === 'object'
        ? result.summary
        : {
            matched: false,
            skipped: false,
            status: null,
            error: null,
            totalMs: 0,
            notifySent: false,
            notifyFailed: false,
          }) as TestSummary,
    },
    test_run_id: asNumberOrNull(raw.test_run_id),
    history_id: historyId,
    history_saved: historySaved,
    history_error: historyError,
    duplicate: raw.duplicate === true,
    sent: raw.sent === true,
    historyId,
    historySaved,
    historyError,
  }
}

/** 把响应头 / 请求头（对象 / 键值数组 / JSON 字符串）转成 name→value 映射。 */
export function normalizeHeaderRecord(value: unknown): Record<string, string> | null {
  const parsed = parseMaybeJson(value)
  if (parsed === null || parsed === undefined) return null
  if (typeof parsed === 'string') return parsed.trim() === '' ? null : { '': parsed }
  if (Array.isArray(parsed)) {
    const out: Record<string, string> = {}
    for (const item of parsed) {
      const pair = asRecord(item)
      const name = asString(pair.name)
      if (name) out[name] = asString(pair.value)
    }
    return Object.keys(out).length > 0 ? out : null
  }
  if (typeof parsed === 'object') {
    const out: Record<string, string> = {}
    for (const [key, item] of Object.entries(parsed as Rec)) {
      out[key] = typeof item === 'string' ? item : JSON.stringify(item ?? '')
    }
    return Object.keys(out).length > 0 ? out : null
  }
  return null
}

/** 任意头数据 → 有序 name/value 列表（兼容对象、数组、JSON 字符串）。 */
export function headerPairs(value: unknown): Array<{ name: string; value: string }> {
  if (value === null || value === undefined) return []
  if (Array.isArray(value)) {
    return value.map((item) => {
      const pair = asRecord(item)
      return { name: asString(pair.name), value: asString(pair.value) }
    })
  }
  if (typeof value === 'string') {
    const parsed = parseMaybeJson(value)
    if (parsed !== value) return headerPairs(parsed)
    // 纯文本头：每行 name: value
    return value
      .split(/\r?\n/)
      .map((line) => line.trim())
      .filter(Boolean)
      .map((line) => {
        const index = line.indexOf(':')
        return index === -1
          ? { name: line, value: '' }
          : { name: line.slice(0, index).trim(), value: line.slice(index + 1).trim() }
      })
  }
  if (typeof value === 'object') {
    return Object.entries(value as Rec).map(([name, item]) => ({
      name,
      value: typeof item === 'string' ? item : JSON.stringify(item ?? ''),
    }))
  }
  return []
}

const OUTCOMES = new Set([
  'pending',
  'success',
  'condition_miss',
  'failed',
  'skipped',
  'interrupted',
])

export function normalizeHistoryOutcome(value: unknown): HistoryOutcome | string {
  const text = typeof value === 'string' ? value : ''
  return OUTCOMES.has(text) ? text : text || 'pending'
}

export function normalizeHistorySummary(value: unknown): HistorySummary {
  const raw = asRecord(value)
  const matchedRaw = raw.matched
  return {
    id: asString(raw.id),
    attemptId: asString(raw.attemptId ?? raw.attempt_id),
    createdAt: asNumber(raw.createdAt ?? raw.created_at),
    finishedAt: asNumberOrNull(raw.finishedAt ?? raw.finished_at),
    source: asString(raw.source),
    taskId: asStringOrNull(raw.taskId ?? raw.task_id),
    savedRequestId: asStringOrNull(raw.savedRequestId ?? raw.saved_request_id),
    name: asString(raw.name),
    method: asString(raw.method),
    url: asString(raw.url),
    status: asNumberOrNull(raw.status),
    durationMs: asNumberOrNull(raw.durationMs ?? raw.duration_ms),
    sent: raw.sent === true,
    matched: typeof matchedRaw === 'boolean' ? matchedRaw : null,
    skipped: raw.skipped === true,
    outcome: normalizeHistoryOutcome(raw.outcome),
    error: asStringOrNull(raw.error),
    pinnedAt: asNumberOrNull(raw.pinnedAt ?? raw.pinned_at),
    truncated: raw.truncated === true,
    bodyBytes: asNumber(raw.bodyBytes ?? raw.body_bytes ?? raw.bytes, 0),
  }
}

/** 历史详情容错规范化：旧记录 / 损坏 JSON 不崩溃，缺字段回退为空。 */
export function normalizeHistoryDetail(value: unknown): HistoryDetail | null {
  if (!value || typeof value !== 'object') return null
  const raw = asRecord(value)
  const itemRaw = raw.item && typeof raw.item === 'object' ? asRecord(raw.item) : raw
  const summary = normalizeHistorySummary(itemRaw)

  const draftRaw = parseMaybeJson(itemRaw.draft ?? itemRaw.draft_json)
  let draft: RequestDraft | null = null
  if (draftRaw && typeof draftRaw === 'object' && !Array.isArray(draftRaw)) {
    const record = asRecord(draftRaw)
    if (Object.keys(record).length > 0) draft = normalizeRequestDraft(record)
  }

  const snapshotRaw = parseMaybeJson(itemRaw.variableSnapshot ?? itemRaw.variable_snapshot_json)
  let variableSnapshot: VariableSnapshot | null = null
  if (snapshotRaw && typeof snapshotRaw === 'object' && !Array.isArray(snapshotRaw)) {
    const record = asRecord(snapshotRaw)
    if (Object.keys(record).length > 0) variableSnapshot = normalizeVariableSnapshot(record)
  }

  const resolvedRaw = parseMaybeJson(itemRaw.resolved ?? itemRaw.resolved_json)
  let resolved: HistoryResolved | null = null
  if (resolvedRaw && typeof resolvedRaw === 'object' && !Array.isArray(resolvedRaw)) {
    const record = asRecord(resolvedRaw)
    if (Object.keys(record).length > 0) {
      const direct = typeof record.url === 'string' || typeof record.method === 'string'
      resolved = {
        main: direct ? normalizeResolvedRequest(record) : normalizeResolvedRequest(record.main),
        precheck: direct ? null : normalizeResolvedRequest(record.precheck),
        notify: direct ? null : normalizeResolvedRequest(record.notify),
        warnings: normalizeFieldIssues(record.warnings),
        errors: normalizeFieldIssues(record.errors),
        variables: Array.isArray(record.variables) ? record.variables.map(normalizeVariableEntry) : [],
      }
    }
  }

  const summaryRaw = parseMaybeJson(itemRaw.summary ?? itemRaw.summary_json)
  const summaryValue =
    summaryRaw && typeof summaryRaw === 'object' && !Array.isArray(summaryRaw)
      ? (summaryRaw as TestSummary)
      : null

  const stepsRaw = parseMaybeJson(itemRaw.steps ?? itemRaw.steps_json)
  const steps = Array.isArray(stepsRaw) ? (stepsRaw as TestStep[]) : []

  const bodyRaw = itemRaw.responseBody ?? itemRaw.response_body
  const requestBodyRaw = itemRaw.requestBody ?? itemRaw.request_body
  return {
    ...summary,
    draft,
    variableSnapshot,
    resolved,
    summary: summaryValue,
    steps,
    responseBody:
      typeof bodyRaw === 'string' ? bodyRaw : bodyRaw === null || bodyRaw === undefined ? null : JSON.stringify(bodyRaw),
    responseHeaders: normalizeHeaderRecord(itemRaw.responseHeaders ?? itemRaw.response_headers_json),
    requestHeaders: normalizeHeaderRecord(itemRaw.requestHeaders ?? itemRaw.request_headers_json),
    requestBody:
      typeof requestBodyRaw === 'string'
        ? requestBodyRaw
        : requestBodyRaw === null || requestBodyRaw === undefined
          ? null
          : JSON.stringify(requestBodyRaw),
  }
}

/* ============================================================
 * 8. 任务固定值：转为任务 / 同步已有任务
 * ============================================================ */

/** 从草稿 + 预览构造交给 TaskForm 的固定值负载；预览未通过或缺少主请求返回 null。 */
export function buildResolvedTaskPayload(
  draft: RequestDraft,
  preview: PreviewResponse | null,
  name?: string,
): ResolvedTaskDraftPayload | null {
  if (!preview || !preview.ok || !preview.main) return null
  const payload: ResolvedTaskDraftPayload = {
    main: preview.main,
    precheck: draft.precheckEnabled ? preview.precheck : null,
    notify: draft.notifyEnabled ? preview.notify : null,
    conditions: cloneDraft(draft.conditions),
    expectStatus: draft.expectStatus,
    expectBody: draft.expectBody,
    expectExpr: draft.expectExpr,
    precheckEnabled: draft.precheckEnabled,
    notifyEnabled: draft.notifyEnabled,
  }
  const trimmed = (name ?? '').trim()
  if (trimmed) payload.name = trimmed
  return payload
}

/** 把已有任务（草稿）的请求级变量是否缺失 / 无效的检查留给 Rust preview；这里只做固定值结构校验。 */

function parseStoredJson(value: string | null | undefined): unknown {
  if (!value) return null
  try {
    return JSON.parse(value)
  } catch {
    return null
  }
}

/** 兼容读取 task.request_options（历史为 snake_case，也接受 camelCase）。 */
export function normalizeRequestOptionsInput(raw: unknown): RequestOptionsInput | undefined {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return undefined
  const record = asRecord(raw)
  const redirectRaw = record.redirect
  const timeoutRaw = record.timeoutMs ?? record.timeout_ms
  const proxyRaw = record.proxy
  const proxyAuthRaw = record.proxyAuthorization ?? record.proxy_authorization
  const insecureRaw = record.insecure
  const out: RequestOptionsInput = {}
  if (typeof insecureRaw === 'boolean') out.insecure = insecureRaw
  if (redirectRaw === 'follow' || redirectRaw === 'manual') out.redirect = redirectRaw
  if (typeof timeoutRaw === 'number' && Number.isFinite(timeoutRaw)) out.timeoutMs = timeoutRaw
  if (typeof proxyRaw === 'string') out.proxy = proxyRaw
  if (typeof proxyAuthRaw === 'string') out.proxyAuthorization = proxyAuthRaw
  return Object.keys(out).length > 0 ? out : undefined
}

export function parseStoredRequestOptions(value: string | null | undefined): RequestOptionsInput | undefined {
  return normalizeRequestOptionsInput(parseStoredJson(value))
}

export function resolvedOptionsToInput(options: ResolvedRequest['options']): RequestOptionsInput {
  return {
    insecure: options.insecure,
    redirect: options.redirect,
    timeoutMs: options.timeoutMs,
    proxy: options.proxy,
    proxyAuthorization: options.proxyAuthorization,
  }
}

export function resolvedHeadersToMap(headers: Array<{ name: string; value: string }>): Record<string, string> {
  const out: Record<string, string> = {}
  for (const header of headers) out[header.name] = header.value
  return out
}

function headerObjectFromTask(task: Task): Record<string, string> | undefined {
  const parsed = parseStoredJson(task.request_headers)
  if (Array.isArray(parsed)) {
    const out: Record<string, string> = {}
    for (const item of parsed) {
      const pair = asRecord(item)
      if (typeof pair.name === 'string') out[pair.name] = asString(pair.value)
    }
    return Object.keys(out).length > 0 ? out : undefined
  }
  if (parsed && typeof parsed === 'object') {
    const out: Record<string, string> = {}
    for (const [key, value] of Object.entries(parsed as Rec)) {
      out[key] = typeof value === 'string' ? value : JSON.stringify(value ?? '')
    }
    return Object.keys(out).length > 0 ? out : undefined
  }
  // 纯文本头：name: value 每行
  const text = task.request_headers ?? ''
  if (text.trim() === '') return undefined
  const out: Record<string, string> = {}
  for (const line of text.split(/\r?\n/)) {
    const index = line.indexOf(':')
    if (index > 0) out[line.slice(0, index).trim()] = line.slice(index + 1).trim()
  }
  return Object.keys(out).length > 0 ? out : undefined
}

function parseStoredHeaderObject(value: string | null | undefined): Record<string, string> | undefined {
  if (!value) return undefined
  const parsed = parseStoredJson(value)
  if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return undefined
  const out: Record<string, string> = {}
  for (const [key, item] of Object.entries(parsed as Rec)) {
    out[key] = typeof item === 'string' ? item : JSON.stringify(item ?? '')
  }
  return Object.keys(out).length > 0 ? out : undefined
}

function parseWeekdays(value: string | null): number[] {
  if (!value) return []
  return value
    .split(',')
    .map((item) => Number(item.trim()))
    .filter((item) => Number.isInteger(item) && item >= 0 && item <= 6)
}

function parseExpectStatusNumber(text: string): number | null | 'invalid' {
  const raw = (text ?? '').trim()
  if (raw === '') return null
  if (!/^\d{3}$/.test(raw)) return 'invalid'
  const value = Number(raw)
  if (!Number.isInteger(value) || value < 100 || value > 599) return 'invalid'
  return value
}

function conditionSummary(conditions: ConditionDraft): string {
  const parts: string[] = []
  if (conditions.weekdays.length > 0) parts.push(`weekdays=${conditions.weekdays.join(',')}`)
  if (conditions.timeStart || conditions.timeEnd) {
    parts.push(`time=${conditions.timeStart || '*'}~${conditions.timeEnd || '*'}`)
  }
  if (conditions.requireAc) parts.push('requireAc=true')
  if (conditions.requireNetwork) parts.push('requireNetwork=true')
  if (conditions.ipPattern.trim()) parts.push(`ip=${conditions.ipPattern.trim()}`)
  if (conditions.dayType) parts.push(`dayType=${conditions.dayType}`)
  if (conditions.expectStatus.trim()) parts.push(`expectStatus=${conditions.expectStatus.trim()}`)
  if (conditions.expr.trim()) parts.push(`expr=${conditions.expr.trim()}`)
  return parts.join('\n')
}

function hasLocalConditions(conditions: ConditionDraft): boolean {
  return (
    conditions.weekdays.length > 0 ||
    Boolean(conditions.timeStart) ||
    Boolean(conditions.timeEnd) ||
    conditions.requireAc ||
    conditions.requireNetwork ||
    Boolean(conditions.ipPattern.trim()) ||
    Boolean(conditions.dayType)
  )
}

/** 同步前的本地校验；返回空数组表示可以提交（最终仍以 Rust preview 为准）。 */
export function validateTaskSyncSelection(
  draft: RequestDraft,
  payload: ResolvedTaskDraftPayload | null,
  selection: TaskSyncSelection,
): TaskSyncErrorKey[] {
  const errors: TaskSyncErrorKey[] = []
  if (!payload) {
    errors.push('main-missing')
    return errors
  }
  if (selection.main && !payload.main) errors.push('main-missing')
  if (selection.precheck) {
    if (payload.precheckEnabled) {
      if (!payload.precheck && !hasLocalConditions(draft.conditions)) {
        errors.push('precheck-conditions-empty')
      }
      if (!payload.precheck && (draft.conditions.expectStatus.trim() || draft.conditions.expr.trim())) {
        errors.push('precheck-expect-without-request')
      }
      if (parseExpectStatusNumber(draft.conditions.expectStatus) === 'invalid') {
        errors.push('precheck-expect-status-invalid')
      }
    }
  }
  if (selection.judgment) {
    if (parseExpectStatusNumber(draft.expectStatus) === 'invalid') errors.push('expect-status-invalid')
  }
  if (selection.notify && payload.notifyEnabled && !payload.notify) errors.push('notify-missing')
  return Array.from(new Set(errors))
}

function applyPrecheckFields(payload: Record<string, unknown>, task: Task): void {
  const enabled = task.precheck_enabled === 1
  payload.precheck_enabled = enabled
  if (!enabled) return
  const weekdays = parseWeekdays(task.precheck_weekdays)
  if (weekdays.length > 0) payload.precheck_weekdays = weekdays
  if (task.precheck_time_start && task.precheck_time_end) {
    payload.precheck_time_start = task.precheck_time_start
    payload.precheck_time_end = task.precheck_time_end
  }
  if (task.precheck_require_ac === 1) payload.precheck_require_ac = true
  if (task.precheck_require_network === 1) payload.precheck_require_network = true
  if (task.precheck_ip_pattern) payload.precheck_ip_pattern = task.precheck_ip_pattern
  if (task.precheck_day_type) payload.precheck_day_type = task.precheck_day_type
  if (task.precheck_expect_status !== null && task.precheck_expect_status !== undefined) {
    payload.precheck_expect_status = task.precheck_expect_status
  }
  if (task.precheck_expr) payload.precheck_expr = task.precheck_expr
  if (task.precheck_curl_command) {
    payload.precheck_curl = task.precheck_curl_command
    // 前置 cURL 同样保留其显式 options，避免未勾选前置时丢设置。
    const curlPrecheckOptions = parseStoredRequestOptions(task.precheck_options)
    if (curlPrecheckOptions) payload.precheck_options = curlPrecheckOptions
  } else if (task.precheck_url) {
    payload.precheck_url = task.precheck_url
    payload.precheck_method = task.precheck_method ?? 'GET'
    const headers = parseStoredHeaderObject(task.precheck_headers)
    if (headers) payload.precheck_headers = headers
    payload.precheck_body = task.precheck_body ?? ''
    const options = parseStoredRequestOptions(task.precheck_options)
    if (options) payload.precheck_options = options
  }
}

function syncChange(
  group: TaskSyncChange['group'],
  field: string,
  before: string,
  after: string,
): TaskSyncChange {
  return { group, field, before, after, changed: before !== after }
}

/**
 * 构造「同步到已有任务」的 PUT 载荷：
 * - 先按目标任务原值补全所有会保存的字段（名称、排期、启停、展示、日志、未选中的部分）；
 * - 再只覆盖勾选的组（主请求 / 前置与判定 / 通知）；
 * - 带 expected_updated_at，服务端版本不一致会 409。
 */
export function buildTaskSyncPlan(
  task: Task,
  resolvedPayload: ResolvedTaskDraftPayload | null,
  selection: TaskSyncSelection,
  draft: RequestDraft,
): TaskSyncPlan {
  const payload: Record<string, unknown> = {
    name: task.name,
    schedule_kind: task.schedule_kind,
    mode: task.curl_command !== null ? 'curl' : 'structured',
    notify_enabled: task.notify_enabled === 1,
    precheck_enabled: task.precheck_enabled === 1,
    run_on_startup: task.run_on_startup === 1,
    expected_updated_at: task.updated_at,
  }
  if (task.schedule_kind === 'daily') {
    payload.window_start = task.window_start
    payload.window_end = task.window_end
    if (task.daily_jitter_minutes > 0) payload.daily_jitter_minutes = task.daily_jitter_minutes
  } else {
    if (task.interval_seconds !== null) payload.interval_seconds = task.interval_seconds
    payload.interval_jitter_seconds = task.interval_jitter_seconds ?? 0
    if (task.interval_start_at !== null) payload.interval_start_at = task.interval_start_at
  }
  payload.log_retention_days = task.log_retention_days
  payload.view_enabled = task.view_enabled === 1
  if (task.view_enabled === 1) {
    if (task.view_template) payload.view_template = task.view_template
    const fields = parseStoredJson(task.view_card_fields)
    if (Array.isArray(fields)) payload.view_card_fields = fields.map(String)
  }

  // 保留旧主请求（未勾选主请求时原样提交）。
  if (task.curl_command !== null) {
    payload.curl = task.curl_command
    // cURL 模式下执行器仍按旧的固定 options 运行；不写回就会在同步时静默丢失代理 / 超时 / TLS 等设置。
    const curlOptions = parseStoredRequestOptions(task.request_options)
    if (curlOptions) payload.request_options = curlOptions
  } else {
    payload.url = task.request_url
    payload.method = task.request_method
    const headers = headerObjectFromTask(task)
    if (headers) payload.headers = headers
    // 空请求体不写 body 字段：否则 GET/HEAD 会被后端判定为「携带请求体」。
    if (task.request_body) payload.body = task.request_body
    const options = parseStoredRequestOptions(task.request_options)
    if (options) payload.request_options = options
  }

  applyPrecheckFields(payload, task)
  if (task.expect_status !== null && task.expect_status !== undefined) {
    payload.expect_status = task.expect_status
  }
  if (task.expect_body) payload.expect_body = task.expect_body
  if (task.expect_expr) payload.expect_expr = task.expect_expr
  if (task.notify_enabled === 1) payload.notify_curl = task.notify_curl_command ?? ''

  const changes: TaskSyncChange[] = []
  const oldMainHeaders = task.request_headers ?? ''
  const oldMainBody = task.request_body ?? ''
  const oldMainOptions = task.request_options ?? ''
  const oldPrecheckCurl = task.precheck_curl_command ?? ''
  const oldPrecheckHeaders = task.precheck_headers ?? ''
  const oldPrecheckBody = task.precheck_body ?? ''
  const oldPrecheckOptions = task.precheck_options ?? ''

  // 主请求
  const beforeMain = {
    method: task.request_method ?? '',
    url: task.request_url ?? '',
    headers: oldMainHeaders,
    body: oldMainBody,
    options: oldMainOptions,
  }
  if (selection.main && resolvedPayload) {
    const main = resolvedPayload.main
    delete payload.curl
    payload.mode = 'structured'
    payload.url = main.url
    payload.method = main.method
    payload.headers = resolvedHeadersToMap(main.headers)
    // 新主请求没有正文时删除旧 body；GET 带空字符串会被后端拒绝。
    if (main.body !== null) payload.body = main.body
    else delete payload.body
    payload.request_options = resolvedOptionsToInput(main.options)
  }
  const afterMain = {
    method: asString(payload.method),
    url: asString(payload.url),
    headers:
      typeof payload.headers === 'string'
        ? payload.headers
        : payload.headers
          ? JSON.stringify(payload.headers, null, 2)
          : '',
    body: asString(payload.body),
    options: payload.request_options
      ? JSON.stringify(payload.request_options, null, 2)
      : '',
  }
  changes.push(
    syncChange('main', 'method', beforeMain.method, afterMain.method),
    syncChange('main', 'url', beforeMain.url, afterMain.url),
    syncChange('main', 'headers', beforeMain.headers, afterMain.headers),
    syncChange('main', 'body', beforeMain.body, afterMain.body),
    syncChange('main', 'options', beforeMain.options, afterMain.options),
  )

  // 前置与执行条件
  if (selection.precheck && resolvedPayload) {
    const enabled = resolvedPayload.precheckEnabled
    for (const key of [
      'precheck_curl',
      'precheck_url',
      'precheck_method',
      'precheck_headers',
      'precheck_body',
      'precheck_options',
      'precheck_weekdays',
      'precheck_time_start',
      'precheck_time_end',
      'precheck_require_ac',
      'precheck_require_network',
      'precheck_ip_pattern',
      'precheck_day_type',
      'precheck_expect_status',
      'precheck_expr',
    ]) {
      delete payload[key]
    }
    payload.precheck_enabled = enabled
    if (enabled) {
      const cond = draft.conditions
      if (cond.weekdays.length > 0) payload.precheck_weekdays = [...cond.weekdays]
      if (cond.timeStart && cond.timeEnd) {
        payload.precheck_time_start = cond.timeStart
        payload.precheck_time_end = cond.timeEnd
      }
      if (cond.requireAc) payload.precheck_require_ac = true
      if (cond.requireNetwork) payload.precheck_require_network = true
      if (cond.ipPattern.trim()) payload.precheck_ip_pattern = cond.ipPattern.trim()
      if (cond.dayType) payload.precheck_day_type = cond.dayType
      const status = parseExpectStatusNumber(cond.expectStatus)
      if (typeof status === 'number') payload.precheck_expect_status = status
      if (cond.expr.trim()) payload.precheck_expr = cond.expr.trim()
      if (resolvedPayload.precheck) {
        const precheck = resolvedPayload.precheck
        payload.precheck_url = precheck.url
        payload.precheck_method = precheck.method
        payload.precheck_headers = resolvedHeadersToMap(precheck.headers)
        payload.precheck_body = precheck.body ?? ''
        payload.precheck_options = resolvedOptionsToInput(precheck.options)
      }
    }
  }
  changes.push(
    syncChange('precheck', 'enabled', String(task.precheck_enabled === 1), String(payload.precheck_enabled === true)),
    syncChange(
      'precheck',
      'method',
      task.precheck_method ?? (task.precheck_curl_command ? 'curl' : ''),
      asString(payload.precheck_method, payload.precheck_curl ? 'curl' : ''),
    ),
    syncChange(
      'precheck',
      'url',
      task.precheck_url ?? '',
      asString(
        payload.precheck_url,
        typeof payload.precheck_curl === 'string' ? payload.precheck_curl : '',
      ),
    ),
    syncChange(
      'precheck',
      'headers',
      oldPrecheckHeaders,
      payload.precheck_headers
        ? JSON.stringify(payload.precheck_headers, null, 2)
        : '',
    ),
    syncChange(
      'precheck',
      'body',
      oldPrecheckBody,
      asString(payload.precheck_body),
    ),
    syncChange(
      'precheck',
      'options',
      oldPrecheckOptions,
      payload.precheck_options ? JSON.stringify(payload.precheck_options, null, 2) : '',
    ),
    syncChange(
      'precheck',
      'conditions',
      conditionSummaryFromTask(task),
      selection.precheck && resolvedPayload && resolvedPayload.precheckEnabled
        ? conditionSummaryFromDraftFields(draft)
        : selection.precheck && resolvedPayload && !resolvedPayload.precheckEnabled
          ? ''
          : conditionSummaryFromTask(task),
    ),
  )

  // 成功判定
  if (selection.judgment && resolvedPayload) {
    delete payload.expect_status
    delete payload.expect_body
    delete payload.expect_expr
    const status = parseExpectStatusNumber(resolvedPayload.expectStatus)
    if (typeof status === 'number') payload.expect_status = status
    if (resolvedPayload.expectBody !== '') payload.expect_body = resolvedPayload.expectBody
    if (resolvedPayload.expectExpr.trim() !== '') payload.expect_expr = resolvedPayload.expectExpr.trim()
  }
  changes.push(
    syncChange(
      'judgment',
      'expectStatus',
      task.expect_status === null || task.expect_status === undefined ? '' : String(task.expect_status),
      payload.expect_status === undefined ? '' : String(payload.expect_status),
    ),
    syncChange('judgment', 'expectBody', task.expect_body ?? '', asString(payload.expect_body)),
    syncChange('judgment', 'expectExpr', task.expect_expr ?? '', asString(payload.expect_expr)),
  )

  // 通知
  if (selection.notify && resolvedPayload) {
    payload.notify_enabled = resolvedPayload.notifyEnabled
    if (resolvedPayload.notifyEnabled && resolvedPayload.notify) {
      payload.notify_curl = resolvedPayload.notify.actualCurl
      // 固定值通知的最终 options 来自预览解析结果（与 notify_curl 的固定值一致）。
      payload.notify_options = resolvedOptionsToInput(resolvedPayload.notify.options)
    } else {
      payload.notify_curl = ''
      delete payload.notify_options
    }
  } else if (task.notify_enabled === 1) {
    // 未勾选通知：原样保留旧通知的 options。
    const notifyOptions = parseStoredRequestOptions(task.notify_options)
    if (notifyOptions) payload.notify_options = notifyOptions
  }
  changes.push(
    syncChange(
      'notify',
      'enabled',
      String(task.notify_enabled === 1),
      String(payload.notify_enabled === true),
    ),
    syncChange(
      'notify',
      'curl',
      task.notify_curl_command ?? '',
      asString(payload.notify_curl),
    ),
  )

  void oldPrecheckCurl
  return { payload, changes }
}

function conditionSummaryFromTask(task: Task): string {
  return conditionSummary({
    weekdays: parseWeekdays(task.precheck_weekdays),
    timeStart: task.precheck_time_start ?? '',
    timeEnd: task.precheck_time_end ?? '',
    requireAc: task.precheck_require_ac === 1,
    requireNetwork: task.precheck_require_network === 1,
    ipPattern: task.precheck_ip_pattern ?? '',
    dayType:
      task.precheck_day_type === 'workday' || task.precheck_day_type === 'offday'
        ? task.precheck_day_type
        : '',
    expectStatus:
      task.precheck_expect_status === null || task.precheck_expect_status === undefined
        ? ''
        : String(task.precheck_expect_status),
    expr: task.precheck_expr ?? '',
  })
}

function conditionSummaryFromDraftFields(draft: RequestDraft): string {
  return conditionSummary(draft.conditions)
}

/** 在 `@/api/workspace` 的 parseCurl 之上做一层便捷封装：返回解析后的 HttpDraft。 */
export async function httpDraftFromCurl(curl: string): Promise<HttpDraft> {
  const result = await parseCurlApi(curl)
  const http = normalizeRequestDraft(result.draft).http
  return { ...http, source: 'curl', rawCurl: curl }
}

/* ============================================================
 * 9. 错误码辅助
 * ============================================================ */

function errorCode(error: unknown): string {
  if (!error || typeof error !== 'object') return ''
  const code = (error as { code?: unknown }).code
  return typeof code === 'string' ? code : ''
}

export function isVersionConflict(error: unknown): boolean {
  return errorCode(error) === 'VERSION_CONFLICT'
}

export function isTaskVersionConflict(error: unknown): boolean {
  return errorCode(error) === 'TASK_VERSION_CONFLICT'
}

export function isAttemptInProgress(error: unknown): boolean {
  return errorCode(error) === 'ATTEMPT_IN_PROGRESS'
}

/** 上次尝试被中断 / 结果缺失：结果未知，不会重发，必须换新 attemptId。 */
export function isAttemptInterrupted(error: unknown): boolean {
  return errorCode(error) === 'ATTEMPT_INTERRUPTED'
}

export function isPinnedConfirmRequired(error: unknown): boolean {
  return errorCode(error) === 'PINNED_CONFIRM_REQUIRED'
}

export function isEnvironmentNameTaken(error: unknown): boolean {
  return errorCode(error) === 'ENVIRONMENT_NAME_TAKEN'
}

export function isEnvironmentInUse(error: unknown): boolean {
  return errorCode(error) === 'ENVIRONMENT_IN_USE'
}

/* ============================================================
 * 10. 类型便捷重导出（供组件/测试）
 * ============================================================ */

export type { Task, TestBenchResult, TestSummary, TestStep }
