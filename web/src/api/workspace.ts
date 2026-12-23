/**
 * 接口调试工作区 · API 客户端。
 *
 * 全部复用 `api/client.ts` 的 request / postJson（统一错误类型、登录失效回调、GET 重试）。
 * 新接口字段统一 camelCase；返回值的容错规范化放在 `types/workspace.ts` 的 normalize* 中。
 */
import { postJson, request } from './client'
import type { Task } from '@/types/task'
import type {
  CleanupPreview,
  CleanupResult,
  CleanupScope,
  Collection,
  DeleteEnvironmentResult,
  Environment,
  HistoryDetail,
  HistoryListResponse,
  HistoryQuery,
  HistorySummary,
  HistoryPatch,
  ParseDraftResult,
  PreviewRequest,
  PreviewResponse,
  RunDraftPayload,
  RunDraftResponse,
  SaveVariablesPayload,
  SaveVariablesResponse,
  SavedRequest,
  SavedRequestCreatePayload,
  SavedRequestQuery,
  SavedRequestSummary,
  SavedRequestUpdatePayload,
  TaskDraftResponse,
  VariableRow,
  VariableType,
} from '@/types/workspace'
import {
  normalizeHistoryDetail,
  normalizeHistorySummary,
  normalizeParseDraftResult,
  normalizePreviewResponse,
  normalizeRequestDraft,
  normalizeRunDraftResponse,
  normalizeTaskDraftResponse,
} from '@/types/workspace'

type Rec = Record<string, unknown>

function asRecord(value: unknown): Rec {
  return value && typeof value === 'object' && !Array.isArray(value) ? (value as Rec) : {}
}

function asString(value: unknown, fallback = ''): string {
  return typeof value === 'string' ? value : fallback
}

function asNumber(value: unknown, fallback = 0): number {
  return typeof value === 'number' && Number.isFinite(value) ? value : fallback
}

function asNullableString(value: unknown): string | null {
  return typeof value === 'string' && value !== '' ? value : null
}

function asNullableNumber(value: unknown): number | null {
  return typeof value === 'number' && Number.isFinite(value) ? value : null
}

function typeOf(value: unknown): VariableType {
  return value === 'number' || value === 'boolean' || value === 'json' || value === 'string'
    ? value
    : 'string'
}

/* ---------------- 解析 / 预览 / 任务草稿 ---------------- */

/** `POST /api/requests/parse`：cURL 原文 → 草稿 + 参数来源 + 警告/错误（HTTP 200 即使有错误）。 */
export async function parseCurl(curl: string): Promise<ParseDraftResult> {
  const data = await postJson<unknown>('/api/requests/parse', { curl }, 30_000)
  return normalizeParseDraftResult(data)
}

/** `POST /api/requests/preview`：只展开变量并校验，不发目标请求、不写库。 */
export async function previewDraft(payload: PreviewRequest): Promise<PreviewResponse> {
  const body: Record<string, unknown> = { draft: payload.draft }
  if (payload.variableMode) body.variableMode = payload.variableMode
  if (payload.variableSnapshot) body.variableSnapshot = payload.variableSnapshot
  const data = await postJson<unknown>('/api/requests/preview', body, 30_000)
  return normalizePreviewResponse(data)
}

/** `GET /api/requests/task-draft/:taskId`：已有任务 → 可编辑草稿。 */
export async function getTaskDraft(taskId: string): Promise<TaskDraftResponse> {
  const data = await request<unknown>(`/api/requests/task-draft/${encodeURIComponent(taskId)}`)
  return normalizeTaskDraftResponse(data)
}

/* ---------------- 试跑（draft 模式） ---------------- */

/** `POST /api/test/run` 的 `mode:'draft'` 模式；响应同时带 snake_case 与 camelCase 别名。 */
export async function runDraft(payload: RunDraftPayload): Promise<RunDraftResponse> {
  const body: Record<string, unknown> = {
    mode: 'draft',
    draft: payload.draft,
    attemptId: payload.attemptId,
    sendNotify: payload.sendNotify === true,
  }
  if (payload.source !== undefined) body.source = payload.source
  if (payload.name !== undefined) body.name = payload.name
  if (payload.taskId !== undefined) body.taskId = payload.taskId
  if (payload.savedRequestId !== undefined) body.savedRequestId = payload.savedRequestId
  if (payload.variableMode) body.variableMode = payload.variableMode
  if (payload.variableSnapshot) body.variableSnapshot = payload.variableSnapshot
  const data = await postJson<unknown>('/api/test/run', body, 130_000)
  return normalizeRunDraftResponse(data)
}

