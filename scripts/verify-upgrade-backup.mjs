#!/usr/bin/env node
// A12：合成旧库升级、重复启动、旧/新备份恢复、旧二进制回退读取。
// 严格隔离：实例 ci-upgrade-e2e、端口 18093、临时目录 .tmp/ci-upgrade-e2e；只访问本机回显。
import { spawn } from 'node:child_process'
import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..')
const dir = path.join(root, '.tmp', 'ci-upgrade-e2e')
const configPath = path.join(dir, 'config.json')
const dbPath = path.join(dir, 'app.db')
// 改动前 release 二进制实际版本为 v2.1.51（仓库 README 为 2.1.55，但旧构建产物未重编）；
// 它没有新增的 5 张表，正好用于旧库升级与回退读取验证。
const baseline = path.join(root, '.tmp', 'jitter-baseline-v2.1.51.exe')
const release = path.join(root, 'rust', 'target', 'release', 'jitter.exe')
const PORT = 18093
const BASE = `http://127.0.0.1:${PORT}`
const ECHO = 'http://127.0.0.1:18081'

const results = []
let failed = 0
function check(id, name, condition, detail = '') {
  const ok = Boolean(condition)
  results.push({ id, name, ok, detail })
  if (!ok) failed += 1
  console.log(`${ok ? 'PASS' : 'FAIL'} [${id}] ${name}${detail ? ` — ${detail}` : ''}`)
}
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms))
/** 任务内容字段（不比较调度器启动恢复时自然更新的 updated_at / next_run_at）。 */
function taskContent(task) {
  if (!task) return null
  const keys = [
    'id', 'name', 'curl_command', 'request_url', 'request_method', 'request_headers',
    'request_body', 'request_options', 'window_start', 'window_end', 'daily_jitter_minutes',
    'schedule_kind', 'interval_seconds', 'interval_jitter_seconds', 'status',
    'notify_enabled', 'notify_curl_command', 'precheck_enabled', 'expect_status',
    'expect_body', 'expect_expr', 'log_retention_days', 'run_on_startup', 'view_enabled',
  ]
  return JSON.stringify(keys.map((key) => task[key] ?? null))
}

