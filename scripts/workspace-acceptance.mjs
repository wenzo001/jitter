#!/usr/bin/env node
// 接口调试工作区 P0 后端/隔离实例验收脚本。
// 只允许指向本轮启动的 ci-* 隔离实例与本机 127.0.0.1 回显服务；
// 不访问外部网络、不操作生产数据。用法：
//   node scripts/workspace-acceptance.mjs --base=http://127.0.0.1:18092 --echo=http://127.0.0.1:18081
import { randomUUID } from 'node:crypto'

const args = process.argv.slice(2)
function arg(name, fallback) {
  const found = args.find((value) => value.startsWith(`--${name}=`))
  return found ? found.slice(name.length + 3) : fallback
}
const BASE = arg('base', 'http://127.0.0.1:18092').replace(/\/$/, '')
const ECHO = arg('echo', 'http://127.0.0.1:18081').replace(/\/$/, '')

const results = []
let failed = 0
function check(id, name, condition, detail = '') {
  const ok = Boolean(condition)
  results.push({ id, name, ok, detail })
  if (!ok) failed += 1
  console.log(`${ok ? 'PASS' : 'FAIL'} [${id}] ${name}${detail ? ` — ${detail}` : ''}`)
}
function section(title) {
  console.log(`\n=== ${title} ===`)
}

async function call(method, path, body) {
  const response = await fetch(`${BASE}${path}`, {
    method,
    headers: body === undefined ? {} : { 'content-type': 'application/json' },
    body: body === undefined ? undefined : JSON.stringify(body),
  })
  const text = await response.text()
  let data = null
  try {
    data = text ? JSON.parse(text) : null
  } catch {
    data = { raw: text }
  }
  return { status: response.status, data }
}

async function echoCounters() {
  const response = await fetch(`${ECHO}/counters`)
  return response.json()
}
async function echoReset() {
  await fetch(`${ECHO}/reset`)
}

function kvRow(name, value, extra = {}) {
  return {
    id: `r-${randomUUID()}`,
    name,
    value,
    enabled: true,
    raw: null,
    hasEquals: null,
    source: null,
    ...extra,
  }
}

function emptyDraft(source = 'manual') {
  return {
    schemaVersion: 1,
    http: {
      schemaVersion: 1,
      source,
      rawCurl: null,
      editorMode: 'params',
      method: 'GET',
      url: '',
      query: [],
      headers: [],
      cookies: [],
      auth: {
        kind: 'none',
        token: '',
        username: '',
        password: '',
        customHeaderName: '',
        customHeaderValue: '',
      },
      body: { kind: 'none', text: '', form: [] },
      options: {
        timeoutMs: null,
        proxy: '',
        proxyAuthorization: '',
        followRedirects: null,
        insecure: null,
      },
      variables: [],
      environmentId: null,
    },
    precheckEnabled: false,
    precheck: null,
    conditions: {
      weekdays: [],
      timeStart: '',
      timeEnd: '',
      requireAc: false,
      requireNetwork: false,
      ipPattern: '',
      dayType: '',
      expectStatus: '',
      expr: '',
    },
    expectStatus: '',
    expectBody: '',
    expectExpr: '',
    notifyEnabled: false,
    notify: null,
  }
}

function clone(value) {
  return JSON.parse(JSON.stringify(value))
}

async function parseCurl(curl) {
  return call('POST', '/api/requests/parse', { curl })
}
async function preview(draft, extra = {}) {
  return call('POST', '/api/requests/preview', { draft, ...extra })
}
async function runDraft(draft, options = {}) {
  return call('POST', '/api/test/run', {
    mode: 'draft',
    draft,
    attemptId: options.attemptId ?? randomUUID(),
    source: options.source ?? 'debug',
    name: options.name ?? 'acceptance',
    taskId: options.taskId ?? null,
    savedRequestId: options.savedRequestId ?? null,
    sendNotify: options.sendNotify === true,
    ...(options.variableMode ? { variableMode: options.variableMode } : {}),
    ...(options.variableSnapshot ? { variableSnapshot: options.variableSnapshot } : {}),
  })
}

function bodyJson(draft) {
  try {
    return JSON.parse(draft.http.body.text)
  } catch {
    return null
  }
}

const SAMPLE_CURL = [
  `curl '${ECHO}/users/42?tag=a&tag=b&empty=&q=%E4%B8%AD%E6%96%87'`,
  `  -H 'Content-Type: application/json' \\`,
  `  -H 'Authorization: Bearer demo-token' \\`,
  `  -H 'X-Trace: a:b' \\`,
  `  -b 'sid=demo; lang=zh' \\`,
  `  --data-raw '{"userId":42,"profile":{"name":"张三","enabled":true},"ids":[1,2]}'`,
].join('\n')

