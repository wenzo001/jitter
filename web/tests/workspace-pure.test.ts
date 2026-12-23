/**
 * 接口调试工作区 · 纯函数测试：
 * 草稿默认值 / normalize / 克隆等价、变量引用与提取替换、JSON 树、
 * 历史分组与详情容错、draft 响应 normalize、任务固定值与同步载荷、版本冲突辅助。
 */
import { describe, expect, it } from 'vitest'
import {
  buildResolvedTaskPayload,
  buildTaskSyncPlan,
  cloneDraft,
  collectDraftVariableNames,
  collectVariableNames,
  createEmptyDraft,
  createKeyValueRow,
  draftFingerprint,
  extractLiteralToVariable,
  groupHistoryItems,
  isDraftEqual,
  isTaskVersionConflict,
  isValidVariableName,
  isValidVariableValue,
  isVersionConflict,
  normalizeHistoryDetail,
  normalizeRequestDraft,
  normalizeRunDraftResponse,
  parseJsonText,
  removeJsonPath,
  replacePlainLiteralInText,
  replaceLiteralInText,
  setJsonPath,
  stableStringify,
  upsertDraftVariable,
  validateTaskSyncSelection,
  variableRefs,
  type HistorySummary,
  type KeyValueRow,
  type PreviewResponse,
  type RequestDraft,
  type ResolvedRequest,
  type ResolvedTaskDraftPayload,
  type Task,
} from '@/types/workspace'

function row(name: string, value: string, extra: Partial<KeyValueRow> = {}): KeyValueRow {
  return createKeyValueRow({ name, value, ...extra })
}

function sampleDraft(): RequestDraft {
  const draft = createEmptyDraft('manual')
  draft.http.url = 'https://api.example.com/users/42'
  draft.http.query = [row('tag', 'a'), row('tag', 'b'), row('uid', '42')]
  draft.http.headers = [row('Authorization', 'Bearer demo-token'), row('X-User', '42')]
  draft.http.cookies = [row('sid', 'demo')]
  draft.http.body = {
    kind: 'json',
    text: '{"userId":42,"name":"张三","enabled":true}',
    form: [],
  }
  draft.http.variables = [
    { id: 'v1', name: 'host', value: 'https://api.example.com', type: 'string', enabled: true },
  ]
  return draft
}

function resolvedFixture(overrides: Partial<ResolvedRequest> = {}): ResolvedRequest {
  return {
    method: 'POST',
    url: 'https://new.example.com/users',
    headers: [
      { name: 'Content-Type', value: 'application/json' },
      { name: 'Authorization', value: 'Bearer new-token' },
    ],
    body: '{"name":"李四"}',
    options: {
      insecure: true,
      redirect: 'manual',
      timeoutMs: 3000,
      proxy: 'http://127.0.0.1:7890',
      proxyAuthorization: 'Basic abc',
    },
    headerPlan: [],
    actualCurl: "curl -X POST 'https://new.example.com/users' -H 'Content-Type: application/json' --data-raw '{\"name\":\"李四\"}'",
    templateCurl: "curl -X POST 'https://new.example.com/users' -H 'Content-Type: application/json'",
    ...overrides,
  }
}

function previewFixture(): PreviewResponse {
  return {
    ok: true,
    main: resolvedFixture(),
    precheck: resolvedFixture({
      method: 'GET',
      url: 'https://new.example.com/ping',
      headers: [],
      body: null,
      options: { insecure: null, redirect: null, timeoutMs: null, proxy: null, proxyAuthorization: null },
      actualCurl: "curl 'https://new.example.com/ping'",
      templateCurl: "curl 'https://new.example.com/ping'",
    }),
    notify: resolvedFixture({
      method: 'POST',
      url: 'https://hooks.example.com/notify',
      headers: [],
      body: '{"text":"ok"}',
      options: { insecure: null, redirect: null, timeoutMs: null, proxy: null, proxyAuthorization: null },
      actualCurl: "curl -X POST 'https://hooks.example.com/notify' --data-raw '{\"text\":\"ok\"}'",
      templateCurl: "curl -X POST 'https://hooks.example.com/notify'",
    }),
    variables: [],
    warnings: [],
    errors: [],
    variableSnapshot: { environmentId: null, environmentName: null, entries: [], takenAt: 1 },
  }
}

function taskFixture(overrides: Partial<Task> = {}): Task {
  return {
    id: 'task-1',
    name: '每天查用户',
    curl_command: null,
    request_url: 'https://old.example.com/users',
    request_method: 'GET',
    request_headers: '{"X-Old":"1"}',
    request_body: null,
    request_options: '{"timeout_ms":5000,"redirect":"follow"}',
    window_start: '09:00',
    window_end: '09:30',
    daily_jitter_minutes: 5,
    schedule_kind: 'daily',
    interval_seconds: null,
    interval_jitter_seconds: 0,
    interval_start_at: null,
    status: 'active',
    next_run_at: null,
    paused_from: null,
    paused_until: null,
    created_at: 100,
    updated_at: 1234,
    sort_order: 0,
    notify_enabled: 0,
    notify_curl_command: null,
    notify_url: null,
    notify_method: null,
    notify_headers: null,
    notify_body: null,
    notify_options: null,
    precheck_enabled: 0,
    precheck_curl_command: null,
    precheck_url: null,
    precheck_method: null,
    precheck_headers: null,
    precheck_body: null,
    precheck_options: null,
    precheck_expect_status: null,
    precheck_expr: null,
    precheck_weekdays: null,
    precheck_time_start: null,
    precheck_time_end: null,
    precheck_require_ac: 0,
    precheck_require_network: 0,
    log_retention_days: 30,
    precheck_ip_pattern: null,
    precheck_day_type: null,
    run_on_startup: 0,
    expect_status: 200,
    expect_body: '',
    expect_expr: null,
    schedule_description: '每天 09:00–09:30',
    running: false,
    running_since: null,
    schedule_error: null,
    last_run: null,
    view_enabled: 0,
    view_template_id: null,
    view_template: null,
    view_card_fields: null,
    ...overrides,
  }
}

