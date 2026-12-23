/**
 * 接口调试工作区 · 组件测试（真实挂载）：
 * KeyValueEditor 行操作 / 禁用项 / 批量粘贴 / 查找替换 / 提取变量 / 复制；
 * RequestEditor 页签、JSON 源码↔树、条件与通知开关、cURL 解析失败保留旧草稿；
 * JsonTreeEditor 保留嵌套类型；
 * ResponseViewer 区分失败 / 条件未命中 / 跳过 / 通知失败、安全文本渲染、搜索与步骤。
 */
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { defineComponent, h, nextTick, ref } from 'vue'
import { flushPromises, mount, type VueWrapper } from '@vue/test-utils'
import { i18n } from '@/i18n'
import KeyValueEditor from '@/components/workspace/KeyValueEditor.vue'
import RequestEditor from '@/components/workspace/RequestEditor.vue'
import JsonTreeEditor from '@/components/workspace/JsonTreeEditor.vue'
import BodyEditor from '@/components/workspace/BodyEditor.vue'
import ResponseViewer from '@/components/workspace/ResponseViewer.vue'
import {
  createEmptyDraft,
  createEmptyHttpDraft,
  createKeyValueRow,
  type ExtractVariableRequest,
  type KeyValueRow,
  type PreviewResponse,
  type RequestDraft,
  type ResolvedRequest,
  type RunDraftResponse,
  type TestStep,
  type TestSummary,
} from '@/types/workspace'

const mockParseCurl = vi.hoisted(() => vi.fn())
vi.mock('@/api/workspace', () => ({
  parseCurl: (...args: unknown[]) => mockParseCurl(...args),
}))

beforeEach(() => {
  mockParseCurl.mockReset()
  mockParseCurl.mockResolvedValue({
    draft: createEmptyDraft('curl'),
    params: [],
    warnings: [],
    errors: [],
  })
})

function fieldInput(wrapper: VueWrapper, testId: string) {
  const el = wrapper.find(`[data-testid="${testId}"]`)
  if (!el.exists()) throw new Error(`missing testid ${testId}`)
  const tag = el.element.tagName
  if (tag === 'INPUT' || tag === 'TEXTAREA') return el
  return el.find('input, textarea')
}

/* ============================================================
 * KeyValueEditor
 * ============================================================ */

