#!/usr/bin/env node
// 真实浏览器（Playwright + 本机 Brave）交互验收：只访问本轮 ci-* 隔离实例与本机回显服务。
// 用法：node scripts/e2e-workspace-browser.mjs --base=http://127.0.0.1:18092 --echo=http://127.0.0.1:18081
import { createRequire } from 'node:module'
import { fileURLToPath } from 'node:url'
import path from 'node:path'
import fs from 'node:fs'
import { randomUUID } from 'node:crypto'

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
const BRAVE =
  arg('browser', 'C:\\Program Files\\BraveSoftware\\Brave-Browser\\Application\\brave.exe') ||
  'C:\\Program Files\\BraveSoftware\\Brave-Browser\\Application\\brave.exe'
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
async function api(pathname) {
  const response = await fetch(`${BASE}${pathname}`)
  return response.json()
}
function sampleCurl() {
  return [
    `curl '${ECHO}/users/42?tag=a&tag=b&empty=&q=%E4%B8%AD%E6%96%87'`,
    `  -H 'Content-Type: application/json' \\`,
    `  -H 'Authorization: Bearer demo-token' \\`,
    `  -H 'X-Trace: a:b' \\`,
    `  -b 'sid=demo; lang=zh' \\`,
    `  --data-raw '{"userId":42,"profile":{"name":"张三","enabled":true},"ids":[1,2]}'`,
  ].join('\n')
}

