import { describe, expect, it, vi } from 'vitest'
import {
  collectElection,
  createActivationBridge,
  parseActivateMessage,
  parseRuntimeIdentity,
  parseSystemMessage,
  winnerId,
  type BridgeDeps,
} from '@/runtime'

/** 简易 BroadcastChannel 组：同名频道互相投递，模拟同源多标签。 */
class FakeChannelGroup {
  readonly channels: FakeBroadcastChannel[] = []

  create(name: string): FakeBroadcastChannel {
    const channel = new FakeBroadcastChannel(name, this)
    this.channels.push(channel)
    return channel
  }

  post(from: FakeBroadcastChannel, data: unknown): void {
    for (const channel of this.channels) {
      if (channel !== from && channel.name === from.name && !channel.closed && channel.onmessage) {
        channel.onmessage({ data } as MessageEvent)
      }
    }
  }
}

class FakeBroadcastChannel {
  closed = false
  onmessage: ((event: MessageEvent) => void) | null = null

  constructor(readonly name: string, private readonly group: FakeChannelGroup) {}

  postMessage(data: unknown): void {
    if (!this.closed) this.group.post(this, data)
  }

  close(): void {
    this.closed = true
  }
}

class FakeEventSource {
  static instances: FakeEventSource[] = []

  onmessage: ((event: MessageEvent) => void) | null = null
  onerror: ((event: unknown) => void) | null = null
  closed = false
  readonly url: string

  constructor(url: string) {
    this.url = url
    FakeEventSource.instances.push(this)
  }

  static last(): FakeEventSource {
    return FakeEventSource.instances[FakeEventSource.instances.length - 1]
  }

  emit(data: unknown): void {
    this.onmessage?.({ data: JSON.stringify(data) } as MessageEvent)
  }

  close(): void {
    this.closed = true
  }
}

function jsonResponse(body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status: 200,
    headers: { 'Content-Type': 'application/json' },
  })
}

const IDENTITY = {
  schema: 2,
  instance: 'prod',
  port: 3210,
  pid: 999,
  startTime: 1700000000000,
  nonce: 'nonce-page-test',
  url: 'http://127.0.0.1:3210',
  dbPath: 'C:/data/app.db',
  lockId: 'lock-1',
}

interface Harness {
  deps: BridgeDeps
  group: FakeChannelGroup
  acks: { url: string; body: Record<string, unknown> }[]
  focus: ReturnType<typeof vi.fn>
}

function makeHarness(overrides: Partial<BridgeDeps> = {}): Harness {
  const group = new FakeChannelGroup()
  const acks: Harness['acks'] = []
  const focus = vi.fn()
  const deps: BridgeDeps = {
    fetch:
      overrides.fetch ??
      ((async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input)
        if (url.endsWith('/activate/ack')) {
          acks.push({ url, body: JSON.parse(String(init?.body ?? '{}')) })
        }
        return jsonResponse(IDENTITY)
      }) as typeof fetch),
    EventSourceCtor: FakeEventSource as unknown as new (url: string) => {
      onmessage: ((event: MessageEvent) => void) | null
      onerror: ((event: unknown) => void) | null
      close(): void
    },
    BroadcastChannelCtor: (name: string) => group.create(name) as unknown as never,
    focusWindow: focus,
    now: () => Date.now(),
    electionWindowMs: 10,
    ...overrides,
  }
  return { deps, group, acks, focus }
}

async function settle(ms = 60): Promise<void> {
  await new Promise((resolve) => setTimeout(resolve, ms))
}

describe('runtime identity 解析', () => {
  it('解析 v2 完整身份', () => {
    const identity = parseRuntimeIdentity(IDENTITY)
    expect(identity?.nonce).toBe('nonce-page-test')
    expect(identity?.schema).toBe(2)
  })

  it('v1 身份可读但没有 nonce，不可用于激活', () => {
    expect(parseRuntimeIdentity({ port: 3000, pid: 40004 })).toBeNull()
  })

  it('非法输入返回 null', () => {
    expect(parseRuntimeIdentity(null)).toBeNull()
    expect(parseRuntimeIdentity('json')).toBeNull()
  })
})