describe('KeyValueEditor · 行操作 / 禁用项 / 批量 / 查找替换 / 提取 / 复制', () => {
  function rows(): KeyValueRow[] {
    return [
      createKeyValueRow({ name: 'Accept', value: 'application/json' }),
      createKeyValueRow({
        name: 'Authorization',
        value: 'Bearer token',
        enabled: false,
        raw: 'Authorization: Bearer token',
      }),
    ]
  }

  function mountKv(extra: Record<string, unknown> = {}) {
    return mount(KeyValueEditor, {
      props: { rows: rows(), table: 'headers' as const, ...extra },
      global: { plugins: [i18n] },
    })
  }

  it('添加 / 启停 / 复制一行 / 删除 行，并通过 data-section 区分表格', async () => {
    const wrapper = mountKv()
    const add = wrapper.find('[data-testid="ws-row-add"]')
    expect(add.attributes('data-section')).toBe('headers')

    await add.trigger('click')
    let emitted = wrapper.emitted('update:rows')![0][0] as KeyValueRow[]
    expect(emitted).toHaveLength(3)
    expect(emitted[2]).toMatchObject({ name: '', value: '', enabled: true })

    // 禁用行仍保留在草稿里；取消禁用后 enabled=true。
    const toggles = wrapper.findAll('[data-testid="ws-row-enabled"]')
    expect(toggles).toHaveLength(2)
    await toggles[1].setValue(true)
    emitted = wrapper.emitted('update:rows')!.at(-1)![0] as KeyValueRow[]
    expect(emitted[1].enabled).toBe(true)
    expect(emitted).toHaveLength(2)

    // 复制一行：插入到原行之后，值相同但 id 不同。
    await wrapper.findAll('[data-testid="ws-row-more"]')[0].trigger('click')
    await wrapper.find('[data-testid="ws-row-duplicate"]').trigger('click')
    emitted = wrapper.emitted('update:rows')!.at(-1)![0] as KeyValueRow[]
    expect(emitted).toHaveLength(3)
    expect(emitted[1]).toMatchObject({ name: 'Accept', value: 'application/json' })
    expect(emitted[1].id).not.toBe(emitted[0].id)

    // 删除一行。
    await wrapper.findAll('[data-testid="ws-row-more"]')[0].trigger('click')
    await wrapper.find('[data-testid="ws-row-delete"]').trigger('click')
    emitted = wrapper.emitted('update:rows')!.at(-1)![0] as KeyValueRow[]
    expect(emitted).toHaveLength(1)
    expect(emitted[0].name).toBe('Authorization')
  })

  it('编辑名称 / 值会清空导入原文 raw，保留启用状态', async () => {
    const wrapper = mountKv()
    const valueInput = wrapper.findAll('[data-testid="ws-row-value"]')[1]
    await valueInput.setValue('Bearer next')
    const emitted = wrapper.emitted('update:rows')![0][0] as KeyValueRow[]
    expect(emitted[1]).toMatchObject({ name: 'Authorization', value: 'Bearer next', enabled: false, raw: null })
    // 未编辑的行原文保留。
    expect(emitted[0].value).toBe('application/json')
  })

  it('批量粘贴：Headers 按首个冒号拆分，保留 raw；Query 按首个等号拆分', async () => {
    const wrapper = mountKv()
    await wrapper.find('[data-testid="ws-kv-bulk-toggle"]').trigger('click')
    const textarea = fieldInput(wrapper, 'ws-kv-bulk-input')
    await textarea.setValue('X-One: a:b\nX-Two: c\nX-No-Colon')
    await nextTick()
    expect(wrapper.find('[data-testid="ws-kv-bulk-apply"]').text()).toBeTruthy()
    await wrapper.find('[data-testid="ws-kv-bulk-apply"]').trigger('click')

    const emitted = wrapper.emitted('update:rows')![0][0] as KeyValueRow[]
    expect(emitted).toHaveLength(5)
    expect(emitted[2]).toMatchObject({ name: 'X-One', value: 'a:b', raw: 'X-One: a:b', enabled: true })
    expect(emitted[3]).toMatchObject({ name: 'X-Two', value: 'c', raw: 'X-Two: c', enabled: true })
    expect(emitted[4]).toMatchObject({ name: 'X-No-Colon', value: '', raw: 'X-No-Colon', enabled: true })
    expect(emitted[2].id).not.toBe(emitted[3].id)

    // Query 表：等号拆分 + hasEquals 标记；无等号项保留。
    const queryWrapper = mount(KeyValueEditor, {
      props: { rows: [] as KeyValueRow[], table: 'query' as const },
      global: { plugins: [i18n] },
    })
    await queryWrapper.find('[data-testid="ws-kv-bulk-toggle"]').trigger('click')
    await fieldInput(queryWrapper, 'ws-kv-bulk-input').setValue('tag=a\nbare\nempty=')
    await queryWrapper.find('[data-testid="ws-kv-bulk-apply"]').trigger('click')
    const queryEmitted = queryWrapper.emitted('update:rows')![0][0] as KeyValueRow[]
    expect(queryEmitted).toHaveLength(3)
    expect(queryEmitted[0]).toMatchObject({ name: 'tag', value: 'a', hasEquals: true, raw: 'tag=a' })
    expect(queryEmitted[1]).toMatchObject({ name: 'bare', value: '', hasEquals: false, raw: 'bare' })
    expect(queryEmitted[2]).toMatchObject({ name: 'empty', value: '', hasEquals: true, raw: 'empty=' })
  })

  it('查找替换：显示匹配数，全部替换名称与值并清空 raw，不破坏已有变量表达式', async () => {
    const wrapper = mount(KeyValueEditor, {
      props: {
        rows: [
          createKeyValueRow({ name: 'x-token', value: 'Bearer token', raw: 'x-token: Bearer token' }),
          createKeyValueRow({ name: 'x-token', value: '{{token}} token', raw: 'x-token: {{token}} token', enabled: false }),
        ],
        table: 'headers' as const,
      },
      global: { plugins: [i18n] },
    })
    await wrapper.find('[data-testid="ws-kv-find-toggle"]').trigger('click')
    await fieldInput(wrapper, 'ws-kv-find').setValue('token')
    await fieldInput(wrapper, 'ws-kv-replace').setValue('secret')
    await nextTick()
    // x-token 名称里 2 处 + 两个值里各 1 处；{{token}} 内不算。
    expect(wrapper.find('[data-testid="ws-kv-match-count"]').text()).toContain('4')

    await wrapper.find('[data-testid="ws-kv-replace-all"]').trigger('click')
    const emitted = wrapper.emitted('update:rows')!.at(-1)![0] as KeyValueRow[]
    expect(emitted[0]).toMatchObject({ name: 'x-secret', value: 'Bearer secret', raw: null })
    expect(emitted[1].name).toBe('x-secret')
    expect(emitted[1].value).toBe('{{token}} secret')
    expect(emitted[1].raw).toBeNull()
  })

  it('提取变量：从行值发出 extract 请求（literal / 来源表 / 行 / 字段）', async () => {
    const wrapper = mountKv()
    await wrapper.findAll('[data-testid="ws-row-extract"]')[0].trigger('click')
    const request = wrapper.emitted('extract')![0][0] as ExtractVariableRequest
    expect(request).toMatchObject({
      literal: 'application/json',
      table: 'headers',
      rowField: 'value',
      source: 'header',
    })
    expect(request.rowId).toBe(wrapper.findAll('[data-testid="ws-row-enabled"]')[0].attributes('data-id'))

    // 空行没有可提取内容：不发出事件。
    const empty = mount(KeyValueEditor, {
      props: { rows: [createKeyValueRow()], table: 'cookies' as const },
      global: { plugins: [i18n] },
    })
    await empty.find('[data-testid="ws-row-extract"]').trigger('click')
    expect(empty.emitted('extract')).toBeUndefined()
  })

  it('复制名称 / 值 / 整行走剪贴板（Headers 整行为 name: value）', async () => {
    const writeText = vi.fn().mockResolvedValue(undefined)
    Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true })
    const wrapper = mountKv()

    await wrapper.findAll('[data-testid="ws-row-more"]')[0].trigger('click')
    await wrapper.find('[data-testid="ws-row-copy-name"]').trigger('click')
    await flushPromises()
    expect(writeText).toHaveBeenLastCalledWith('Accept')

    await wrapper.findAll('[data-testid="ws-row-more"]')[0].trigger('click')
    await wrapper.find('[data-testid="ws-row-copy-value"]').trigger('click')
    await flushPromises()
    expect(writeText).toHaveBeenLastCalledWith('application/json')

    await wrapper.findAll('[data-testid="ws-row-more"]')[0].trigger('click')
    await wrapper.find('[data-testid="ws-row-copy-row"]').trigger('click')
    await flushPromises()
    expect(writeText).toHaveBeenLastCalledWith('Accept: application/json')
  })

  it('禁用项在派生操作中仍保留（复制 / 查找替换不丢行）', async () => {
    const wrapper = mountKv()
    await wrapper.find('[data-testid="ws-kv-find-toggle"]').trigger('click')
    await fieldInput(wrapper, 'ws-kv-find').setValue('application')
    await fieldInput(wrapper, 'ws-kv-replace').setValue('text/plain')
    await wrapper.find('[data-testid="ws-kv-replace-all"]').trigger('click')
    const emitted = wrapper.emitted('update:rows')!.at(-1)![0] as KeyValueRow[]
    expect(emitted).toHaveLength(2)
    expect(emitted[1]).toMatchObject({ name: 'Authorization', enabled: false })
  })
})