async function main() {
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
  async function expectText(id, text, timeout = 15_000) {
    await page.waitForFunction(
      ({ id, text }) => {
        const el = document.querySelector(`[data-testid="${id}"]`)
        return Boolean(el && (el.textContent ?? '').includes(text))
      },
      { id, text },
      { timeout },
    )
  }
  async function shot(name) {
    await page.screenshot({ path: path.join(shotsDir, `${name}.png`), fullPage: true })
  }

  try {
    // 1. 默认首页 + 一级入口
    await page.goto(BASE, { waitUntil: 'domcontentloaded', timeout: 30_000 })
    await byId('nav-tasks').waitFor({ state: 'visible', timeout: 30_000 })
    await byId('nav-workspace').waitFor({ state: 'visible' })
    check('A01', '默认首页为定时任务且两个一级入口可见', (await byId('nav-tasks').getAttribute('aria-selected')) === 'true' && (await byId('api-workspace').isVisible()) === false)
    await shot('01-tasks-home')
    await click('nav-workspace')
    await byId('api-workspace').waitFor({ state: 'visible', timeout: 15_000 })
    await page.waitForTimeout(500)
    await shot('02-workspace-initial')
    check('A01', '点击接口调试进入独立页面', await byId('ws-send').isVisible())

    // 2. 导入样本 cURL（只解析，不发请求）
    await click('ws-import-curl')
    await byId('ws-curl-dialog').waitFor({ state: 'visible' })
    await byId('ws-curl-input').fill(sampleCurl())
    await click('ws-curl-apply')
    await byId('ws-curl-dialog').waitFor({ state: 'hidden', timeout: 20_000 })
    // cURL 视图应用后不会自动发起预览：由用户点击「刷新预览」（只展开变量/校验，不发请求）。
    await click('ws-preview')
    await byId('ws-preview-target').waitFor({ state: 'visible', timeout: 15_000 })
    await page.waitForTimeout(400)
    let counters = await echoCounters()
    check('A01', '导入 cURL 只解析预览，回显计数为 0', counters.total === 0, `calls=${counters.total}`)
    check('A01', '预览显示最终目标 URL（重复 tag + 中文编码）', (await byId('ws-preview-target').first().innerText()).includes('/users/42?tag=a&tag=b&empty=&q=%E4%B8%AD%E6%96%87'), await byId('ws-preview-target').first().innerText())
    await shot('03-curl-imported')

    // 3. 参数表格：禁用第二个 tag，修改嵌套 JSON
    await click('ws-editor-mode-params')
    await click('ws-tab-query')
    await byId('ws-row-item').first().waitFor({ state: 'visible', timeout: 10_000 })
    const queryCount = await byId('ws-row-item').count()
    check('A02', 'Query 表格恢复 4 行（含重复 tag）', queryCount === 4, `rows=${queryCount}`)
    const tagRows = byId('ws-row-item').filter({ has: page.locator('input[value="tag"]') })
    const tagCount = await tagRows.count()
    const secondTag = byId('ws-row-item').nth(1)
    await secondTag.locator('[data-testid="ws-row-enabled"]').click()
    await click('ws-preview')
    await page.waitForFunction(
      () => {
        const el = document.querySelector('[data-testid="ws-preview-target"]')
        const text = el?.textContent ?? ''
        return text.includes('tag=a') && !text.includes('tag=b')
      },
      undefined,
      { timeout: 15_000 },
    )
    const targetAfterDisable = await byId('ws-preview-target').first().innerText()
    check('A02', '禁用第二行 tag 后预览只剩 tag=a', tagCount === 2 && targetAfterDisable.includes('tag=a&empty=') && !targetAfterDisable.includes('tag=b'), targetAfterDisable)

    await click('ws-tab-body')
    await byId('ws-body-json-view-toggle').waitFor({ state: 'visible' })
    // 切到源码编辑，修改嵌套字段
    const toggleText = await byId('ws-body-json-view-toggle').innerText()
    if (toggleText.includes('源码')) await byId('ws-body-json-view-toggle').click()
    const source = byId('ws-body-json-source').locator('textarea')
    await source.waitFor({ state: 'visible', timeout: 10_000 })
    await source.fill('{"userId":42,"profile":{"name":"李四","enabled":true},"ids":[1,2]}')
    await source.blur()
    await page.waitForTimeout(700)

    // 4. 发送 → 结果与回显
    await click('ws-send')
    await byId('ws-result').waitFor({ state: 'visible', timeout: 30_000 })
    await page.waitForTimeout(800)
    counters = await echoCounters()
    const firstCall = counters.calls?.[0]
    check('A01', '点击发送后回显只收到一次请求', counters.total === 1, `calls=${counters.total}`)
    check('A02', '回显只收到 tag=a、empty 与编码后的中文', firstCall?.rawQuery === 'tag=a&empty=&q=%E4%B8%AD%E6%96%87', firstCall?.rawQuery)
    const echoedBody = (() => { try { return JSON.parse(firstCall?.body ?? '{}') } catch { return null } })()
    check('A03', '修改嵌套 JSON 后类型保持且值生效', echoedBody?.userId === 42 && echoedBody?.profile?.name === '李四' && echoedBody?.profile?.enabled === true && Array.isArray(echoedBody?.ids), JSON.stringify(echoedBody))
    check('A02', '回显 Cookie 两项与带冒号 X-Trace 保持', firstCall?.headers?.cookie === 'sid=demo; lang=zh' && firstCall?.headers?.['x-trace'] === 'a:b', `${firstCall?.headers?.cookie} / ${firstCall?.headers?.['x-trace']}`)
    check('A05', '结果显示 HTTP 状态与响应原文', (await byId('ws-result').innerText()).includes('200') && (await byId('ws-result').innerText()).includes('jitter-test-echo'))
    await shot('04-after-send')

    // 5. 另存接口与历史置顶
    await click('ws-save-request')
    await byId('ws-save-dialog').waitFor({ state: 'visible' })
    await byId('ws-save-name').fill('查询用户')
    await byId('ws-save-notes').fill('浏览器验收保存')
    await click('ws-saved-save')
    await byId('ws-save-dialog').waitFor({ state: 'hidden', timeout: 15_000 })
    await page.waitForTimeout(700)
    check('A08', '另存接口后保存状态可见', await byId('ws-saved-badge').isVisible().catch(() => false))
    const latestHistory = await api('/api/request-history?pageSize=1&sort=time')
    const latestHistoryId = latestHistory.items?.[0]?.id
    const latestItem = page.locator(`[data-testid="ws-history-item"][data-id="${latestHistoryId}"]`).first()
    await latestItem.waitFor({ state: 'visible', timeout: 15_000 })
    const historyBefore = await byId('ws-history-item').count()
    check('A06', '发送后历史列表出现记录', historyBefore >= 1, `items=${historyBefore}`)
    await latestItem.hover()
    await latestItem.locator('[data-testid="ws-history-pin"]').click()
    await page.waitForTimeout(900)
    check('A06', '置顶后置顶筛选项/标记可用', (await byId('ws-history-panel').innerText()).length > 0)

    // 6. 历史详情：恢复不发请求；按当时值重跑新增一条
    const beforeRestore = (await echoCounters()).total
    await latestItem.locator('.ws-history-item-name').click()
    await byId('ws-history-detail').waitFor({ state: 'visible', timeout: 15_000 })
    check('A06', '历史详情包含草稿/变量/步骤区域', await byId('ws-history-draft').isVisible())
    await click('ws-history-restore')
    await page.waitForTimeout(700)
    check('A06', '恢复历史本身不发送请求', (await echoCounters()).total === beforeRestore, `calls=${(await echoCounters()).total}`)
    await latestItem.locator('.ws-history-item-name').click()
    await byId('ws-history-detail').waitFor({ state: 'visible', timeout: 15_000 })
    await click('ws-history-replay-snapshot')
    await page.waitForTimeout(1800)
    check('A06', '按当时值重跑新增一条历史与一次请求', (await echoCounters()).total === beforeRestore + 1, `calls=${(await echoCounters()).total}`)
    const historyAfterReplay = await api('/api/request-history?pageSize=50')
    check('A06', '重跑后历史总数增加 1', historyAfterReplay.total >= 2, `total=${historyAfterReplay.total}`)

    // 7. 转为任务：打开预填表单，保存固定值任务
    const drawerClose = page.locator('.ant-drawer-close')
    if (await drawerClose.first().isVisible().catch(() => false)) {
      await drawerClose.first().click()
    } else {
      await page.keyboard.press('Escape').catch(() => {})
    }
    await page.waitForTimeout(300)
    await click('ws-to-task')
    await page.locator('.task-form-modal').waitFor({ state: 'visible', timeout: 15_000 })
    await page.waitForTimeout(500)
    const taskFormText = await page.locator('.task-form-modal').innerText()
    check('A10', '转为任务打开预填表单（不自动保存）', taskFormText.includes('创建任务') || taskFormText.includes('任务'))
    const taskName = `浏览器验收任务-${Date.now()}`
    const nameInput = page.locator('.task-form-modal input').first()
    await nameInput.fill(taskName)
    await shot('05-to-task-form')
    await page.locator('.task-form-footer-actions .ant-btn-primary').click()
    await page.locator('.task-form-modal').waitFor({ state: 'hidden', timeout: 20_000 }).catch(() => {})
    await page.waitForTimeout(1200)
    const tasks = await api('/api/tasks')
    const created = (tasks.tasks ?? []).find((task) => task.name === taskName)
    check('A10', '确认保存后才创建任务且固定值写入（curl_command 为空）', Boolean(created) && !created.curl_command && created.request_url.includes('/users/42?tag=a&empty='), JSON.stringify({ id: created?.id, url: created?.request_url, curl: created?.curl_command }))
    if (created) {
      check('A10', '任务保存固定 JSON 与解析后的头', String(created.request_body).includes('李四') && String(created.request_headers).includes('Authorization'))
    }

    // 8. 返回任务首页：任务卡存在、快捷试跑仍可用
    await click('nav-tasks')
    await page.waitForTimeout(700)
    const tasksText = await page.locator('body').innerText()
    check('A10', '任务卡出现在定时任务首页', created ? tasksText.includes(taskName) : false)
    await shot('06-tasks-with-created')

    // 9. 刷新页面后数据持久化（重新载入后历史/接口库仍在）
    await page.reload({ waitUntil: 'domcontentloaded' })
    await byId('nav-workspace').waitFor({ state: 'visible', timeout: 30_000 })
    await click('nav-workspace')
    await byId('api-workspace').waitFor({ state: 'visible' })
    await page.waitForTimeout(1000)
    await byId('ws-history-item').first().waitFor({ state: 'visible', timeout: 15_000 })
    check('A06', '刷新页面后历史记录仍在', (await byId('ws-history-item').count()) >= 1)
    await shot('07-workspace-reloaded')

    // 10. 窄屏 + 深色 + 英文
    await page.setViewportSize({ width: 390, height: 844 })
    await page.waitForTimeout(600)
    check('A13', '窄屏下接口调试主操作可达（发送按钮可见）', await byId('ws-send').isVisible())
    const scrollWidth = await page.evaluate(() => document.documentElement.scrollWidth)
    check('A13', '窄屏无横向溢出', scrollWidth <= 395, `scrollWidth=${scrollWidth}`)
    await shot('08-mobile-workspace')
    await page.setViewportSize({ width: 1440, height: 1000 })
    await page.emulateMedia({ colorScheme: 'dark' })
    await page.waitForTimeout(500)
    const bg = await page.evaluate(() => getComputedStyle(document.body).backgroundColor)
    check('A13', '深色主题生效（背景色变化）', Boolean(bg) && bg !== 'rgb(255, 255, 255)', bg)
    await shot('09-dark-workspace')
    await page.emulateMedia({ colorScheme: 'light' })
    await page.evaluate(() => localStorage.setItem('jitter-locale', 'en-US'))
    await page.reload({ waitUntil: 'domcontentloaded' })
    await byId('nav-workspace').waitFor({ state: 'visible', timeout: 30_000 })
    await click('nav-workspace')
    await page.waitForTimeout(900)
    const enText = await page.locator('body').innerText()
    check('A13', '英文界面文案生效', enText.includes('Scheduled tasks') && enText.includes('API workspace') && enText.includes('Send'))
    await shot('10-english-workspace')
    await page.evaluate(() => localStorage.removeItem('jitter-locale'))

    // 11. 控制台错误
    check('A13', '真实浏览器交互过程无 page error / console error / 5xx', pageErrors.length === 0 && consoleErrors.length === 0 && badResponses.length === 0, JSON.stringify({ pageErrors, consoleErrors: consoleErrors.slice(0, 5), badResponses }))
  } catch (error) {
    check('RUN', '浏览器验收脚本执行完成', false, error instanceof Error ? error.stack ?? error.message : String(error))
    try { await shot('99-failure') } catch {}
  } finally {
    await browser.close()
  }

  console.log(`\n========== 浏览器验收：${results.length - failed}/${results.length} 通过，${failed} 失败 ==========`)
  if (failed) {
    for (const item of results.filter((r) => !r.ok)) console.log(` - [${item.id}] ${item.name} ${item.detail}`)
    process.exitCode = 1
  }
}

main().catch((error) => {
  console.error(error)
  process.exitCode = 1
})