describe('workspace · 草稿默认构造 / normalize / 等价', () => {
  it('createEmptyDraft 满足契约默认值', () => {
    const draft = createEmptyDraft()
    expect(draft.schemaVersion).toBe(1)
    expect(draft.http.source).toBe('manual')
    expect(draft.http.editorMode).toBe('params')
    expect(draft.http.method).toBe('GET')
    expect(draft.http.url).toBe('')
    expect(draft.http.rawCurl).toBeNull()
    expect(draft.http.query).toEqual([])
    expect(draft.http.headers).toEqual([])
    expect(draft.http.cookies).toEqual([])
    expect(draft.http.auth.kind).toBe('none')
    expect(draft.http.body).toEqual({ kind: 'none', text: '', form: [] })
    expect(draft.http.options).toEqual({
      timeoutMs: null,
      proxy: '',
      proxyAuthorization: '',
      followRedirects: null,
      insecure: null,
    })
    expect(draft.http.environmentId).toBeNull()
    expect(draft.precheckEnabled).toBe(false)
    expect(draft.precheck).toBeNull()
    expect(draft.notifyEnabled).toBe(false)
    expect(draft.notify).toBeNull()
    expect(draft.expectStatus).toBe('')
    expect(draft.expectBody).toBe('')
    expect(draft.expectExpr).toBe('')
    expect(draft.conditions).toEqual({
      weekdays: [],
      timeStart: '',
      timeEnd: '',
      requireAc: false,
      requireNetwork: false,
      ipPattern: '',
      dayType: '',
      expectStatus: '',
      expr: '',
    })
  })

  it('normalizeRequestDraft 宽容缺字段、补齐行 id 与默认值', () => {
    const normalized = normalizeRequestDraft({
      http: {
        method: 'post',
        url: 'https://example.com/a',
        query: [{ name: 'a', value: '1' }],
        headers: [{ id: 'keep-me', name: 'X-A', value: 'b', enabled: false, raw: 'X-A: b' }],
        body: { kind: 'raw', text: 'hello' },
        options: { timeoutMs: '1500', insecure: true },
      },
      expectStatus: 201,
      precheckEnabled: true,
      conditions: { weekdays: [1, 3, '3', 9], dayType: 'offday' },
    })
    expect(normalized.http.method).toBe('POST')
    expect(normalized.http.query[0].id).toBeTruthy()
    expect(normalized.http.query[0].enabled).toBe(true)
    expect(normalized.http.headers[0]).toMatchObject({
      id: 'keep-me',
      enabled: false,
      raw: 'X-A: b',
    })
    expect(normalized.http.body.kind).toBe('raw')
    expect(normalized.http.body.text).toBe('hello')
    expect(normalized.http.options.timeoutMs).toBe(1500)
    expect(normalized.http.options.insecure).toBe(true)
    expect(normalized.http.options.followRedirects).toBeNull()
    expect(normalized.expectStatus).toBe('201')
    expect(normalized.precheckEnabled).toBe(true)
    expect(normalized.precheck).toBeNull()
    expect(normalized.conditions.weekdays).toEqual([1, 3])
    expect(normalized.conditions.dayType).toBe('offday')
  })

  it('normalizeRequestDraft 对 null / 垃圾输入返回可用默认草稿', () => {
    const draft = normalizeRequestDraft(null)
    expect(draft.http.method).toBe('GET')
    expect(draft.http.body.kind).toBe('none')
    expect(draft.conditions.weekdays).toEqual([])
    expect(normalizeRequestDraft({ http: { body: { kind: 'nope' }, auth: { kind: 'nope' } } }).http.body.kind).toBe('none')
    expect(normalizeRequestDraft({ http: { auth: { kind: 'nope' } } }).http.auth.kind).toBe('none')
  })

  it('cloneDraft 深拷贝；isDraftEqual 忽略键顺序并补齐默认值', () => {
    const original = sampleDraft()
    const copy = cloneDraft(original)
    copy.http.query[0].value = 'changed'
    copy.http.headers.push(row('X-Extra', '1'))
    expect(original.http.query[0].value).toBe('a')
    expect(original.http.headers).toHaveLength(2)

    expect(isDraftEqual(original, cloneDraft(original))).toBe(true)
    expect(isDraftEqual(original, copy)).toBe(false)
    expect(draftFingerprint(original)).toBe(draftFingerprint(cloneDraft(original)))

    const a = normalizeRequestDraft({ http: { url: 'https://x', method: 'GET' }, expectStatus: '' })
    const b = normalizeRequestDraft({ expectStatus: '', http: { method: 'GET', url: 'https://x' } })
    expect(draftFingerprint(a)).toBe(draftFingerprint(b))
    expect(stableStringify({ b: 1, a: { d: 2, c: 3 } })).toBe('{"a":{"c":3,"d":2},"b":1}')
  })

  it('保留禁用行 / 原始片段 / 变量 / 环境引用（保存模板不丢编辑元数据）', () => {
    const draft = sampleDraft()
    draft.http.query[1].enabled = false
    draft.http.query[1].raw = 'tag=b'
    draft.http.environmentId = 'env-1'
    const normalized = normalizeRequestDraft(cloneDraft(draft))
    expect(normalized.http.query[1].enabled).toBe(false)
    expect(normalized.http.query[1].raw).toBe('tag=b')
    expect(normalized.http.variables).toHaveLength(1)
    expect(normalized.http.variables[0]).toMatchObject({ name: 'host', value: 'https://api.example.com', enabled: true })
    expect(normalized.http.environmentId).toBe('env-1')
  })
})