/* ============================================================
 * JsonTreeEditor
 * ============================================================ */

describe('JsonTreeEditor · 保留嵌套类型', () => {
  it('修改字符串字段不改变数字 / 布尔 / 数组类型；新增字段为空字符串', async () => {
    const wrapper = mount(JsonTreeEditor, {
      props: { value: { count: 1, enabled: true, name: 'a', nested: { list: [1, 2] } } },
      global: { plugins: [i18n] },
    })
    const nameRow = wrapper
      .findAll('.json-row')
      .find((row) => (row.find('.json-key-input').element as HTMLInputElement).value === 'name')
    expect(nameRow).toBeTruthy()
    await nameRow!.find('.json-primitive input').setValue('b')
    const edited = wrapper.emitted('update:value')!.at(-1)![0] as {
      count: number
      enabled: boolean
      name: string
      nested: { list: number[] }
    }
    expect(edited.name).toBe('b')
    expect(edited.count).toBe(1)
    expect(edited.enabled).toBe(true)
    expect(edited.nested).toEqual({ list: [1, 2] })
    expect(typeof edited.count).toBe('number')

    await wrapper.find('[data-testid="ws-json-add-field"]').trigger('click')
    const withField = wrapper.emitted('update:value')!.at(-1)![0] as Record<string, unknown>
    expect(withField.field).toBe('')

    // 嵌套数组追加一项，其它字段保持。
    await wrapper.find('[data-testid="ws-json-add-item"]').trigger('click')
    const withItem = wrapper.emitted('update:value')!.at(-1)![0] as {
      count: number
      enabled: boolean
      name: string
      nested: { list: unknown[] }
    }
    expect(withItem.nested.list).toEqual([1, 2, ''])
    expect(withItem.count).toBe(1)
  })
})