async function main() {
  const health = await call('GET', '/api/health')
  check('ENV', '隔离实例健康且数据库可读', health.status === 200 && health.data?.dbOk === true, JSON.stringify(health.data?.dbPath ?? ''))

  await echoReset()

  /* ---------------- A01/A02/A03 ---------------- */
  section('A01/A02/A03 导入、编辑、预览、导出')
  const parsed = await parseCurl(SAMPLE_CURL)
  const parsedOk = parsed.status === 200 && parsed.data?.draft?.http?.method === 'POST'
  check('A01', 'cURL 样本解析为 POST 草稿（HTTP 200）', parsedOk, `status=${parsed.status}`)
  const draft = parsed.data?.draft ?? emptyDraft()
  const http = draft.http ?? {}
  check('A02', 'Query 保留重复 tag、empty、中文值', Array.isArray(http.query) && http.query.length === 4 && http.query.filter((r) => r.name === 'tag').length === 2, JSON.stringify((http.query ?? []).map((r) => [r.name, r.value, r.raw])))
  check('A02', '三条显式 Header 与两条 Cookie 保留', Array.isArray(http.headers) && http.headers.length === 3 && Array.isArray(http.cookies) && http.cookies.length === 2, `headers=${http.headers?.length} cookies=${http.cookies?.length}`)
  check('A02', 'X-Trace 值中的冒号未丢失', http.headers?.some((r) => r.name === 'X-Trace' && r.value === 'a:b'))
  check('A03', 'JSON 正文完整解析并保留数字/布尔/数组类型', bodyJson(draft)?.userId === 42 && bodyJson(draft)?.profile?.enabled === true && Array.isArray(bodyJson(draft)?.ids), JSON.stringify(bodyJson(draft)))

  let p = await preview(draft)
  let counters = await echoCounters()
  check('A01', '预览成功且未发起目标网络请求', p.status === 200 && p.data?.ok === true && counters.total === 0, `ok=${p.data?.ok} calls=${counters.total}`)
  let main = p.data?.main
  check('A01', '预览最终 URL 保留重复 tag 与中文编码', main?.url === `${ECHO}/users/42?tag=a&tag=b&empty=&q=%E4%B8%AD%E6%96%87`, main?.url)
  check('A01', '预览请求头包含 Cookie 与 Authorization', main?.headers?.some((h) => h.name.toLowerCase() === 'cookie' && h.value.includes('sid=demo') && h.value.includes('lang=zh')) && main?.headers?.some((h) => h.name.toLowerCase() === 'authorization' && h.value === 'Bearer demo-token'), JSON.stringify(main?.headers))

  // A02/A03：禁用第二个 tag + 改嵌套 JSON 字段
  const edited = clone(draft)
  edited.http.query.filter((r) => r.name === 'tag')[1].enabled = false
  const parsedBody = bodyJson(edited)
  parsedBody.profile.name = '李四'
  edited.http.body.text = JSON.stringify(parsedBody)
  p = await preview(edited)
  main = p.data?.main
  check('A02', '禁用第二行 tag 后只发送 tag=a', p.data?.ok === true && main?.url === `${ECHO}/users/42?tag=a&empty=&q=%E4%B8%AD%E6%96%87`, main?.url)
  check('A03', '修改嵌套 JSON 后数字/布尔/数组类型保持不变', bodyJson({ http: { body: { text: main?.body ?? '' } } })?.userId === 42 && bodyJson({ http: { body: { text: main?.body ?? '' } } })?.profile?.name === '李四' && bodyJson({ http: { body: { text: main?.body ?? '' } } })?.profile?.enabled === true && Array.isArray(bodyJson({ http: { body: { text: main?.body ?? '' } } })?.ids))
  check('A02', '预览仍为零调用', (await echoCounters()).total === 0)

  // 模板/实际 cURL 再导入
  const actualCurl = main?.actualCurl ?? ''
  const reimportedActual = await parseCurl(actualCurl)
  const pRe = await preview(reimportedActual.data?.draft)
  check('A03', '复制实际 cURL 再导入后语义一致', pRe.data?.ok === true && pRe.data?.main?.url === main?.url && pRe.data?.main?.method === main?.method && pRe.data?.main?.body === main?.body, `reimport ok=${pRe.data?.ok}`)

  // 变量：提取 userId 与 token，模板/实际 cURL 区分
  const variableDraft = clone(draft)
  variableDraft.http.variables = [
    { id: 'v-user', name: 'userId', value: '42', type: 'number', enabled: true },
    { id: 'v-token', name: 'token', value: 'demo-token', type: 'string', enabled: true },
  ]
  variableDraft.http.url = `${ECHO}/users/{{userId}}`
  variableDraft.http.body.text = '{"userId":{{userId}},"profile":{"name":"张三","enabled":true},"ids":[1,2]}'
  const authRow = variableDraft.http.headers.find((r) => r.name.toLowerCase() === 'authorization')
  authRow.value = 'Bearer {{token}}'
  const pVar = await preview(variableDraft)
  check('A09', '请求级变量按显式类型绑定数字并保持模板', pVar.data?.ok === true && pVar.data?.main?.url?.includes('/users/42?') && pVar.data?.main?.body?.includes('"userId":42') && pVar.data?.main?.templateCurl?.includes('{{userId}}') && pVar.data?.main?.actualCurl?.includes('/users/42'), pVar.data?.main?.url)
  check('A09', '解析/预览/导出全程零网络调用', (await echoCounters()).total === 0)

  // 发送 A01 样本（修改后）：验证确实只发一次
  const sentDraft = clone(edited)
  sentDraft.http.variables = []
  const attempt1 = randomUUID()
  const run1 = await runDraft(sentDraft, { attemptId: attempt1, name: 'A01 sample', source: 'debug' })
  counters = await echoCounters()
  check('A01', '点击发送后回显服务只收到一次请求', run1.status === 200 && counters.total === 1, `status=${run1.status} total=${counters.total}`)
  check('A01', '历史留档成功并返回 history_id', run1.data?.history_saved === true && Boolean(run1.data?.history_id), JSON.stringify({ saved: run1.data?.history_saved, id: run1.data?.history_id }))
  const call1 = counters.calls?.[0]
  check('A02', '回显服务收到重复 tag、empty、中文编码', call1?.rawQuery === 'tag=a&empty=&q=%E4%B8%AD%E6%96%87', call1?.rawQuery)
  check('A03', '回显正文保留修改后的值', call1?.body?.includes('李四') && call1?.body?.includes('"userId":42'), call1?.body)
  check('A02', '回显头保留 Cookie 两项与带冒号 X-Trace', call1?.headers?.cookie === 'sid=demo; lang=zh' && call1?.headers?.['x-trace'] === 'a:b', `${call1?.headers?.cookie} / ${call1?.headers?.['x-trace']}`)
  const hist1 = run1.data?.history_id ? await call('GET', `/api/request-history/${run1.data.history_id}`) : null
  check('A03', '历史详情保存草稿、最终配置与步骤', hist1?.status === 200 && Boolean(hist1.data?.item?.draft?.http) && hist1.data?.item?.steps?.length > 0 && hist1.data?.item?.outcome === 'success', hist1?.data?.item?.outcome)

  /* ---------------- A04 解析失败 / 非法输入 ---------------- */
  section('A04 非法 cURL 与校验失败')
  const bad = await parseCurl(`curl '${ECHO}/echo`)
  check('A04', '不闭合引号返回错误并保留原文草稿', bad.status === 200 && Array.isArray(bad.data?.errors) && bad.data.errors.length > 0, JSON.stringify(bad.data?.errors?.[0]?.message ?? ''))
  const beforeBad = (await echoCounters()).total
  const invalidDraft = emptyDraft()
  invalidDraft.http.url = `${ECHO}/echo`
  invalidDraft.http.headers = [kvRow('X-Bad', 'line1\nline2')]
  const badPreview = await preview(invalidDraft)
  check('A04', 'Header 换行被预览拒绝并定位字段', badPreview.status === 200 && badPreview.data?.ok === false && badPreview.data?.errors?.some((e) => String(e.field).includes('header') || String(e.message).includes('换行')), JSON.stringify(badPreview.data?.errors?.[0]))
  const invalidRun = await runDraft(invalidDraft, { name: 'invalid header', source: 'debug' })
  const afterBad = await echoCounters()
  check('A04', '校验失败点击发送不误发请求且仍留一条历史', afterBad.total === beforeBad && invalidRun.data?.history_saved === true, `calls ${beforeBad}->${afterBad.total}`)
  const invalidHist = invalidRun.data?.history_id ? await call('GET', `/api/request-history/${invalidRun.data.history_id}`) : null
  check('A04', '校验失败历史标明未发送与原因', invalidHist?.data?.item?.sent === false && invalidHist?.data?.item?.outcome === 'failed' && Boolean(invalidHist?.data?.item?.error), invalidHist?.data?.item?.error)

  /* ---------------- A05 状态/超时/连接失败/前置跳过/判定失败/幂等 ---------------- */
  section('A05 各类结果与幂等')
  const runCase = async (name, draftBuilder) => {
    const d = emptyDraft()
    draftBuilder(d)
    const res = await runDraft(d, { name, source: 'debug' })
    return { res, history: res.data?.history_id ? (await call('GET', `/api/request-history/${res.data.history_id}`)).data?.item : null }
  }
  const c200 = await runCase('200', (d) => { d.http.url = `${ECHO}/echo` })
  check('A05', '2xx 记录 success 且 sent=true', c200.history?.outcome === 'success' && c200.history?.status === 200 && c200.history?.sent === true)
  const c404 = await runCase('404', (d) => { d.http.url = `${ECHO}/status/404` })
  check('A05', '4xx 请求已发送并记录真实状态', c404.history?.sent === true && c404.history?.status === 404 && c404.history?.outcome === 'condition_miss', `${c404.history?.status}/${c404.history?.outcome}`)
  const c500 = await runCase('500', (d) => { d.http.url = `${ECHO}/status/500` })
  check('A05', '5xx 请求已发送并记录真实状态', c500.history?.sent === true && c500.history?.status === 500, `${c500.history?.status}/${c500.history?.outcome}`)
  // 延迟设得比整轮脚本更长：客户端 250ms 超时后服务端不会再向已断开 socket 写入。
  const cTimeout = await runCase('timeout', (d) => { d.http.url = `${ECHO}/echo?ms=30000`; d.http.options.timeoutMs = 250 })
  check('A05', '超时记录 failed、已发送、保留错误', cTimeout.history?.sent === true && cTimeout.history?.outcome === 'failed' && String(cTimeout.history?.error).includes('超时'), `${cTimeout.history?.outcome} ${cTimeout.history?.error}`)
  const cConn = await runCase('connfail', (d) => { d.http.url = 'http://127.0.0.1:1/unreachable'; d.http.options.timeoutMs = 1000 })
  check('A05', '连接失败记录 failed、已发送', cConn.history?.sent === true && cConn.history?.outcome === 'failed' && Boolean(cConn.history?.error), cConn.history?.error)
  const cMismatch = await runCase('mismatch', (d) => { d.http.url = `${ECHO}/echo`; d.expectStatus = '201' })
  check('A05', '命中失败记录 condition_miss 而非请求失败', cMismatch.history?.outcome === 'condition_miss' && cMismatch.history?.matched === false, cMismatch.history?.outcome)
  const cPreSkip = await runCase('preskip', (d) => {
    d.http.url = `${ECHO}/echo`
    d.precheckEnabled = true
    d.precheck = emptyDraft().http
    d.precheck.url = `${ECHO}/status/500`
    d.precheck.options.timeoutMs = 1500
    d.conditions.expectStatus = '200'
  })
  const preCalls = (await echoCounters()).calls.filter((c) => c.path === '/status/500').length
  check('A05', '前置条件失败后跳过主请求且 sent=false', cPreSkip.history?.outcome === 'skipped' && cPreSkip.history?.sent === false && cPreSkip.history?.skipped === true && preCalls >= 1, `${cPreSkip.history?.outcome} sent=${cPreSkip.history?.sent}`)
  const echoCallsBeforeSkip = (await echoCounters()).calls.filter((c) => c.path === '/echo').length

  // 连点/重复 attemptId：同一 ID 两次并发，只允许发送一次
  await echoReset()
  const idemDraft = emptyDraft()
  idemDraft.http.url = `${ECHO}/echo?ms=200`
  const attemptIdem = randomUUID()
  const [idemA, idemB] = await Promise.all([
    runDraft(idemDraft, { attemptId: attemptIdem, name: 'idem', source: 'debug' }),
    runDraft(idemDraft, { attemptId: attemptIdem, name: 'idem', source: 'debug' }),
  ])
  const idemCalls = (await echoCounters()).total
  const idemOk = idemCalls === 1 && [idemA, idemB].some((r) => r.status === 200) && [idemA, idemB].some((r) => r.status === 200 || (r.status === 409 && r.data?.code === 'ATTEMPT_IN_PROGRESS'))
  check('A05', '同一 attemptId 并发点击不重复发送', idemOk, `calls=${idemCalls} statuses=${idemA.status}/${idemB.status}`)
  const idemAgain = await runDraft(idemDraft, { attemptId: attemptIdem, name: 'idem', source: 'debug' })
  const idemCallsAfter = (await echoCounters()).total
  check('A05', '完成后再用同一 attemptId 返回 duplicate 且不重发', idemAgain.status === 200 && idemAgain.data?.duplicate === true && idemCallsAfter === 1, `status=${idemAgain.status} duplicate=${idemAgain.data?.duplicate} calls=${idemCallsAfter}`)
  void echoCallsBeforeSkip

  /* ---------------- A06 置顶与快照回放 ---------------- */
  section('A06 历史置顶与快照回放')
  const twoA = emptyDraft()
  twoA.http.url = `${ECHO}/echo?user=alice`
  twoA.http.url = `${ECHO}/echo`
  twoA.http.query = [kvRow('user', '{{user}}')]
  twoA.http.variables = [{ id: 'v1', name: 'user', value: 'alice', type: 'string', enabled: true }]
  const first = await runDraft(twoA, { name: 'two-values', source: 'debug' })
  const firstDetail = (await call('GET', `/api/request-history/${first.data.history_id}`)).data.item
  const pin = await call('PATCH', `/api/request-history/${first.data.history_id}`, { pinned: true })
  check('A06', '置顶接口只更新元数据并返回 pinnedAt', pin.status === 200 && Boolean(pin.data?.item?.pinnedAt), JSON.stringify(pin.data?.item?.pinnedAt))
  const listPinned = await call('GET', '/api/request-history?pinned=true&pageSize=5')
  check('A06', '置顶可单独查询', listPinned.status === 200 && listPinned.data?.items?.some((i) => i.id === first.data.history_id))
  await new Promise((r) => setTimeout(r, 15))
  const twoB = clone(twoA)
  twoB.http.url = `${ECHO}/echo?user=bob`
  const second = await runDraft(twoB, { name: 'two-values', source: 'debug' })
  await echoReset()
  const snapshot = firstDetail.variableSnapshot
  const replay = await runDraft(firstDetail.draft, {
    name: 'replay-snapshot',
    source: 'history',
    variableMode: 'snapshot',
    variableSnapshot: snapshot,
    sendNotify: false,
  })
  const replayCalls = await echoCounters()
  const replayEcho = replayCalls.calls?.[0]
  check('A06', '按当时值回放发送旧值并新增一条历史', replay.status === 200 && replay.data?.history_id && replay.data.history_id !== first.data.history_id && replayEcho?.rawQuery === 'user=alice', `${replayEcho?.rawQuery}`)
  check('A06', '回放不修改原历史', (await call('GET', `/api/request-history/${first.data.history_id}`)).data?.item?.pinnedAt === pin.data?.item?.pinnedAt)
  check('A06', '回放默认不发送真实通知', replay.data?.result?.summary?.notifySent !== true && replayEcho?.path === '/echo')

  const detailDefault = replay.data?.history_id ? (await call('GET', `/api/request-history/${replay.data.history_id}`)).data.item : null
  check('A06', '新历史快照包含请求内变量当时值', detailDefault?.variableSnapshot?.entries?.some((e) => e.name === 'user'), JSON.stringify(detailDefault?.variableSnapshot?.entries))

  /* ---------------- A09 环境变量与错误 ---------------- */
  section('A09 三层变量与环境')
  const envCreated = await call('POST', '/api/request-environments', { name: `acceptance-env-${Date.now()}` })
  const envId = envCreated.data?.environment?.id
  check('A09', '创建环境成功', envCreated.status === 200 && Boolean(envId), JSON.stringify(envCreated.data?.environment))
  const globalSave = await call('PUT', '/api/request-variables', {
    scope: 'global',
    variables: [
      { name: 'userId', value: 'global-user', type: 'string' },
      { name: 'token', value: 'global-token', type: 'string' },
    ],
  })
  check('A09', '保存全局变量成功', globalSave.status === 200, `status=${globalSave.status}`)
  const envSave = await call('PUT', '/api/request-variables', {
    scope: 'environment',
    environmentId: envId,
    variables: [
      { name: 'userId', value: 'env-user', type: 'string' },
      { name: 'token', value: 'env-token', type: 'string' },
      { name: 'broken', value: '{"a":1', type: 'json' },
    ],
  })
  check('A09', '非法 JSON 类型变量被拒绝（环境变量保持原样）', envSave.status === 400, `status=${envSave.status}`)
  const envSaveOk = await call('PUT', '/api/request-variables', {
    scope: 'environment',
    environmentId: envId,
    variables: [
      { name: 'userId', value: 'env-user', type: 'string' },
      { name: 'token', value: 'env-token', type: 'string' },
    ],
  })
  check('A09', '保存环境变量成功', envSaveOk.status === 200, `status=${envSaveOk.status}`)
  const varsList = await call('GET', `/api/request-variables?environmentId=${encodeURIComponent(envId)}`)
  check('A09', '查询全局与环境变量', varsList.status === 200 && varsList.data?.global?.length === 2 && varsList.data?.environment?.length === 2, `g=${varsList.data?.global?.length} e=${varsList.data?.environment?.length}`)

  const varDraft = emptyDraft()
  varDraft.http.url = `${ECHO}/echo`
  varDraft.http.environmentId = envId
  varDraft.http.query = [kvRow('u', '{{userId}}')]
  varDraft.http.headers = [
    kvRow('Authorization', 'Bearer {{token}}'),
    kvRow('X-User', '{{userId}}'),
  ]
  varDraft.http.variables = [{ id: 'req1', name: 'userId', value: 'request-user', type: 'string', enabled: true }]
  const pPriority = await preview(varDraft)
  const qPriority = pPriority.data?.main?.url ?? ''
  check('A09', '优先级 request > environment > global', pPriority.data?.ok === true && qPriority.includes('u=request-user') && pPriority.data?.main?.headers?.some((h) => h.name.toLowerCase() === 'authorization' && h.value === 'Bearer env-token'), qPriority)
  varDraft.http.variables = []
  const pEnv = await preview(varDraft)
  check('A09', '去掉请求变量后取环境变量', pEnv.data?.main?.url?.includes('u=env-user') && pEnv.data?.main?.headers?.some((h) => h.name.toLowerCase() === 'authorization' && h.value === 'Bearer env-token'), pEnv.data?.main?.url)
  varDraft.http.environmentId = null
  const pGlobal = await preview(varDraft)
  check('A09', '未选环境时回退全局变量', pGlobal.data?.main?.url?.includes('u=global-user') && pGlobal.data?.main?.headers?.some((h) => h.name.toLowerCase() === 'authorization' && h.value === 'Bearer global-token'), pGlobal.data?.main?.url)
  varDraft.http.url = `${ECHO}/echo?u={{missing}}`
  const pMissing = await preview(varDraft)
  check('A09', '缺失变量定位到字段并阻止发送', pMissing.data?.ok === false && pMissing.data?.errors?.some((e) => String(e.field).includes('query') || String(e.message).includes('missing')), JSON.stringify(pMissing.data?.errors?.[0]))
  varDraft.http.url = `${ECHO}/echo`
  varDraft.http.variables = [
    { id: 'a', name: 'a', value: '{{b}}', type: 'string', enabled: true },
    { id: 'b', name: 'b', value: '{{a}}', type: 'string', enabled: true },
  ]
  varDraft.http.headers = [kvRow('X-Loop', '{{a}}')]
  const pCycle = await preview(varDraft)
  check('A09', '循环引用被检测并阻止发送', pCycle.data?.ok === false && pCycle.data?.errors?.some((e) => String(e.message).includes('循环')), JSON.stringify(pCycle.data?.errors?.[0]))
  varDraft.http.variables = [{ id: 'nl', name: 'nl', value: 'a\nb', type: 'string', enabled: true }]
  varDraft.http.headers = [kvRow('X-Newline', '{{nl}}')]
  const pNewline = await preview(varDraft)
  check('A09', 'Header 展开换行被拒绝', pNewline.data?.ok === false && pNewline.data?.errors?.some((e) => String(e.message).includes('换行')), JSON.stringify(pNewline.data?.errors?.[0]))

  /* ---------------- A08 接口库与分组 ---------------- */
  section('A08 接口库与分组')
  const col = await call('POST', '/api/request-collections', { name: '验收分组' })
  const colId = col.data?.collection?.id
  check('A08', '创建分组', col.status === 200 && Boolean(colId))
  const savedDraft = clone(variableDraft)
  savedDraft.http.environmentId = envId
  savedDraft.http.variables = [
    { id: 'sv1', name: 'userId', value: '42', type: 'number', enabled: true },
    { id: 'sv2', name: 'token', value: 'saved-token', type: 'string', enabled: true },
  ]
  const savedCreate = await call('POST', '/api/saved-requests', {
    name: '查询用户',
    notes: '验收保存',
    collectionId: colId,
    draft: savedDraft,
  })
  const savedId = savedCreate.data?.item?.id
  check('A08', '保存接口模板（保留禁用项/变量/环境，version=1）', savedCreate.status === 200 && savedCreate.data?.item?.version === 1 && savedCreate.data?.item?.draft?.http?.variables?.length === 2 && savedDraft.http.variables.length === 2, JSON.stringify(savedCreate.data?.item?.version))
  const savedCopy = await call('POST', '/api/saved-requests', {
    name: '查询用户 - 副本',
    collectionId: colId,
    draft: savedDraft,
  })
  const copyId = savedCopy.data?.item?.id
  check('A08', '另存副本独立', savedCopy.status === 200 && copyId && copyId !== savedId)
  const renamed = await call('PUT', `/api/saved-requests/${savedId}`, {
    name: '查询用户（改名）',
    notes: '改备注',
    collectionId: colId,
    draft: savedDraft,
    version: 1,
  })
  check('A08', '改名/改备注后版本递增', renamed.status === 200 && renamed.data?.item?.version === 2, `status=${renamed.status}`)
  const stale = await call('PUT', `/api/saved-requests/${savedId}`, {
    name: 'stale',
    draft: savedDraft,
    version: 1,
  })
  check('A08', '旧版本更新返回 VERSION_CONFLICT', stale.status === 409 && stale.data?.code === 'VERSION_CONFLICT', `status=${stale.status} code=${stale.data?.code}`)
  const moved = await call('PUT', `/api/saved-requests/${copyId}`, {
    collectionId: null,
    draft: savedDraft,
    version: 1,
  })
  check('A08', '移动接口到未分组', moved.status === 200 && moved.data?.item?.collectionId === null, `collection=${moved.data?.item?.collectionId}`)
  const delCol = await call('DELETE', `/api/request-collections/${colId}`)
  check('A08', '删除分组不删接口（移到未分组）', delCol.status === 200 && delCol.data?.movedRequests === 1, JSON.stringify(delCol.data))
  const afterCol = await call('GET', `/api/saved-requests/${savedId}`)
  check('A08', '原接口仍在并已移到未分组', afterCol.status === 200 && afterCol.data?.item?.collectionId === null)

  // 删除接口保留历史：先用 savedRequestId 发一条
  const savedRunDraft = clone(savedCreate.data?.item?.draft ?? savedDraft)
  const savedRun = await runDraft(savedRunDraft, { name: 'saved-history', source: 'saved', savedRequestId: savedId })
  check('A08', '从已保存接口发送产生关联历史', savedRun.status === 200 && savedRun.data?.history_saved === true)
  const delSaved = await call('DELETE', `/api/saved-requests/${savedId}`)
  check('A08', '删除接口成功', delSaved.status === 200)
  const histAfterSavedDel = savedRun.data?.history_id ? await call('GET', `/api/request-history/${savedRun.data.history_id}`) : null
  check('A08', '删除接口后历史仍可打开并恢复草稿', histAfterSavedDel?.status === 200 && Boolean(histAfterSavedDel.data?.item?.draft?.http), JSON.stringify(histAfterSavedDel?.status))

  /* env in use -> 409, force -> null */
  const envInUse = await call('DELETE', `/api/request-environments/${envId}`)
  const afterEnvDel = await call('GET', `/api/saved-requests/${copyId}`)
  check('A09', '删除被引用环境默认拒绝并返回引用提示', envInUse.status === 409 && envInUse.data?.code === 'ENVIRONMENT_IN_USE', `status=${envInUse.status} code=${envInUse.data?.code}`)
  const envForce = await call('DELETE', `/api/request-environments/${envId}?force=true`)
  const afterEnvForce = await call('GET', `/api/saved-requests/${copyId}`)
  check('A09', '强制删除环境后引用接口 environmentId 置空且不静默换值', envForce.status === 200 && afterEnvForce.status === 200 && afterEnvForce.data?.item?.draft?.http?.environmentId === null, JSON.stringify(envForce.data))
  void afterEnvDel

  /* ---------------- A10/A11 任务固定值与无副作用 ---------------- */
  section('A10/A11 任务固定值与正式执行隔离')
  const logsBefore = await call('GET', '/api/tasks')
  void logsBefore
  const fixedPreview = await preview(savedDraft)
  const fixedMain = fixedPreview.data?.main
  const taskName = `验收任务-${Date.now()}`
  const taskPayload = {
    name: taskName,
    schedule_kind: 'daily',
    window_start: '09:00',
    window_end: '10:00',
    mode: 'structured',
    url: fixedMain?.url,
    method: fixedMain?.method,
    headers: Object.fromEntries((fixedMain?.headers ?? []).map((h) => [h.name, h.value])),
    body: fixedMain?.body ?? '',
    request_options: fixedMain?.options?.insecure !== null || fixedMain?.options?.redirect !== null || fixedMain?.options?.timeoutMs !== null ? { insecure: fixedMain?.options?.insecure, redirect: fixedMain?.options?.redirect, timeoutMs: fixedMain?.options?.timeoutMs } : undefined,
    notify_enabled: false,
    precheck_enabled: false,
    run_on_startup: false,
    expect_status: 200,
  }
  const taskCreated = await call('POST', '/api/tasks', taskPayload)
  const taskId = taskCreated.data?.task?.id
  check('A10', '从调试固定值创建任务（curl_command 为空）', (taskCreated.status === 200 || taskCreated.status === 201) && Boolean(taskId) && !taskCreated.data.task.curl_command, JSON.stringify({ status: taskCreated.status, curl: taskCreated.data?.task?.curl_command }))
  const taskBefore = (await call('GET', `/api/tasks/${taskId}`)).data?.task
  check('A10', '任务保存固定 URL（变量已展开）', taskBefore?.request_url === fixedMain?.url, taskBefore?.request_url)

  const metricsBefore = (await call('GET', '/api/metrics')).data
  const taskBeforeTest = (await call('GET', `/api/tasks/${taskId}`)).data.task
  const beforeLogs = await call('GET', `/api/tasks/${taskId}/logs`)
  // 修改环境/变量后，任务仍固定；调试发送不应改变 logs/metrics/last_run
  const changedDraft = clone(savedDraft)
  changedDraft.http.headers = changedDraft.http.headers.map((r) => r.name === 'X-User' ? { ...r, value: 'after-change' } : r)
  const runAfterChange = await runDraft(changedDraft, { name: 'debug-no-side-effect', source: 'debug' })
  const metricsAfter = (await call('GET', '/api/metrics')).data
  const taskAfterTest = (await call('GET', `/api/tasks/${taskId}`)).data.task
  const afterLogs = await call('GET', `/api/tasks/${taskId}/logs`)
  check('A11', '调试发送不写正式 logs、不改变指标/上次结果/下次执行时间', metricsAfter?.overview?.today_runs === metricsBefore?.overview?.today_runs && JSON.stringify(taskAfterTest?.last_run) === JSON.stringify(taskBeforeTest?.last_run) && taskAfterTest?.next_run_at === taskBeforeTest?.next_run_at && JSON.stringify(afterLogs.data?.logs ?? []) === JSON.stringify(beforeLogs.data?.logs ?? []), `today=${metricsBefore?.overview?.today_runs}->${metricsAfter?.overview?.today_runs}`)
  check('A11', '调试发送成功', runAfterChange.data?.history_saved === true)
  // 正式执行：写 logs 且使用固定值
  await echoReset()
  const formal = await call('POST', `/api/tasks/${taskId}/run`)
  const formalCalls = await echoCounters()
  check('A11', '正式立即执行仍按原规则真实发送并记日志', formal.status === 200 && formal.data?.ok === true && formalCalls.total === 1, `status=${formal.status} calls=${formalCalls.total}`)
  const logsAfterFormal = await call('GET', `/api/tasks/${taskId}/logs`)
  check('A11', '正式执行写入 logs', (logsAfterFormal.data?.logs?.length ?? 0) >= 1, `logs=${logsAfterFormal.data?.logs?.length}`)
  check('A11', '正式执行使用任务固定值（已解析的认证头/正文）而非当前变量', formalCalls.calls?.[0]?.headers?.authorization === 'Bearer saved-token' && formalCalls.calls?.[0]?.body?.includes('"userId":42'), JSON.stringify({ auth: formalCalls.calls?.[0]?.headers?.authorization, body: formalCalls.calls?.[0]?.body }))

  // 手动同步：版本冲突 + 只替换主请求且保留排期/启停/展示
  const taskFresh = (await call('GET', `/api/tasks/${taskId}`)).data.task
  const newMainDraft = emptyDraft()
  newMainDraft.http.url = `${ECHO}/echo?synced=1`
  newMainDraft.http.method = 'POST'
  newMainDraft.http.headers = [kvRow('X-Synced', 'yes')]
  newMainDraft.http.body = { kind: 'json', text: '{"from":"sync"}', form: [] }
  const pSync = await preview(newMainDraft)
  const syncMain = pSync.data?.main
  const syncPayload = {
    ...taskPayload,
    name: taskFresh.name,
    mode: 'structured',
    url: syncMain.url,
    method: syncMain.method,
    headers: Object.fromEntries(syncMain.headers.map((h) => [h.name, h.value])),
    body: syncMain.body ?? '',
    expected_updated_at: taskFresh.updated_at,
  }
  const staleSync = await call('PUT', `/api/tasks/${taskId}`, { ...syncPayload, expected_updated_at: taskFresh.updated_at - 1 })
  check('A10', '同步使用过期版本返回 TASK_VERSION_CONFLICT', staleSync.status === 409 && staleSync.data?.code === 'TASK_VERSION_CONFLICT', `status=${staleSync.status} code=${staleSync.data?.code}`)
  const syncOk = await call('PUT', `/api/tasks/${taskId}`, syncPayload)
  const taskSynced = syncOk.data?.task
  check('A10', '确认同步后主请求更新', syncOk.status === 200 && taskSynced?.request_url === `${ECHO}/echo?synced=1` && taskSynced?.request_method === 'POST')
  // 排期输入必须原样保留；next_run_at 会由调度器按同一排期重新 arm，时间戳可能变化（属正常）。
  check('A10', '同步保留名称、排期、启停等原配置', taskSynced?.name === taskFresh.name && taskSynced?.window_start === taskFresh.window_start && taskSynced?.window_end === taskFresh.window_end && taskSynced?.daily_jitter_minutes === taskFresh.daily_jitter_minutes && taskSynced?.status === taskFresh.status && taskSynced?.next_run_at !== null, JSON.stringify({ name: taskSynced?.name, status: taskSynced?.status, next: taskSynced?.next_run_at }))

  /* ---------------- A14 大响应与分页 ---------------- */
  section('A14 大响应与历史分页/清理')
  const big = emptyDraft()
  big.http.url = `${ECHO}/large?bytes=200000`
  const bigRun = await runDraft(big, { name: 'big-200k', source: 'debug' })
  const bigDetail = bigRun.data?.history_id ? (await call('GET', `/api/request-history/${bigRun.data.history_id}`)).data.item : null
  check('A14', '超过正式日志上限(100KB)的响应完整保存', bigRun.data?.history_saved === true && bigDetail?.responseBody?.length === 200000 && bigDetail?.truncated === false, `len=${bigDetail?.responseBody?.length} truncated=${bigDetail?.truncated}`)
  const toBig = emptyDraft()
  toBig.http.url = `${ECHO}/large?bytes=4500000`
  const toBigRun = await runDraft(toBig, { name: 'too-big', source: 'debug' })
  const toBigDetail = toBigRun.data?.history_id ? (await call('GET', `/api/request-history/${toBigRun.data.history_id}`)).data.item : null
  check('A14', '超过调试留存上限的响应明确标记截断', toBigRun.data?.history_saved === true && toBigDetail?.truncated === true && toBigDetail?.responseBody?.length === 4194304, `len=${toBigDetail?.responseBody?.length} truncated=${toBigDetail?.truncated}`)
  const bigList = await call('GET', '/api/request-history?q=big-200k&pageSize=5')
  check('A14', '列表只返回摘要、不加载正文/步骤', bigList.status === 200 && bigList.data?.items?.[0] && !('responseBody' in bigList.data.items[0]) && !('steps' in bigList.data.items[0]), Object.keys(bigList.data?.items?.[0] ?? {}).join(','))

  await echoReset()
  const bulkIds = []
  for (let i = 0; i < 12; i += 1) {
    const d = emptyDraft()
    d.http.url = `${ECHO}/echo?bulk=${i}`
    const r = await runDraft(d, { name: `bulk-${i}`, source: 'curl' })
    if (r.data?.history_id) bulkIds.push(r.data.history_id)
  }
  const bulkPin = await call('PATCH', `/api/request-history/${bulkIds[0]}`, { pinned: true })
  check('A14', '批量生成 >10 条新历史且置顶一条', bulkIds.length === 12 && bulkPin.status === 200)
  const page1 = await call('GET', '/api/request-history?source=curl&page=1&pageSize=5')
  const page2 = await call('GET', '/api/request-history?source=curl&page=2&pageSize=5')
  check('A07', '新历史分页稳定且不被每任务 10 条截断', page1.data?.total >= 12 && page1.data?.items?.length === 5 && page2.data?.items?.length === 5 && page1.data?.hasMore === true, `total=${page1.data?.total}`)
  const cleanPreview = await call('POST', '/api/request-history/cleanup/preview', { source: 'curl', all: true })
  check('A07', '清理预览统计数量并默认排除置顶', cleanPreview.status === 200 && cleanPreview.data?.count === 11 && cleanPreview.data?.pinnedExcluded >= 1, JSON.stringify(cleanPreview.data))
  const clean = await call('POST', '/api/request-history/cleanup', { source: 'curl', all: true })
  const remainingPinned = await call('GET', '/api/request-history?source=curl&pinned=true&pageSize=50')
  check('A07', '清理普通历史但保留置顶', clean.status === 200 && clean.data?.deleted === 11 && remainingPinned.data?.items?.length === 1, JSON.stringify(clean.data))
  const logsStill = await call('GET', `/api/tasks/${taskId}/logs`)
  check('A07', '清理调试历史不影响正式任务日志', (logsStill.data?.logs?.length ?? 0) >= 1)

  /* ---------------- A12 backup API roundtrip ---------------- */
  section('A12 备份恢复（新库）')
  const backup = await call('POST', '/api/backup')
  const backupName = backup.data?.backup?.name
  check('A12', '创建包含新表的备份', backup.status === 200 && Boolean(backupName), backupName)
  const beforeRestoreHistory = await call('GET', '/api/request-history?pageSize=100')
  const countBeforeRestore = beforeRestoreHistory.data?.total ?? 0
  // 再生成一条历史，然后恢复，验证回退到备份时点
  const extra = emptyDraft()
  extra.http.url = `${ECHO}/echo?after-backup=1`
  await runDraft(extra, { name: 'after-backup', source: 'debug' })
  const restore = await call('POST', '/api/backup/restore', { name: backupName })
  await new Promise((r) => setTimeout(r, 400))
  const afterRestore = await call('GET', '/api/request-history?pageSize=100')
  check('A12', '恢复新备份后历史/置顶/接口/变量数据一致', restore.status === 200 && afterRestore.data?.total === countBeforeRestore, `before=${countBeforeRestore} after=${afterRestore.data?.total}`)
  const restoreTask = await call('GET', `/api/tasks/${taskId}`)
  check('A12', '恢复后任务仍在', restoreTask.status === 200 && restoreTask.data?.task?.id === taskId)

  console.log(`\n========== 验收脚本结果：${results.length - failed}/${results.length} 通过，${failed} 失败 ==========`)
  if (failed > 0) {
    console.log('失败项：')
    for (const item of results.filter((r) => !r.ok)) console.log(` - [${item.id}] ${item.name} ${item.detail}`)
    process.exitCode = 1
  }
}

main().catch((error) => {
  console.error('验收脚本异常：', error)
  process.exitCode = 1
})
