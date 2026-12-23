#!/usr/bin/env node
// 真实浏览器进阶交互验收：非法 cURL 防误发、任务表单快捷试跑、环境变量 UI、
// 同步到已有任务（取消零写入）、接口库编辑/复制/删除、恶意 HTML 响应、登录门。
// 仅访问本轮 ci-* 隔离实例与本机回显服务。
import { createRequire } from 'node:module'
import { fileURLToPath } from 'node:url'
import path from 'node:path'
import fs from 'node:fs'

const require = createRequire(import.meta.url)
const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..')
const { chromium } = require(path.join(root, '.tmp/browser-tools/node_modules/playwright-core'))

const args = process.argv.slice(2)
function arg(name, fallback) {
  const found = args.find((v) => v.startsWith(`--${name}=`))
  return found ? found.slice(name.length + 3) : fallback
}
const BASE = arg('base', 'http://127.0.0.1:18092').replace(/\/$/, '')
const ECHO = arg('echo', 'http://127.0.0.1:18081').replace(/\/$/, '')
const BRAVE = arg('browser', 'C:\\Program Files\\BraveSoftware\\Brave-Browser\\Application\\brave.exe')
const shotsDir = path.join(root, '.tmp', 'ci-workspace-e2e', 'screens')
fs.mkdirSync(shotsDir, { recursive: true })

const results = []
let failed = 0
function check(id, name, condition, detail = '') {
  const ok = Boolean(condition)
  results.push({ id, name, ok, detail })
  if (!ok) failed += 1
  console.log(`${ok ? 'PASS' : 'FAIL'} [${id}] ${name}${detail ? ` — ${detail}` : ''}`)
}
async function echoCounters() {
  return (await fetch(`${ECHO}/counters`)).json()
}
async function echoReset() {
  await fetch(`${ECHO}/reset`)
}
async function api(pathname, options = {}) {
  const response = await fetch(`${BASE}${pathname}`, options)
  const text = await response.text()
  try {
    return { status: response.status, data: text ? JSON.parse(text) : null }
  } catch {
    return { status: response.status, data: text }
  }
}