/* ---------------- 历史 ---------------- */

function buildHistorySearch(params: HistoryQuery = {}): string {
  const search = new URLSearchParams()
  if (params.page !== undefined) search.set('page', String(params.page))
  if (params.pageSize !== undefined) search.set('pageSize', String(params.pageSize))
  if (params.q) search.set('q', params.q)
  if (params.method) search.set('method', params.method)
  if (params.taskId) search.set('taskId', params.taskId)
  if (params.savedRequestId) search.set('savedRequestId', params.savedRequestId)
  if (params.source) search.set('source', params.source)
  if (params.status) search.set('status', params.status)
  if (params.outcome) search.set('outcome', params.outcome)
  if (params.pinned === true) search.set('pinned', 'true')
  if (params.sort) search.set('sort', params.sort)
  if (params.from !== undefined) search.set('from', String(params.from))
  if (params.to !== undefined) search.set('to', String(params.to))
  const suffix = search.toString()
  return suffix ? `?${suffix}` : ''
}

function normalizeHistoryList(raw: unknown, fallbackPage: number, fallbackPageSize: number): HistoryListResponse {
  const data = asRecord(raw)
  const items = Array.isArray(data.items) ? data.items.map(normalizeHistorySummary) : []
  const page = asNumber(data.page, fallbackPage)
  const pageSize = asNumber(data.pageSize ?? data.page_size, fallbackPageSize)
  const total = asNumber(data.total, items.length)
  return {
    items,
    total,
    page,
    pageSize,
    hasMore: data.hasMore === true || data.has_more === true,
  }
}

/** `GET /api/request-history`：摘要分页；支持 q/方法/状态/来源/置顶/排序/时间范围。 */
export async function listHistory(params: HistoryQuery = {}): Promise<HistoryListResponse> {
  const data = await request<unknown>(`/api/request-history${buildHistorySearch(params)}`, {
    timeoutMs: 30_000,
  })
  return normalizeHistoryList(data, params.page ?? 1, params.pageSize ?? 20)
}

/** `GET /api/tasks/:id/request-history`：某任务的调试历史（分页）。 */
export async function listTaskHistory(taskId: string, params: HistoryQuery = {}): Promise<HistoryListResponse> {
  const data = await request<unknown>(
    `/api/tasks/${encodeURIComponent(taskId)}/request-history${buildHistorySearch(params)}`,
    { timeoutMs: 30_000 },
  )
  return normalizeHistoryList(data, params.page ?? 1, params.pageSize ?? 20)
}

/** `GET /api/request-history/:id`：完整详情（草稿、变量快照、最终配置、步骤、响应原文）。 */
export async function getHistoryDetail(id: string): Promise<{ item: HistoryDetail }> {
  const data = await request<unknown>(`/api/request-history/${encodeURIComponent(id)}`, {
    timeoutMs: 30_000,
  })
  const detail = normalizeHistoryDetail(data)
  if (!detail) throw new Error('Invalid history detail response')
  return { item: detail }
}

/** `PATCH /api/request-history/:id`：只改置顶。 */
export async function pinHistory(id: string, pinned: boolean): Promise<{ item: HistorySummary }> {
  const data = await request<unknown>(`/api/request-history/${encodeURIComponent(id)}`, {
    method: 'PATCH',
    body: JSON.stringify({ pinned } satisfies HistoryPatch),
  })
  const record = asRecord(data)
  return { item: normalizeHistorySummary(record.item ?? record) }
}

/** `DELETE /api/request-history/:id`；置顶项需 `confirmPinned=true`。 */
export async function deleteHistory(
  id: string,
  confirmPinned = false,
): Promise<{ ok: boolean }> {
  const query = confirmPinned ? '?confirm_pinned=true' : ''
  const data = await request<{ ok?: boolean }>(
    `/api/request-history/${encodeURIComponent(id)}${query}`,
    { method: 'DELETE' },
  )
  return { ok: data?.ok !== false }
}