describe('workspace · 变量引用 / 校验 / 提取替换', () => {
  it('{{name}} 引用不匹配转义 \\{{ 与已有变量内部', () => {
    expect(collectVariableNames('{{a}} {{b}} \\{{c}} {{a}}')).toEqual(['a', 'b'])
    expect(variableRefs('x \\{{no}} {{yes}}').map((item) => item.name)).toEqual(['yes'])
    expect(variableRefs('plain text')).toEqual([])

    const replaced = replaceLiteralInText('{{token}} token TOKEN token', 'token', 'abc')
    expect(replaced.text).toBe('{{token}} {{abc}} TOKEN {{abc}}')
    expect(replaced.count).toBe(2)

    expect(replaceLiteralInText('a a', 'a', 'x', { all: false })).toEqual({
      text: '{{x}} a',
      count: 1,
    })
    expect(replaceLiteralInText('nothing', 'zzz', 'x')).toEqual({ text: 'nothing', count: 0 })

    // 普通查找替换按字面文本替换（不包 {{}}），同样不碰变量表达式内部。
    const plain = replacePlainLiteralInText('x-token Bearer token', 'token', 'secret')
    expect(plain).toEqual({ text: 'x-secret Bearer secret', count: 2 })
    expect(replacePlainLiteralInText('{{token}} token', 'token', 'secret')).toEqual({
      text: '{{token}} secret',
      count: 1,
    })
    expect(replacePlainLiteralInText('a a', 'a', 'b', { all: false })).toEqual({ text: 'b a', count: 1 })
  })

  it('collectDraftVariableNames 收集 URL / 行 / Body / 请求变量中的引用（忽略禁用行）', () => {
    const draft = sampleDraft()
    draft.http.url = 'https://{{host}}/users/{{userId}}'
    draft.http.query = [
      row('tag', '{{tagName}}'),
      row('ignored', '{{shouldNotAppear}}', { enabled: false }),
    ]
    draft.http.body.text = '{"user":"{{bodyUser}}"}'
    draft.http.variables.push({
      id: 'v2',
      name: 'combo',
      value: '{{host}}-{{comboPart}}',
      type: 'string',
      enabled: true,
    })
    const names = collectDraftVariableNames(draft)
    expect(names).toEqual(expect.arrayContaining(['host', 'userId', 'tagName', 'bodyUser', 'comboPart']))
    expect(names).not.toContain('shouldNotAppear')
  })

  it('extractLiteralToVariable 当前行 / 当前字段 / 当前表 / 整请求，且不修改原草稿', () => {
    const draft = sampleDraft()
    draft.http.headers[1].raw = 'X-User: 42'
    draft.http.query[2].raw = 'uid=42'

    // 当前表：只改 query 表中出现 42 的行；raw 清空，其它表不动。
    const byTable = extractLiteralToVariable(draft, {
      literal: '42',
      variableName: 'userId',
      scope: 'table',
      table: 'query',
    })
    expect(byTable.count).toBe(1)
    expect(byTable.draft.http.query[2].value).toBe('{{userId}}')
    expect(byTable.draft.http.query[2].raw).toBeNull()
    expect(byTable.draft.http.query[0].value).toBe('a')
    expect(byTable.draft.http.headers[1].value).toBe('42')
    expect(draft.http.query[2].value).toBe('42')

    // 当前字段：只替换该行 value，名称不动。
    const byField = extractLiteralToVariable(draft, {
      literal: 'a',
      variableName: 'tagValue',
      scope: 'field',
      table: 'query',
      rowId: draft.http.query[0].id,
      rowField: 'value',
    })
    expect(byField.count).toBe(1)
    expect(byField.draft.http.query[0].value).toBe('{{tagValue}}')
    expect(byField.draft.http.query[0].name).toBe('tag')
    expect(byField.draft.http.query[1].value).toBe('b')

    // 当前行：名称与值都命中时计数 2。
    const bothRow = row('token', 'token')
    const draft2 = cloneDraft(draft)
    draft2.http.headers = [bothRow]
    const byRow = extractLiteralToVariable(draft2, {
      literal: 'token',
      variableName: 'tok',
      scope: 'row',
      table: 'headers',
      rowId: bothRow.id,
    })
    expect(byRow.count).toBe(2)
    expect(byRow.draft.http.headers[0].name).toBe('{{tok}}')
    expect(byRow.draft.http.headers[0].value).toBe('{{tok}}')

    // 整请求：URL / query / header / JSON body 都替换；cookie 未命中保持原样。
    const all = extractLiteralToVariable(draft, {
      literal: '42',
      variableName: 'userId',
      scope: 'all',
    })
    expect(all.draft.http.url).toBe('https://api.example.com/users/{{userId}}')
    expect(all.draft.http.query[2].value).toBe('{{userId}}')
    expect(all.draft.http.headers[1].value).toBe('{{userId}}')
    expect(all.draft.http.body.text).toContain('"userId":{{userId}}')
    expect(all.draft.http.cookies[0].value).toBe('demo')
    expect(all.count).toBe(4)

    // 已存在的变量表达式内部不被二次替换。
    const again = extractLiteralToVariable(all.draft, {
      literal: 'userId',
      variableName: 'other',
      scope: 'all',
    })
    // 变量表达式 {{userId}} 内部不替换；只有 JSON 的键名 "userId" 是普通文本，命中 1 处。
    expect(again.count).toBe(1)
    expect(again.draft.http.url).toBe(all.draft.http.url)
    expect(again.draft.http.query[2].value).toBe('{{userId}}')
    expect(again.draft.http.body.text).toContain('{{userId}}')
  })

  it('非法变量名 / 空字面量不产生替换', () => {
    const draft = sampleDraft()
    expect(
      extractLiteralToVariable(draft, { literal: '42', variableName: 'bad name', scope: 'all' }).count,
    ).toBe(0)
    expect(
      extractLiteralToVariable(draft, { literal: '', variableName: 'x', scope: 'all' }).count,
    ).toBe(0)
  })

  it('upsertDraftVariable 添加或覆盖；变量名与类型校验', () => {
    const draft = sampleDraft()
    const added = upsertDraftVariable(draft, { name: 'userId', value: '42', type: 'number' })
    expect(added.http.variables.find((item) => item.name === 'userId')).toMatchObject({
      value: '42',
      type: 'number',
      enabled: true,
    })
    const replaced = upsertDraftVariable(added, { name: 'userId', value: '7' })
    expect(replaced.http.variables.filter((item) => item.name === 'userId')).toHaveLength(1)
    expect(replaced.http.variables.find((item) => item.name === 'userId')?.value).toBe('7')
    expect(upsertDraftVariable(draft, { name: 'bad name', value: '1' }).http.variables).toHaveLength(1)

    expect(isValidVariableName('user_id')).toBe(true)
    expect(isValidVariableName('user-id.2')).toBe(true)
    expect(isValidVariableName('')).toBe(false)
    expect(isValidVariableName('bad name')).toBe(false)
    expect(isValidVariableName('a{{b}}')).toBe(false)

    expect(isValidVariableValue('anything', 'string')).toBe(true)
    expect(isValidVariableValue('42', 'number')).toBe(true)
    expect(isValidVariableValue('', 'number')).toBe(false)
    expect(isValidVariableValue('abc', 'number')).toBe(false)
    expect(isValidVariableValue('true', 'boolean')).toBe(true)
    expect(isValidVariableValue('yes', 'boolean')).toBe(false)
    expect(isValidVariableValue('{"a":1}', 'json')).toBe(true)
    expect(isValidVariableValue('{oops', 'json')).toBe(false)
  })
})