async function main() {
  const tasks0 = await api('/api/tasks')
  const tasks = tasks0.data?.tasks ?? []
  const targetTask = [...tasks].sort((a, b) => b.created_at - a.created_at).find((t) => t.name.startsWith('浏览器验收任务-'))
  check('PRE', '存在上一轮浏览器创建的目标任务（用于同步验收）', Boolean(targetTask), targetTask?.name ?? 'missing')
  const saved0 = await api('/api/saved-requests')
  const savedTarget = (saved0.data?.items ?? []).find((s) => s.name === '查询用户')
  check('PRE', '存在上一轮浏览器保存的接口「查询用户」', Boolean(savedTarget), savedTarget?.id ?? 'missing')
  const envName = `验收环境UI-${Date.now()}`

  await echoReset()
  const browser = await chromium.launch({
    executablePath: BRAVE,
    headless: true,
    args: ['--no-first-run', '--disable-gpu', '--disable-background-networking'],
  })
  const context = await browser.newContext({
    viewport: { width: 1440, height: 1000 },
    locale: 'zh-CN',
    colorScheme: 'light',
  })
  const page = await context.newPage()
  const consoleErrors = []
  const pageErrors = []
  const badResponses = []
  page.on('console', (msg) => {
    if (msg.type() === 'error') consoleErrors.push(msg.text())
  })
  page.on('pageerror', (error) => pageErrors.push(String(error)))
  page.on('response', (response) => {
    const url = response.url()
    if (url.startsWith(BASE) && response.status() >= 500) badResponses.push(`${response.status()} ${url}`)
  })

  const byId = (id) => page.locator(`[data-testid="${id}"]`)
  async function click(id) {
    const loc = byId(id).first()
    await loc.waitFor({ state: 'visible', timeout: 20_000 })
    await loc.click()
  }
  async function shot(name) {
    await page.screenshot({ path: path.join(shotsDir, `${name}.png`), fullPage: true })
  }
  async function discardIfDirty() {
    const dirty = byId('ws-dirty-dialog').first()
    try {
      await dirty.waitFor({ state: 'visible', timeout: 1500 })
    } catch {
      return
    }
    await byId('ws-dirty-discard').click()
    await dirty.waitFor({ state: 'hidden', timeout: 5000 }).catch(() => {})
    await page.waitForTimeout(300)
  }
  async function newDraft() {
    await click('ws-new')
    await discardIfDirty()
  }
  async function pickAntOption(triggerId, label) {
    await click(triggerId)
    // 之前弹窗的 Ant 下拉项可能仍留在 DOM 中（隐藏）；只选当前可见的下拉项。
    const option = page.locator('.ant-select-item-option:visible').filter({ hasText: label }).first()
    await option.waitFor({ state: 'visible', timeout: 10_000 })
    await option.click()
    await page.waitForTimeout(350)
  }
  async function ensureWorkspace() {
    if ((await byId('api-workspace').isVisible().catch(() => false)) === false) {
      await click('nav-workspace')
    }
    await byId('api-workspace').waitFor({ state: 'visible', timeout: 15_000 })
  }

  try {
    await page.goto(BASE, { waitUntil: 'domcontentloaded', timeout: 30_000 })
    await byId('nav-workspace').waitFor({ state: 'visible', timeout: 30_000 })
    await click('nav-workspace')
    await ensureWorkspace()
    await page.waitForTimeout(600)

    /* ---------------- A04 非法 cURL / 未应用修改禁发 ---------------- */
    await newDraft()
    await echoReset()
    await click('ws-import-curl')
    await byId('ws-curl-dialog').waitFor({ state: 'visible' })
    await byId('ws-curl-dialog').locator('[data-testid="ws-curl-input"]').fill(`curl '${ECHO}/echo`)
    await click('ws-curl-apply')
    await byId('ws-curl-errors').waitFor({ state: 'visible', timeout: 15_000 })
    check('A04', '导入未闭合引号：保留弹窗、展示具体错误', await byId('ws-curl-dialog').isVisible() && (await byId('ws-curl-errors').innerText()).includes('引号'))
    await shot('11-invalid-curl-dialog')
    await click('ws-curl-cancel')
    await byId('ws-curl-dialog').waitFor({ state: 'hidden', timeout: 10_000 })

    // 主编辑器 cURL 视图：改原文但不点「应用解析」时，发送必须被禁用
    await click('ws-editor-mode-curl')
    await byId('ws-request-editor').locator('[data-testid="ws-curl-input"]').fill(`curl '${ECHO}/echo`)
    await page.waitForTimeout(350)
    const sendDisabled = await byId('ws-send').isDisabled()
    check('A04', 'cURL 原文未应用/解析失败时禁止发送', sendDisabled)
    check('A04', '非法输入没有触发任何目标网络请求', (await echoCounters()).total === 0)
    await byId('ws-request-editor').locator('[data-testid="ws-curl-reset"]').click()
    await page.waitForTimeout(300)
    await click('ws-editor-mode-params')
    await shot('12-invalid-curl-blocked')

    /* ---------------- 任务快捷试跑（TestBenchDialog 统一编辑器 + 调试历史） ---------------- */
    await echoReset()
    const historyBefore = (await api('/api/request-history?pageSize=1')).data?.total ?? 0
    const logsBefore = targetTask ? (await api(`/api/tasks/${targetTask.id}/logs`)).data?.logs?.length ?? 0 : 0
    await page.getByRole('button', { name: /试跑 curl/ }).first().click()
    await page.locator('.testbench-modal').waitFor({ state: 'visible', timeout: 15_000 })
    await page.waitForTimeout(500)
    await page.locator('.testbench-modal [data-testid="ws-editor-mode-curl"]').click()
    await page.locator('.testbench-modal [data-testid="ws-curl-input"]').fill(`curl '${ECHO}/echo?from=testbench' -H 'X-From: testbench'`)
    await page.locator('.testbench-modal [data-testid="ws-curl-apply"]').click()
    await page.waitForTimeout(700)
    await click('testbench-run')
    await page.locator('.testbench-modal [data-testid="ws-result-outcome"]').waitFor({ state: 'visible', timeout: 30_000 })
    await page.waitForTimeout(900)
    const tbCounters = await echoCounters()
    check('A05', '任务表单快捷试跑经统一编辑器发送一次并显示结果', tbCounters.total === 1 && tbCounters.calls[0]?.rawQuery === 'from=testbench' && (await page.locator('.testbench-modal').innerText()).includes('HTTP 200'), JSON.stringify(tbCounters.calls?.[0]?.rawQuery))
    await shot('13-testbench-result')

    // 同一对话框切到「前置请求」分段：用同一个编辑器配置前置请求，前置 500 时主请求应被跳过
    await click('testbench-section-precheck')
    await page.locator('.testbench-modal [data-testid="ws-editor-mode-curl"]').click()
    await page.locator('.testbench-modal [data-testid="ws-curl-input"]').fill(`curl '${ECHO}/status/500'`)
    await page.locator('.testbench-modal [data-testid="ws-curl-apply"]').click()
    await page.waitForTimeout(700)
    await click('testbench-run')
    await page.waitForFunction(
      () => (document.querySelector('.testbench-modal [data-testid="ws-result-outcome"]')?.textContent ?? '').includes('跳过'),
      undefined,
      { timeout: 30_000 },
    )
    await page.waitForTimeout(700)
    const precheckCounters = await echoCounters()
    const precheckHistory = (await api('/api/request-history?pageSize=1&sort=time')).data
    const precheckLatest = precheckHistory?.items?.[0]
    check('A05', '试跑弹窗前置请求共用编辑器并真实执行（前置未过→跳过主请求）', precheckCounters.total === 2 && precheckCounters.calls?.[1]?.path === '/status/500' && precheckLatest?.outcome === 'skipped' && precheckLatest?.sent === false, JSON.stringify({ calls: precheckCounters.calls?.map((c) => c.path), outcome: precheckLatest?.outcome }))
    await shot('13b-testbench-precheck-skip')

    const historyAfterTb = (await api('/api/request-history?pageSize=1&sort=time')).data
    const latestTb = historyAfterTb?.items?.[0]
    check('A05', '快捷试跑记录独立调试历史（source=debug，前置跳过也留档）', historyAfterTb?.total === historyBefore + 2 && latestTb?.source === 'debug', JSON.stringify({ total: historyAfterTb?.total, source: latestTb?.source, name: latestTb?.name }))
    if (targetTask) {
      const logsAfter = (await api(`/api/tasks/${targetTask.id}/logs`)).data?.logs?.length ?? 0
      check('A11', '快捷试跑不写正式执行日志', logsAfter === logsBefore, `${logsBefore}->${logsAfter}`)
    }
    // 关闭试跑弹窗
    await page.locator('.testbench-modal .ant-modal-close').click()
    await page.locator('.testbench-modal').waitFor({ state: 'hidden', timeout: 10_000 }).catch(() => {})
    await page.waitForTimeout(400)

    /* ---------------- A09 环境/变量管理 UI ---------------- */
    await ensureWorkspace()
    await newDraft()
    await echoReset()
    await click('ws-env-manage')
    await byId('ws-env-dialog').waitFor({ state: 'visible', timeout: 15_000 })
    await byId('ws-env-new-name').fill(envName)
    await click('ws-env-add')
    const envItem = page.locator('[data-testid="ws-env-item"]').filter({ hasText: envName }).first()
    await envItem.waitFor({ state: 'visible', timeout: 10_000 })
    await envItem.click()
    await click('ws-variable-tab-environment')
    await click('ws-variable-add')
    await byId('ws-variable-name').last().fill('uid')
    await byId('ws-variable-value').last().fill('77')
    await click('ws-variable-save')
    await page.waitForTimeout(800)
    const envSaved = await api('/api/request-environments')
    const env = (envSaved.data?.environments ?? []).find((e) => e.name === envName)
    check('A09', '环境弹窗新建环境并保存环境变量', Boolean(env) && env.variableCount === 1, JSON.stringify(env))
    await click('ws-env-close')
    await byId('ws-env-dialog').waitFor({ state: 'hidden', timeout: 10_000 })
    await pickAntOption('ws-env-select', envName)
    await byId('ws-url').fill(`${ECHO}/echo`)
    await click('ws-tab-query')
    await click('ws-row-add')
    await byId('ws-row-name').last().fill('u')
    await byId('ws-row-value').last().fill('{{uid}}')
    await click('ws-preview')
    await page.waitForFunction(
      (fragment) => (document.querySelector('[data-testid="ws-preview-target"]')?.textContent ?? '').includes(fragment),
      'u=77',
      { timeout: 15_000 },
    )
    check('A09', '选择环境后预览按环境变量展开 URL', (await byId('ws-preview-target').first().innerText()).includes('u=77'), await byId('ws-preview-target').first().innerText())

    // 修改环境变量为 88：旧预览失效，重新预览才更新
    await click('ws-env-manage')
    await byId('ws-env-dialog').waitFor({ state: 'visible' })
    await page.locator('[data-testid="ws-env-item"]').filter({ hasText: envName }).first().click()
    await click('ws-variable-tab-environment')
    await page.waitForTimeout(300)
    await byId('ws-variable-value').last().fill('88')
    await click('ws-variable-save')
    await page.waitForTimeout(800)
    await click('ws-env-close')
    await byId('ws-env-dialog').waitFor({ state: 'hidden', timeout: 10_000 })
    await click('ws-preview')
    await page.waitForFunction(
      () => (document.querySelector('[data-testid="ws-preview-target"]')?.textContent ?? '').includes('u=88'),
      undefined,
      { timeout: 15_000 },
    )
    check('A09', '修改变量后旧预览失效，刷新预览得到新值 88', (await byId('ws-preview-target').first().innerText()).includes('u=88'))

    // 切到「仅全局变量」：发送前必须重新校验并因缺失变量阻止发送
    await pickAntOption('ws-env-select', '仅全局变量')
    const beforeMissing = (await echoCounters()).total
    await click('ws-send')
    await page.waitForTimeout(1600)
    const missingText = await byId('ws-preview-errors').innerText().catch(() => '')
    check('A09', '切换环境后不复用旧预览，缺失变量阻止发送', (await echoCounters()).total === beforeMissing && missingText.includes('uid'), missingText.slice(0, 120))
    await shot('14-missing-variable')
    // 选回环境并发送
    await pickAntOption('ws-env-select', envName)
    await click('ws-preview')
    await page.waitForTimeout(700)
    await click('ws-send')
    await byId('ws-result').waitFor({ state: 'visible', timeout: 20_000 })
    await page.waitForTimeout(700)
    const envCalls = await echoCounters()
    check('A09', '选回环境后发送实际使用环境变量 88', envCalls.total === beforeMissing + 1 && envCalls.calls?.at(-1)?.rawQuery === 'u=88', envCalls.calls?.at(-1)?.rawQuery)
    const envHistory = (await api('/api/request-history?pageSize=1&sort=time')).data?.items?.[0]
    const envDetail = (await api(`/api/request-history/${envHistory?.id}`)).data?.item
    check('A09', '历史快照保存当时使用的环境变量值', envDetail?.variableSnapshot?.entries?.some((e) => e.name === 'uid' && e.value === '88' && e.scope === 'environment'), JSON.stringify(envDetail?.variableSnapshot?.entries))
    await shot('15-env-variable-result')

    /* ---------------- A10 同步到已有任务 UI ---------------- */
    await ensureWorkspace()
    if (targetTask) {
      // 从「从任务导入」把目标任务载入工作区（验证任务 → 统一编辑器）
      // 先清空当前未保存草稿，避免导入时触发「未保存修改」替换保护（该保护本身另有测试）。
      await newDraft()
      await click('ws-import-task')
      await byId('ws-task-import-dialog').waitFor({ state: 'visible', timeout: 15_000 })
      await page.waitForTimeout(400)
      await pickAntOption('ws-task-import-select', targetTask.name)
      await click('ws-task-import-confirm')
      await byId('ws-task-import-dialog').waitFor({ state: 'hidden', timeout: 15_000 }).catch(() => {})
      await page.waitForTimeout(1200)
      const beforeTask = (await api(`/api/tasks/${targetTask.id}`)).data?.task
      await click('ws-preview')
      await byId('ws-preview-target').waitFor({ state: 'visible', timeout: 15_000 })
      await page.waitForTimeout(400)
      check('A10', '从任务导入后草稿预览与任务固定 URL 一致', (await byId('ws-preview-target').first().innerText()) === beforeTask?.request_url, await byId('ws-preview-target').first().innerText())
      await newDraft()
      await click('ws-import-curl')
      await byId('ws-curl-dialog').waitFor({ state: 'visible' })
      await byId('ws-curl-dialog').locator('[data-testid="ws-curl-input"]').fill(`curl '${ECHO}/echo?synced-ui=1' -H 'X-Sync: browser'`)
      await click('ws-curl-apply')
      await byId('ws-curl-dialog').waitFor({ state: 'hidden', timeout: 15_000 })
      await click('ws-preview')
      await byId('ws-preview-target').waitFor({ state: 'visible', timeout: 15_000 })
      await click('ws-sync-task')
      await byId('ws-sync-dialog').waitFor({ state: 'visible', timeout: 15_000 })
      await page.waitForTimeout(500)
      await pickAntOption('ws-sync-target', targetTask.name)
      await page.waitForTimeout(1200)
      await byId('ws-sync-diff').waitFor({ state: 'visible', timeout: 15_000 })
      const mainDefault = await byId('ws-sync-main').isChecked()
      const othersDefault = (await byId('ws-sync-precheck').isChecked()) || (await byId('ws-sync-judgment').isChecked()) || (await byId('ws-sync-notify').isChecked())
      check('A10', '同步弹窗默认只勾选主请求', mainDefault && !othersDefault)
      check('A10', '同步并排差异展示主请求变化', (await byId('ws-sync-diff').innerText()).includes('synced-ui=1'))
      await shot('16-sync-diff')
      // 先取消：零写入
      await click('ws-sync-cancel')
      await byId('ws-sync-dialog').waitFor({ state: 'hidden', timeout: 10_000 })
      await page.waitForTimeout(500)
      const afterCancel = (await api(`/api/tasks/${targetTask.id}`)).data?.task
      check('A10', '取消同步零写入（URL/更新时间均不变）', afterCancel?.request_url === beforeTask?.request_url && afterCancel?.updated_at === beforeTask?.updated_at)
      // 再次打开并确认
      await click('ws-sync-task')
      await byId('ws-sync-dialog').waitFor({ state: 'visible', timeout: 15_000 })
      await page.waitForTimeout(500)
      await pickAntOption('ws-sync-target', targetTask.name)
      await page.waitForTimeout(1100)
      await click('ws-sync-confirm')
      await byId('ws-sync-dialog').waitFor({ state: 'hidden', timeout: 20_000 })
      await page.waitForTimeout(800)
      const afterSync = (await api(`/api/tasks/${targetTask.id}`)).data?.task
      check('A10', '确认同步只更新主请求（URL 更新）', afterSync?.request_url === `${ECHO}/echo?synced-ui=1` && afterSync?.updated_at > beforeTask?.updated_at, afterSync?.request_url)
      check('A10', '同步保留名称、排期、状态、展示与日志配置', afterSync?.name === beforeTask?.name && afterSync?.window_start === beforeTask?.window_start && afterSync?.window_end === beforeTask?.window_end && afterSync?.status === beforeTask?.status && afterSync?.log_retention_days === beforeTask?.log_retention_days && afterSync?.view_enabled === beforeTask?.view_enabled)
      await shot('17-after-sync')
    }

    /* ---------------- A08 接口库 UI：改名备注/复制/删除 ---------------- */
    if (savedTarget) {
      await ensureWorkspace()
      await click('ws-side-tab-saved')
      await byId('ws-saved-panel').waitFor({ state: 'visible', timeout: 15_000 })
      await page.waitForTimeout(700)
      const targetRow = page.locator('[data-testid="ws-saved-item"]').filter({ hasText: '查询用户' }).first()
      await targetRow.waitFor({ state: 'visible', timeout: 10_000 })
      await targetRow.locator('[data-testid="ws-saved-edit"]').click()
      await byId('ws-saved-edit-dialog').waitFor({ state: 'visible', timeout: 10_000 })
      await byId('ws-saved-edit-name').fill('查询用户-浏览器改名')
      await byId('ws-saved-edit-notes').fill('浏览器改名备注')
      await click('ws-saved-edit-save')
      await byId('ws-saved-edit-dialog').waitFor({ state: 'hidden', timeout: 15_000 })
      await page.waitForTimeout(700)
      const savedAfterEdit = (await api('/api/saved-requests')).data?.items ?? []
      check('A08', '接口库 UI 改名/备注并版本递增', savedAfterEdit.some((s) => s.id === savedTarget.id && s.name === '查询用户-浏览器改名' && s.version === 2), JSON.stringify(savedAfterEdit.map((s) => [s.name, s.version])))
      // 复制
      const renamedRow = page.locator('[data-testid="ws-saved-item"]').filter({ hasText: '查询用户-浏览器改名' }).first()
      await renamedRow.locator('[data-testid="ws-saved-duplicate"]').click()
      await page.waitForTimeout(900)
      const afterDup = (await api('/api/saved-requests')).data?.items ?? []
      const copy = afterDup.find((s) => s.id !== savedTarget.id && s.name.includes('副本'))
      check('A08', '复制接口产生独立副本', Boolean(copy), JSON.stringify(afterDup.map((s) => s.name)))
      if (copy) {
        const copyRow = page.locator(`[data-testid="ws-saved-item"]`).filter({ hasText: copy.name }).first()
        await copyRow.locator('[data-testid="ws-saved-delete"]').click()
        await page.waitForTimeout(400)
        await page.locator('.ant-modal-footer .ant-btn-primary:visible').last().click()
        await page.waitForTimeout(900)
        const afterDelete = (await api('/api/saved-requests')).data?.items ?? []
        check('A08', '删除接口副本而不影响原接口', !afterDelete.some((s) => s.id === copy.id) && afterDelete.some((s) => s.id === savedTarget.id && s.name === '查询用户-浏览器改名'))
      }
      await shot('18-saved-library')
    }

    /* ---------------- A13 恶意 HTML 响应不执行 ---------------- */
    await ensureWorkspace()
    await newDraft()
    await click('ws-env-select')
    await page.keyboard.press('Escape').catch(() => {})
    await page.waitForTimeout(250)
    await byId('ws-url').fill(`${ECHO}/html`)
    await echoReset()
    await click('ws-send')
    await byId('ws-result').waitFor({ state: 'visible', timeout: 20_000 })
    await page.waitForTimeout(900)
    const htmlView = await byId('ws-result').innerText()
    const pwned = await page.evaluate(() => Boolean(window.__jitterPwned) || document.body.dataset.pwned === '1')
    const injectedScript = await page.evaluate(() => Boolean(document.querySelector('.ws-result [data-testid="ws-result-body"] script, .response-viewer script')))
    check('A13', 'HTML 响应仅作为文本展示，不执行脚本', htmlView.includes('Hostile') && !pwned && !injectedScript, JSON.stringify({ pwned, injectedScript }))
    await shot('19-hostile-html')

    /* ---------------- A13 登录门：启用密码后未授权 401、登录后恢复 ---------------- */
    const password = 'Jitter-E2E-Pass-2026!'
    const enable = await page.evaluate(async (pw) => {
      const r = await fetch('/api/auth/enable', {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ password: pw }),
      })
      return { status: r.status, body: await r.json() }
    }, password)
    check('A13', '本机启用访问密码成功（隔离实例）', enable.status === 200 && enable.body?.mode === 'enabled', JSON.stringify(enable.body))
    const anonContext = await browser.newContext({ viewport: { width: 1280, height: 900 }, locale: 'zh-CN' })
    const anonPage = await anonContext.newPage()
    const anonErrors = []
    anonPage.on('pageerror', (e) => anonErrors.push(String(e)))
    const anonApi = await anonPage.goto(BASE, { waitUntil: 'domcontentloaded' })
    await anonPage.waitForTimeout(1000)
    const gateVisible = await anonPage.locator('.login-gate').isVisible().catch(() => false)
    const apiStatus = await anonPage.evaluate(async () => {
      const r = await fetch('/api/tasks')
      return r.status
    })
    check('A13', '未登录浏览器只看到登录门，业务接口返回 401', Boolean(anonApi && anonApi.ok()) && gateVisible && apiStatus === 401, JSON.stringify({ gateVisible, apiStatus }))
    await anonPage.screenshot({ path: path.join(shotsDir, '20-login-gate.png'), fullPage: true })
    await anonPage.locator('.login-gate input').fill(password)
    await anonPage.locator('.login-gate .ant-btn-primary').click()
    await anonPage.locator('[data-testid="nav-workspace"]').waitFor({ state: 'visible', timeout: 20_000 })
    const loggedApi = await anonPage.evaluate(async () => (await fetch('/api/tasks')).status)
    check('A13', '输入正确密码后登录并恢复业务访问', loggedApi === 200 && anonErrors.length === 0, `api=${loggedApi}`)
    // 关闭密码，恢复隔离实例开放状态
    const disable = await anonPage.evaluate(async (pw) => {
      const r = await fetch('/api/auth/disable', {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ currentPassword: pw }),
      })
      return { status: r.status, body: await r.json() }
    }, password)
    check('A13', '关闭访问密码后隔离实例恢复开放', disable.status === 200 && disable.body?.mode === 'disabled', JSON.stringify(disable.body))
    await anonContext.close()

    check('A13', '进阶浏览器流程无 page error / console error / 5xx', pageErrors.length === 0 && consoleErrors.length === 0 && badResponses.length === 0, JSON.stringify({ pageErrors, consoleErrors: consoleErrors.slice(0, 5), badResponses }))
  } catch (error) {
    check('RUN', '进阶浏览器验收脚本执行完成', false, error instanceof Error ? error.stack ?? error.message : String(error))
    try { await shot('98-advanced-failure') } catch {}
  } finally {
    await browser.close()
  }

  console.log(`\n========== 进阶浏览器验收：${results.length - failed}/${results.length} 通过，${failed} 失败 ==========`)
  if (failed) {
    for (const item of results.filter((r) => !r.ok)) console.log(` - [${item.id}] ${item.name} ${item.detail}`)
    process.exitCode = 1
  }
}

main().catch((error) => {
  console.error(error)
  process.exitCode = 1
})