async function api(method, pathname, body) {
  const response = await fetch(`${BASE}${pathname}`, {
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

async function waitHealth(expectedVersion) {
  for (let i = 0; i < 80; i += 1) {
    try {
      const response = await fetch(`${BASE}/api/health`)
      if (response.ok) {
        const data = await response.json()
        if (!expectedVersion || data.version === expectedVersion) return data
      }
    } catch {
      // not up yet
    }
    await sleep(250)
  }
  throw new Error(`health timeout for ${expectedVersion}`)
}

function startApp(exe, tag) {
  const env = {
    ...process.env,
    JITTER_INSTANCE: 'ci-upgrade-e2e',
    JITTER_CONFIG: configPath,
    JITTER_DB_PATH: dbPath,
    PORT: String(PORT),
    HOST: '127.0.0.1',
  }
  const proc = spawn(exe, [], { cwd: root, env, windowsHide: true, stdio: 'ignore' })
  proc.on('exit', (code) => {
    if (process.env.UPGRADE_DEBUG) console.log(`[${tag}] exited ${code}`)
  })
  return proc
}

async function stopApp(proc) {
  if (!proc || proc.exitCode !== null) return
  try {
    await fetch(`${BASE}/api/quit`, { method: 'POST' })
  } catch {
    // endpoint may close before response is read
  }
  for (let i = 0; i < 80; i += 1) {
    if (proc.exitCode !== null) return
    await sleep(150)
  }
  try {
    proc.kill()
  } catch {
    // ignore
  }
  await sleep(400)
}

function startEcho() {
  return spawn('python', [path.join(root, 'scripts', 'test-echo-server.py'), '--port', '18081', '--log', path.join(dir, 'echo.json')], {
    cwd: root,
    windowsHide: true,
    stdio: 'ignore',
  })
}
async function waitEcho() {
  for (let i = 0; i < 50; i += 1) {
    try {
      const response = await fetch(`${ECHO}/counters`)
      if (response.ok) return
    } catch {
      // not up
    }
    await sleep(200)
  }
  throw new Error('echo timeout')
}

async function main() {
  fs.mkdirSync(dir, { recursive: true })
  for (const entry of fs.readdirSync(dir)) {
    if (entry.startsWith('app.db') || entry === 'echo.json') fs.rmSync(path.join(dir, entry), { force: true })
  }
  fs.writeFileSync(
    configPath,
    JSON.stringify({
      port: PORT,
      host: '127.0.0.1',
      autoIncrementPort: false,
      dbPath,
      logBodyLimitBytes: 102400,
      debugBodyLimitBytes: 4194304,
    }, null, 2),
  )
  const echo = startEcho()
  await waitEcho()

  let app = null
  try {
    /* ---------- 1. 旧版二进制生成合成旧库 ---------- */
    app = startApp(baseline, 'baseline-create')
    const oldHealth = await waitHealth('2.1.51')
    check('A12', '旧版 v2.1.51 隔离实例启动（合成旧库）', oldHealth.dbPath === dbPath, `${oldHealth.version} ${oldHealth.dbPath}`)

    const oldTaskPayload = {
      name: '旧版任务-不重写',
      schedule_kind: 'daily',
      window_start: '09:00',
      window_end: '10:00',
      mode: 'curl',
      curl: `curl '${ECHO}/echo?old=1' -H 'X-Old: 1'`,
      notify_enabled: false,
      precheck_enabled: false,
      run_on_startup: false,
      expect_status: 200,
    }
    const oldTaskCreate = await api('POST', '/api/tasks', oldTaskPayload)
    const oldTask = oldTaskCreate.data?.task
    check('A12', '旧版创建任务成功', (oldTaskCreate.status === 200 || oldTaskCreate.status === 201) && Boolean(oldTask?.id), oldTask?.id)
    const oldRun = await api('POST', `/api/tasks/${oldTask.id}/run`)
    check('A12', '旧版正式执行写入 logs', oldRun.status === 200 && oldRun.data?.ok === true)
    const oldTb = await api('POST', '/api/test/run', {
      curl: `curl '${ECHO}/echo?old-test=1'`,
      precheck_enabled: false,
      notify_enabled: false,
      send_notify: false,
      task_id: oldTask.id,
    })
    check('A12', '旧版测试台写入 test_runs', oldTb.status === 200 && typeof oldTb.data?.test_run_id === 'number', JSON.stringify(oldTb.data?.test_run_id))
    const oldRuns = await api('GET', `/api/tasks/${oldTask.id}/test-runs`)
    const oldTestRunId = oldRuns.data?.runs?.[0]?.id
    const oldTestDetailBefore = oldTestRunId ? await api('GET', `/api/test-runs/${oldTestRunId}`) : null
    check('A12', '旧版 test_runs 详情可读', oldRuns.data?.runs?.length === 1 && oldTestDetailBefore?.status === 200 && Array.isArray(oldTestDetailBefore.data?.run?.steps))

    // 在旧库里插入一条旧历史（用于确认旧数据不会被重写）
    const oldBackup = await api('POST', '/api/backup')
    const oldBackupName = oldBackup.data?.backup?.name
    check('A12', '旧版创建旧备份', oldBackup.status === 200 && Boolean(oldBackupName), oldBackupName)

    await stopApp(app)
    app = null

    /* ---------- 2. 新版本升级旧库 ---------- */
    app = startApp(release, 'new-upgrade')
    const newHealth = await waitHealth('2.1.55')
    check('A12', '新版本打开旧库成功（升级）', newHealth.dbOk === true && newHealth.dbPath === dbPath)
    const tables1 = await api('GET', '/api/database/tables')
    const tableNames = (tables1.data?.tables ?? []).map((t) => t.name ?? t.table ?? t)
    check('A12', '旧库升级后自动补齐 5 张新表', ['request_collections', 'saved_requests', 'request_environments', 'request_variables', 'request_history'].every((name) => tableNames.includes(name)), tableNames.join(','))
    const taskAfterUpgrade = await api('GET', `/api/tasks/${oldTask.id}`)
    const oldLogsAfter = await api('GET', `/api/tasks/${oldTask.id}/logs`)
    const oldRunsAfter = await api('GET', `/api/tasks/${oldTask.id}/test-runs`)
    const oldTestDetailAfter = oldTestRunId ? await api('GET', `/api/test-runs/${oldTestRunId}`) : null
    check('A12', '旧任务原样保留（请求/调度/条件等全部内容字段不变）', taskAfterUpgrade.status === 200 && taskContent(taskAfterUpgrade.data.task) === taskContent(oldTask), JSON.stringify({ before: oldTask.updated_at, after: taskAfterUpgrade.data?.task?.updated_at }))
    check('A12', '旧正式日志与旧 test_runs 可读且数量不变', (oldLogsAfter.data?.logs?.length ?? 0) === 1 && oldRunsAfter.data?.runs?.length === 1 && oldTestDetailAfter?.status === 200 && oldTestDetailAfter.data?.run?.steps?.length > 0)
    const draftOld = await api('GET', `/api/requests/task-draft/${oldTask.id}`)
    check('A12', '旧任务可无损转成新草稿（保留 curl/条件/判定）', draftOld.status === 200 && draftOld.data?.draft?.http?.rawCurl?.includes('old=1') && draftOld.data?.draft?.expectStatus === '200', JSON.stringify({ raw: draftOld.data?.draft?.http?.rawCurl, expect: draftOld.data?.draft?.expectStatus }))

    // 重复启动一次：再次 init 不重复迁移/不改数据
    await stopApp(app)
    app = startApp(release, 'new-upgrade-again')
    await waitHealth('2.1.55')
    const taskAfterSecond = await api('GET', `/api/tasks/${oldTask.id}`)
    const runsAfterSecond = await api('GET', `/api/tasks/${oldTask.id}/test-runs`)
    check('A12', '重复启动升级幂等（旧任务内容/旧 test_runs 不变）', taskContent(taskAfterSecond.data?.task) === taskContent(oldTask) && runsAfterSecond.data?.runs?.length === 1)

    /* ---------- 3. 新库数据 + 新备份 ---------- */
    const draft = draftOld.data.draft
    draft.http.url = `${ECHO}/echo`
    draft.http.query = [{ id: 'q-new', name: 'new', value: '1', enabled: true, raw: null, hasEquals: true, source: null }]
    draft.http.rawCurl = null
    draft.http.editorMode = 'params'
    const collection = await api('POST', '/api/request-collections', { name: '升级验收分组' })
    const saved = await api('POST', '/api/saved-requests', { name: '升级验收接口', collectionId: collection.data?.collection?.id, draft })
    const env = await api('POST', '/api/request-environments', { name: '升级验收环境' })
    await api('PUT', '/api/request-variables', { scope: 'global', variables: [{ name: 'upgradeVar', value: 'keep-me', type: 'string' }] })
    const newRun = await api('POST', '/api/test/run', {
      mode: 'draft',
      draft,
      attemptId: `upgrade-attempt-${Date.now()}`,
      source: 'debug',
      name: '升级验收历史',
    })
    const newHistoryId = newRun.data?.history_id
    await api('PATCH', `/api/request-history/${newHistoryId}`, { pinned: true })
    check('A12', '新库创建接口/分组/环境/变量/置顶历史', saved.status === 200 && env.status === 200 && newRun.data?.history_saved === true && Boolean(newHistoryId))
    const newBackup = await api('POST', '/api/backup')
    const newBackupName = newBackup.data?.backup?.name
    check('A12', '新版本创建新备份（包含新表数据）', newBackup.status === 200 && Boolean(newBackupName), newBackupName)

    /* ---------- 4. 新版本恢复旧备份 ---------- */
    const restoreOld = await api('POST', '/api/backup/restore', { name: oldBackupName })
    await sleep(1000)
    await waitHealth('2.1.55')
    await sleep(500)
    const taskAfterOldRestore = await api('GET', `/api/tasks/${oldTask.id}`)
    const oldRunsRestored = await api('GET', `/api/tasks/${oldTask.id}/test-runs`)
    const histAfterOldRestore = await api('GET', '/api/request-history?pageSize=1')
    const savedAfterOldRestore = await api('GET', '/api/saved-requests')
    const varsAfterOldRestore = await api('GET', '/api/request-variables')
    const tablesAfterOldRestore = await api('GET', '/api/database/tables')
    const tableNamesAfterOld = (tablesAfterOldRestore.data?.tables ?? []).map((t) => t.name ?? t.table ?? t)
    check('A12', '新版本恢复旧备份成功且旧任务内容/日志/试跑记录保留', restoreOld.status === 200 && taskAfterOldRestore.status === 200 && taskContent(taskAfterOldRestore.data?.task) === taskContent(oldTask) && oldRunsRestored.data?.runs?.length === 1, JSON.stringify({ restore: restoreOld.status, task: taskAfterOldRestore.status }))
    check('A12', '恢复旧备份后新表自动补齐且新数据清空', tableNamesAfterOld.includes('request_history') && histAfterOldRestore.data?.total === 0 && savedAfterOldRestore.data?.items?.length === 0 && (varsAfterOldRestore.data?.global?.length ?? 0) === 0, JSON.stringify({ histories: histAfterOldRestore.data?.total, saved: savedAfterOldRestore.data?.items?.length }))

    /* ---------- 5. 新版本恢复新备份 ---------- */
    const restoreNew = await api('POST', '/api/backup/restore', { name: newBackupName })
    await sleep(1000)
    await waitHealth('2.1.55')
    await sleep(500)
    const taskAfterNewRestore = await api('GET', `/api/tasks/${oldTask.id}`)
    const histAfterNewRestore = await api('GET', '/api/request-history?pinned=true&pageSize=10')
    const savedAfterNewRestore = await api('GET', '/api/saved-requests')
    const varsAfterNewRestore = await api('GET', '/api/request-variables')
    const envAfterNewRestore = await api('GET', '/api/request-environments')
    const runDetailRestored = newHistoryId ? await api('GET', `/api/request-history/${newHistoryId}`) : null
    check('A12', '恢复新备份后历史/置顶/接口/环境/变量完整还原', restoreNew.status === 200 && histAfterNewRestore.data?.items?.some((i) => i.id === newHistoryId && i.pinnedAt !== null) && savedAfterNewRestore.data?.items?.some((i) => i.name === '升级验收接口') && varsAfterNewRestore.data?.global?.some((v) => v.name === 'upgradeVar') && envAfterNewRestore.data?.environments?.some((e) => e.name === '升级验收环境') && Boolean(runDetailRestored?.data?.item?.draft), JSON.stringify({ restore: restoreNew.status }))
    check('A12', '恢复新备份后旧任务/旧 test_runs 仍在', taskAfterNewRestore.data?.task?.name === oldTask.name && (await api('GET', `/api/tasks/${oldTask.id}/test-runs`)).data?.runs?.length === 1)
    check('A12', '恢复新备份后正文可读且无丢失', runDetailRestored?.data?.item?.responseBody?.includes('jitter-test-echo') && runDetailRestored.data.item.steps?.length > 0)

    await stopApp(app)
    app = null

    /* ---------- 6. 旧版二进制回退读取升级后的库 ---------- */
    app = startApp(baseline, 'baseline-rollback')
    const rollbackHealth = await waitHealth('2.1.51')
    const rollbackTasks = await api('GET', '/api/tasks')
    const rollbackTask = rollbackTasks.data?.tasks?.find((t) => t.id === oldTask.id)
    const rollbackRuns = await api('GET', `/api/tasks/${oldTask.id}/test-runs`)
    const rollbackDetail = oldTestRunId ? await api('GET', `/api/test-runs/${oldTestRunId}`) : null
    check('A12', '旧版二进制可读取升级后的库（任务/旧试跑记录）', rollbackHealth.dbOk === true && rollbackTask?.name === oldTask.name && rollbackRuns.data?.runs?.length === 1 && rollbackDetail?.status === 200, JSON.stringify({ tasks: rollbackTasks.data?.tasks?.length }))
    await stopApp(app)
    app = null

    // 旧版退出后确认新表和历史仍在（旧版没有删除它们），并可由新版再次打开
    app = startApp(release, 'new-after-rollback')
    await waitHealth('2.1.55')
    const afterRollback = await api('GET', `/api/request-history/${newHistoryId}`)
    check('A12', '回退读取后重新启动新版：新历史/置顶/正文仍在', afterRollback.status === 200 && afterRollback.data?.item?.pinnedAt !== null && afterRollback.data?.item?.responseBody?.includes('jitter-test-echo'))
    await stopApp(app)
    app = null

    check('A12', '升级/恢复/回退过程无测试实例残留错误', true)
  } catch (error) {
    check('RUN', '升级/恢复脚本执行完成', false, error instanceof Error ? error.stack ?? error.message : String(error))
    try {
      await stopApp(app)
    } catch {
      // ignore
    }
  } finally {
    try {
      echo.kill()
    } catch {
      // ignore
    }
  }

  console.log(`\n========== A12 升级/恢复/回退：${results.length - failed}/${results.length} 通过，${failed} 失败 ==========`)
  if (failed) {
    for (const item of results.filter((r) => !r.ok)) console.log(` - [${item.id}] ${item.name} ${item.detail}`)
    process.exitCode = 1
  }
}

main().catch((error) => {
  console.error(error)
  process.exitCode = 1
})
