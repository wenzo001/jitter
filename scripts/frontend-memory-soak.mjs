#!/usr/bin/env node
/**
 * Jitter 前端内存长稳测试（本机手工运行，不进入 CI）。
 *
 * 流程：打开页面 → 选日志最多的任务 → 关闭合并 → 筛选「只看成功」加载大列表 →
 * 重置回默认 50 条 → 每分钟采样一次 heap / DOM / listeners / renderer private，
 * 每 10 分钟做一轮互动（切可见性、开/关设置、开/关日志详情）。
 *
 * 60 分钟长稳用于证明：筛选大列表、反复轮询与互动之后，GC 后的 heap 没有持续增长，
 * 也没有 detached DOM / listener 累积。
 *
 * 加 --keep-filtered=true 时，高负载列表会一直保留在页面上（不再重置回 50 条），
 * 用于额外验证虚拟列表本身的长稳（ResizeObserver / 行高缓存 / 滚动生命周期）。
 *
 * 依赖与用法同 frontend-memory-bench.mjs；务必指向隔离实例。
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
const LABEL = args.label || 'soak'
const MINUTES = Number(args.minutes || 60)
const INTERVAL_MS = Number(args.interval || 60) * 1000
const OUT = args.out || 'frontend-memory-soak.jsonl'
const KEEP_FILTERED = args['keep-filtered'] === true || args['keep-filtered'] === 'true'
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

fs.mkdirSync(path.dirname(path.resolve(OUT)), { recursive: true })
fs.writeFileSync(OUT, '')

const browser = await chromium.launch({
  headless: true,
  executablePath: process.env.CHROME_PATH || undefined,
  args: ['--enable-precise-memory-info'],
})
const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 } })
await ctx.addInitScript(() => {
  try {
    localStorage.setItem('jitter-locale', 'zh-CN')
    localStorage.setItem('jitter.mergeLogs', 'false')
    localStorage.setItem('jitter.logsOutcome', 'all')
  } catch {
    /* ignore */
  }
})
const page = await ctx.newPage()
page.setDefaultTimeout(60000)
const helper = await ctx.newPage()
await helper.goto('about:blank')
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
const start = Date.now()
const browserVersion = await browser.version()
fs.appendFileSync(
  OUT,
  `${JSON.stringify({ label: 'meta', at: new Date().toISOString(), url: TARGET_URL, task: TASK, minutes: MINUTES, intervalSeconds: INTERVAL_MS / 1000, keepFiltered: KEEP_FILTERED, browserVersion, git: gitMeta(), viewport: { width: 1440, height: 900 } })}\n`,
)

async function sample(label, extra = {}) {
  for (let i = 0; i < 2; i++) await session.send('HeapProfiler.collectGarbage')
  await page.waitForTimeout(300)
  const [heap, dom, processInfo] = await Promise.all([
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
    byType[process.type] ??= { wsBytes: 0, privateBytes: 0 }
    byType[process.type].wsBytes += found.WS
    byType[process.type].privateBytes += found.Private
  }
  const info = await page.evaluate(() => {
    const list = document.querySelector('.log-list')
    return {
      visibility: document.visibilityState,
      logItems: document.querySelectorAll('.log-item').length,
      allElements: document.querySelectorAll('*').length,
      logList: list
        ? { scrollHeight: list.scrollHeight, clientHeight: list.clientHeight, scrollTop: list.scrollTop }
        : null,
      outcome:
        document.querySelector('.logs-filter .ant-segmented-item-selected')?.textContent?.trim() ?? null,
      mergeOn:
        document
          .querySelector('.logs-merge-toggle .ant-switch')
          ?.classList.contains('ant-switch-checked') ?? null,
      drawerOpen: Boolean(document.querySelector('.ant-drawer-open')),
    }
  })
  const record = {
    label,
    at: new Date().toISOString(),
    elapsedMin: +((Date.now() - start) / 60000).toFixed(2),
    heapMB: mb(heap.usedSize),
    dom,
    info,
    processes: Object.fromEntries(
      Object.entries(byType).map(([type, value]) => [
        type,
        { wsMB: mb(value.wsBytes), privateMB: mb(value.privateBytes) },
      ]),
    ),
    errors: errors.slice(-5),
    ...extra,
  }
  fs.appendFileSync(OUT, `${JSON.stringify(record)}\n`)
  console.log(
    JSON.stringify({
      at: record.at,
      elapsedMin: record.elapsedMin,
      label,
      heapMB: record.heapMB,
      nodes: dom.nodes,
      listeners: dom.jsEventListeners,
      logItems: info.logItems,
      visibility: info.visibility,
      renderer: record.processes.renderer ?? null,
      ...extra,
    }),
  )
  return record
}

try {
  await page.goto(TARGET_URL, { waitUntil: 'networkidle' })
  await page.waitForTimeout(3000)
  if (TASK) {
    await page.locator('.task-card .task-name').filter({ hasText: TASK }).first().click()
    await page.waitForTimeout(1500)
  }
  await page.locator('.logs-filters .ant-segmented-item').filter({ hasText: '只看成功' }).click()
  await page
    .waitForFunction(
      () => {
        const list = document.querySelector('.log-list')
        return Boolean(document.querySelector('.empty')) || (list?.scrollHeight ?? 0) > 50000
      },
      null,
      { timeout: 90000 },
    )
    .catch((error) => errors.push(`wait-filtered: ${error.message}`))
  await page.waitForTimeout(1000)
  await sample('start-after-heavy-filter')
  if (KEEP_FILTERED) {
    await sample('start-heavy-kept')
  } else {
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
    await page.waitForTimeout(1500)
    await sample('start-after-reset')
  }

  for (let tick = 1; tick <= MINUTES; tick++) {
    await page.waitForTimeout(INTERVAL_MS)
    if (tick % 10 === 0) {
      try {
        await helper.bringToFront()
        await page.waitForTimeout(4000)
        await page.bringToFront()
        await page.waitForTimeout(1500)
        await page.getByRole('button', { name: /更\s*多/ }).first().click()
        await page.waitForTimeout(250)
        await page.getByRole('menuitem', { name: '设置', exact: true }).click()
        await page.waitForTimeout(700)
        await page.keyboard.press('Escape')
        await page.waitForTimeout(500)
        if (KEEP_FILTERED) {
          await page.evaluate(() => {
            const list = document.querySelector('.log-list')
            if (list) {
              list.scrollTop = list.scrollHeight
              list.dispatchEvent(new Event('scroll'))
            }
          })
          await page.waitForTimeout(900)
          await page.evaluate(() => {
            const list = document.querySelector('.log-list')
            if (list) {
              list.scrollTop = 0
              list.dispatchEvent(new Event('scroll'))
            }
          })
          await page.waitForTimeout(600)
        }
        const detailButton = page.locator('.log-detail-btn:visible').first()
        if ((await detailButton.count()) > 0) {
          await detailButton.click()
          await page.waitForTimeout(800)
          await page.locator('.ant-drawer-open .ant-drawer-close').click()
          await page.waitForTimeout(450)
        }
      } catch (error) {
        errors.push(`interaction: ${error.message}`)
      }
      await sample('soak-with-interaction', { tick })
    } else {
      await sample('soak', { tick })
    }
  }
  await sample('final')
} finally {
  fs.appendFileSync(
    OUT,
    `${JSON.stringify({ label: 'meta-end', at: new Date().toISOString(), browserVersion, keepFiltered: KEEP_FILTERED, git: gitMeta(), blockedRequests, errors: errors.slice(-20) })}\n`,
  )
  await browser.close()
}