describe('BodyEditor · 选中源码文本提取变量', () => {
  it('选中 JSON 源码片段后发出 extract（literal / source=body / path=bodyText）；未选中不发', async () => {
    const wrapper = mount(BodyEditor, {
      props: { body: { kind: 'json' as const, text: '{"userId":42}', form: [] } },
      global: { plugins: [i18n] },
    })
    const textarea = wrapper.find('[data-testid="ws-body-json-source"] textarea')
    const el = textarea.element as HTMLTextAreaElement
    el.focus()
    el.setSelectionRange(2, 8)
    await textarea.trigger('select')
    await wrapper.find('[data-testid="ws-body-extract"]').trigger('click')
    const request = wrapper.emitted('extract')![0][0] as ExtractVariableRequest
    expect(request).toMatchObject({ literal: 'userId', source: 'body', path: 'bodyText' })

    // 未选中：不发出 extract，给出就地提示。
    el.setSelectionRange(0, 0)
    await textarea.trigger('select')
    await wrapper.find('[data-testid="ws-body-extract"]').trigger('click')
    expect(wrapper.emitted('extract')).toHaveLength(1)
    expect(wrapper.text()).toContain('请先在源码')
  })
})

/* ============================================================
 * RequestEditor
 * ============================================================ */

function sampleDraft(): RequestDraft {
  const draft = createEmptyDraft('manual')
  draft.http.url = 'https://api.example.com/users'
  draft.http.headers = [createKeyValueRow({ name: 'Accept', value: 'application/json' })]
  return draft
}

function mountEditor(initial: RequestDraft) {
  const draft = ref<RequestDraft>(initial)
  const extracts: ExtractVariableRequest[] = []
  const notify = ref(false)
  const Host = defineComponent({
    setup() {
      return () =>
        h(RequestEditor, {
          draft: draft.value,
          sendNotify: notify.value,
          'onUpdate:draft': (next: RequestDraft) => {
            draft.value = next
          },
          'onUpdate:sendNotify': (value: boolean) => {
            notify.value = value
          },
          onExtract: (request: ExtractVariableRequest) => {
            extracts.push(request)
          },
        })
    },
  })
  const wrapper = mount(Host, { global: { plugins: [i18n] } })
  return { wrapper, draft, extracts, notify }
}

