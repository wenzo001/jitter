import { describe, expect, it, vi } from 'vitest'
import { emptyFormModel } from '@/types/form'
import {
  createEmptyDraft,
  type PreviewResponse,
  type ResolvedRequest,
} from '@/types/workspace'
import {
  applyDraftToTaskForm,
  applyResolvedPayloadToTaskForm,
  draftFromTaskForm,
  escapeFormBraces,
  structuredToCurl,
} from '@/utils/draftBridge'
import { parseCurl } from '@/api/workspace'

vi.mock('@/api/workspace', () => ({
  parseCurl: vi.fn(),
}))

function resolved(overrides: Partial<ResolvedRequest> = {}): ResolvedRequest {
  return {
    method: 'POST',
    url: 'http://127.0.0.1:18081/users/42?tag=a&empty=',
    headers: [
      { name: 'Content-Type', value: 'application/json' },
      { name: 'Authorization', value: 'Bearer fixed-token' },
    ],
    body: '{"userId":42,"enabled":true}',
    options: {
      insecure: false,
      redirect: 'manual',
      timeoutMs: 5000,
      proxy: 'http://127.0.0.1:8888',
      proxyAuthorization: null,
    },
    headerPlan: [],
    actualCurl: "curl -X POST 'http://127.0.0.1:18081/users/42?tag=a&empty='",
    templateCurl: "curl -X POST 'http://127.0.0.1:18081/users/{{userId}}?tag=a&empty='",
    ...overrides,
  }
}