function cleanupBody(scope: CleanupScope): Record<string, unknown> {
  const body: Record<string, unknown> = {}
  if (scope.keepDays !== undefined) body.keepDays = scope.keepDays
  if (scope.before !== undefined) body.before = scope.before
  if (scope.all !== undefined) body.all = scope.all
  if (scope.source) body.source = scope.source
  if (scope.taskId) body.taskId = scope.taskId
  if (scope.savedRequestId) body.savedRequestId = scope.savedRequestId
  if (scope.includePinned !== undefined) body.includePinned = scope.includePinned
  return body
}

/** `POST /api/request-history/cleanup/preview`：清理前预览数量/容量/置顶排除数。 */
export async function previewHistoryCleanup(scope: CleanupScope = {}): Promise<CleanupPreview> {
  const data = await postJson<unknown>('/api/request-history/cleanup/preview', cleanupBody(scope), 30_000)
  const raw = asRecord(data)
  return {
    count: asNumber(raw.count),
    bytes: asNumber(raw.bytes),
    pinnedExcluded: asNumber(raw.pinnedExcluded ?? raw.pinned_excluded),
    oldestCreatedAt: asNullableNumber(raw.oldestCreatedAt ?? raw.oldest_created_at),
    newestCreatedAt: asNullableNumber(raw.newestCreatedAt ?? raw.newest_created_at),
    scope: (raw.scope && typeof raw.scope === 'object' ? (raw.scope as CleanupScope) : scope),
  }
}

/** `POST /api/request-history/cleanup`：按同一条件执行清理，只影响 request_history。 */
export async function cleanupHistory(scope: CleanupScope = {}): Promise<CleanupResult> {
  const data = await postJson<unknown>('/api/request-history/cleanup', cleanupBody(scope), 60_000)
  const raw = asRecord(data)
  return {
    deleted: asNumber(raw.deleted),
    bytes: asNumber(raw.bytes),
    pinnedExcluded: asNumber(raw.pinnedExcluded ?? raw.pinned_excluded),
  }
}

/* ---------------- 接口库 / 分组 ---------------- */

function normalizeCollection(raw: unknown): Collection {
  const data = asRecord(raw)
  return {
    id: asString(data.id),
    name: asString(data.name),
    sortOrder: asNumber(data.sortOrder ?? data.sort_order),
    requestCount: asNumber(data.requestCount ?? data.request_count),
    createdAt: asNumber(data.createdAt ?? data.created_at),
    updatedAt: asNumber(data.updatedAt ?? data.updated_at),
  }
}

function normalizeSavedSummary(raw: unknown): SavedRequestSummary {
  const data = asRecord(raw)
  return {
    id: asString(data.id),
    collectionId: asNullableString(data.collectionId ?? data.collection_id),
    name: asString(data.name),
    notes: asString(data.notes),
    method: asString(data.method),
    url: asString(data.url),
    version: asNumber(data.version, 1),
    createdAt: asNumber(data.createdAt ?? data.created_at),
    updatedAt: asNumber(data.updatedAt ?? data.updated_at),
  }
}

/** `GET /api/request-collections` */
export async function listCollections(): Promise<{ collections: Collection[] }> {
  const data = await request<unknown>('/api/request-collections')
  const raw = asRecord(data)
  return {
    collections: Array.isArray(raw.collections) ? raw.collections.map(normalizeCollection) : [],
  }
}

/** `POST /api/request-collections` */
export async function createCollection(name: string): Promise<{ collection: Collection }> {
  const data = await postJson<unknown>('/api/request-collections', { name })
  const raw = asRecord(data)
  return { collection: normalizeCollection(raw.collection ?? raw) }
}

/** `PUT /api/request-collections/:id`（改名 / 排序） */
export async function updateCollection(
  id: string,
  payload: { name?: string; sortOrder?: number },
): Promise<{ collection: Collection }> {
  const data = await request<unknown>(`/api/request-collections/${encodeURIComponent(id)}`, {
    method: 'PUT',
    body: JSON.stringify(payload),
  })
  const raw = asRecord(data)
  return { collection: normalizeCollection(raw.collection ?? raw) }
}

/** `DELETE /api/request-collections/:id`：接口移到未分组，不删历史。 */
export async function deleteCollection(id: string): Promise<{ ok: boolean; movedRequests: number }> {
  const data = await request<unknown>(`/api/request-collections/${encodeURIComponent(id)}`, {
    method: 'DELETE',
  })
  const raw = asRecord(data)
  return { ok: raw.ok !== false, movedRequests: asNumber(raw.movedRequests ?? raw.moved_requests) }
}