describe('workspace · JSON 树 / 源码辅助', () => {
  it('parseJsonText 成功 / 失败给出可读行列', () => {
    const good = parseJsonText('{"a":1,"b":[true,null]}')
    expect(good.ok).toBe(true)
    expect(good.value).toEqual({ a: 1, b: [true, null] })

    const bad = parseJsonText('{\n  "a": 1,\n  "b": }\n}')
    expect(bad.ok).toBe(false)
    // 不同 V8 版本会把错误指向出错 token（第 3 行 `}`）或其后位置（第 4 行），两者都能定位。
    expect(bad.error?.line).toBeGreaterThanOrEqual(3)
    expect(bad.error?.line).toBeLessThanOrEqual(4)
    expect(bad.error?.column).toBeGreaterThanOrEqual(1)
    expect(bad.error?.message).toBeTruthy()

    expect(parseJsonText('').ok).toBe(false)
  })

  it('setJsonPath / removeJsonPath 不可变更新且保留类型', () => {
    const root = { a: { b: [1, 2], flag: true }, n: 7, text: 'x' }
    const updated = setJsonPath(root, ['a', 'b', 1], 99) as typeof root
    expect(updated.a.b).toEqual([1, 99])
    expect((updated.a.flag as unknown as boolean)).toBe(true)
    expect(root.a.b).toEqual([1, 2])

    const withField = setJsonPath(root, ['a', 'newField'], false) as Record<string, unknown>
    expect((withField.a as Record<string, unknown>).newField).toBe(false)
    expect(root.a).not.toHaveProperty('newField')

    const withNull = setJsonPath(root, ['a', 'b', 0], null) as typeof root
    expect(withNull.a.b[0]).toBeNull()

    const withoutArrayItem = removeJsonPath(root, ['a', 'b', 0]) as typeof root
    expect(withoutArrayItem.a.b).toEqual([2])
    expect(root.a.b).toEqual([1, 2])

    const withoutKey = removeJsonPath(root, ['a', 'flag']) as typeof root
    expect(withoutKey.a).not.toHaveProperty('flag')
    expect(withoutKey.n).toBe(7)
  })
})

describe('workspace · 历史分组 / 详情容错 / draft 响应', () => {
  function historyItem(
    id: string,
    createdAt: number,
    pinnedAt: number | null = null,
  ): HistorySummary {
    return {
      id,
      attemptId: `att-${id}`,
      createdAt,
      finishedAt: createdAt + 10,
      source: 'manual',
      taskId: null,
      savedRequestId: null,
      name: id,
      method: 'GET',
      url: `https://example.com/${id}`,
      status: 200,
      durationMs: 10,
      sent: true,
      matched: true,
      skipped: false,
      outcome: 'success',
      error: null,
      pinnedAt,
      truncated: false,
      bodyBytes: 10,
    }
  }

  it('groupHistoryItems 置顶优先（按置顶时间倒序），其余按本地日期分组', () => {
    const now = new Date(2026, 11, 23, 12, 0, 0).getTime()
    const items = [
      historyItem('today-1', now - 1000),
      historyItem('yesterday-1', now - 24 * 60 * 60 * 1000),
      historyItem('pinned-old', now - 5 * 24 * 60 * 60 * 1000, now - 100),
      historyItem('pinned-new', now - 6 * 24 * 60 * 60 * 1000, now - 50),
      historyItem('earlier-1', new Date(2026, 11, 20, 10, 0, 0).getTime()),
    ]
    const groups = groupHistoryItems(items, now)
    expect(groups[0]).toMatchObject({ kind: 'pinned', dayKey: null })
    expect(groups[0].items.map((item) => item.id)).toEqual(['pinned-new', 'pinned-old'])

    expect(groups.slice(1).map((group) => group.kind)).toEqual(['today', 'yesterday', 'earlier'])
    expect(groups[1].items.map((item) => item.id)).toEqual(['today-1'])
    expect(groups[2].items.map((item) => item.id)).toEqual(['yesterday-1'])
    expect(groups[3].dayKey).toBe('2026-12-20')
    expect(groups[3].items.map((item) => item.id)).toEqual(['earlier-1'])

    // 同一批记录只出现一次（置顶不再出现在日期分组）。
    const flat = groups.flatMap((group) => group.items.map((item) => item.id))
    expect(new Set(flat).size).toBe(items.length)
  })

  it('旧记录 / 损坏字段容错：无 draft 不崩溃，字段回退为空', () => {
    const old = normalizeHistoryDetail({
      item: {
        id: 'old-1',
        attemptId: 'att-old',
        createdAt: 1000,
        source: 'task',
        task_id: 'task-1',
        method: 'GET',
        url: 'https://old.example.com',
        status: 500,
        durationMs: 20,
        sent: true,
        outcome: 'failed',
        error: 'boom',
        pinnedAt: null,
        draft: null,
        variableSnapshot: null,
        resolved: null,
        summary: null,
        steps: '[]',
        responseBody: null,
        responseHeaders: null,
        requestHeaders: null,
        requestBody: null,
      },
    })
    expect(old).not.toBeNull()
    expect(old?.id).toBe('old-1')
    expect(old?.taskId).toBe('task-1')
    expect(old?.draft).toBeNull()
    expect(old?.variableSnapshot).toBeNull()
    expect(old?.resolved).toBeNull()
    expect(old?.steps).toEqual([])
    expect(old?.responseHeaders).toBeNull()
    expect(old?.outcome).toBe('failed')
    expect(old?.error).toBe('boom')
    expect(old?.pinnedAt).toBeNull()
    expect(old?.finishedAt).toBeNull()
    expect(old?.bodyBytes).toBe(0)
  })

  it('完整详情：JSON 字符串字段被解析为草稿 / 快照 / 最终配置 / 步骤 / 头', () => {
    const draft = sampleDraft()
    draft.http.url = 'https://api.example.com/users/{{userId}}'
    const detail = normalizeHistoryDetail({
      item: {
        id: 'h-full',
        attemptId: 'att-full',
        createdAt: 2000,
        finishedAt: 2050,
        source: 'manual',
        method: 'POST',
        url: 'https://api.example.com/users/42',
        status: 200,
        durationMs: 50,
        sent: true,
        matched: true,
        skipped: false,
        outcome: 'success',
        error: null,
        pinnedAt: 3000,
        truncated: true,
        bodyBytes: 99,
        draft: JSON.stringify(draft),
        variableSnapshot: JSON.stringify({
          environmentId: 'env-1',
          environmentName: '测试',
          entries: [
            { scope: 'environment', scopeId: 'env-1', name: 'userId', value: '42', type: 'string' },
          ],
          takenAt: 1500,
        }),
        resolved: JSON.stringify({
          main: {
            method: 'POST',
            url: 'https://api.example.com/users/42',
            headers: [{ name: 'X-A', value: '1' }],
            body: '{"a":1}',
            options: {},
            headerPlan: [],
            actualCurl: "curl -X POST 'https://api.example.com/users/42'",
            templateCurl: "curl -X POST 'https://api.example.com/users/{{userId}}'",
          },
          precheck: null,
          notify: null,
          warnings: [],
          errors: [],
          variables: [],
        }),
        summary: JSON.stringify({
          matched: true,
          skipped: false,
          status: 200,
          error: null,
          totalMs: 50,
          notifySent: false,
          notifyFailed: false,
        }),
        steps: JSON.stringify([
          {
            key: 'main',
            title: '主请求',
            status: 'ok',
            detail: 'HTTP 200',
            durationMs: 40,
            request: { method: 'POST', url: 'https://api.example.com/users/42', headers: {}, body: '{"a":1}' },
            response: { status: 200, headers: { 'content-type': 'application/json' }, body: '{"ok":true}', truncated: false, error: null, aborted: false, durationMs: 40 },
          },
        ]),
        responseBody: '{"ok":true}',
        responseHeaders: JSON.stringify({ 'content-type': 'application/json' }),
        requestHeaders: JSON.stringify([{ name: 'X-A', value: '1' }]),
        requestBody: '{"a":1}',
      },
    })
    expect(detail?.draft?.http.url).toBe('https://api.example.com/users/{{userId}}')
    expect(detail?.draft?.http.headers[0]).toMatchObject({ name: 'Authorization', value: 'Bearer demo-token' })
    expect(detail?.variableSnapshot?.environmentName).toBe('测试')
    expect(detail?.variableSnapshot?.entries[0]).toMatchObject({ name: 'userId', value: '42', scope: 'environment' })
    expect(detail?.resolved?.main?.url).toBe('https://api.example.com/users/42')
    expect(detail?.summary?.matched).toBe(true)
    expect(detail?.summary?.totalMs).toBe(50)
    expect(detail?.steps).toHaveLength(1)
    expect(detail?.steps[0].key).toBe('main')
    expect(detail?.responseBody).toBe('{"ok":true}')
    expect(detail?.responseHeaders).toEqual({ 'content-type': 'application/json' })
    expect(detail?.requestHeaders).toEqual({ 'X-A': '1' })
    expect(detail?.requestBody).toBe('{"a":1}')
    expect(detail?.pinnedAt).toBe(3000)
    expect(detail?.truncated).toBe(true)
    expect(detail?.finishedAt).toBe(2050)
  })

  it('normalizeRunDraftResponse 同时提供 snake_case 与 camelCase 别名', () => {
    const fromSnake = normalizeRunDraftResponse({
      result: { steps: [], summary: { matched: true, skipped: false, status: 200, error: null, totalMs: 12, notifySent: false, notifyFailed: false } },
      test_run_id: null,
      history_id: 'hist-1',
      history_saved: false,
      history_error: 'disk full',
      duplicate: true,
      sent: true,
    })
    expect(fromSnake.historyId).toBe('hist-1')
    expect(fromSnake.history_id).toBe('hist-1')
    expect(fromSnake.historySaved).toBe(false)
    expect(fromSnake.history_saved).toBe(false)
    expect(fromSnake.historyError).toBe('disk full')
    expect(fromSnake.history_error).toBe('disk full')
    expect(fromSnake.duplicate).toBe(true)
    expect(fromSnake.sent).toBe(true)
    expect(fromSnake.result.summary.matched).toBe(true)
    expect(fromSnake.test_run_id).toBeNull()

    const fromCamel = normalizeRunDraftResponse({
      result: { steps: [], summary: {} },
      historyId: 'hist-2',
      historySaved: true,
    })
    expect(fromCamel.history_id).toBe('hist-2')
    expect(fromCamel.historyId).toBe('hist-2')
    expect(fromCamel.historySaved).toBe(true)
    expect(fromCamel.history_saved).toBe(true)
    expect(fromCamel.historyError).toBeNull()
    expect(fromCamel.duplicate).toBe(false)
    expect(fromCamel.result.steps).toEqual([])

    const missing = normalizeRunDraftResponse({})
    expect(missing.historyId).toBeNull()
    expect(missing.historySaved).toBe(false)
    expect(missing.sent).toBe(false)
  })
})

