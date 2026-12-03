/**
 * runtime v2 前端桥接。
 *
 * 职责：
 * 1. 启动时从 `/api/runtime/identity` 拿当前实例身份（关键是 nonce）；
 * 2. 订阅 `/api/runtime/events`（SSE），收到 activate 事件时代表「有第二个实例
 *    或托盘想把这个已有实例的窗口带到前台」；收到 system 事件时刷新设置状态；
 * 3. 同 origin 可能开了多个标签：用 `BroadcastChannel(jitter-activate-${nonce})`
 *    做单标签选举——短窗口收集候选，字典序最小的随机 id 胜出，只有胜者
 *    `window.focus()` 并向 `/api/runtime/activate/ack` 回报；
 * 4. 后端收不到任何 ack 才会回退 OS opener 开新标签。
 *
 * 生命周期严格有界：stop() 关闭 EventSource 与 BroadcastChannel，
 * SSE 断连或页面卸载都不会泄漏监听器；选举状态按请求 id 有界清理。
 */

/** runtime v2 身份（v1 {port,pid} 缺 nonce，视为不可激活，返回 null）。 */
export interface RuntimeIdentity {
  schema: number
  instance: string
  port: number
  pid: number
  startTime: number
  nonce: string
  url: string
  dbPath?: string
  lockId?: string
}

export interface ActivateMessage {
  requestId: string
  nonce: string
}

export interface SystemMessage {
  type: 'system'
  scope: string
}

export interface Election {
  add(candidate: string): boolean
  candidates(): string[]
  done(): boolean
}

/** 最小化的 EventSource / BroadcastChannel 依赖面，方便测试注入。 */
export interface ActiveEventSource {
  onmessage: ((event: MessageEvent) => void) | null
  onerror: ((event: unknown) => void) | null
  close(): void
}

export interface ActiveChannel {
  onmessage: ((event: MessageEvent) => void) | null
  postMessage(data: unknown): void
  close(): void
}

export interface BridgeDeps {
  fetch: typeof fetch
  EventSourceCtor: new (url: string) => ActiveEventSource
  BroadcastChannelCtor: (name: string) => ActiveChannel
  focusWindow?: () => void
  now?: () => number
  /** 选举收集窗口（毫秒）。 */
  electionWindowMs?: number
  /** 测试可注入固定候选 id；默认随机。 */
  candidateSeed?: string
  /** 收到系统设置变化（如开机自启）时刷新页面状态。 */
  onSystemChange?: (message: SystemMessage) => void
}

export interface ActivationBridge {
  start(): Promise<void>
  stop(): void
}

const IDENTITY_URL = '/api/runtime/identity'
const EVENTS_URL = '/api/runtime/events'
const ACK_URL = '/api/runtime/activate/ack'
const DEFAULT_ELECTION_WINDOW_MS = 150
/** 选举状态上限：只保留最近 N 个 requestId，防泄漏。 */
const MAX_TRACKED_REQUESTS = 8

function asRecord(raw: unknown): Record<string, unknown> | null {
  return typeof raw === 'object' && raw !== null && !Array.isArray(raw)
    ? (raw as Record<string, unknown>)
    : null
}

/** 解析 runtime v2 身份；v1 或残缺身份返回 null（不可激活）。 */
export function parseRuntimeIdentity(raw: unknown): RuntimeIdentity | null {
  const record = asRecord(raw)
  if (!record) return null
  if (record.schema !== 2) return null
  const nonce = record.nonce
  if (typeof nonce !== 'string' || nonce.length === 0) return null
  const port = record.port
  if (typeof port !== 'number' || !Number.isInteger(port) || port <= 0 || port > 65535) {
    return null
  }
  return {
    schema: 2,
    instance: String(record.instance ?? ''),
    port,
    pid: Number(record.pid) || 0,
    startTime: Number(record.startTime) || 0,
    nonce,
    url: String(record.url ?? ''),
    dbPath: typeof record.dbPath === 'string' ? record.dbPath : undefined,
    lockId: typeof record.lockId === 'string' ? record.lockId : undefined,
  }
}

/** 解析 SSE activate 事件负载；类型不符或字段缺失返回 null。 */
export function parseActivateMessage(raw: unknown): ActivateMessage | null {
  const record = asRecord(raw)
  if (!record) return null
  if (record.type !== 'activate') return null
  const { requestId, nonce } = record
  if (typeof requestId !== 'string' || requestId.length === 0) return null
  if (typeof nonce !== 'string' || nonce.length === 0) return null
  return { requestId, nonce }
}

/** 解析 SSE 系统设置事件；只接受带 scope 的 system 消息。 */
export function parseSystemMessage(raw: unknown): SystemMessage | null {
  const record = asRecord(raw)
  if (!record || record.type !== 'system') return null
  const scope = record.scope
  if (typeof scope !== 'string' || scope.length === 0) return null
  return { type: 'system', scope }
}

/** 胜者 = 去重后字典序最小的候选 id。 */
export function winnerId(candidates: string[]): string | null {
  const unique = [...new Set(candidates)]
  if (unique.length === 0) return null
  return unique.reduce((best, id) => (id < best ? id : best))
}

/** 短窗口收集候选（纯函数，时钟注入）。 */
export function collectElection(options: {
  deadline: number
  now: () => number
}): Election {
  const candidates: string[] = []
  return {
    add(candidate: string): boolean {
      if (options.now() >= options.deadline) return false
      if (!candidates.includes(candidate)) candidates.push(candidate)
      return true
    },
    candidates(): string[] {
      return [...candidates]
    },
    done(): boolean {
      return options.now() >= options.deadline
    },
  }
}

function randomCandidate(): string {
  return Math.random().toString(36).slice(2, 10)
}

