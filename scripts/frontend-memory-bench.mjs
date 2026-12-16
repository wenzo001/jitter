#!/usr/bin/env node
/**
 * Jitter 前端内存基准（本机手工运行，不进入 CI）。
 *
 * 复现 2026-12-16 的 693 MB 场景：选中日志最多的任务、关闭合并、筛选「只看成功」，
 * 一次把 3000+ 条执行记录挂到列表里；记录 Chrome 扩展（JS heap / DOM / listeners /
 * renderer private）和页面内 DOM 数量。
 *
 * 依赖：
 *   - Chrome / Chromium（CHROME_PATH；不传则用 Playwright 自带浏览器）
 *   - playwright-core（PLAYWRIGHT_CORE_PATH 指向已安装目录，或正常 require 能解析到）
 *   - Windows 上额外用 PowerShell 读取进程私有内存；其它系统只记录 JS heap / DOM。
 *
 * 用法（先在隔离实例上启动，不要指向生产 3000）：
 *   PLAYWRIGHT_CORE_PATH="<...>/playwright-core" CHROME_PATH="<...>/chrome.exe" \
 *   node scripts/frontend-memory-bench.mjs \
 *     --url=http://127.0.0.1:3113 --task="公司DeepSeek额度" --label=baseline \
 *     --out=docs/benchmarks/2026-12-16-frontend-memory/baseline-scenarios.json
 */
import { createRequire } from 'node:module'
import { execFileSync } from 'node:child_process'
import fs from 'node:fs'
import path from 'node:path'

const args = Object.fromEntries(
  process.argv.slice(2).map((arg) => {
    const match = arg.match(/^--([^=]+)=(.*)$/)
    return match ? [match[1], match[2]] : [arg.replace(/^--/, ''), true]
  }),
)
const TARGET_URL = args.url || 'http://127.0.0.1:3113'
const TASK = args.task || ''
const LABEL = args.label || 'run'
const OUT = args.out || 'frontend-memory-bench.json'
const DETAILS = Number(args.details || 20)
const require = createRequire(import.meta.url)

const targetUrl = new URL(TARGET_URL)
const isLoopback = ['127.0.0.1', 'localhost', '::1'].includes(targetUrl.hostname)
if (!isLoopback && !args['allow-remote']) {
  throw new Error('拒绝连接非本机地址：基准脚本只应跑在隔离实例上（确需远程请显式加 --allow-remote）')
}
if (targetUrl.port === '3000' && !args['allow-production']) {
  throw new Error('拒绝默认连接 3000 端口（生产实例）；请使用隔离实例，确需测量生产请显式加 --allow-production')
}

function gitMeta() {
  try {
    return {
      commit: execFileSync('git', ['rev-parse', '--short', 'HEAD'], { encoding: 'utf8' }).trim(),
      dirty: Boolean(execFileSync('git', ['status', '--porcelain'], { encoding: 'utf8' }).trim()),
    }
  } catch {
    return null
  }
}

function loadChromium() {
  const candidates = []
  if (process.env.PLAYWRIGHT_CORE_PATH) candidates.push(process.env.PLAYWRIGHT_CORE_PATH)
  candidates.push('playwright-core', 'playwright', '@playwright/test')
  for (const candidate of candidates) {
    try {
      return require(candidate).chromium
    } catch {
      /* try next */
    }
  }
  throw new Error('找不到 playwright-core：请设置 PLAYWRIGHT_CORE_PATH')
}

const chromium = loadChromium()
const scopes = [
  'JSHeapUsedSize',
  'JSHeapTotalSize',
  'Nodes',
  'Documents',
  'JSEventListeners',
  'LayoutCount',
  'RecalcStyleCount',
]

function osMemory(pids) {
  if (process.platform !== 'win32' || pids.length === 0) return []
  const script = `Get-Process -Id ${pids.join(',')} -ErrorAction SilentlyContinue | ForEach-Object { [pscustomobject]@{ Id=$_.Id; WS=[int64]$_.WorkingSet64; Private=[int64]$_.PrivateMemorySize64 } } | ConvertTo-Json -Compress`
  const raw = execFileSync('powershell.exe', ['-NoProfile', '-Command', script], {
    encoding: 'utf8',
  }).trim()
  let parsed
  try {
    parsed = raw ? JSON.parse(raw) : []
  } catch {
    return []
  }
  return Array.isArray(parsed) ? parsed : [parsed]
}

function mb(bytes) {
  return +(bytes / 1048576).toFixed(2)
}

const bench = {
  meta: {
    label: LABEL,
    url: TARGET_URL,
    task: TASK,
    detailsToOpen: DETAILS,
    viewport: { width: 1440, height: 900 },
    startedAt: new Date().toISOString(),
    node: process.version,
    platform: process.platform,
    git: gitMeta(),
    blockedRequests: [],
  },
  snapshots: [],
}