describe('workspace · 任务固定值与同步载荷', () => {
  it('buildResolvedTaskPayload 仅在预览通过且有主请求时返回；按启用状态带前置 / 通知', () => {
    const draft = sampleDraft()
    draft.precheckEnabled = false
    draft.notifyEnabled = false
    expect(buildResolvedTaskPayload(draft, previewFixture(), '  我的接口  ')).toMatchObject({
      name: '我的接口',
      precheckEnabled: false,
      notifyEnabled: false,
      precheck: null,
      notify: null,
    })
    expect(buildResolvedTaskPayload(draft, { ...previewFixture(), ok: false })).toBeNull()
    expect(buildResolvedTaskPayload(draft, { ...previewFixture(), main: null })).toBeNull()
    expect(buildResolvedTaskPayload(draft, null)).toBeNull()

    draft.precheckEnabled = true
    draft.notifyEnabled = true
    const payload = buildResolvedTaskPayload(draft, previewFixture())
    expect(payload?.precheck?.url).toBe('https://new.example.com/ping')
    expect(payload?.notify?.url).toBe('https://hooks.example.com/notify')
    expect(payload?.main.url).toBe('https://new.example.com/users')
    expect(payload?.conditions).toEqual(draft.conditions)
    expect(payload?.expectBody).toBe('')
  })

  it('默认仅主请求：写入结构化固定值、camelCase options 与 expected_updated_at，保留排期/判定/通知/日志配置', () => {
    const task = taskFixture({
      expect_status: 201,
      expect_body: '{"ok":true}',
      expect_expr: 'data.ok=true',
      notify_enabled: 1,
      notify_curl_command: "curl -X POST 'https://old.example.com/notify'",
      precheck_enabled: 1,
      precheck_weekdays: '1,3',
      precheck_expect_status: 200,
      precheck_url: 'https://old.example.com/ping',
      precheck_method: 'GET',
      log_retention_days: 14,
      view_enabled: 1,
      view_template: '{"rows":[]}',
      view_card_fields: '["today"]',
    })
    const draft = sampleDraft()
    const resolvedPayload = buildResolvedTaskPayload(draft, previewFixture()) as ResolvedTaskDraftPayload
    const selection = { main: true, precheck: false, judgment: false, notify: false }
    const { payload, changes } = buildTaskSyncPlan(task, resolvedPayload, selection, draft)

    expect(payload.expected_updated_at).toBe(1234)
    expect(payload.name).toBe('每天查用户')
    expect(payload.mode).toBe('structured')
    expect(payload.schedule_kind).toBe('daily')
    expect(payload.window_start).toBe('09:00')
    expect(payload.window_end).toBe('09:30')
    expect(payload.daily_jitter_minutes).toBe(5)
    expect(payload.run_on_startup).toBe(false)
    expect(payload.url).toBe('https://new.example.com/users')
    expect(payload.method).toBe('POST')
    expect(payload.headers).toEqual({
      'Content-Type': 'application/json',
      Authorization: 'Bearer new-token',
    })
    expect(payload.body).toBe('{"name":"李四"}')
    expect(payload.request_options).toEqual({
      insecure: true,
      redirect: 'manual',
      timeoutMs: 3000,
      proxy: 'http://127.0.0.1:7890',
      proxyAuthorization: 'Basic abc',
    })
    expect(payload.curl).toBeUndefined()

    // 未勾选的组保持原值。
    expect(payload.precheck_enabled).toBe(true)
    expect(payload.precheck_weekdays).toEqual([1, 3])
    expect(payload.precheck_expect_status).toBe(200)
    expect(payload.precheck_url).toBe('https://old.example.com/ping')
    expect(payload.expect_status).toBe(201)
    expect(payload.expect_body).toBe('{"ok":true}')
    expect(payload.expect_expr).toBe('data.ok=true')
    expect(payload.notify_enabled).toBe(true)
    expect(payload.notify_curl).toBe("curl -X POST 'https://old.example.com/notify'")
    expect(payload.log_retention_days).toBe(14)
    expect(payload.view_enabled).toBe(true)
    expect(payload.view_template).toBe('{"rows":[]}')
    expect(payload.view_card_fields).toEqual(['today'])
    // 不传 status：保持目标任务启停 / 暂停状态。
    expect(payload.status).toBeUndefined()

    const mainChanges = changes.filter((change) => change.group === 'main')
    expect(mainChanges.map((change) => change.field)).toEqual([
      'method',
      'url',
      'headers',
      'body',
      'options',
    ])
    expect(mainChanges.find((change) => change.field === 'url')).toMatchObject({
      before: 'https://old.example.com/users',
      after: 'https://new.example.com/users',
      changed: true,
    })
    expect(mainChanges.find((change) => change.field === 'method')?.changed).toBe(true)
    expect(changes.filter((change) => change.group === 'precheck').every((change) => !change.changed)).toBe(true)
    expect(changes.filter((change) => change.group === 'notify').every((change) => !change.changed)).toBe(true)
  })

  it('勾选全部：更新主请求 + 前置/条件 + 成功判定 + 通知', () => {
    const task = taskFixture({ notify_enabled: 1, notify_curl_command: "curl -X POST 'https://old.example.com/notify'" })
    const draft = sampleDraft()
    draft.precheckEnabled = true
    draft.notifyEnabled = true
    draft.conditions = {
      weekdays: [2, 4],
      timeStart: '08:00',
      timeEnd: '09:00',
      requireAc: true,
      requireNetwork: true,
      ipPattern: '10.*',
      dayType: 'workday',
      expectStatus: '204',
      expr: 'data.ok=1',
    }
    draft.expectStatus = '202'
    draft.expectBody = '{"accepted":true}'
    draft.expectExpr = 'data.accepted=true'
    const resolvedPayload = buildResolvedTaskPayload(draft, previewFixture()) as ResolvedTaskDraftPayload
    const selection = { main: true, precheck: true, judgment: true, notify: true }
    const { payload, changes } = buildTaskSyncPlan(task, resolvedPayload, selection, draft)

    expect(payload.precheck_enabled).toBe(true)
    expect(payload.precheck_weekdays).toEqual([2, 4])
    expect(payload.precheck_time_start).toBe('08:00')
    expect(payload.precheck_time_end).toBe('09:00')
    expect(payload.precheck_require_ac).toBe(true)
    expect(payload.precheck_require_network).toBe(true)
    expect(payload.precheck_ip_pattern).toBe('10.*')
    expect(payload.precheck_day_type).toBe('workday')
    expect(payload.precheck_expect_status).toBe(204)
    expect(payload.precheck_expr).toBe('data.ok=1')
    expect(payload.precheck_url).toBe('https://new.example.com/ping')
    expect(payload.precheck_method).toBe('GET')
    expect(payload.precheck_headers).toEqual({})
    expect(payload.precheck_body).toBe('')
    expect(payload.precheck_options).toEqual({
      insecure: null,
      redirect: null,
      timeoutMs: null,
      proxy: null,
      proxyAuthorization: null,
    })
    expect(payload.precheck_curl).toBeUndefined()

    expect(payload.expect_status).toBe(202)
    expect(payload.expect_body).toBe('{"accepted":true}')
    expect(payload.expect_expr).toBe('data.accepted=true')
    expect(payload.notify_enabled).toBe(true)
    expect(payload.notify_curl).toBe(resolvedPayload.notify?.actualCurl)

    const changedGroups = new Set(changes.filter((change) => change.changed).map((change) => change.group))
    expect(changedGroups).toEqual(new Set(['main', 'precheck', 'judgment', 'notify']))
  })

  it('仅本地条件的前置：不写 precheck_url；关闭前置 / 通知时清空对应固定值', () => {
    const task = taskFixture({
      precheck_enabled: 1,
      precheck_curl_command: "curl 'https://old.example.com/ping'",
      notify_enabled: 1,
      notify_curl_command: "curl -X POST 'https://old.example.com/notify'",
    })
    const draft = sampleDraft()
    draft.precheckEnabled = true
    draft.precheck = null
    draft.conditions.weekdays = [1, 5]
    draft.conditions.requireNetwork = true
    draft.notifyEnabled = false
    const preview = previewFixture()
    preview.precheck = null
    preview.notify = null
    const resolvedPayload = buildResolvedTaskPayload(draft, preview) as ResolvedTaskDraftPayload
    expect(resolvedPayload.precheck).toBeNull()

    const plan = buildTaskSyncPlan(
      task,
      resolvedPayload,
      { main: false, precheck: true, judgment: false, notify: true },
      draft,
    )
    expect(plan.payload.precheck_enabled).toBe(true)
    expect(plan.payload.precheck_weekdays).toEqual([1, 5])
    expect(plan.payload.precheck_require_network).toBe(true)
    expect(plan.payload.precheck_url).toBeUndefined()
    expect(plan.payload.precheck_curl).toBeUndefined()
    expect(plan.payload.notify_enabled).toBe(false)
    expect(plan.payload.notify_curl).toBe('')

    // 关闭前置：删除所有 precheck_* 字段（只发送 precheck_enabled:false）。
    const offDraft = sampleDraft()
    offDraft.precheckEnabled = false
    const offPayload = buildResolvedTaskPayload(offDraft, previewFixture()) as ResolvedTaskDraftPayload
    const offPlan = buildTaskSyncPlan(task, offPayload, { main: false, precheck: true, judgment: false, notify: false }, offDraft)
    expect(offPlan.payload.precheck_enabled).toBe(false)
    expect(
      Object.keys(offPlan.payload).filter((key) => key.startsWith('precheck_') && key !== 'precheck_enabled'),
    ).toEqual([])
  })

  it('validateTaskSyncSelection 覆盖缺少主请求 / 条件为空 / 前置判定无请求 / 通知缺失 / 状态码非法', () => {
    const draft = sampleDraft()
    const resolvedPayload = buildResolvedTaskPayload(draft, previewFixture()) as ResolvedTaskDraftPayload
    const selection = { main: true, precheck: false, judgment: false, notify: false }
    expect(validateTaskSyncSelection(draft, resolvedPayload, selection)).toEqual([])
    expect(validateTaskSyncSelection(draft, null, selection)).toEqual(['main-missing'])

    // 前置开启但既无本地条件也无前置请求。
    const emptyPre = cloneDraft(draft)
    emptyPre.precheckEnabled = true
    emptyPre.precheck = null
    const preview = previewFixture()
    preview.precheck = null
    const emptyPayload = buildResolvedTaskPayload(emptyPre, preview) as ResolvedTaskDraftPayload
    const preSelection = { main: false, precheck: true, judgment: false, notify: false }
    expect(validateTaskSyncSelection(emptyPre, emptyPayload, preSelection)).toContain(
      'precheck-conditions-empty',
    )

    // 本地条件存在，但配了前置成功判定却没有前置请求。
    emptyPre.conditions.requireAc = true
    emptyPre.conditions.expectStatus = '200'
    const errors = validateTaskSyncSelection(emptyPre, emptyPayload, preSelection)
    expect(errors).toContain('precheck-expect-without-request')
    expect(errors).not.toContain('precheck-conditions-empty')

    // 状态码非法。
    const badStatus = cloneDraft(draft)
    badStatus.precheckEnabled = true
    badStatus.expectStatus = 'abc'
    badStatus.conditions.expectStatus = '99'
    const badSel = { main: true, precheck: true, judgment: true, notify: false }
    const badPayload = buildResolvedTaskPayload(badStatus, previewFixture()) as ResolvedTaskDraftPayload
    const badErrors = validateTaskSyncSelection(badStatus, badPayload, badSel)
    expect(badErrors).toContain('expect-status-invalid')
    expect(badErrors).toContain('precheck-expect-status-invalid')

    // 通知启用但没有通知固定值。
    const notifyDraft = cloneDraft(draft)
    notifyDraft.notifyEnabled = true
    const notifyPreview = previewFixture()
    notifyPreview.notify = null
    const notifyPayload = buildResolvedTaskPayload(notifyDraft, notifyPreview) as ResolvedTaskDraftPayload
    expect(
      validateTaskSyncSelection(notifyDraft, notifyPayload, {
        main: false,
        precheck: false,
        judgment: false,
        notify: true,
      }),
    ).toContain('notify-missing')
  })

  it('旧任务 curl 模式：未勾选主请求时原样保留 curl；勾选后切换为结构化且删除 curl', () => {
    const task = taskFixture({ curl_command: "curl -X GET 'https://legacy.example.com/a'" })
    const draft = sampleDraft()
    const resolvedPayload = buildResolvedTaskPayload(draft, previewFixture()) as ResolvedTaskDraftPayload
    const kept = buildTaskSyncPlan(task, resolvedPayload, { main: false, precheck: false, judgment: false, notify: false }, draft)
    expect(kept.payload.mode).toBe('curl')
    expect(kept.payload.curl).toBe("curl -X GET 'https://legacy.example.com/a'")
    expect(kept.payload.url).toBeUndefined()

    const replaced = buildTaskSyncPlan(task, resolvedPayload, { main: true, precheck: false, judgment: false, notify: false }, draft)
    expect(replaced.payload.mode).toBe('structured')
    expect(replaced.payload.curl).toBeUndefined()
    expect(replaced.payload.url).toBe('https://new.example.com/users')
  })

  it('版本冲突辅助按 code 识别', () => {
    expect(isVersionConflict({ code: 'VERSION_CONFLICT' })).toBe(true)
    expect(isVersionConflict({ code: 'SOMETHING_ELSE' })).toBe(false)
    expect(isVersionConflict(new Error('x'))).toBe(false)
    expect(isVersionConflict(null)).toBe(false)
    expect(isTaskVersionConflict({ code: 'TASK_VERSION_CONFLICT' })).toBe(true)
    expect(isTaskVersionConflict({ code: 'VERSION_CONFLICT' })).toBe(false)
  })
})