describe('RequestEditor · 草稿编辑 / 页签 / 条件通知 / cURL 解析', () => {
  it('Query 行：新增、编辑、禁用后仍保留在草稿中；提取变量透传', async () => {
    const { wrapper, draft, extracts } = mountEditor(sampleDraft())
    await wrapper.find('[data-testid="ws-row-add"]').trigger('click')
    await nextTick()
    expect(draft.value.http.query).toHaveLength(1)

    await wrapper.find('[data-testid="ws-row-name"]').setValue('tag')
    await wrapper.find('[data-testid="ws-row-value"]').setValue('a')
    await nextTick()
    expect(draft.value.http.query[0]).toMatchObject({ name: 'tag', value: 'a', enabled: true })

    await wrapper.find('[data-testid="ws-row-enabled"]').setValue(false)
    await nextTick()
    expect(draft.value.http.query[0].enabled).toBe(false)
    // 禁用行不被删除，仍留在草稿（保存模板 / 导出时由后端忽略）。
    expect(draft.value.http.query).toHaveLength(1)

    await wrapper.find('[data-testid="ws-row-extract"]').trigger('click')
    expect(extracts).toHaveLength(1)
    expect(extracts[0]).toMatchObject({ literal: 'a', table: 'query', source: 'query' })
  })

  it('Headers 页签可编辑并保留其它页签数据；切页不丢草稿', async () => {
    const { wrapper, draft } = mountEditor(sampleDraft())
    await wrapper.find('[data-testid="ws-tab-headers"]').trigger('click')
    await wrapper.find('[data-testid="ws-row-add"]').trigger('click')
    await nextTick()
    const newRowId = draft.value.http.headers[1].id
    await wrapper.find(`[data-testid="ws-row-name"][data-id="${newRowId}"]`).setValue('X-Trace')
    await wrapper.find(`[data-testid="ws-row-value"][data-id="${newRowId}"]`).setValue('a:b')
    await nextTick()
    expect(draft.value.http.headers).toHaveLength(2)
    expect(draft.value.http.headers[1]).toMatchObject({ name: 'X-Trace', value: 'a:b' })
    expect(draft.value.http.url).toBe('https://api.example.com/users')

    await wrapper.find('[data-testid="ws-tab-query"]').trigger('click')
    await wrapper.find('[data-testid="ws-row-add"]').trigger('click')
    await nextTick()
    expect(draft.value.http.query).toHaveLength(1)
    expect(draft.value.http.headers).toHaveLength(2)
  })

  it('JSON 源码 ↔ 树形编辑：源码写回，树形修改保留数字 / 布尔类型并写回源码', async () => {
    const { wrapper, draft } = mountEditor(sampleDraft())
    await wrapper.find('[data-testid="ws-tab-body"]').trigger('click')
    await wrapper.find('[data-testid="ws-body-mode-json"]').trigger('click')
    await nextTick()
    expect(draft.value.http.body.kind).toBe('json')

    const source = wrapper.find('[data-testid="ws-body-json-source"] textarea')
    await source.setValue('{"count":1,"enabled":true,"name":"a"}')
    await nextTick()
    expect(draft.value.http.body.text).toBe('{"count":1,"enabled":true,"name":"a"}')
    expect(wrapper.find('[data-testid="ws-body-json-tree"]').exists()).toBe(false)

    await wrapper.find('[data-testid="ws-body-json-view-toggle"]').trigger('click')
    await nextTick()
    expect(wrapper.find('[data-testid="ws-body-json-tree"]').exists()).toBe(true)

    await wrapper.find('[data-testid="ws-json-add-field"]').trigger('click')
    await nextTick()
    const withField = draft.value.http.body.text
    expect(withField).toContain('"field": ""')
    expect(withField).toContain('"count": 1')
    expect(withField).toContain('"enabled": true')

    // 树里改字符串字段，数字与布尔仍是原始类型。
    const nameRow = wrapper
      .findAll('.json-row')
      .find((row) => (row.find('.json-key-input').element as HTMLInputElement).value === 'name')
    await nameRow!.find('.json-primitive input').setValue('b')
    await nextTick()
    const parsed = JSON.parse(draft.value.http.body.text) as Record<string, unknown>
    expect(parsed.name).toBe('b')
    expect(parsed.count).toBe(1)
    expect(parsed.enabled).toBe(true)

    // 无效 JSON：保留源码与错误提示；树形不可用。
    const invalid = '{ "count": }'
    await wrapper.find('[data-testid="ws-body-json-view-toggle"]').trigger('click')
    await wrapper.find('[data-testid="ws-body-json-source"] textarea').setValue(invalid)
    await nextTick()
    expect(draft.value.http.body.text).toBe(invalid)
    expect(wrapper.text()).toContain('JSON 语法错误')
    expect(wrapper.find('[data-testid="ws-body-json-tree"]').exists()).toBe(false)
  })

  it('执行条件开关、前置请求与通知 / 真实发送开关', async () => {
    const { wrapper, draft, notify } = mountEditor(sampleDraft())
    await wrapper.find('[data-testid="ws-tab-conditions"]').trigger('click')
    await nextTick()
    expect(wrapper.find('[data-testid="ws-toggle-precheck"]').exists()).toBe(true)
    await wrapper.find('[data-testid="ws-toggle-precheck"]').setValue(true)
    await nextTick()
    expect(draft.value.precheckEnabled).toBe(true)
    expect(wrapper.find('[data-testid="ws-cond-empty-warning"]').exists()).toBe(true)

    // 添加前置请求后可编辑 URL。
    await wrapper.find('[data-testid="ws-precheck-add"]').trigger('click')
    await nextTick()
    expect(draft.value.precheck).not.toBeNull()
    const precheckUrl = wrapper.find('[data-testid="ws-precheck-url"]')
    if (precheckUrl.exists() && precheckUrl.element.tagName === 'INPUT') {
      await precheckUrl.setValue('https://api.example.com/precheck')
      await nextTick()
      expect(draft.value.precheck?.url).toBe('https://api.example.com/precheck')
    }

    // 通知：启用时自动创建通知草稿；真实发送开关独立并只影响本次。
    await wrapper.find('[data-testid="ws-tab-notify"]').trigger('click')
    await nextTick()
    expect(draft.value.notifyEnabled).toBe(false)
    await wrapper.find('[data-testid="ws-notify-enabled"]').setValue(true)
    await nextTick()
    expect(draft.value.notifyEnabled).toBe(true)
    expect(draft.value.notify).not.toBeNull()

    const sendNotify = wrapper.find('[data-testid="ws-send-notify"]')
    await sendNotify.setValue(true)
    await nextTick()
    expect(notify.value).toBe(true)

    // 关闭通知时同时关闭真实发送。
    await wrapper.find('[data-testid="ws-notify-enabled"]').setValue(false)
    await nextTick()
    expect(draft.value.notifyEnabled).toBe(false)
    expect(notify.value).toBe(false)
  })

  it('cURL 视图：解析失败保留输入与旧草稿、显示错误并禁发；重新解析成功才替换草稿', async () => {
    const { wrapper, draft } = mountEditor(sampleDraft())
    await wrapper.find('[data-testid="ws-editor-mode-curl"]').trigger('click')
    await nextTick()
    const textarea = wrapper.find('[data-testid="ws-curl-input"]')
    expect(textarea.exists()).toBe(true)

    // 失败：保留用户输入 + 显示错误 + 草稿仍是上次可用值。
    mockParseCurl.mockResolvedValueOnce({
      draft: createEmptyDraft('curl'),
      params: [{ flag: '-H', kind: 'ignored', detail: '格式不完整' }],
      warnings: [],
      errors: [{ code: 'UNCLOSED_QUOTE', field: 'curl', message: '引号未闭合' }],
    })
    await textarea.setValue("curl 'https://bad.example.com/unclosed")
    await wrapper.find('[data-testid="ws-curl-apply"]').trigger('click')
    await flushPromises()
    await nextTick()
    expect(mockParseCurl).toHaveBeenCalledWith("curl 'https://bad.example.com/unclosed")
    expect(draft.value.http.url).toBe('https://api.example.com/users')
    expect(wrapper.find('[data-testid="ws-curl-errors"]').exists()).toBe(true)
    expect(wrapper.find('[data-testid="ws-curl-errors"]').text()).toContain('引号未闭合')
    expect((wrapper.find('[data-testid="ws-curl-input"]').element as HTMLTextAreaElement).value).toBe(
      "curl 'https://bad.example.com/unclosed",
    )

    // 成功：替换主请求并停留在 cURL 视图，rawCurl 保存原文。
    const parsedDraft = createEmptyDraft('curl')
    parsedDraft.http.method = 'POST'
    parsedDraft.http.url = 'https://api.example.com/parsed'
    parsedDraft.http.headers = [createKeyValueRow({ name: 'X-New', value: '1' })]
    mockParseCurl.mockResolvedValueOnce({
      draft: parsedDraft,
      params: [{ flag: '-X', kind: 'applied', detail: 'POST' }],
      warnings: [],
      errors: [],
    })
    await wrapper.find('[data-testid="ws-curl-reset"]').trigger('click')
    await nextTick()
    await wrapper.find('[data-testid="ws-curl-input"]').setValue("curl -X POST 'https://api.example.com/parsed' -H 'X-New: 1'")
    await wrapper.find('[data-testid="ws-curl-apply"]').trigger('click')
    await flushPromises()
    await nextTick()
    expect(draft.value.http.method).toBe('POST')
    expect(draft.value.http.url).toBe('https://api.example.com/parsed')
    expect(draft.value.http.rawCurl).toBe("curl -X POST 'https://api.example.com/parsed' -H 'X-New: 1'")
    expect(draft.value.http.editorMode).toBe('curl')
    expect(wrapper.find('[data-testid="ws-curl-errors"]').exists()).toBe(false)
  })
})

