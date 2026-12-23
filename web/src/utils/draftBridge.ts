/**
 * 任务表单（旧模型）与统一请求草稿之间的桥接。
 *
 * 新链路里草稿是唯一执行依据：表单快捷试跑、在接口调试中编辑任务、
 * 从调试结果创建/同步任务都通过这里转换，避免再走「手填配置 -> cURL 文本」
 * 的有损路径。旧任务仍可由后端 `task_request_draft` 还原。
 */
import type { TaskFormModel } from '@/types/form'
import type { FieldIssue, PreviewResponse, RequestDraft, ResolvedRequest } from '@/types/workspace'
import {
  cloneDraft,
  createEmptyDraft,
  createEmptyHttpDraft,
  normalizeRequestDraft,
  parseStoredRequestOptions,
} from '@/types/workspace'
import { parseCurl } from '@/api/workspace'
import { shellQuote } from '@/utils/curl'

interface StructuredRequest {
  method: string
  url: string
  headers: string
  body: string
}

/** 结构化表单 → cURL 文本（保留重复 header、空头与精确正文）。仅用于交给后端解析成草稿。 */
export function structuredToCurl(input: StructuredRequest): string {
  const parts = ['curl', '-X', input.method || 'GET', shellQuote(input.url)]
  for (const line of input.headers.split(/\r?\n/)) {
    const trimmed = line.trim()
    if (!trimmed) continue
    parts.push('-H', shellQuote(trimmed))
  }
  if (input.body !== '') parts.push('--data-raw', shellQuote(input.body))
  return parts.join(' ')
}

function optionsToDraft(raw: string): {
  timeoutMs: number | null
  proxy: string
  proxyAuthorization: string
  followRedirects: boolean | null
  insecure: boolean | null
} {
  const options = parseStoredRequestOptions(raw)
  return {
    timeoutMs: typeof options?.timeoutMs === 'number' ? options.timeoutMs : null,
    proxy: options?.proxy ?? '',
    proxyAuthorization: options?.proxyAuthorization ?? '',
    followRedirects:
      options?.redirect === 'follow' ? true : options?.redirect === 'manual' ? false : null,
    insecure: typeof options?.insecure === 'boolean' ? options.insecure : null,
  }
}

function optionsToStorageText(options: ResolvedRequest['options']): string {
  const out: Record<string, unknown> = {}
  if (typeof options.insecure === 'boolean') out.insecure = options.insecure
  if (options.redirect) out.redirect = options.redirect
  if (typeof options.timeoutMs === 'number') out.timeoutMs = options.timeoutMs
  if (options.proxy) out.proxy = options.proxy
  if (options.proxyAuthorization) out.proxyAuthorization = options.proxyAuthorization
  return Object.keys(out).length ? JSON.stringify(out) : ''
}

function optionsFromDraft(http: RequestDraft['http']): ResolvedRequest['options'] {
  return {
    insecure: http.options.insecure,
    redirect:
      http.options.followRedirects === true
        ? 'follow'
        : http.options.followRedirects === false
          ? 'manual'
          : null,
    timeoutMs: http.options.timeoutMs,
    proxy: http.options.proxy || null,
    proxyAuthorization: http.options.proxyAuthorization || null,
  }
}

/**
 * 任务表单没有变量功能，所有 `{{` 都是字面量（与后端 task_request_draft 的旧任务转义一致）。
 * 交给解析器前转义，避免旧任务 / 表单里的双花括号被新变量引擎展开。
 */
