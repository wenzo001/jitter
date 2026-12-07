/**
 * 看板块渲染：后端已经把值格式化好，前端只按 kind 摆版面。
 * 这里用真实 `/v1/quota` 渲染结果的关键字符串做断言（与核心单测同一口径）。
 */
import { describe, expect, it } from 'vitest'
import { mount } from '@vue/test-utils'
import { createPinia } from 'pinia'
import { i18n } from '@/i18n'
import ViewBlock from '@/components/view/ViewBlock.vue'
import ViewBadges from '@/components/view/ViewBadges.vue'
import type { ResolvedBlock, ResolvedItem } from '@/types/view'

function mountBlock(block: ResolvedBlock) {
  return mount(ViewBlock, {
    props: { block },
    global: { plugins: [i18n, createPinia()] },
  })
}

describe('ViewBadges', () => {
  it('渲染指标徽标并带上完整值提示', () => {
    const items: ResolvedItem[] = [
      { label: 'flash', text: '1.81%', full: '3.62M / 200M (1.81%)' },
      { label: 'pro', text: '0.00%' },
    ]
    const wrapper = mount(ViewBadges, {
      props: { items },
      global: { plugins: [i18n, createPinia()] },
    })
    expect(wrapper.text()).toContain('flash')
    expect(wrapper.text()).toContain('1.81%')
    expect(wrapper.text()).toContain('pro')
    expect(wrapper.find('.view-badge').attributes('title')).toContain('3.62M / 200M')
  })

  it('最多显示 3 个，解析失败时显示不可用', () => {
    const items: ResolvedItem[] = Array.from({ length: 5 }, (_, index) => ({
      label: `m${index}`,
      text: `${index}%`,
    }))
    const wrapper = mount(ViewBadges, {
      props: { items },
      global: { plugins: [i18n, createPinia()] },
    })
    expect(wrapper.findAll('.view-badge')).toHaveLength(3)

    const failed = mount(ViewBadges, {
      props: { items: null, error: '模板有问题' },
      global: { plugins: [i18n, createPinia()] },
    })
    expect(failed.text()).toContain('看板数据不可用')
  })
})

describe('ViewBlock 表格', () => {
  const tableBlock: ResolvedBlock = {
    kind: 'table',
    title: '额度',
    body: {
      columns: ['模型', '5 小时', '本周'],
      rows: [
        [
          { text: 'deepseek-flash' },
          {
            text: '3.62M / 200M',
            percent: 1.81,
            percentText: '1.81%',
            tone: null,
            sub: '重置 明天 10:30',
            full: '3,623,988 / 200,000,000 (1.81%)',
          },
          {
            text: '5.25M / 1B',
            percent: 0.53,
            percentText: '0.53%',
            tone: null,
            sub: '重置 12-14 08:00',
          },
        ],
        [
          { text: 'deepseek-v4-pro' },
          { text: '0 / 50M', percent: 0, percentText: '0.00%', sub: '重置 明天 10:30' },
          { text: '0 / 250M', percent: 0, percentText: '0.00%', sub: '重置 12-14 08:00' },
        ],
      ],
      emptyText: '没有数据',
    },
  }

  it('百分比单独醒目展示，数值是次要小字', () => {
    const wrapper = mountBlock(tableBlock)
    expect(wrapper.findAll('th').map((th) => th.text())).toEqual(['模型', '5 小时', '本周'])
    expect(wrapper.findAll('tbody tr')).toHaveLength(2)
    // 百分比有自己的样式类，数值不再是「一堆数字里夹着括号」。
    const percent = wrapper.findAll('.cell-percent')
    expect(percent).toHaveLength(4)
    expect(percent[0].text()).toBe('1.81%')
    expect(wrapper.text()).toContain('3.62M / 200M')
    expect(wrapper.text()).toContain('1.81%')
  })

  it('每个窗口列下面挂自己的重置时间', () => {
    const wrapper = mountBlock(tableBlock)
    const subs = wrapper.findAll('.cell-sub').map((node) => node.text())
    expect(subs).toContain('重置 明天 10:30')
    expect(subs).toContain('重置 12-14 08:00')
  })

  it('完整值进 title 提示', () => {
    const wrapper = mountBlock(tableBlock)
    // 第二行第二列（跳过模型列）
    const cell = wrapper.findAll('tbody td')[1]
    expect(cell.attributes('title')).toContain('3,623,988')
  })

  it('空数组显示空态文案', () => {
    const wrapper = mountBlock({
      kind: 'table',
      body: { columns: ['模型'], rows: [], emptyText: '没有数据' },
    })
    expect(wrapper.text()).toContain('没有数据')
  })
})

describe('ViewBlock 其他块', () => {
  it('status 渲染窗口状态', () => {
    const wrapper = mountBlock({
      kind: 'status',
      body: {
        label: '当前窗口',
        item: {
          label: '当前窗口',
          text: 'B 15:30–19:30',
          full: 'B 15:30–19:30 · 明天 10:30 重新计数',
        },
      },
    })
    expect(wrapper.text()).toContain('B 15:30–19:30')
  })

  it('kpi 渲染大数字', () => {
    const wrapper = mountBlock({
      kind: 'kpi',
      body: { items: [{ label: '5 小时', text: '1.81%', tone: 'warn' }] },
    })
    expect(wrapper.text()).toContain('1.81%')
    expect(wrapper.find('.view-kpi-item').classes()).toContain('tone-warn')
  })

  it('fields 渲染键值并支持色调', () => {
    const wrapper = mountBlock({
      kind: 'fields',
      body: { items: [{ label: '状态', text: '正常', tone: 'ok' }] },
    })
    expect(wrapper.text()).toContain('状态')
    expect(wrapper.text()).toContain('正常')
    expect(wrapper.find('.view-field-row').classes()).toContain('tone-ok')
  })

  it('trend 至少渲染一条折线', () => {
    const wrapper = mountBlock({
      kind: 'trend',
      body: {
        points: [
          { t: 1, v: 1, x: 0, y: 0 },
          { t: 2, v: 2, x: 1, y: 1 },
        ],
        min: 1,
        max: 2,
      },
    })
    expect(wrapper.find('path').attributes('d')).toContain('M')
  })
})