/* ============================================================
 * ResponseViewer
 * ============================================================ */

function resolvedFixture(overrides: Partial<ResolvedRequest> = {}): ResolvedRequest {
  return {
    method: 'GET',
    url: 'https://api.example.com/users/42',
    headers: [{ name: 'Accept', value: 'application/json' }],
    body: null,
    options: {
      insecure: null,
      redirect: null,
      timeoutMs: null,
      proxy: null,
      proxyAuthorization: null,
    },
    headerPlan: [],
    actualCurl: "curl 'https://api.example.com/users/42' -H 'Accept: application/json'",
    templateCurl: "curl 'https://api.example.com/users/42' -H 'Accept: application/json'",
    ...overrides,
  }
}

function previewFixture(overrides: Partial<PreviewResponse> = {}): PreviewResponse {
  return {
    ok: true,
    main: resolvedFixture(),
    precheck: null,
    notify: null,
    variables: [],
    warnings: [],
    errors: [],
    variableSnapshot: { environmentId: null, environmentName: null, entries: [], takenAt: 1 },
    ...overrides,
  }
}

function summaryFixture(overrides: Partial<TestSummary> = {}): TestSummary {
  return {
    matched: true,
    skipped: false,
    status: 200,
    error: null,
    totalMs: 12,
    notifySent: false,
    notifyFailed: false,
    ...overrides,
  }
}

function mainStep(body: string, overrides: Partial<TestStep> = {}): TestStep {
  return {
    key: 'main',
    title: '主请求',
    status: 'ok',
    detail: 'HTTP 200',
    durationMs: 12,
    request: {
      method: 'GET',
      url: 'https://api.example.com/users/42',
      headers: { Accept: 'application/json' },
      body: null,
    },
    response: {
      status: 200,
      headers: { 'content-type': 'text/plain' },
      body,
      truncated: false,
      error: null,
      aborted: false,
      durationMs: 12,
    },
    ...overrides,
  }
}

function resultFixture(options: {
  body?: string
  summary?: Partial<TestSummary>
  steps?: TestStep[]
  sent?: boolean
  historySaved?: boolean
  historyError?: string | null
  duplicate?: boolean
} = {}): RunDraftResponse {
  const summary = summaryFixture(options.summary)
  return {
    result: {
      steps: options.steps ?? [mainStep(options.body ?? 'ok')],
      summary,
    },
    test_run_id: null,
    history_id: 'hist-1',
    history_saved: options.historySaved ?? true,
    history_error: options.historyError ?? null,
    historyId: 'hist-1',
    historySaved: options.historySaved ?? true,
    historyError: options.historyError ?? null,
    sent: options.sent ?? true,
    duplicate: options.duplicate ?? false,
  }
}