async function measureBlankFloor() {
  const blankBrowser = await chromium.launch({
    headless: true,
    executablePath: process.env.CHROME_PATH || undefined,
    args: ['--enable-precise-memory-info'],
  })
  try {
    const blankContext = await blankBrowser.newContext({ viewport: { width: 1440, height: 900 } })
    const blankPage = await blankContext.newPage()
    await blankPage.goto('about:blank')
    const blankSession = await blankContext.newCDPSession(blankPage)
    const blankBrowserSession = await blankBrowser.newBrowserCDPSession()
    await blankSession.send('HeapProfiler.enable')
    await blankSession.send('HeapProfiler.collectGarbage')
    await blankPage.waitForTimeout(200)
    const [heap, dom, processInfo] = await Promise.all([
      blankSession.send('Runtime.getHeapUsage'),
      blankSession.send('Memory.getDOMCounters'),
      blankBrowserSession.send('SystemInfo.getProcessInfo'),
    ])
    const memory = osMemory(processInfo.processInfo.map((process) => process.id))
    const byType = {}
    for (const process of processInfo.processInfo) {
      const found = memory.find((item) => item.Id === process.id)
      if (!found) continue
      byType[process.type] ??= { wsBytes: 0, privateBytes: 0 }
      byType[process.type].wsBytes += found.WS
      byType[process.type].privateBytes += found.Private
    }
    return {
      label: 'blank-about',
      heapMB: mb(heap.usedSize),
      dom,
      processes: Object.fromEntries(
        Object.entries(byType).map(([type, info]) => [
          type,
          { wsMB: mb(info.wsBytes), privateMB: mb(info.privateBytes) },
        ]),
      ),
    }
  } finally {
    await blankBrowser.close()
  }
}

bench.floor = { blank: await measureBlankFloor() }

const browser = await chromium.launch({
  headless: true,
  executablePath: process.env.CHROME_PATH || undefined,
  args: ['--enable-precise-memory-info'],
})
const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 } })
// 固定基准状态：中文界面、关闭合并、默认查询；筛选按钮由脚本点击。
await ctx.addInitScript(() => {
  try {
    localStorage.setItem('jitter-locale', 'zh-CN')
    localStorage.setItem('jitter.mergeLogs', 'false')
  } catch {
    /* ignore */
  }
})
const page = await ctx.newPage()
page.setDefaultTimeout(60000)
const session = await ctx.newCDPSession(page)
const browserSession = await browser.newBrowserCDPSession()
await session.send('Performance.enable')
await session.send('HeapProfiler.enable')
const errors = []
const blockedRequests = []
const safeNonGetPaths = new Set(['/api/schedule/preview'])
await page.route('**/api/**', (route) => {
  const pathname = new URL(route.request().url()).pathname
  if (route.request().method() === 'GET' || safeNonGetPaths.has(pathname)) return route.continue()
  blockedRequests.push(`${route.request().method()} ${pathname}`)
  return route.abort()
})
page.on('pageerror', (error) => errors.push(`pageerror: ${error.message}`))
page.on('console', (message) => {
  if (message.type() === 'error' && !/Failed to load resource/.test(message.text())) {
    errors.push(`console: ${message.text()}`)
  }
})
bench.meta.browserVersion = await browser.version()
bench.meta.blockedRequests = blockedRequests

async function snapshot(label) {
  for (let i = 0; i < 2; i++) await session.send('HeapProfiler.collectGarbage')
  await page.waitForTimeout(300)
  const [metrics, heap, dom, processInfo] = await Promise.all([
    session.send('Performance.getMetrics'),
    session.send('Runtime.getHeapUsage'),
    session.send('Memory.getDOMCounters'),
    browserSession.send('SystemInfo.getProcessInfo'),
  ])
  const pids = processInfo.processInfo.map((process) => process.id)
  const memory = osMemory(pids)
  const byType = {}
  for (const process of processInfo.processInfo) {
    const found = memory.find((item) => item.Id === process.id)
    if (!found) continue
    byType[process.type] ??= { wsBytes: 0, privateBytes: 0, pids: [] }
    byType[process.type].wsBytes += found.WS
    byType[process.type].privateBytes += found.Private
    byType[process.type].pids.push(process.id)
  }
  const pageInfo = await page.evaluate(() => {
    const list = document.querySelector('.log-list')
    return {
      logItems: document.querySelectorAll('.log-item').length,
      logRows: document.querySelectorAll('.log-row').length,
      logDetailButtons: document.querySelectorAll('.log-detail-btn').length,
      allElements: document.querySelectorAll('*').length,
      logList: list
        ? {
            scrollHeight: list.scrollHeight,
            clientHeight: list.clientHeight,
            scrollTop: list.scrollTop,
            virtual: list.classList.contains('is-virtual'),
          }
        : null,
      outcome:
        document.querySelector('.logs-filter .ant-segmented-item-selected')?.textContent?.trim() ?? null,
      mergeOn:
        document
          .querySelector('.logs-merge-toggle .ant-switch')
          ?.classList.contains('ant-switch-checked') ?? null,
      emptyText: document.querySelector('.empty')?.textContent?.trim() ?? null,
      drawerOpen: Boolean(document.querySelector('.ant-drawer-open')),
    }
  })
  const metric = Object.fromEntries(
    metrics.metrics.filter((item) => scopes.includes(item.name)).map((item) => [item.name, item.value]),
  )
  const record = {
    label,
    at: new Date().toISOString(),
    heapMB: mb(heap.usedSize),
    heapTotalMB: mb(heap.totalSize),
    embedderHeapMB: mb(heap.embedderHeapUsedSize),
    metric,
    dom,
    pageInfo,
    processes: Object.fromEntries(
      Object.entries(byType).map(([type, info]) => [
        type,
        {
          wsMB: mb(info.wsBytes),
          privateMB: mb(info.privateBytes),
          pids: info.pids,
        },
      ]),
    ),
    errors: [...errors],
  }
  bench.snapshots.push(record)
  console.log(`\n### ${label}`)
  console.log(
    JSON.stringify(
      {
        heapMB: record.heapMB,
        nodes: dom.nodes,
        listeners: dom.jsEventListeners,
        logItems: pageInfo.logItems,
        logList: pageInfo.logList,
        renderer: record.processes.renderer ?? null,
        errors: record.errors,
      },
      null,
      1,
    ),
  )
  return record
}