interface CandidateMessage {
  requestId: string
  candidate: string
}

function parseCandidateMessage(raw: unknown): CandidateMessage | null {
  const record = asRecord(raw)
  if (!record) return null
  const { requestId, candidate } = record
  if (typeof requestId !== 'string' || typeof candidate !== 'string') return null
  return { requestId, candidate }
}

/** 创建激活桥。start() 之后才订阅；stop() 释放全部资源且幂等。 */
export function createActivationBridge(deps: BridgeDeps): ActivationBridge {
  const now = deps.now ?? ((): number => Date.now())
  const windowMs = deps.electionWindowMs ?? DEFAULT_ELECTION_WINDOW_MS
  const focusWindow = deps.focusWindow ?? ((): void => window.focus())
  const candidateId = deps.candidateSeed ?? randomCandidate()

  let source: ActiveEventSource | null = null
  let channel: ActiveChannel | null = null
  let nonce: string | null = null
  let stopped = true
  let disposed = false
  const elections = new Map<string, Election>()
  /** 先到但还没有对应选举的候选，短暂缓冲（有界，防泄漏）。 */
  const seenCandidates = new Map<string, string[]>()
  const timers = new Set<ReturnType<typeof setTimeout>>()

  function pruneElections(): void {
    while (elections.size > MAX_TRACKED_REQUESTS) {
      const oldest = elections.keys().next().value
      if (oldest === undefined) break
      elections.delete(oldest)
    }
  }

  function finishElection(requestId: string): void {
    const election = elections.get(requestId)
    if (!election || stopped) return
    elections.delete(requestId)
    const winner = winnerId(election.candidates())
    if (winner !== candidateId || nonce === null) return
    focusWindow()
    deps
      .fetch(ACK_URL, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ requestId, nonce, candidate: candidateId }),
      })
      .catch(() => {
        /* ack 失败：后端超时回退 opener，属于正常降级路径 */
      })
  }

  function bufferCandidate(requestId: string, candidate: string): void {
    while (seenCandidates.size > MAX_TRACKED_REQUESTS) {
      const oldest = seenCandidates.keys().next().value
      if (oldest === undefined) break
      seenCandidates.delete(oldest)
    }
    const list = seenCandidates.get(requestId) ?? []
    if (!list.includes(candidate)) list.push(candidate)
    seenCandidates.set(requestId, list.slice(0, 16))
  }

  function runElection(requestId: string): void {
    if (stopped || nonce === null) return
    if (elections.has(requestId)) return
    const election = collectElection({ deadline: now() + windowMs, now })
    elections.set(requestId, election)
    pruneElections()
    election.add(candidateId)
    for (const buffered of seenCandidates.get(requestId) ?? []) election.add(buffered)
    seenCandidates.delete(requestId)
    channel?.postMessage({ requestId, candidate: candidateId })
    const timer = setTimeout(() => {
      timers.delete(timer)
      finishElection(requestId)
    }, windowMs)
    timers.add(timer)
  }

  function onChannelMessage(event: MessageEvent): void {
    const message = parseCandidateMessage(event.data)
    if (!message) return
    const election = elections.get(message.requestId)
    if (election) {
      election.add(message.candidate)
    } else {
      bufferCandidate(message.requestId, message.candidate)
    }
  }

  async function start(): Promise<void> {
    if (!disposed) {
      stopped = false
    }
    let identity: RuntimeIdentity | null = null
    try {
      const response = await deps.fetch(IDENTITY_URL, { headers: { Accept: 'application/json' } })
      if (!response.ok) return
      identity = parseRuntimeIdentity(await response.json())
    } catch {
      return
    }
    if (!identity) return
    if (disposed) return
    nonce = identity.nonce
    stopped = false

    channel = deps.BroadcastChannelCtor(`jitter-activate-${identity.nonce}`)
    channel.onmessage = onChannelMessage

    source = new deps.EventSourceCtor(EVENTS_URL)
    source.onmessage = (event: MessageEvent) => {
      let payload: unknown = event.data
      if (typeof payload === 'string') {
        try {
          payload = JSON.parse(payload)
        } catch {
          return
        }
      }
      const systemMessage = parseSystemMessage(payload)
      if (systemMessage) {
        deps.onSystemChange?.(systemMessage)
        return
      }
      const message = parseActivateMessage(payload)
      if (!message || message.nonce !== nonce) return
      runElection(message.requestId)
    }
    source.onerror = () => {
      /* EventSource 自带重连；页面 unload 时 stop() 统一关闭，不泄漏 */
    }
  }

  function stop(): void {
    stopped = true
    disposed = true
    for (const timer of timers) clearTimeout(timer)
    timers.clear()
    elections.clear()
    seenCandidates.clear()
    if (source) {
      source.onmessage = null
      source.onerror = null
      source.close()
      source = null
    }
    if (channel) {
      channel.onmessage = null
      channel.close()
      channel = null
    }
  }

  return { start, stop }
}

/**
 * 生产入口：用真实浏览器 API 启动桥接，并在页面卸载时释放资源。
 * 返回 stop 句柄，方便测试或热更新时手动关闭。
 */
export function registerRuntimeBridge(
  handlers: Pick<BridgeDeps, 'onSystemChange'> = {},
): ActivationBridge {
  const bridge = createActivationBridge({
    fetch: (input, init) => fetch(input, init),
    EventSourceCtor:
      EventSource as unknown as new (url: string) => ActiveEventSource,
    BroadcastChannelCtor: (name: string) => new BroadcastChannel(name) as unknown as ActiveChannel,
    onSystemChange: handlers.onSystemChange,
  })
  void bridge.start()
  window.addEventListener('pagehide', () => bridge.stop(), { once: true })
  return bridge
}