describe('任务表单 ↔ 草稿桥接', () => {
  it('结构化表单转 cURL 保留重复 header、空正文与带引号字段', () => {
    const curl = structuredToCurl({
      method: 'POST',
      url: 'http://127.0.0.1:18081/echo',
      headers: "Content-Type: application/json\nX-Dup: a\nX-Dup: b\nX-Empty:",
      body: '{"name":"O\'Reilly"}',
    })
    expect(curl).toContain("-X POST 'http://127.0.0.1:18081/echo'")
    expect(curl).toContain("-H 'X-Dup: a' -H 'X-Dup: b'")
    expect(curl).toContain("-H 'X-Empty:'")
    expect(curl).toContain("--data-raw '{\"name\":\"O'\\''Reilly\"}'")
  })

  it('解析后的固定值回填任务表单：主请求结构化、options/条件/通知固定、调度字段不动', () => {
    const model = emptyFormModel()
    model.scheduleKind = 'interval'
    model.intervalValue = 7
    model.intervalUnit = 60
    model.name = '保留原名'
    const precheck = resolved({
      method: 'GET',
      url: 'http://127.0.0.1:18081/status/200',
      headers: [],
      body: null,
      options: { insecure: true, redirect: 'follow', timeoutMs: 1000, proxy: null, proxyAuthorization: null },
      actualCurl: "curl -X GET 'http://127.0.0.1:18081/status/200'",
    })
    const notify = resolved({
      method: 'POST',
      url: 'http://127.0.0.1:18081/notify',
      headers: [{ name: 'Content-Type', value: 'application/json' }],
      body: '{"done":true}',
      options: { insecure: false, redirect: 'follow', timeoutMs: 2000, proxy: null, proxyAuthorization: null },
      actualCurl: "curl -X POST 'http://127.0.0.1:18081/notify' --data-raw '{\"done\":true}'",
    })
    const precheckOn = applyResolvedPayloadToTaskForm(model, {
      main: resolved(),
      precheck,
      notify,
      conditions: {
        weekdays: [1, 3],
        timeStart: '09:00',
        timeEnd: '10:00',
        requireAc: true,
        requireNetwork: false,
        ipPattern: '',
        dayType: 'workday',
        expectStatus: '200',
        expr: '',
      },
      expectStatus: '201',
      expectBody: '{"ok":true}',
      expectExpr: '',
      precheckEnabled: true,
      notifyEnabled: true,
    })
    expect(precheckOn).toBe(true)
    expect(model.scheduleKind).toBe('interval')
    expect(model.intervalValue).toBe(7)
    expect(model.name).toBe('保留原名')
    expect(model.mode).toBe('structured')
    expect(model.curl).toBe('')
    expect(model.url).toBe('http://127.0.0.1:18081/users/42?tag=a&empty=')
    expect(model.headers).toContain('Authorization: Bearer fixed-token')
    expect(model.body).toBe('{"userId":42,"enabled":true}')
    expect(JSON.parse(model.requestOptions)).toMatchObject({
      insecure: false,
      redirect: 'manual',
      timeoutMs: 5000,
      proxy: 'http://127.0.0.1:8888',
    })
    expect(model.conditions.weekdays).toEqual([1, 3])
    expect(model.conditions.requireAc).toBe(true)
    expect(model.conditions.curl).toBe("curl -X GET 'http://127.0.0.1:18081/status/200'")
    expect(model.notifyCurl).toContain("/notify")
    expect(model.expectStatus).toBe('201')
  })

  it('草稿回填保留原模式：cURL 草稿不被强制转结构化，参数草稿保留模板/解析值', () => {
    const draft = createEmptyDraft('task')
    draft.http.editorMode = 'curl'
    draft.http.rawCurl = "curl -X GET 'http://127.0.0.1:18081/echo'"
    draft.http.url = 'http://127.0.0.1:18081/echo'
    const model = emptyFormModel()
    model.mode = 'structured'
    model.url = 'http://old'
    const result = applyDraftToTaskForm(model, draft)
    expect(result.precheckOn).toBe(false)
    expect(model.mode).toBe('curl')
    expect(model.curl).toBe("curl -X GET 'http://127.0.0.1:18081/echo'")

    const paramDraft = createEmptyDraft('task')
    paramDraft.http.method = 'PATCH'
    paramDraft.http.url = 'http://127.0.0.1:18081/users/{{id}}'
    paramDraft.http.query = [
      {
        id: 'q1',
        name: 'tag',
        value: 'a',
        enabled: true,
        raw: 'tag=a',
        hasEquals: true,
        source: 'curl',
      },
    ]
    paramDraft.http.options.followRedirects = true
    const preview = {
      ok: true,
      main: resolved({ method: 'PATCH', url: 'http://127.0.0.1:18081/users/42?tag=a' }),
      precheck: null,
      notify: null,
      variables: [],
      warnings: [],
      errors: [],
      variableSnapshot: { environmentId: null, environmentName: null, entries: [], takenAt: 0 },
    } as PreviewResponse
    const model2 = emptyFormModel()
    model2.scheduleKind = 'daily'
    model2.windowStart = '08:00'
    model2.windowEnd = '09:00'
    applyDraftToTaskForm(model2, paramDraft, preview)
    expect(model2.mode).toBe('structured')
    expect(model2.method).toBe('PATCH')
    expect(model2.url).toBe('http://127.0.0.1:18081/users/42?tag=a')
    expect(model2.windowStart).toBe('08:00')
    // 有预览时以预览里的最终生效选项为准（resolved.main.options.redirect = manual）。
    expect(JSON.parse(model2.requestOptions)).toMatchObject({ redirect: 'manual' })
  })

  it('任务表单试跑：解析错误必须返回而不是产出可发送的残缺草稿', async () => {
    vi.mocked(parseCurl).mockResolvedValue({
      draft: createEmptyDraft('task'),
      params: [],
      warnings: [],
      errors: [
        {
          code: 'CURL_FILE_REFERENCE',
          field: 'curl',
          message: '不支持从本地文件读取请求体',
        },
      ],
    })
    const model = emptyFormModel()
    model.mode = 'curl'
    model.curl = "curl -d @C:/secret.txt http://127.0.0.1:18081/api"
    const result = await draftFromTaskForm(model, false, false)
    expect(result.parseErrors).toHaveLength(1)
    expect(result.parseErrors[0].message).toContain('本地文件')
  })

  it('任务表单试跑：旧任务里的 {{...}} 按字面量转义，不获得变量语义', async () => {
    const parsed = createEmptyDraft('task')
    const mock = vi.mocked(parseCurl).mockResolvedValue({ draft: parsed, params: [], warnings: [], errors: [] })
    const model = emptyFormModel()
    model.mode = 'structured'
    model.method = 'POST'
    model.url = 'http://127.0.0.1:18081/users/{{id}}'
    model.headers = 'X-Note: {{not-a-var}}'
    model.body = '{"tpl":"{{x}}"}'
    await draftFromTaskForm(model, false, true)
    const sent = mock.mock.calls.at(-1)?.[0] ?? ''
    expect(sent).toContain('\\{{id}}')
    expect(sent).toContain('\\{{not-a-var}}')
    expect(sent).toContain('\\{{x}}')
    expect(escapeFormBraces('{{a}}')).toBe('\\{{a}}')
    expect(escapeFormBraces('\\{{a}}')).toBe('\\{{a}}')
  })

  it('任务表单试跑：未改动的高级选项按正式来源覆盖 cURL 文本，options 往返不丢', async () => {
    const parsed = createEmptyDraft('task')
    parsed.http.options.insecure = true
    parsed.http.options.timeoutMs = null
    const mock = vi.mocked(parseCurl).mockResolvedValue({ draft: parsed, params: [], warnings: [], errors: [] })
    const model = emptyFormModel()
    model.mode = 'curl'
    model.curl = "curl -k 'http://127.0.0.1:18081/api'"
    model.requestOptions = JSON.stringify({ timeoutMs: 5000, redirect: 'manual' })
    model.notifyEnabled = true
    model.notifyCurl = "curl -X POST 'http://127.0.0.1:18081/notify'"
    model.notifyOptions = JSON.stringify({ insecure: true })
    const precheckParsed = createEmptyDraft('task')
    precheckParsed.http.options.insecure = true
    mock
      .mockResolvedValueOnce({ draft: parsed, params: [], warnings: [], errors: [] })
      .mockResolvedValueOnce({ draft: precheckParsed, params: [], warnings: [], errors: [] })
    model.conditions.curl = "curl -k 'http://127.0.0.1:18081/status/200'"
    model.precheckOptions = JSON.stringify({ timeoutMs: 1111 })
    const result = await draftFromTaskForm(model, true, true)
    expect(result.draft.http.options.insecure).toBeNull()
    expect(result.draft.http.options.timeoutMs).toBe(5000)
    expect(result.draft.http.options.followRedirects).toBe(false)
    expect(result.draft.precheck?.options.timeoutMs).toBe(1111)
    expect(result.draft.precheck?.options.insecure).toBeNull()
    expect(result.draft.notify?.options.insecure).toBe(true)
  })

  it('草稿回填 cURL 模式也更新/清理高级选项与前置通知 options', () => {
    const draft = createEmptyDraft('task')
    draft.http.editorMode = 'curl'
    draft.http.rawCurl = "curl -k 'http://127.0.0.1:18081/api'"
    draft.http.options.insecure = true
    draft.http.options.followRedirects = false
    draft.precheckEnabled = true
    draft.precheck = createEmptyDraft('task').http
    draft.precheck.options.timeoutMs = 2222
    draft.notifyEnabled = true
    draft.notify = createEmptyDraft('task').http
    draft.notify.options.insecure = true
    const model = emptyFormModel()
    applyDraftToTaskForm(model, draft)
    expect(JSON.parse(model.requestOptions)).toMatchObject({ insecure: true, redirect: 'manual' })
    expect(JSON.parse(model.precheckOptions)).toMatchObject({ timeoutMs: 2222 })
    expect(JSON.parse(model.notifyOptions)).toMatchObject({ insecure: true })
  })
})