async function openDetails(count) {
  let opened = 0
  for (let index = 0; index < count; index++) {
    const button = page.locator('.log-detail-btn').nth(index)
    if ((await button.count()) === 0) break
    await button.click()
    await page.waitForTimeout(650)
    const drawer = page.locator('.ant-drawer-open')
    if ((await drawer.count()) === 0) continue
    await drawer.locator('.ant-drawer-close').click()
    await page.waitForTimeout(200)
    opened++
  }
  return opened
}

try {
  await page.goto(TARGET_URL, { waitUntil: 'networkidle' })
  await page.waitForTimeout(3500)
  await snapshot('01-fresh')
  if (TASK) {
    await page.locator('.task-card .task-name').filter({ hasText: TASK }).first().click()
    await page.waitForTimeout(1800)
  }
  await snapshot('02-task-selected')
  const opened = await openDetails(DETAILS)
  console.log(`opened ${opened} log details`)
  await snapshot('03-after-20-details')
  const beforeHeight = await page.evaluate(
    () => document.querySelector('.log-list')?.scrollHeight ?? 0,
  )
  await page.locator('.logs-filters .ant-segmented-item').filter({ hasText: '只看成功' }).click()
  await page
    .waitForFunction(
      (previous) => {
        const list = document.querySelector('.log-list')
        const empty = document.querySelector('.empty')
        const height = list?.scrollHeight ?? 0
        return Boolean(empty) || height > Math.max(previous + 1000, 50000)
      },
      beforeHeight,
      { timeout: 45000 },
    )
    .catch((error) => errors.push(`wait-filtered: ${error.message}`))
  await page.waitForTimeout(2500)
  await snapshot('04-after-success-filter')
  await page.evaluate(() => {
    const list = document.querySelector('.log-list')
    if (list) {
      list.scrollTop = list.scrollHeight
      list.dispatchEvent(new Event('scroll'))
    }
  })
  await page.waitForTimeout(900)
  await snapshot('05-filtered-bottom')
  await page.locator('.logs-filters .ant-segmented-item').filter({ hasText: '全部' }).click()
  await page
    .waitForFunction(
      () => {
        const list = document.querySelector('.log-list')
        return Boolean(document.querySelector('.empty')) || (list?.scrollHeight ?? 0) < 10000
      },
      null,
      { timeout: 30000 },
    )
    .catch((error) => errors.push(`wait-reset: ${error.message}`))
  await page.waitForTimeout(1200)
  await snapshot('06-reset-to-all')
  // 复现截图里的「启动后就占大内存」：筛选口径与合并开关都会持久化到
  // localStorage；重新加载页面时，默认任务如果恰好有几千条成功记录，
  // 旧版会立刻把 3000+ 行全部挂出来。
  await page.evaluate(() => localStorage.setItem('jitter.logsOutcome', 'success'))
  await page.reload({ waitUntil: 'networkidle' })
  await page
    .waitForFunction(
      () => {
        const list = document.querySelector('.log-list')
        return Boolean(document.querySelector('.empty')) || (list?.scrollHeight ?? 0) > 50000
      },
      null,
      { timeout: 45000 },
    )
    .catch((error) => errors.push(`wait-persisted: ${error.message}`))
  await page.waitForTimeout(2500)
  await snapshot('07-persisted-filter-reload')
} finally {
  bench.meta.finishedAt = new Date().toISOString()
  bench.meta.blockedRequests = blockedRequests
  fs.mkdirSync(path.dirname(path.resolve(OUT)), { recursive: true })
  fs.writeFileSync(OUT, `${JSON.stringify(bench, null, 2)}\n`)
  console.log(`\nwritten ${OUT}`)
  await browser.close()
}