export function escapeFormBraces(text: string): string {
  return text.replace(/(^|[^\\])\{\{/g, '$1\\{{')
}

function conditionsOf(model: TaskFormModel) {
  const c = model.conditions
  return {
    weekdays: [...c.weekdays],
    timeStart: c.timeStart,
    timeEnd: c.timeEnd,
    requireAc: c.requireAc,
    requireNetwork: c.requireNetwork,
    ipPattern: c.ipPattern,
    dayType: c.dayType,
    expectStatus: c.expectStatus,
    expr: c.expr,
  }
}

function applyConditionsToForm(model: TaskFormModel, payload: {
  conditions: RequestDraft['conditions']
  expectStatus?: string
  expectBody?: string
  expectExpr?: string
  precheckCurl?: string
}): void {
  const c = payload.conditions
  model.conditions = {
    weekdays: [...c.weekdays],
    timeStart: c.timeStart,
    timeEnd: c.timeEnd,
    requireAc: c.requireAc,
    requireNetwork: c.requireNetwork,
    ipPattern: c.ipPattern,
    dayType: c.dayType,
    curl: payload.precheckCurl ?? '',
    expectStatus: c.expectStatus,
    expr: c.expr,
  }
  model.expectStatus = payload.expectStatus ?? ''
  model.expectBody = payload.expectBody ?? ''
  model.expectExpr = payload.expectExpr ?? ''
}

async function parseToHttp(curl: string, source: RequestDraft['http']['source']) {
  const parsed = await parseCurl(curl)
  const http = createEmptyHttpDraft({ ...parsed.draft.http, source, rawCurl: curl.trim() })
  return { http, result: parsed }
}

/** 任务表单当前内容 → 统一测试草稿（主请求 / 前置 / 通知）。 */
export async function draftFromTaskForm(
  model: TaskFormModel,
  precheckOn: boolean,
  editing: boolean,
): Promise<{ draft: RequestDraft; parseWarnings: string[]; parseErrors: FieldIssue[] }> {
  const source = editing ? 'task' : 'manual'
  const parseErrors: FieldIssue[] = []
  const parseWarnings: string[] = []
  const collect = (result: Awaited<ReturnType<typeof parseCurl>>) => {
    parseErrors.push(...(result.errors ?? []))
    parseWarnings.push(...(result.warnings ?? []).map((item) => item.message))
  }
  let mainHttp = createEmptyHttpDraft({ source })
  if (model.mode === 'curl') {
    if (model.curl.trim()) {
      const parsed = await parseToHttp(escapeFormBraces(model.curl), source)
      collect(parsed.result)
      mainHttp = parsed.http
      mainHttp.editorMode = 'curl'
      mainHttp.rawCurl = model.curl
    }
  } else if (model.url.trim()) {
    const curl = structuredToCurl({
      method: model.method,
      url: escapeFormBraces(model.url),
      headers: escapeFormBraces(model.headers),
      body: escapeFormBraces(model.body),
    })
    const parsed = await parseToHttp(curl, source)
    collect(parsed.result)
    mainHttp = parsed.http
    mainHttp.editorMode = 'params'
    mainHttp.rawCurl = null
  }
  // 表单里未改动的高级选项才是权威（正式执行只读这些 options 列）；
  // 用户改过 cURL 时 TaskForm 会清空对应 options，此时保留 cURL 新解析出的值。
  if (model.requestOptions.trim()) {
    mainHttp.options = optionsToDraft(model.requestOptions)
  }

  let precheckHttp = null
  if (precheckOn && model.conditions.curl.trim()) {
    const parsed = await parseToHttp(escapeFormBraces(model.conditions.curl), source)
    collect(parsed.result)
    precheckHttp = parsed.http
    precheckHttp.rawCurl = model.conditions.curl.trim()
    if (model.precheckOptions.trim()) precheckHttp.options = optionsToDraft(model.precheckOptions)
  }
  let notifyHttp = null
  if (model.notifyEnabled && model.notifyCurl.trim()) {
    const parsed = await parseToHttp(escapeFormBraces(model.notifyCurl), source)
    collect(parsed.result)
    notifyHttp = parsed.http
    notifyHttp.rawCurl = model.notifyCurl.trim()
    if (model.notifyOptions.trim()) notifyHttp.options = optionsToDraft(model.notifyOptions)
  }

  const draft = createEmptyDraft(source)
  draft.http = mainHttp
  draft.precheckEnabled = precheckOn
  draft.precheck = precheckHttp
  draft.conditions = conditionsOf(model)
  draft.expectStatus = model.expectStatus
  draft.expectBody = model.expectBody
  draft.expectExpr = model.expectExpr
  draft.notifyEnabled = model.notifyEnabled
  draft.notify = notifyHttp
  return { draft: normalizeRequestDraft(draft), parseWarnings, parseErrors }
}

/** 草稿（含预览解析值）→ 回填任务表单；不改动执行时间等未保存设置。 */
export function applyDraftToTaskForm(
  model: TaskFormModel,
  draftInput: RequestDraft,
  preview?: PreviewResponse | null,
): { precheckOn: boolean } {
  const draft = cloneDraft(normalizeRequestDraft(draftInput))
  const mainResolved = preview?.ok ? preview.main : null
  const main = draft.http

  if (main.editorMode === 'curl' && main.rawCurl !== null) {
    model.mode = 'curl'
    model.curl = main.rawCurl
  } else {
    model.mode = 'structured'
    model.url = mainResolved?.url ?? main.url
    model.method = mainResolved?.method ?? main.method
    if (mainResolved) {
      model.headers = mainResolved.headers.map((h) => `${h.name}: ${h.value}`).join('\n')
      model.body = mainResolved.body ?? ''
    } else {
      model.headers = main.headers
        .filter((row) => row.enabled)
        .map((row) => `${row.name}: ${row.value}`)
        .join('\n')
      model.body = main.body.kind === 'form'
        ? main.body.form
            .filter((row) => row.enabled)
            .map((row) => `${row.name}=${row.value}`)
            .join('&')
        : main.body.kind === 'none'
          ? ''
          : main.body.text
    }
  }
  model.requestOptions = optionsToStorageText(mainResolved?.options ?? optionsFromDraft(main))

  model.conditions.curl = preview?.precheck?.actualCurl ??
    (draft.precheck?.rawCurl ?? '')
  applyConditionsToForm(model, {
    conditions: draft.conditions,
    expectStatus: draft.expectStatus,
    expectBody: draft.expectBody,
    expectExpr: draft.expectExpr,
    precheckCurl: model.conditions.curl,
  })
  model.notifyEnabled = draft.notifyEnabled
  model.notifyCurl = preview?.notify?.actualCurl ??
    (draft.notify?.rawCurl ?? '')
  model.notifyOptions = draft.notify
    ? optionsToStorageText(preview?.notify?.options ?? optionsFromDraft(draft.notify))
    : ''
  model.precheckOptions = draft.precheck
    ? optionsToStorageText(preview?.precheck?.options ?? optionsFromDraft(draft.precheck))
    : ''
  return { precheckOn: draft.precheckEnabled }
}

/**
 * 工作区解析后的固定值 -> 任务表单。用于「转为任务」；所有值已展开，任务保存后不再依赖环境。
 * 主请求以结构化字段 + options 保存（curl_command 保持为空），前置固定为实际 cURL（或结构化），
 * 通知固定为实际 cURL；调用方只负责填写名称与调度后保存。
 */
export function applyResolvedPayloadToTaskForm(
  model: TaskFormModel,
  payload: {
    main: ResolvedRequest
    precheck?: ResolvedRequest | null
    notify?: ResolvedRequest | null
    conditions: RequestDraft['conditions']
    expectStatus: string
    expectBody: string
    expectExpr: string
    precheckEnabled: boolean
    notifyEnabled: boolean
    name?: string
  },
): boolean {
  if (payload.name) model.name = payload.name
  model.mode = 'structured'
  model.curl = ''
  model.url = payload.main.url
  model.method = payload.main.method
  model.headers = payload.main.headers.map((h) => `${h.name}: ${h.value}`).join('\n')
  model.body = payload.main.body ?? ''
  model.requestOptions = optionsToStorageText(payload.main.options)
  model.precheckOptions =
    payload.precheckEnabled && payload.precheck ? optionsToStorageText(payload.precheck.options) : ''
  model.notifyOptions =
    payload.notifyEnabled && payload.notify ? optionsToStorageText(payload.notify.options) : ''

  const precheckCurl = payload.precheckEnabled ? (payload.precheck?.actualCurl ?? '') : ''
  applyConditionsToForm(model, {
    conditions: payload.conditions,
    expectStatus: payload.expectStatus,
    expectBody: payload.expectBody,
    expectExpr: payload.expectExpr,
    precheckCurl,
  })
  model.notifyEnabled = Boolean(payload.notifyEnabled && payload.notify)
  model.notifyCurl = payload.notifyEnabled ? (payload.notify?.actualCurl ?? '') : ''
  return Boolean(payload.precheckEnabled)
}

export function draftToOptionsSnapshot(draft: RequestDraft): Record<string, unknown> | null {
  const opts = draft.http.options
  const out: Record<string, unknown> = {}
  if (opts.insecure !== null) out.insecure = opts.insecure
  if (opts.followRedirects !== null) out.redirect = opts.followRedirects ? 'follow' : 'manual'
  if (opts.timeoutMs !== null) out.timeoutMs = opts.timeoutMs
  if (opts.proxy) out.proxy = opts.proxy
  if (opts.proxyAuthorization) out.proxyAuthorization = opts.proxyAuthorization
  return Object.keys(out).length ? out : null
}