/** `GET /api/saved-requests`（q / collectionId，'none' 表示未分组） */
export async function listSavedRequests(
  params: SavedRequestQuery = {},
): Promise<{ items: SavedRequestSummary[] }> {
  const search = new URLSearchParams()
  if (params.q) search.set('q', params.q)
  if (params.collectionId) search.set('collectionId', params.collectionId)
  const suffix = search.toString()
  const data = await request<unknown>(`/api/saved-requests${suffix ? `?${suffix}` : ''}`)
  const raw = asRecord(data)
  return {
    items: Array.isArray(raw.items) ? raw.items.map(normalizeSavedSummary) : [],
  }
}

/** `GET /api/saved-requests/:id`：含完整可编辑模板（保留禁用项/变量/环境引用）。 */
export async function getSavedRequest(id: string): Promise<{ item: SavedRequest }> {
  const data = await request<unknown>(`/api/saved-requests/${encodeURIComponent(id)}`)
  const raw = asRecord(data)
  const item = asRecord(raw.item ?? raw)
  return {
    item: {
      ...normalizeSavedSummary(item),
      draft: normalizeSavedDraft(item.draft),
    },
  }
}

function normalizeSavedDraft(value: unknown): SavedRequest['draft'] {
  return normalizeRequestDraft(value)
}

/** `POST /api/saved-requests`：保存 / 另存 / 复制（version=1）。 */
export async function createSavedRequest(
  payload: SavedRequestCreatePayload,
): Promise<{ item: SavedRequest }> {
  const body: Record<string, unknown> = {
    name: payload.name,
    draft: payload.draft,
  }
  if (payload.notes !== undefined) body.notes = payload.notes
  if (payload.collectionId !== undefined) body.collectionId = payload.collectionId
  const data = await postJson<unknown>('/api/saved-requests', body)
  const raw = asRecord(data)
  const item = asRecord(raw.item ?? raw)
  return { item: { ...normalizeSavedSummary(item), draft: normalizeRequestDraft(item.draft) } }
}

/** `PUT /api/saved-requests/:id`：带 version；409 VERSION_CONFLICT 由调用方处理。 */
export async function updateSavedRequest(
  id: string,
  payload: SavedRequestUpdatePayload,
): Promise<{ item: SavedRequest }> {
  const body: Record<string, unknown> = { version: payload.version }
  if (payload.name !== undefined) body.name = payload.name
  if (payload.notes !== undefined) body.notes = payload.notes
  if (payload.collectionId !== undefined) body.collectionId = payload.collectionId
  if (payload.draft !== undefined) body.draft = payload.draft
  const data = await request<unknown>(`/api/saved-requests/${encodeURIComponent(id)}`, {
    method: 'PUT',
    body: JSON.stringify(body),
  })
  const raw = asRecord(data)
  const item = asRecord(raw.item ?? raw)
  return { item: { ...normalizeSavedSummary(item), draft: normalizeRequestDraft(item.draft) } }
}

/** `DELETE /api/saved-requests/:id`：历史保留，任务不受影响。 */
export async function deleteSavedRequest(id: string): Promise<{ ok: boolean }> {
  const data = await request<{ ok?: boolean }>(`/api/saved-requests/${encodeURIComponent(id)}`, {
    method: 'DELETE',
  })
  return { ok: data?.ok !== false }
}

/* ---------------- 环境 / 变量 ---------------- */

function normalizeEnvironment(raw: unknown): Environment {
  const data = asRecord(raw)
  return {
    id: asString(data.id),
    name: asString(data.name),
    version: asNumber(data.version, 1),
    createdAt: asNumber(data.createdAt ?? data.created_at),
    updatedAt: asNumber(data.updatedAt ?? data.updated_at),
    variableCount: asNumber(data.variableCount ?? data.variable_count),
    savedRequestCount: asNumber(data.savedRequestCount ?? data.saved_request_count),
  }
}

function normalizeVariableRow(raw: unknown): VariableRow {
  const data = asRecord(raw)
  const scope = data.scope === 'environment' ? 'environment' : 'global'
  return {
    id: asString(data.id),
    scope,
    environmentId: asNullableString(data.environmentId ?? data.environment_id),
    name: asString(data.name),
    value: asString(data.value),
    type: typeOf(data.type ?? data.value_type),
    sortOrder: asNumber(data.sortOrder ?? data.sort_order),
  }
}