describe('workspace · F3 同步时保留未勾选组的 options', () => {
  const selectionNone = { main: false, precheck: false, judgment: false, notify: false }

  it('未勾选的主请求 cURL / 前置 cURL / 通知：request_options、precheck_options、notify_options 原样保留', () => {
    const task = taskFixture({
      curl_command: "curl -k --max-time 9 'https://old.example.com/main'",
      request_options: '{"insecure":true,"timeout_ms":2222,"proxy":"http://127.0.0.1:7890"}',
      precheck_enabled: 1,
      precheck_curl_command: "curl -k 'https://old.example.com/pre'",
      precheck_options: '{"insecure":true,"timeoutMs":3333,"redirect":"manual"}',
      notify_enabled: 1,
      notify_curl_command: "curl -k --max-time 4 'https://hooks.example.com/notify'",
      notify_options: '{"insecure":true,"timeoutMs":4444,"proxy_authorization":"Bearer p"}',
    })
    const plan = buildTaskSyncPlan(task, null, selectionNone, sampleDraft())
    expect(plan.payload.mode).toBe('curl')
    expect(plan.payload.curl).toBe(task.curl_command)
    // snake_case → camelCase 归一化后写回，不能丢。
    expect(plan.payload.request_options).toEqual({
      insecure: true,
      timeoutMs: 2222,
      proxy: 'http://127.0.0.1:7890',
    })
    expect(plan.payload.precheck_curl).toBe(task.precheck_curl_command)
    expect(plan.payload.precheck_options).toEqual({
      insecure: true,
      timeoutMs: 3333,
      redirect: 'manual',
    })
    expect(plan.payload.notify_curl).toBe(task.notify_curl_command)
    expect(plan.payload.notify_options).toEqual({
      insecure: true,
      timeoutMs: 4444,
      proxyAuthorization: 'Bearer p',
    })
  })

  it('未勾选组只有 options、没有 curl / precheck 时：仍保留已有的结构请求 options，不凭空生成 curl', () => {
    const task = taskFixture({
      request_url: 'https://old.example.com/structured',
      request_method: 'POST',
      request_options: '{"insecure":false,"redirect":"follow","timeoutMs":1500}',
      precheck_enabled: 1,
      precheck_url: 'https://old.example.com/ping',
      precheck_method: 'GET',
      precheck_options: '{"insecure":true,"timeoutMs":2500}',
      notify_enabled: 1,
      notify_curl_command: "curl 'https://hooks.example.com/notify'",
    })
    const plan = buildTaskSyncPlan(task, null, selectionNone, sampleDraft())
    expect(plan.payload.mode).toBe('structured')
    expect(plan.payload.curl).toBeUndefined()
    expect(plan.payload.request_options).toEqual({
      insecure: false,
      redirect: 'follow',
      timeoutMs: 1500,
    })
    expect(plan.payload.precheck_url).toBe('https://old.example.com/ping')
    expect(plan.payload.precheck_options).toEqual({ insecure: true, timeoutMs: 2500 })
    // 任务没有 notify_options 时不额外写字段。
    expect(plan.payload.notify_options).toBeUndefined()
  })

  it('勾选通知：notify_options 取 preview 解析出的最终 options；关闭通知时清除旧 notify_options', () => {
    const task = taskFixture({
      notify_enabled: 1,
      notify_curl_command: "curl -k 'https://old.example.com/notify'",
      notify_options: '{"insecure":true,"timeoutMs":4444}',
    })
    const draft = sampleDraft()
    draft.notifyEnabled = true
    const preview = previewFixture()
    preview.notify = resolvedFixture({
      method: 'POST',
      url: 'https://hooks.example.com/notify',
      headers: [],
      body: '{"text":"ok"}',
      options: {
        insecure: false,
        redirect: 'follow',
        timeoutMs: 2500,
        proxy: 'http://127.0.0.1:7890',
        proxyAuthorization: 'Bearer p',
      },
      actualCurl: "curl -X POST 'https://hooks.example.com/notify' --max-time 2.5 --data-raw '{\"text\":\"ok\"}'",
      templateCurl: "curl -X POST 'https://hooks.example.com/notify'",
    })
    const payload = buildResolvedTaskPayload(draft, preview) as ResolvedTaskDraftPayload
    const plan = buildTaskSyncPlan(task, payload, { ...selectionNone, notify: true }, draft)
    expect(plan.payload.notify_enabled).toBe(true)
    expect(plan.payload.notify_curl).toBe(preview.notify.actualCurl)
    expect(plan.payload.notify_options).toEqual({
      insecure: false,
      redirect: 'follow',
      timeoutMs: 2500,
      proxy: 'http://127.0.0.1:7890',
      proxyAuthorization: 'Bearer p',
    })

    // 勾选通知但关闭通知：清掉旧 notify_options，不残留旧代理 / TLS 设置。
    const offDraft = sampleDraft()
    offDraft.notifyEnabled = false
    const offPayload = buildResolvedTaskPayload(offDraft, previewFixture()) as ResolvedTaskDraftPayload
    const offPlan = buildTaskSyncPlan(task, offPayload, { ...selectionNone, notify: true }, offDraft)
    expect(offPlan.payload.notify_enabled).toBe(false)
    expect(offPlan.payload.notify_curl).toBe('')
    expect(offPlan.payload.notify_options).toBeUndefined()
  })

  it('勾选前置（结构化 / 本地条件）时用预览值覆盖旧 options；无前置请求时清除旧 precheck_options', () => {
    const task = taskFixture({
      precheck_enabled: 1,
      precheck_curl_command: "curl -k 'https://old.example.com/pre'",
      precheck_options: '{"insecure":true,"timeoutMs":3333}',
    })
    const draft = sampleDraft()
    draft.precheckEnabled = true
    draft.conditions.weekdays = [1, 3]
    const preview = previewFixture()
    const payload = buildResolvedTaskPayload(draft, preview) as ResolvedTaskDraftPayload
    expect(payload.precheck?.options).toEqual({
      insecure: null,
      redirect: null,
      timeoutMs: null,
      proxy: null,
      proxyAuthorization: null,
    })
    const structuredPlan = buildTaskSyncPlan(task, payload, { ...selectionNone, precheck: true }, draft)
    expect(structuredPlan.payload.precheck_curl).toBeUndefined()
    expect(structuredPlan.payload.precheck_url).toBe('https://new.example.com/ping')
    expect(structuredPlan.payload.precheck_options).toEqual({
      insecure: null,
      redirect: null,
      timeoutMs: null,
      proxy: null,
      proxyAuthorization: null,
    })

    // 仅本地条件（无前置请求）：旧的 precheck_options / precheck_curl 全部移除。
    const localDraft = sampleDraft()
    localDraft.precheckEnabled = true
    localDraft.precheck = null
    localDraft.conditions.requireNetwork = true
    const localPreview = previewFixture()
    localPreview.precheck = null
    const localPayload = buildResolvedTaskPayload(localDraft, localPreview) as ResolvedTaskDraftPayload
    const localPlan = buildTaskSyncPlan(task, localPayload, { ...selectionNone, precheck: true }, localDraft)
    expect(localPlan.payload.precheck_enabled).toBe(true)
    expect(localPlan.payload.precheck_require_network).toBe(true)
    expect(localPlan.payload.precheck_curl).toBeUndefined()
    expect(localPlan.payload.precheck_options).toBeUndefined()
  })

  it('勾选主请求：cURL 旧任务切结构化，request_options 取预览 options（含清空旧代理 / TLS）', () => {
    const task = taskFixture({
      curl_command: "curl -k 'https://old.example.com/main'",
      request_options: '{"insecure":true,"timeoutMs":2222}',
    })
    const draft = sampleDraft()
    const preview = previewFixture()
    preview.main = resolvedFixture({
      options: {
        insecure: false,
        redirect: null,
        timeoutMs: null,
        proxy: null,
        proxyAuthorization: null,
      },
    })
    const payload = buildResolvedTaskPayload(draft, preview) as ResolvedTaskDraftPayload
    const plan = buildTaskSyncPlan(task, payload, { ...selectionNone, main: true }, draft)
    expect(plan.payload.mode).toBe('structured')
    expect(plan.payload.curl).toBeUndefined()
    expect(plan.payload.request_options).toEqual({
      insecure: false,
      redirect: null,
      timeoutMs: null,
      proxy: null,
      proxyAuthorization: null,
    })
  })
})