describe('runtime activate 消息解析', () => {
  it('提取 requestId 与 nonce', () => {
    const message = parseActivateMessage({ type: 'activate', requestId: 'r1', nonce: 'n1' })
    expect(message).toEqual({ requestId: 'r1', nonce: 'n1' })
  })

  it('非 activate 类型或缺字段返回 null', () => {
    expect(parseActivateMessage({ type: 'ping', requestId: 'r1', nonce: 'n1' })).toBeNull()
    expect(parseActivateMessage({ type: 'activate', nonce: 'n1' })).toBeNull()
    expect(parseActivateMessage(null)).toBeNull()
  })
})

describe('runtime system 消息解析', () => {
  it('提取系统设置 scope', () => {
    expect(parseSystemMessage({ type: 'system', scope: 'autostart', enabled: true })).toEqual({
      type: 'system',
      scope: 'autostart',
    })
  })

  it('非 system 类型或缺 scope 返回 null', () => {
    expect(parseSystemMessage({ type: 'activate', scope: 'autostart' })).toBeNull()
    expect(parseSystemMessage({ type: 'system' })).toBeNull()
    expect(parseSystemMessage(null)).toBeNull()
  })
})

describe('单标签选举（纯函数）', () => {
  it('最小（字典序）随机 id 胜出', () => {
    expect(winnerId(['aaa', 'zzz', 'mmm'])).toBe('aaa')
  })

  it('重复候选去重后仍选最小', () => {
    expect(winnerId(['bbb', 'bbb', 'ccc'])).toBe('bbb')
  })

  it('空候选无胜者', () => {
    expect(winnerId([])).toBeNull()
  })

  it('窗口内持续收集候选，窗口关闭后拒绝加入', () => {
    let now = 1000
    const election = collectElection({ deadline: 1100, now: () => now })
    expect(election.add('me-1')).toBe(true)
    expect(election.add('me-2')).toBe(true)
    now = 1200
    expect(election.add('late')).toBe(false)
    expect(election.candidates()).toEqual(['me-1', 'me-2'])
    now = 1101
    expect(election.done()).toBe(true)
  })
})

