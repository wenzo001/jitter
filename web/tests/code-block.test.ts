import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { mount } from '@vue/test-utils'
import CodeBlock from '@/components/common/CodeBlock.vue'
import { i18n } from '@/i18n'

type CodeBlockProps = {
  text: string | null | undefined
  language?: string | null
  empty?: string
  copyable?: boolean
}

function mountBlock(props: CodeBlockProps) {
  return mount(CodeBlock, { props, global: { plugins: [i18n] } })
}

/** 剪贴板 mock：jsdom 没有 navigator.clipboard，按需注入。 */
const writeText = vi.fn()

beforeEach(() => {
  writeText.mockReset().mockResolvedValue(undefined)
  Object.defineProperty(navigator, 'clipboard', {
    configurable: true,
    value: { writeText },
  })
})

afterEach(() => {
  Reflect.deleteProperty(navigator, 'clipboard')
})

describe('CodeBlock', () => {
  it('JSON 先缩进排版再高亮', () => {
    const wrapper = mountBlock({ text: '{"ok":true,"code":0}' })
    const code = wrapper.find('.code-block')
    expect(code.exists()).toBe(true)
    // 两行 + 缩进：{ 之后是换行和两个空格
    expect(code.text()).toContain('\n  "ok": true')
    // 高亮类名在，说明走了 highlight.js
    expect(code.find('.hljs-attr').exists()).toBe(true)
  })

  it('嵌套 JSON 按层级缩进', () => {
    const wrapper = mountBlock({ text: '{"data":{"list":[1,2]}}' })
    expect(wrapper.find('.code-block').text()).toContain('\n  "data": {')
    expect(wrapper.find('.code-block').text()).toContain('\n    "list": [')
  })

  it('curl / bash 脚本按 bash 高亮', () => {
    const wrapper = mountBlock({
      text: 'curl -X POST https://example.com/api -d \'{"a":1}\'',
    })
    // bash 高亮会把引号里的内容标成字符串；纯文本则一个 hljs-* 标签都没有
    expect(wrapper.find('.code-block').find('.hljs-string').exists()).toBe(true)
  })

  it('显式指定语言优先于自动识别', () => {
    const wrapper = mountBlock({ text: 'SELECT 1', language: 'sql' })
    expect(wrapper.find('.code-block').find('.hljs-keyword').exists()).toBe(true)
  })

  it('认不出来的内容按纯文本显示，HTML 不会被执行', () => {
    const wrapper = mountBlock({ text: '<script>alert(1)</script>' })
    const code = wrapper.find('.code-block')
    expect(code.text()).toContain('<script>alert(1)</script>')
    expect(code.find('script').exists()).toBe(false)
  })

  it('空内容显示 empty 文案', () => {
    const wrapper = mountBlock({ text: '', empty: '（空）' })
    expect(wrapper.find('.code-empty').text()).toBe('（空）')
  })

  it('null / undefined 也不会炸', () => {
    expect(mountBlock({ text: null }).find('.code-empty').exists()).toBe(true)
    expect(mountBlock({ text: undefined }).find('.code-empty').exists()).toBe(true)
  })
})

describe('CodeBlock 一键复制', () => {
  it('有内容时显示复制按钮，点击复制的是展示出来的文本', async () => {
    const wrapper = mountBlock({ text: '{"ok":true}' })
    const button = wrapper.find('.copy-button')
    expect(button.exists()).toBe(true)
    expect(button.text()).toContain('复制')

    await button.trigger('click')
    // JSON 复制的是排版后的文本，与界面上看到的一致
    expect(writeText).toHaveBeenCalledTimes(1)
    expect(writeText).toHaveBeenCalledWith('{\n  "ok": true\n}')

    // 复制后按钮文案变成「已复制」
    expect(wrapper.find('.copy-button').text()).toContain('已复制')
  })

  it('请求头/响应头这类纯文本同样可复制', async () => {
    const wrapper = mountBlock({ text: 'content-type: application/json\nx-request-id: abc' })
    await wrapper.find('.copy-button').trigger('click')
    expect(writeText).toHaveBeenCalledWith(
      'content-type: application/json\nx-request-id: abc',
    )
  })

  it('空内容不渲染复制按钮（避免点了没反应）', () => {
    expect(mountBlock({ text: '' }).find('.copy-button').exists()).toBe(false)
    expect(mountBlock({ text: '   ' }).find('.copy-button').exists()).toBe(false)
    expect(mountBlock({ text: null }).find('.copy-button').exists()).toBe(false)
  })

  it('copyable=false 时可以由调用方关掉复制按钮', () => {
    const wrapper = mountBlock({ text: '{"a":1}', copyable: false })
    expect(wrapper.find('.copy-button').exists()).toBe(false)
  })

  it('剪贴板不可用时点击不抛异常', async () => {
    Reflect.deleteProperty(navigator, 'clipboard')
    const wrapper = mountBlock({ text: 'plain text' })
    await expect(wrapper.find('.copy-button').trigger('click')).resolves.not.toThrow()
  })
})