/** `GET /api/request-environments` */
export async function listEnvironments(): Promise<{ environments: Environment[] }> {
  const data = await request<unknown>('/api/request-environments')
  const raw = asRecord(data)
  return {
    environments: Array.isArray(raw.environments) ? raw.environments.map(normalizeEnvironment) : [],
  }
}

/** `POST /api/request-environments` */
export async function createEnvironment(name: string): Promise<{ environment: Environment }> {
  const data = await postJson<unknown>('/api/request-environments', { name })
  const raw = asRecord(data)
  return { environment: normalizeEnvironment(raw.environment ?? raw) }
}

/** `PUT /api/request-environments/:id`（改名 / 带 version 的乐观锁） */
export async function updateEnvironment(
  id: string,
  payload: { name: string; version?: number },
): Promise<{ environment: Environment }> {
  const data = await request<unknown>(`/api/request-environments/${encodeURIComponent(id)}`, {
    method: 'PUT',
    body: JSON.stringify(payload),
  })
  const raw = asRecord(data)
  return { environment: normalizeEnvironment(raw.environment ?? raw) }
}

/** `DELETE /api/request-environments/:id?force=true`；被引用且未 force → 409 ENVIRONMENT_IN_USE。 */
export async function deleteEnvironment(
  id: string,
  force = false,
): Promise<DeleteEnvironmentResult> {
  const data = await request<unknown>(
    `/api/request-environments/${encodeURIComponent(id)}${force ? '?force=true' : ''}`,
    { method: 'DELETE' },
  )
  const raw = asRecord(data)
  return {
    ok: raw.ok !== false,
    affectedRequests: asNumber(raw.affectedRequests ?? raw.affected_requests),
  }
}

/** `GET /api/request-variables?environmentId=...`：全局 + 指定环境的变量。 */
export async function getVariables(
  environmentId?: string | null,
): Promise<{ global: VariableRow[]; environment: VariableRow[] }> {
  const search = new URLSearchParams()
  if (environmentId) search.set('environmentId', environmentId)
  const suffix = search.toString()
  const data = await request<unknown>(`/api/request-variables${suffix ? `?${suffix}` : ''}`)
  const raw = asRecord(data)
  return {
    global: Array.isArray(raw.global) ? raw.global.map(normalizeVariableRow) : [],
    environment: Array.isArray(raw.environment)
      ? raw.environment.map(normalizeVariableRow)
      : [],
  }
}

/** `PUT /api/request-variables`：事务替换某作用域全部变量，返回该 scope 最新列表。 */
export async function saveVariables(payload: SaveVariablesPayload): Promise<SaveVariablesResponse> {
  const body: Record<string, unknown> = {
    scope: payload.scope,
    variables: payload.variables.map((variable) => ({
      ...(variable.id ? { id: variable.id } : {}),
      name: variable.name,
      value: variable.value,
      type: variable.type ?? 'string',
    })),
  }
  if (payload.scope === 'environment') body.environmentId = payload.environmentId ?? null
  const data = await postJson<unknown>('/api/request-variables', body)
  const raw = asRecord(data)
  const out: SaveVariablesResponse = {}
  if (Array.isArray(raw.variables)) out.variables = raw.variables.map(normalizeVariableRow)
  if (Array.isArray(raw.global)) out.global = raw.global.map(normalizeVariableRow)
  if (Array.isArray(raw.environment)) out.environment = raw.environment.map(normalizeVariableRow)
  return out
}

/* ---------------- 任务同步（工作区内部使用，避免改动 api/tasks.ts） ---------------- */

/** `GET /api/tasks/:id`：同步前读取目标任务最新版本。 */
export async function getTaskForSync(taskId: string): Promise<{ task: Task }> {
  return request<{ task: Task }>(`/api/tasks/${encodeURIComponent(taskId)}`)
}

/** `PUT /api/tasks/:id`：带 `expected_updated_at` 的完整旧字段 + 选中固定值。 */
export async function saveTaskSync(
  taskId: string,
  payload: Record<string, unknown>,
): Promise<{ task: Task }> {
  return request<{ task: Task }>(`/api/tasks/${encodeURIComponent(taskId)}`, {
    method: 'PUT',
    body: JSON.stringify(payload),
  })
}