describe('激活桥（SSE + BroadcastChannel + ack）', () => {
  it('启动后拉取身份并订阅 SSE', async () => {
    FakeEventSource.instances = []
    const fetchMock = vi.fn(async () => jsonResponse(IDENTITY)) as unknown as typeof fetch
    const { deps } = makeHarness({ fetch: fetchMock })
    const bridge = createActivationBridge(deps)
    await bridge.start()
    expect(fetchMock).toHaveBeenCalledWith('/api/runtime/identity', expect.anything())
    expect(FakeEventSource.last().url).toBe('/api/runtime/events')
    bridge.stop()
  })

  it('收到系统设置事件时通知页面刷新，不触发窗口激活', async () => {
    FakeEventSource.instances = []
    const onSystemChange = vi.fn()
    const { deps, acks, focus } = makeHarness({ onSystemChange })
    const bridge = createActivationBridge(deps)
    await bridge.start()
    FakeEventSource.last().emit({ type: 'system', scope: 'autostart', enabled: true })
    await settle()
    expect(onSystemChange).toHaveBeenCalledWith({ type: 'system', scope: 'autostart' })
    expect(focus).not.toHaveBeenCalled()
    expect(acks).toHaveLength(0)
    bridge.stop()
  })

  it('nonce 不匹配的 activate 事件被忽略', async () => {
    FakeEventSource.instances = []
    const { deps, acks, focus } = makeHarness()
    const bridge = createActivationBridge(deps)
    await bridge.start()
    FakeEventSource.last().emit({ type: 'activate', requestId: 'r1', nonce: 'other-nonce' })
    await settle()
    expect(acks).toHaveLength(0)
    expect(focus).not.toHaveBeenCalled()
    bridge.stop()
  })

  it('单标签胜出：focus 窗口并向 ack 端点回报 requestId', async () => {
    FakeEventSource.instances = []
    const { deps, acks, focus } = makeHarness({ candidateSeed: 'solo-candidate' })
    const bridge = createActivationBridge(deps)
    await bridge.start()
    FakeEventSource.last().emit({
      type: 'activate',
      requestId: 'req-42',
      nonce: IDENTITY.nonce,
    })
    await settle()
    expect(focus).toHaveBeenCalledTimes(1)
    expect(acks).toHaveLength(1)
    expect(acks[0].url).toBe('/api/runtime/activate/ack')
    expect(acks[0].body.requestId).toBe('req-42')
    expect(acks[0].body.nonce).toBe(IDENTITY.nonce)
    expect(acks[0].body.candidate).toBe('solo-candidate')
    bridge.stop()
  })

  it('两个同 origin 标签只有最小 id 的胜者响应', async () => {
    FakeEventSource.instances = []
    const group = new FakeChannelGroup()
    const shared = {
      EventSourceCtor: FakeEventSource as unknown as BridgeDeps['EventSourceCtor'],
      BroadcastChannelCtor: (name: string) => group.create(name) as unknown as never,
      electionWindowMs: 10,
      now: () => Date.now(),
    }
    const acksA: Record<string, unknown>[] = []
    const acksB: Record<string, unknown>[] = []
    const focusA = vi.fn()
    const focusB = vi.fn()
    const bridgeA = createActivationBridge({
      ...shared,
      candidateSeed: 'aaa-candidate',
      focusWindow: focusA,
      fetch: (async (input: RequestInfo | URL, init?: RequestInit) => {
        if (String(input).endsWith('/activate/ack')) {
          acksA.push(JSON.parse(String(init?.body ?? '{}')))
        }
        return jsonResponse(IDENTITY)
      }) as typeof fetch,
    })
    const bridgeB = createActivationBridge({
      ...shared,
      candidateSeed: 'zzz-candidate',
      focusWindow: focusB,
      fetch: (async (input: RequestInfo | URL, init?: RequestInit) => {
        if (String(input).endsWith('/activate/ack')) {
          acksB.push(JSON.parse(String(init?.body ?? '{}')))
        }
        return jsonResponse(IDENTITY)
      }) as typeof fetch,
    })
    await bridgeA.start()
    await bridgeB.start()
    expect(FakeEventSource.instances).toHaveLength(2)
    for (const source of FakeEventSource.instances) {
      source.emit({ type: 'activate', requestId: 'req-7', nonce: IDENTITY.nonce })
    }
    await settle(80)
    // A 的候选 id 最小 → 只有 A 胜者响应。
    expect(focusA).toHaveBeenCalledTimes(1)
    expect(focusB).not.toHaveBeenCalled()
    expect(acksA).toHaveLength(1)
    expect(acksA[0].requestId).toBe('req-7')
    expect(acksB).toHaveLength(0)
    bridgeA.stop()
    bridgeB.stop()
  })

  it('stop 关闭 EventSource 与 BroadcastChannel，之后事件不再触发', async () => {
    FakeEventSource.instances = []
    const { deps, group, focus } = makeHarness()
    const bridge = createActivationBridge(deps)
    await bridge.start()
    const source = FakeEventSource.last()
    expect(group.channels.length).toBe(1)
    bridge.stop()
    expect(source.closed).toBe(true)
    expect(group.channels[0].closed).toBe(true)
    // 重复 stop 安全
    bridge.stop()
    const before = focus.mock.calls.length
    source.emit({ type: 'activate', requestId: 'r2', nonce: IDENTITY.nonce })
    await settle()
    expect(focus.mock.calls.length).toBe(before)
  })

  it('identity 拉不到 nonce 时不订阅（不冒充激活能力）', async () => {
    FakeEventSource.instances = []
    const { deps } = makeHarness({
      fetch: (async () => jsonResponse({ port: 3000, pid: 1 })) as unknown as typeof fetch,
    })
    const bridge = createActivationBridge(deps)
    await bridge.start()
    expect(FakeEventSource.instances).toHaveLength(0)
    bridge.stop()
  })
})