function mountViewer(result: RunDraftResponse | null, props: Record<string, unknown> = {}) {
  return mount(ResponseViewer, {
    props: { result, preview: previewFixture(), ...props },
    global: { plugins: [i18n] },
  })
}

describe('ResponseViewer · 结果分类 / 安全文本 / 搜索 / 步骤 / 实际请求', () => {
  it('区分成功 / 请求失败 / 条件未命中 / 跳过 / 通知失败', async () => {
    const ok = mountViewer(resultFixture({ body: 'ok' }))
    expect(ok.find('[data-testid="ws-result-outcome"]').text()).toBe('成功')
    expect(ok.find('[data-testid="ws-result-sent"]').exists()).toBe(true)

    const failed = mountViewer(
      resultFixture({
        steps: [mainStep('', { status: 'fail', response: null, detail: '连接失败' })],
        summary: { matched: false, status: null, error: 'connect refused' },
      }),
    )
    expect(failed.find('[data-testid="ws-result-outcome"]').text()).toBe('请求失败')
    expect(failed.find('[data-testid="ws-result-error"]').exists()).toBe(false)

    const miss = mountViewer(
      resultFixture({ summary: { matched: false, skipped: false, status: 200, error: null } }),
    )
    expect(miss.find('[data-testid="ws-result-outcome"]').text()).toBe('条件未命中')

    const skipped = mountViewer(
      resultFixture({
        steps: [],
        summary: { matched: false, skipped: true, status: null, error: null },
        sent: false,
      }),
    )
    expect(skipped.find('[data-testid="ws-result-outcome"]').text()).toBe('已跳过')
    expect(skipped.find('[data-testid="ws-result-not-sent"]').exists()).toBe(true)

    const notifyFailed = mountViewer(
      resultFixture({
        steps: [
          mainStep('ok'),
          {
            key: 'notify',
            title: '发送通知',
            status: 'fail',
            detail: 'HTTP 500',
            durationMs: 5,
            request: { method: 'POST', url: 'https://hooks.example.com/notify', headers: {}, body: '{}' },
            response: {
              status: 500,
              headers: {},
              body: 'boom',
              truncated: false,
              error: null,
              aborted: false,
              durationMs: 5,
            },
          },
        ],
        summary: { matched: true, status: 200, notifyFailed: true, notifySent: false },
      }),
    )
    expect(notifyFailed.find('[data-testid="ws-result-outcome"]').text()).toBe('成功')
    expect(notifyFailed.find('[data-testid="ws-result-notify-failed"]').text()).toBe('通知失败')
  })

  it('响应文本按纯文本渲染，不执行 HTML / 脚本', async () => {
    const payload = '<img src=x onerror="window.__jitterXss=1"><script>window.__jitterXss=2</script>'
    const wrapper = mountViewer(resultFixture({ body: payload }))
    await nextTick()
    expect(wrapper.find('img').exists()).toBe(false)
    expect(wrapper.find('script').exists()).toBe(false)
    expect(wrapper.find('[data-testid="ws-result-body"]').text()).toContain('<img src=x onerror=')
    expect((window as unknown as { __jitterXss?: number }).__jitterXss).toBeUndefined()
  })

  it('响应体搜索：高亮全部匹配、显示序号并支持下一处；格式化 / 原文切换', async () => {
    const body = '{"greeting":"hello","nested":{"hello":"hello"}}'
    const wrapper = mountViewer(resultFixture({ body }))
    await flushPromises()
    // 默认 JSON 格式化视图（CodeBlock 安全渲染）。
    expect(wrapper.find('.hljs').exists() || wrapper.find('pre').exists()).toBe(true)

    const search = fieldInput(wrapper, 'ws-result-search')
    await search.setValue('hello')
    await nextTick()
    const marks = wrapper.findAll('mark')
    expect(marks).toHaveLength(3)
    expect(wrapper.find('[data-testid="ws-result-match-count"]').text()).toContain('1 / 3')
    await wrapper.find('[data-testid="ws-result-next-match"]').trigger('click')
    await nextTick()
    expect(wrapper.find('[data-testid="ws-result-match-count"]').text()).toContain('2 / 3')

    // 原文 / 格式化切换：清空搜索后切到原文，展示紧凑 JSON。
    await search.setValue('')
    await nextTick()
    await wrapper.find('[data-testid="ws-result-format-toggle"]').trigger('click')
    await nextTick()
    const raw = wrapper.find('[data-testid="ws-result-body"]')
    expect(raw.text()).toBe(body)
  })

  it('实际请求页：展示最终解析配置、目标 URL、合并计划与实际 cURL；空请求体不伪造', async () => {
    const wrapper = mountViewer(resultFixture({ body: 'ok' }))
    await flushPromises()
    expect(wrapper.find('[data-testid="ws-result-target"]').text()).toContain('https://api.example.com/users/42')
    await wrapper.find('[data-testid="ws-result-tab-request"]').trigger('click')
    await nextTick()
    const block = wrapper.find('[data-testid="ws-resolved-main"]')
    expect(block.exists()).toBe(true)
    expect(block.text()).toContain('https://api.example.com/users/42')
    expect(block.text()).toContain("curl 'https://api.example.com/users/42'")
    expect(block.text()).toContain('Accept')
  })

  it('步骤页：失败步骤默认展开并显示请求 / 响应细节；响应头可查看', async () => {
    const steps: TestStep[] = [
      mainStep('{"ok":true}', { status: 'ok' }),
      mainStep('', {
        key: 'precheck',
        title: '条件检查',
        status: 'fail',
        detail: 'HTTP 500',
        response: {
          status: 500,
          headers: { 'x-err': '1' },
          body: 'precheck failed',
          truncated: true,
          error: 'precheck error',
          aborted: false,
          durationMs: 3,
        },
      }),
    ]
    const wrapper = mountViewer(
      resultFixture({
        steps,
        summary: { matched: false, skipped: true, status: null, error: null },
      }),
    )
    await wrapper.find('[data-testid="ws-result-tab-steps"]').trigger('click')
    await nextTick()
    expect(wrapper.find('[data-testid="ws-result-steps"]').exists()).toBe(true)
    // 失败 / 跳过步骤默认展开。
    expect(wrapper.find('[data-testid="ws-step-response-body"]').exists()).toBe(true)
    expect(wrapper.text()).toContain('precheck failed')
    expect(wrapper.text()).toContain('precheck error')

    // 成功步骤默认收起，点击展开后可见响应体。
    const mainHead = wrapper.find('[data-testid="ws-step-main"]')
    expect(mainHead.exists()).toBe(true)
    expect(wrapper.findAll('[data-testid="ws-step-response-body"]')).toHaveLength(1)
    await mainHead.trigger('click')
    await nextTick()
    const bodies = wrapper.findAll('[data-testid="ws-step-response-body"]')
    expect(bodies).toHaveLength(2)
    expect(wrapper.text()).toContain('{"ok":true}')

    await wrapper.find('[data-testid="ws-result-tab-headers"]').trigger('click')
    await nextTick()
    expect(wrapper.find('[data-testid="ws-result-headers"]').text()).toContain('content-type')
  })

  it('留档失败 / 重复 / 结果过期 / 发送错误都有明确标识，且不自动重发', async () => {
    const wrapper = mountViewer(
      resultFixture({ historySaved: false, historyError: 'disk full', duplicate: true }),
      { resultOutdated: true },
    )
    await nextTick()
    expect(wrapper.find('[data-testid="ws-result-not-saved"]').exists()).toBe(true)
    expect(wrapper.find('[data-testid="ws-result-history-error"]').text()).toContain('disk full')
    expect(wrapper.find('[data-testid="ws-result-duplicate"]').exists()).toBe(true)
    expect(wrapper.find('[data-testid="ws-result-outdated"]').exists()).toBe(true)

    const errored = mountViewer(null, { error: 'network unreachable' })
    expect(errored.find('[data-testid="ws-result-error"]').text()).toContain('network unreachable')
    expect(errored.find('[data-testid="ws-result-empty"]').exists()).toBe(false)

    const empty = mountViewer(null, { preview: null })
    expect(empty.find('[data-testid="ws-result-empty"]').exists()).toBe(true)
  })

  it('只传预览时展示将发送配置与预览错误，不显示「已发送」结果', async () => {
    const preview = previewFixture({
      ok: false,
      main: null,
      errors: [{ code: 'MISSING_VARIABLE', field: 'http.url', message: '缺少变量 userId' }],
      warnings: [],
    })
    const wrapper = mountViewer(null, { preview })
    await nextTick()
    expect(wrapper.find('[data-testid="ws-result-outcome"]').exists()).toBe(false)
    // 预览失败（无 main）时不展示目标，也不得显示「已发送」结果。
    expect(wrapper.find('[data-testid="ws-result-target"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="ws-result-preview-errors"]').exists()).toBe(true)
    expect(wrapper.find('[data-testid="ws-result-preview-errors"]').text()).toContain('缺少变量 userId')
    expect(wrapper.find('[data-testid="ws-result-sent"]').exists()).toBe(false)
  })
})
