<script setup lang="ts">
/**
 * 结果 / 预览查看器（接口调试结果区、历史详情、TestBenchDialog 共用）。
 *
 * - 只把响应内容当作文本渲染：默认走 CodeBlock（内部转义），搜索时用受控 spans，绝不 v-html 响应。
 * - 区分：请求失败 / 条件未命中 / 跳过 / 通知失败 / 已中断 / 进行中。
 * - 展示：状态、耗时、大小、截断、目标 URL、步骤、响应头/体、实际请求配置、错误、预览错误。
 * - `result` 与 `history` 二选一；仅传 `preview` 时可查看「将发送的配置」。
 */
import { computed, nextTick, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import Icon from '@/components/common/Icon.vue'
import CodeBlock from '@/components/common/CodeBlock.vue'
import CopyButton from '@/components/common/CopyButton.vue'
import {
  headerPairs,
  parseJsonText,
  prettyJsonText,
  type HistoryDetail,
  type PreviewResponse,
  type RequestDraft,
  type ResolvedRequest,
  type RunDraftResponse,
  type TestStep,
  type VariableEntry,
} from '@/types/workspace'
import { formatBytes } from '@/utils/format'

const props = withDefaults(
  defineProps<{
    result?: RunDraftResponse | null
    history?: HistoryDetail | null
    preview?: PreviewResponse | null
    draft?: RequestDraft | null
    sending?: boolean
    error?: string | null
    resultOutdated?: boolean
    title?: string
  }>(),
  {
    result: null,
    history: null,
    preview: null,
    draft: null,
    sending: false,
    error: null,
    resultOutdated: false,
    title: '',
  },
)

const { t } = useI18n()

type ResultTab = 'body' | 'headers' | 'request' | 'steps'

const tab = ref<ResultTab>('body')
const searchText = ref('')
const currentMatch = ref(0)
const bodyMode = ref<'pretty' | 'raw'>('pretty')
const expandedSteps = ref<Record<string, boolean>>({})
const bodyPreRef = ref<HTMLElement | null>(null)

/* ---------------- 数据来源 ---------------- */

const steps = computed<TestStep[]>(() =>
  props.history ? props.history.steps ?? [] : props.result?.result.steps ?? [],
)

const summary = computed(() => {
  if (props.result?.result?.summary) return props.result.result.summary
  if (props.history?.summary) return props.history.summary
  return null
})

const hasResult = computed(() => Boolean(props.result || props.history))
const hasPreview = computed(() => Boolean(props.preview))
const hasAnything = computed(() => hasResult.value || hasPreview.value)

const mainStep = computed<TestStep | null>(
  () => steps.value.find((step) => step.key === 'main') ?? null,
)

const outcome = computed(() => {
  if (props.history) return props.history.outcome
  const s = summary.value
  if (!s) return props.result ? 'pending' : ''
  if (s.skipped) return 'skipped'
  if (s.error) return 'failed'
  if (s.matched) return 'success'
  if (s.status !== null && s.status !== undefined) return 'condition_miss'
  return 'failed'
})

const outcomeKey = computed(() => {
  switch (outcome.value) {
    case 'success':
      return 'workspace.result.outcomeSuccess'
    case 'condition_miss':
      return 'workspace.result.outcomeConditionMiss'
    case 'failed':
      return 'workspace.result.outcomeFailed'
    case 'skipped':
      return 'workspace.result.outcomeSkipped'
    case 'interrupted':
      return 'workspace.result.outcomeInterrupted'
    case 'pending':
      return 'workspace.result.outcomePending'
    default:
      return 'workspace.result.outcomeUnknown'
  }
})

const outcomeTone = computed(() => {
  switch (outcome.value) {
    case 'success':
      return 'is-ok'
    case 'skipped':
      return 'is-warn'
    case 'pending':
      return 'is-info'
    default:
      return 'is-err'
  }
})

const httpStatus = computed<number | null>(() => {
  if (props.history) return props.history.status
  const status = summary.value?.status
  return status === null || status === undefined ? null : status
})

const totalMs = computed<number | null>(() => {
  if (props.history) return props.history.durationMs
  const ms = summary.value?.totalMs
  return ms === null || ms === undefined ? null : ms
})

const notifyFailed = computed(() => {
  if (summary.value) return summary.value.notifyFailed === true
  return steps.value.some((step) => step.key === 'notify' && step.status === 'fail')
})
const notifySent = computed(
  () =>
    summary.value?.notifySent === true ||
    steps.value.some((step) => step.key === 'notify' && step.status === 'ok'),
)
const notifyTried = computed(
  () =>
    notifySent.value ||
    notifyFailed.value ||
    steps.value.some((step) => step.key === 'notify'),
)

const sent = computed<boolean | null>(() => {
  if (props.history) return props.history.sent
  if (props.result) return props.result.sent ?? null
  return null
})

const duplicate = computed(() => props.result?.duplicate === true)
const historySaved = computed(() => props.result?.historySaved)
const historyError = computed(() => props.result?.historyError ?? null)

const resolvedMain = computed<ResolvedRequest | null>(() => {
  if (props.history?.resolved?.main) return props.history.resolved.main
  return props.preview?.main ?? null
})
const resolvedPrecheck = computed<ResolvedRequest | null>(() => {
  if (props.history?.resolved?.precheck) return props.history.resolved.precheck
  return props.preview?.precheck ?? null
})
const resolvedNotify = computed<ResolvedRequest | null>(() => {
  if (props.history?.resolved?.notify) return props.history.resolved.notify
  return props.preview?.notify ?? null
})

const targetMethod = computed(
  () => resolvedMain.value?.method ?? mainStep.value?.request?.method ?? '',
)
const targetUrl = computed(() => resolvedMain.value?.url ?? mainStep.value?.request?.url ?? '')

const rawBody = computed<string | null>(() => {
  if (props.history) {
    if (props.history.responseBody !== null && props.history.responseBody !== undefined) {
      return props.history.responseBody
    }
    return mainStep.value?.response?.body ?? null
  }
  if (mainStep.value?.response) return mainStep.value.response.body ?? ''
  if (steps.value.length > 0) {
    const withResponse = steps.value.find((step) => step.response)
    return withResponse?.response?.body ?? null
  }
  return null
})

const bodyTruncated = computed(
  () =>
    props.history?.truncated === true ||
    steps.value.some((step) => step.response?.truncated === true),
)

const bodyBytes = computed<number>(() => {
  if (props.history) return props.history.bodyBytes || 0
  const text = rawBody.value ?? ''
  if (!text) return 0
  try {
    return new TextEncoder().encode(text).length
  } catch {
    return text.length
  }
})

const bodyIsJson = computed(() => {
  const raw = rawBody.value
  if (!raw || raw.trim() === '') return false
  return parseJsonText(raw).ok
})

const displayBody = computed(() => {
  const raw = rawBody.value ?? ''
  if (bodyIsJson.value && bodyMode.value === 'pretty') return prettyJsonText(raw)
  return raw
})

const bodyLanguage = computed(() =>
  bodyIsJson.value && bodyMode.value === 'pretty' ? 'json' : 'plaintext',
)

const responseHeaderPairs = computed(() => {
  if (props.history?.responseHeaders) return headerPairs(props.history.responseHeaders)
  return headerPairs(mainStep.value?.response?.headers)
})

const requestHeaderPairs = computed(() => {
  if (props.history?.requestHeaders) return headerPairs(props.history.requestHeaders)
  const mainHeaders = mainStep.value?.request?.headers
  return mainHeaders ? headerPairs(mainHeaders) : []
})

const observedRequestBody = computed<string | null>(() => {
  if (props.history?.requestBody !== null && props.history?.requestBody !== undefined) {
    return props.history.requestBody
  }
  const body = mainStep.value?.request?.body
  return body === undefined ? null : body
})

const responseHeadersText = computed(() =>
  responseHeaderPairs.value.map((pair) => `${pair.name}: ${pair.value}`).join('\n'),
)

/* ---------------- 搜索高亮（不使用 v-html） ---------------- */

interface SearchSegment {
  text: string
  match: number | null
}

const searchSegments = computed<SearchSegment[]>(() => {
  const text = displayBody.value
  const needle = searchText.value
  if (!needle || !text) return text ? [{ text, match: null }] : []
  const lower = text.toLowerCase()
  const needleLower = needle.toLowerCase()
  const segments: SearchSegment[] = []
  let from = 0
  let matchIndex = 0
  for (;;) {
    const index = lower.indexOf(needleLower, from)
    if (index === -1) break
    if (index > from) segments.push({ text: text.slice(from, index), match: null })
    segments.push({ text: text.slice(index, index + needle.length), match: matchIndex })
    matchIndex += 1
    from = index + needle.length
    if (from >= text.length) break
  }
  if (from < text.length) segments.push({ text: text.slice(from), match: null })
  return segments
})

const matchCount = computed(() =>
  searchSegments.value.reduce((total, segment) => total + (segment.match !== null ? 1 : 0), 0),
)

watch(searchText, () => {
  currentMatch.value = 0
  scrollToCurrentMatch()
})

watch(matchCount, (count) => {
  if (currentMatch.value >= count) currentMatch.value = 0
})

function scrollToCurrentMatch(): void {
  void nextTick(() => {
    const container = bodyPreRef.value
    if (!container) return
    const target = container.querySelector<HTMLElement>('[data-current-match="true"]')
    if (target && typeof target.scrollIntoView === 'function') {
      target.scrollIntoView({ block: 'nearest', inline: 'nearest' })
    }
  })
}

function stepMatch(delta: number): void {
  if (matchCount.value === 0) return
  currentMatch.value = (currentMatch.value + delta + matchCount.value) % matchCount.value
  scrollToCurrentMatch()
}

/* ---------------- 显示辅助 ---------------- */

function parseStatus(status: number | null | undefined): string {
  if (status === null || status === undefined) return ''
  if (status >= 200 && status < 300) return 'is-ok'
  if (status >= 400) return 'is-err'
  return 'is-warn'
}

function stepTone(status: string): string {
  if (status === 'ok') return 'is-ok'
  if (status === 'fail') return 'is-err'
  if (status === 'skip') return 'is-warn'
  return 'is-info'
}

function stepStatusKey(status: string): string {
  if (status === 'ok') return 'workspace.result.stepOk'
  if (status === 'fail') return 'workspace.result.stepFail'
  if (status === 'skip') return 'workspace.result.stepSkip'
  return 'workspace.result.stepInfo'
}

function stepKeyOf(step: TestStep, index: number): string {
  return `${step.key}-${index}`
}

function isStepExpanded(step: TestStep, index: number): boolean {
  const key = stepKeyOf(step, index)
  // 失败 / 跳过的步骤默认展开（即使结果是挂载时直接传入、watch 未触发）。
  if (key in expandedSteps.value) return expandedSteps.value[key] === true
  return step.status === 'fail' || step.status === 'skip'
}

function toggleStep(step: TestStep, index: number): void {
  const key = stepKeyOf(step, index)
  expandedSteps.value = { ...expandedSteps.value, [key]: !expandedSteps.value[key] }
}

const resolvedBlocks = computed<
  Array<{ key: 'main' | 'precheck' | 'notify'; label: string; request: ResolvedRequest }>
>(() => {
  const blocks: Array<{ key: 'main' | 'precheck' | 'notify'; label: string; request: ResolvedRequest }> = []
  if (resolvedMain.value) blocks.push({ key: 'main', label: t('workspace.result.blockMain'), request: resolvedMain.value })
  if (resolvedPrecheck.value) {
    blocks.push({ key: 'precheck', label: t('workspace.result.blockPrecheck'), request: resolvedPrecheck.value })
  }
  if (resolvedNotify.value) {
    blocks.push({ key: 'notify', label: t('workspace.result.blockNotify'), request: resolvedNotify.value })
  }
  return blocks
})

const previewErrors = computed(() => props.preview?.errors ?? [])
const previewWarnings = computed(() => props.preview?.warnings ?? [])

/** 预览 / 历史实际解析用到的变量与来源（request > environment > global）。 */
const previewVariables = computed<VariableEntry[]>(() => {
  if (props.history?.variableSnapshot?.entries?.length) {
    return props.history.variableSnapshot.entries
  }
  return props.preview?.variables ?? []
})

function variableScopeLabel(scope: VariableEntry['scope']): string {
  if (scope === 'request') return t('workspace.variables.scopeRequest')
  if (scope === 'environment') return t('workspace.variables.scopeEnvironment')
  return t('workspace.variables.scopeGlobal')
}

const showEmpty = computed(() => !hasAnything.value && !props.sending && !props.error)

const activeTab = computed<ResultTab>(() => {
  if (!hasResult.value && hasPreview.value && tab.value === 'body') return 'request'
  return tab.value
})

function selectTab(next: ResultTab): void {
  tab.value = next
}

/* 新结果到达：回到响应体页、清空搜索、默认格式化、自动展开失败步骤。 */
watch(
  () => props.result,
  (next) => {
    searchText.value = ''
    currentMatch.value = 0
    bodyMode.value = 'pretty'
    tab.value = next ? 'body' : tab.value
    const expanded: Record<string, boolean> = {}
    ;(next?.result.steps ?? []).forEach((step, index) => {
      if (step.status === 'fail' || step.status === 'skip') expanded[`${step.key}-${index}`] = true
    })
    expandedSteps.value = expanded
  },
)

watch(
  () => props.history,
  (next) => {
    searchText.value = ''
    currentMatch.value = 0
    bodyMode.value = 'pretty'
    tab.value = next ? 'body' : tab.value
    const expanded: Record<string, boolean> = {}
    ;(next?.steps ?? []).forEach((step, index) => {
      if (step.status === 'fail' || step.status === 'skip') expanded[`${step.key}-${index}`] = true
    })
    expandedSteps.value = expanded
  },
)

const showHistorySavedWarning = computed(
  () => historySaved.value === false && Boolean(historyError.value),
)

const pageTitle = computed(() => props.title || t('workspace.result.title'))
</script>

<template>
  <div class="response-viewer" data-testid="ws-result-viewer">
    <!-- 发送中 -->
    <div v-if="sending" class="ws-result-sending" role="status" data-testid="ws-result-sending">
      <span class="ws-spinner" aria-hidden="true" />
      <div>
        <p class="ws-result-sending-title">{{ t('workspace.result.sending') }}</p>
        <p class="field-hint">{{ t('workspace.result.sendingHint') }}</p>
      </div>
    </div>

    <!-- 错误（传输 / 发送失败） -->
    <div v-if="error" class="ws-result-error" role="alert" data-testid="ws-result-error">
      <p class="ws-result-error-title">
        <Icon name="warning" :size="14" />
        {{ t('workspace.result.sendFailed') }}
      </p>
      <p class="ws-result-error-text">{{ error }}</p>
      <p class="field-hint">{{ t('workspace.result.sendFailedHint') }}</p>
    </div>

    <!-- 无内容 -->
    <div v-if="showEmpty" class="ws-result-empty" data-testid="ws-result-empty">
      <div class="ws-result-empty-icon"><Icon name="activity" :size="22" /></div>
      <p class="ws-result-empty-title">{{ t('workspace.result.emptyTitle') }}</p>
      <p class="field-hint">{{ t('workspace.result.emptyHint') }}</p>
    </div>

    <template v-if="hasAnything">
      <!-- 摘要 -->
      <div class="ws-result-summary" data-testid="ws-result-summary">
        <div class="ws-result-summary-main">
          <span v-if="hasResult" class="ws-badge" :class="outcomeTone" data-testid="ws-result-outcome">{{ t(outcomeKey) }}</span>
          <span v-if="httpStatus !== null" class="ws-badge ws-status-badge" :class="parseStatus(httpStatus)">
            HTTP {{ httpStatus }}
          </span>
          <span v-if="totalMs !== null" class="ws-metric">
            <Icon name="clock" :size="12" />
            {{ totalMs }} ms
          </span>
          <span v-if="hasResult" class="ws-metric">
            <Icon name="database" :size="12" />
            {{ formatBytes(bodyBytes) }}
          </span>
          <span v-if="bodyTruncated" class="ws-badge is-warn" data-testid="ws-result-truncated">
            {{ t('workspace.result.truncated') }}
          </span>
          <span v-if="notifyFailed" class="ws-badge is-err" data-testid="ws-result-notify-failed">
            {{ t('workspace.result.notifyFailed') }}
          </span>
          <span
            v-else-if="notifyTried && notifySent"
            class="ws-badge is-ok"
            data-testid="ws-result-notify-sent"
          >
            {{ t('workspace.result.notifySent') }}
          </span>
          <span v-if="sent === false" class="ws-badge is-neutral" data-testid="ws-result-not-sent">
            {{ t('workspace.result.notSent') }}
          </span>
          <span v-if="sent === true" class="ws-badge is-neutral" data-testid="ws-result-sent">
            {{ t('workspace.result.sent') }}
          </span>
          <span v-if="duplicate" class="ws-badge is-info" data-testid="ws-result-duplicate">
            {{ t('workspace.result.duplicate') }}
          </span>
          <span v-if="historySaved === false" class="ws-badge is-warn" data-testid="ws-result-not-saved">
            {{ t('workspace.result.historyNotSaved') }}
          </span>
          <span v-if="resultOutdated" class="ws-badge is-warn" data-testid="ws-result-outdated">
            {{ t('workspace.result.outdated') }}
          </span>
        </div>
        <div v-if="targetUrl" class="ws-result-target" data-testid="ws-result-target">
          <span class="ws-badge ws-method-badge" :class="targetMethod ? `is-${targetMethod}` : ''">{{ targetMethod || '—' }}</span>
          <span class="ws-result-target-url mono" :title="targetUrl">{{ targetUrl }}</span>
          <CopyButton :text="targetUrl" :title="t('workspace.result.copyTarget')" />
        </div>
        <p class="field-hint ws-result-note">
          {{ hasResult ? t('workspace.result.targetHint') : t('workspace.result.previewOnlyHint') }}
        </p>
      </div>

      <!-- 留档失败提示（已发出也不自动重发） -->
      <div v-if="showHistorySavedWarning" class="ws-inline-warning" role="alert" data-testid="ws-result-history-error">
        <Icon name="warning" :size="13" />
        <span>{{ t('workspace.result.historyFailed', { error: historyError }) }}</span>
      </div>

      <!-- 预览错误 / 警告 -->
      <div v-if="!hasResult && previewErrors.length > 0" class="ws-result-preview-errors" role="alert" data-testid="ws-result-preview-errors">
        <p class="ws-result-preview-errors-title">
          <Icon name="warning" :size="13" />
          {{ t('workspace.result.previewErrors', { count: previewErrors.length }) }}
        </p>
        <ul>
          <li v-for="(issue, index) in previewErrors" :key="`${issue.code}-${index}`">
            <code v-if="issue.field">{{ issue.field }}</code>
            <span>{{ issue.message }}</span>
            <span v-if="issue.hint" class="muted"> · {{ issue.hint }}</span>
          </li>
        </ul>
        <p class="field-hint">{{ t('workspace.result.previewBlocked') }}</p>
      </div>
      <div v-if="previewWarnings.length > 0 && (!hasResult || resultOutdated)" class="ws-inline-warning is-soft" data-testid="ws-result-preview-warnings">
        <Icon name="info" :size="13" />
        <span>{{ t('workspace.result.previewWarnings', { count: previewWarnings.length }) }}</span>
      </div>

      <!-- 页签 -->
      <div class="ws-result-tabs" role="tablist" :aria-label="pageTitle">
        <button
          type="button"
          role="tab"
          class="re-tab"
          :class="{ 'is-active': activeTab === 'body' }"
          :aria-selected="activeTab === 'body'"
          data-testid="ws-result-tab-body"
          @click="selectTab('body')"
        >
          {{ t('workspace.result.tabBody') }}
        </button>
        <button
          type="button"
          role="tab"
          class="re-tab"
          :class="{ 'is-active': activeTab === 'headers' }"
          :aria-selected="activeTab === 'headers'"
          data-testid="ws-result-tab-headers"
          @click="selectTab('headers')"
        >
          {{ t('workspace.result.tabHeaders') }}
          <span v-if="responseHeaderPairs.length" class="http-tab-count">{{ responseHeaderPairs.length }}</span>
        </button>
        <button
          type="button"
          role="tab"
          class="re-tab"
          :class="{ 'is-active': activeTab === 'request' }"
          :aria-selected="activeTab === 'request'"
          data-testid="ws-result-tab-request"
          @click="selectTab('request')"
        >
          {{ t('workspace.result.tabRequest') }}
        </button>
        <button
          type="button"
          role="tab"
          class="re-tab"
          :class="{ 'is-active': activeTab === 'steps' }"
          :aria-selected="activeTab === 'steps'"
          data-testid="ws-result-tab-steps"
          @click="selectTab('steps')"
        >
          {{ t('workspace.result.tabSteps') }}
          <span v-if="steps.length" class="http-tab-count">{{ steps.length }}</span>
        </button>
      </div>

      <!-- 响应体 -->
      <div v-if="activeTab === 'body'" class="ws-result-panel" role="tabpanel">
        <div v-if="hasResult" class="ws-result-body-bar">
          <div class="ws-result-search">
            <a-input
              v-model:value="searchText"
              size="small"
              allow-clear
              :placeholder="t('workspace.result.searchPlaceholder')"
              :aria-label="t('workspace.result.searchLabel')"
              data-testid="ws-result-search"
            >
              <template #prefix><Icon name="search" :size="12" /></template>
            </a-input>
            <template v-if="searchText">
              <span class="ws-result-match-count" data-testid="ws-result-match-count">
                {{ matchCount > 0 ? `${currentMatch + 1} / ${matchCount}` : t('workspace.result.noMatch') }}
              </span>
              <button
                type="button"
                class="ws-icon-btn"
                :disabled="matchCount === 0"
                :aria-label="t('workspace.result.prevMatch')"
                data-testid="ws-result-prev-match"
                @click="stepMatch(-1)"
              >
                <Icon name="chevron-left" :size="14" />
              </button>
              <button
                type="button"
                class="ws-icon-btn"
                :disabled="matchCount === 0"
                :aria-label="t('workspace.result.nextMatch')"
                data-testid="ws-result-next-match"
                @click="stepMatch(1)"
              >
                <Icon name="chevron-right" :size="14" />
              </button>
            </template>
          </div>
          <div class="ws-result-body-actions">
            <button
              v-if="bodyIsJson"
              type="button"
              class="ws-ghost-btn is-compact"
              :data-testid="'ws-result-format-toggle'"
              :aria-pressed="bodyMode === 'pretty'"
              @click="bodyMode = bodyMode === 'pretty' ? 'raw' : 'pretty'"
            >
              <Icon name="activity" :size="12" />
              {{ bodyMode === 'pretty' ? t('workspace.result.viewRaw') : t('workspace.result.viewPretty') }}
            </button>
            <CopyButton
              v-if="rawBody"
              :text="rawBody"
              :title="t('workspace.result.copyRawBody')"
            />
            <CopyButton
              v-if="rawBody && displayBody !== rawBody"
              :text="displayBody"
              :title="t('workspace.result.copyPrettyBody')"
            />
          </div>
        </div>

        <template v-if="hasResult">
          <div
            v-if="rawBody !== null && rawBody !== ''"
            class="ws-result-body-wrap"
            data-testid="ws-result-body"
          >
            <!-- 搜索时：安全 spans 高亮；不解析/不执行响应内容 -->
            <pre v-if="searchText" ref="bodyPreRef" class="ws-result-pre"><template v-for="(segment, index) in searchSegments" :key="index"><mark v-if="segment.match !== null" :class="{ 'is-current': segment.match === currentMatch }" :data-current-match="segment.match === currentMatch" :data-match-index="segment.match">{{ segment.text }}</mark><template v-else>{{ segment.text }}</template></template></pre>
            <!-- 未搜索：JSON 格式化走 CodeBlock（安全高亮），原文走 pre -->
            <CodeBlock
              v-else-if="bodyIsJson && bodyMode === 'pretty'"
              :text="rawBody"
              language="json"
              :copyable="false"
            />
            <pre v-else class="ws-result-pre">{{ displayBody }}</pre>
            <p v-if="bodyTruncated" class="field-hint ws-result-truncated-hint">
              {{ t('workspace.result.truncatedHint', { bytes: bodyBytes }) }}
            </p>
          </div>
          <p v-else-if="rawBody === ''" class="ws-empty-inline" data-testid="ws-result-body-empty">
            {{ t('workspace.result.bodyEmpty') }}
          </p>
          <p v-else class="ws-empty-inline" data-testid="ws-result-body-missing">
            {{ t('workspace.result.bodyMissing') }}
          </p>
        </template>
        <p v-else class="ws-empty-inline" data-testid="ws-result-body-not-sent">
          {{ t('workspace.result.notSentYet') }}
        </p>
      </div>

      <!-- 响应头 -->
      <div v-else-if="activeTab === 'headers'" class="ws-result-panel" role="tabpanel">
        <div v-if="responseHeaderPairs.length > 0" class="ws-result-headers" data-testid="ws-result-headers">
          <div class="ws-result-headers-bar">
            <span class="muted">{{ t('workspace.result.responseHeadersCount', { count: responseHeaderPairs.length }) }}</span>
            <CopyButton :text="responseHeadersText" :title="t('workspace.result.copyHeaders')" />
          </div>
          <div class="ws-header-table">
            <div v-for="(pair, index) in responseHeaderPairs" :key="`${pair.name}-${index}`" class="ws-header-row">
              <span class="ws-header-name mono">{{ pair.name }}</span>
              <span class="ws-header-value mono">{{ pair.value }}</span>
            </div>
          </div>
        </div>
        <p v-else class="ws-empty-inline" data-testid="ws-result-headers-empty">
          {{ t('workspace.result.noResponseHeaders') }}
        </p>
      </div>

      <!-- 实际请求配置 -->
      <div v-else-if="activeTab === 'request'" class="ws-result-panel" role="tabpanel">
        <div v-if="!hasResult" class="ws-inline-warning is-soft" data-testid="ws-result-preview-note">
          <Icon name="info" :size="13" />
          {{ t('workspace.result.previewNote') }}
        </div>

        <section v-if="previewVariables.length > 0" class="ws-resolved-block" data-testid="ws-result-variables">
          <div class="ws-resolved-head">
            <h4 class="ws-resolved-title">{{ t('workspace.result.variablesTitle', { count: previewVariables.length }) }}</h4>
          </div>
          <div class="ws-header-table">
            <div class="ws-header-row ws-var-head">
              <span>{{ t('workspace.variables.name') }}</span>
              <span>{{ t('workspace.variables.value') }}</span>
              <span>{{ t('workspace.variables.scope') }}</span>
            </div>
            <div v-for="(entry, index) in previewVariables" :key="`${entry.scope}-${entry.name}-${index}`" class="ws-header-row ws-var-row">
              <span class="ws-header-name mono">{{ entry.name }}</span>
              <span class="ws-header-value mono">{{ entry.value }}</span>
              <span class="ws-meta-chip">{{ variableScopeLabel(entry.scope) }}</span>
            </div>
          </div>
        </section>

        <template v-if="resolvedBlocks.length > 0">
          <section
            v-for="block in resolvedBlocks"
            :key="block.key"
            class="ws-resolved-block"
            :data-testid="`ws-resolved-${block.key}`"
          >
            <div class="ws-resolved-head">
              <h4 class="ws-resolved-title">{{ block.label }}</h4>
              <span class="ws-badge ws-method-badge" :class="`is-${block.request.method}`">{{ block.request.method }}</span>
              <span class="ws-resolved-url mono" :title="block.request.url">{{ block.request.url }}</span>
              <CopyButton :text="block.request.url" :title="t('workspace.result.copyTarget')" />
            </div>

            <div class="ws-resolved-meta">
              <span class="ws-meta-chip">
                {{ t('workspace.result.optionTimeout') }}: {{ block.request.options.timeoutMs === null ? t('workspace.options.inherit') : `${block.request.options.timeoutMs} ms` }}
              </span>
              <span class="ws-meta-chip">
                {{ t('workspace.result.optionRedirect') }}: {{ block.request.options.redirect ?? t('workspace.options.inherit') }}
              </span>
              <span class="ws-meta-chip">
                {{ t('workspace.result.optionInsecure') }}: {{ block.request.options.insecure === null ? t('workspace.options.inherit') : block.request.options.insecure ? t('workspace.result.yes') : t('workspace.result.no') }}
              </span>
              <span v-if="block.request.options.proxy" class="ws-meta-chip">
                {{ t('workspace.result.optionProxy') }}: {{ block.request.options.proxy }}
              </span>
              <span v-if="block.request.options.proxyAuthorization" class="ws-meta-chip">
                {{ t('workspace.result.optionProxyAuth') }}: {{ t('workspace.result.set') }}
              </span>
            </div>

            <div v-if="block.request.headers.length > 0" class="ws-resolved-headers">
              <p class="ws-sub-title">{{ t('workspace.result.finalHeaders', { count: block.request.headers.length }) }}</p>
              <div class="ws-header-table">
                <div v-for="(header, index) in block.request.headers" :key="`${header.name}-${index}`" class="ws-header-row">
                  <span class="ws-header-name mono">{{ header.name }}</span>
                  <span class="ws-header-value mono">{{ header.value }}</span>
                </div>
              </div>
            </div>
            <p v-else class="field-hint">{{ t('workspace.result.noHeaders') }}</p>

            <template v-if="block.request.body !== null">
              <p class="ws-sub-title">{{ t('workspace.result.finalBody') }}</p>
              <CodeBlock :text="block.request.body" :copyable="true" :empty="t('workspace.result.bodyEmpty')" />
            </template>

            <div v-if="block.key === 'main' && block.request.headerPlan.length > 0" class="ws-header-plan">
              <p class="ws-sub-title">{{ t('workspace.result.headerPlan') }}</p>
              <div class="ws-plan-table">
                <div class="ws-plan-head">
                  <span>{{ t('workspace.result.planHeader') }}</span>
                  <span>{{ t('workspace.result.planAction') }}</span>
                  <span>{{ t('workspace.result.planReason') }}</span>
                </div>
                <div v-for="(plan, index) in block.request.headerPlan" :key="index" class="ws-plan-row">
                  <span class="mono ws-plan-name">{{ plan.name }}<template v-if="plan.value">: {{ plan.value }}</template></span>
                  <span class="ws-badge is-neutral ws-plan-action">{{ t(`workspace.result.plan.${plan.action}`) }}</span>
                  <span class="muted">{{ plan.reason }}</span>
                </div>
              </div>
            </div>

            <div class="ws-curl-export">
              <div class="ws-curl-export-row">
                <span class="ws-sub-title">{{ t('workspace.result.actualCurl') }}</span>
                <CopyButton :text="block.request.actualCurl" :title="t('workspace.copy.actual')" />
              </div>
              <CodeBlock :text="block.request.actualCurl" language="bash" :copyable="false" />
              <div class="ws-curl-export-row">
                <span class="ws-sub-title">{{ t('workspace.result.templateCurl') }}</span>
                <CopyButton :text="block.request.templateCurl" :title="t('workspace.copy.template')" />
              </div>
              <CodeBlock :text="block.request.templateCurl" language="bash" :copyable="false" />
            </div>
          </section>
        </template>

        <!-- 没有已解析配置时，退回到步骤里的请求记录 -->
        <template v-else-if="requestHeaderPairs.length > 0 || observedRequestBody !== null || steps.some((step) => step.request)">
          <section class="ws-resolved-block">
            <div class="ws-resolved-head">
              <h4 class="ws-resolved-title">{{ t('workspace.result.observedRequest') }}</h4>
              <span v-if="targetMethod" class="ws-badge ws-method-badge" :class="`is-${targetMethod}`">{{ targetMethod }}</span>
              <span class="ws-resolved-url mono">{{ targetUrl }}</span>
            </div>
            <div v-if="requestHeaderPairs.length > 0" class="ws-resolved-headers">
              <p class="ws-sub-title">{{ t('workspace.result.observedHeaders', { count: requestHeaderPairs.length }) }}</p>
              <div class="ws-header-table">
                <div v-for="(pair, index) in requestHeaderPairs" :key="`${pair.name}-${index}`" class="ws-header-row">
                  <span class="ws-header-name mono">{{ pair.name }}</span>
                  <span class="ws-header-value mono">{{ pair.value }}</span>
                </div>
              </div>
            </div>
            <template v-if="observedRequestBody !== null">
              <p class="ws-sub-title">{{ t('workspace.result.observedBody') }}</p>
              <CodeBlock :text="observedRequestBody" :copyable="true" :empty="t('workspace.result.bodyEmpty')" />
            </template>
          </section>
        </template>
        <p v-else class="ws-empty-inline" data-testid="ws-result-request-empty">
          {{ t('workspace.result.noRequestConfig') }}
        </p>

        <div v-if="previewErrors.length > 0" class="ws-result-preview-errors" role="alert">
          <p class="ws-result-preview-errors-title">
            <Icon name="warning" :size="13" />
            {{ t('workspace.result.previewErrors', { count: previewErrors.length }) }}
          </p>
          <ul>
            <li v-for="(issue, index) in previewErrors" :key="`${issue.code}-${index}`">
              <code v-if="issue.field">{{ issue.field }}</code>
              <span>{{ issue.message }}</span>
              <span v-if="issue.hint" class="muted"> · {{ issue.hint }}</span>
            </li>
          </ul>
        </div>
        <div v-if="previewWarnings.length > 0" class="ws-inline-warning is-soft">
          <Icon name="info" :size="13" />
          <span>{{ t('workspace.result.previewWarnings', { count: previewWarnings.length }) }}</span>
        </div>
      </div>

      <!-- 步骤 -->
      <div v-else-if="activeTab === 'steps'" class="ws-result-panel" role="tabpanel">
        <div v-if="steps.length > 0" class="ws-steps" data-testid="ws-result-steps">
          <div v-for="(step, index) in steps" :key="stepKeyOf(step, index)" class="ws-step" :class="{ 'is-open': isStepExpanded(step, index) }">
            <button
              type="button"
              class="ws-step-head"
              :aria-expanded="isStepExpanded(step, index)"
              :data-testid="`ws-step-${step.key || index}`"
              @click="toggleStep(step, index)"
            >
              <span class="ws-step-dot" :class="stepTone(step.status)" aria-hidden="true" />
              <span class="ws-step-title">{{ step.title || step.key }}</span>
              <span class="ws-badge is-neutral ws-step-status" :class="stepTone(step.status)">{{ t(stepStatusKey(step.status)) }}</span>
              <span v-if="step.durationMs !== null && step.durationMs !== undefined" class="ws-metric ws-step-duration">{{ step.durationMs }} ms</span>
              <span class="ws-step-detail">{{ step.detail }}</span>
              <Icon :name="isStepExpanded(step, index) ? 'chevron-down' : 'chevron-right'" :size="13" class="ws-step-chevron" />
            </button>

            <div v-if="isStepExpanded(step, index)" class="ws-step-body">
              <template v-if="step.request">
                <p class="ws-sub-title">{{ t('workspace.result.stepRequest') }}</p>
                <div class="ws-step-request-line">
                  <span class="ws-badge ws-method-badge" :class="`is-${step.request.method}`">{{ step.request.method }}</span>
                  <span class="mono ws-step-url">{{ step.request.url }}</span>
                  <CopyButton :text="step.request.url" />
                </div>
                <div v-if="headerPairs(step.request.headers).length > 0" class="ws-header-table">
                  <div v-for="(pair, headerIndex) in headerPairs(step.request.headers)" :key="`${pair.name}-${headerIndex}`" class="ws-header-row">
                    <span class="ws-header-name mono">{{ pair.name }}</span>
                    <span class="ws-header-value mono">{{ pair.value }}</span>
                  </div>
                </div>
                <template v-if="step.request.body !== null && step.request.body !== undefined && step.request.body !== ''">
                  <p class="ws-sub-title">{{ t('workspace.result.stepRequestBody') }}</p>
                  <pre class="ws-result-pre is-compact">{{ step.request.body }}</pre>
                </template>
              </template>

              <template v-if="step.response">
                <p class="ws-sub-title">{{ t('workspace.result.stepResponse') }}</p>
                <div class="ws-step-response-meta">
                  <span v-if="step.response.status !== null && step.response.status !== undefined" class="ws-badge" :class="parseStatus(step.response.status)">HTTP {{ step.response.status }}</span>
                  <span v-if="step.response.durationMs !== null && step.response.durationMs !== undefined" class="ws-metric">{{ step.response.durationMs }} ms</span>
                  <span v-if="step.response.truncated" class="ws-badge is-warn">{{ t('workspace.result.truncated') }}</span>
                  <span v-if="step.response.aborted" class="ws-badge is-warn">{{ t('workspace.result.aborted') }}</span>
                  <span v-if="step.response.error" class="ws-badge is-err">{{ t('workspace.result.stepError') }}</span>
                </div>
                <p v-if="step.response.error" class="ws-result-error-text">{{ step.response.error }}</p>
                <div v-if="headerPairs(step.response.headers).length > 0" class="ws-header-table">
                  <div v-for="(pair, headerIndex) in headerPairs(step.response.headers)" :key="`${pair.name}-${headerIndex}`" class="ws-header-row">
                    <span class="ws-header-name mono">{{ pair.name }}</span>
                    <span class="ws-header-value mono">{{ pair.value }}</span>
                  </div>
                </div>
                <template v-if="step.response.body">
                  <p class="ws-sub-title">{{ t('workspace.result.stepResponseBody') }}</p>
                  <pre class="ws-result-pre is-compact" data-testid="ws-step-response-body">{{ step.response.body }}</pre>
                </template>
              </template>

              <p v-if="!step.request && !step.response" class="field-hint">{{ t('workspace.result.stepNoDetail') }}</p>
            </div>
          </div>
        </div>
        <p v-else class="ws-empty-inline" data-testid="ws-result-steps-empty">
          {{ t('workspace.result.noSteps') }}
        </p>
      </div>
    </template>
  </div>
</template>

<style scoped>
.response-viewer {
  display: flex;
  flex-direction: column;
  gap: 9px;
  min-width: 0;
  min-height: 0;
}
.ws-result-sending {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 12px;
  border: 1px solid var(--accent);
  border-radius: var(--radius-md);
  background: var(--accent-soft);
}
.ws-result-sending-title {
  margin: 0 0 2px;
  font-weight: 600;
  font-size: 12.5px;
}
.ws-result-sending .field-hint {
  margin: 0;
}
.ws-spinner {
  width: 18px;
  height: 18px;
  flex: none;
  border: 2px solid var(--accent-soft);
  border-top-color: var(--accent);
  border-radius: 50%;
  animation: ws-spin 0.8s linear infinite;
}
.ws-result-error {
  padding: 10px 12px;
  border: 1px solid var(--err);
  border-radius: var(--radius-md);
  background: var(--err-soft);
  color: var(--err);
}
.ws-result-error-title {
  display: flex;
  align-items: center;
  gap: 5px;
  margin: 0 0 4px;
  font-weight: 600;
  font-size: 12.5px;
}
.ws-result-error-text {
  margin: 0 0 4px;
  font-family: var(--font-mono);
  font-size: 12px;
  line-height: 1.55;
  overflow-wrap: anywhere;
  white-space: pre-wrap;
}
.ws-result-empty {
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  text-align: center;
  gap: 4px;
  padding: 28px 16px;
  color: var(--text-secondary);
}
.ws-result-empty-icon {
  width: 42px;
  height: 42px;
  display: flex;
  align-items: center;
  justify-content: center;
  border-radius: 12px;
  background: var(--fill);
  color: var(--text-tertiary);
  margin-bottom: 4px;
}
.ws-result-empty-title {
  margin: 0;
  font-size: 13px;
  font-weight: 600;
  color: var(--text);
}
.ws-result-empty .field-hint {
  margin: 0;
  max-width: 46ch;
}
.ws-result-summary {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 9px 11px;
  border: 1px solid var(--border);
  border-radius: var(--radius-md);
  background: var(--bg-secondary);
}
.ws-result-summary-main {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 5px 7px;
}
.ws-metric {
  display: inline-flex;
  align-items: center;
  gap: 3px;
  font-size: 11.5px;
  color: var(--text-secondary);
  font-variant-numeric: tabular-nums;
}
.ws-result-target {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
  padding: 5px 7px;
  border-radius: var(--radius-sm);
  background: var(--panel);
  border: 1px solid var(--border);
}
.ws-result-target-url {
  flex: 1 1 auto;
  min-width: 0;
  font-size: 11.5px;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.ws-result-note {
  margin: 0;
}
.ws-result-tabs {
  display: flex;
  flex-wrap: wrap;
  gap: 2px;
  border-bottom: 1px solid var(--border);
  padding-bottom: 2px;
}
.re-tab {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 5px 10px;
  min-height: 30px;
  border: none;
  border-bottom: 2px solid transparent;
  border-radius: 7px 7px 0 0;
  background: transparent;
  color: var(--text-secondary);
  font-family: inherit;
  font-size: 12px;
  cursor: pointer;
}
.re-tab:hover {
  background: var(--fill);
  color: var(--text);
}
.re-tab.is-active {
  color: var(--accent);
  border-bottom-color: var(--accent);
  font-weight: 550;
}
.ws-result-panel {
  display: flex;
  flex-direction: column;
  gap: 8px;
  min-width: 0;
}
.ws-result-body-bar {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
}
.ws-result-search {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 4px;
  flex: 1 1 220px;
  max-width: 420px;
}
.ws-result-search :deep(.ant-input-affix-wrapper) {
  min-width: 130px;
}
.ws-result-match-count {
  font-size: 11px;
  color: var(--text-secondary);
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
}
.ws-result-body-actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 2px;
}
.ws-result-body-wrap {
  display: flex;
  flex-direction: column;
  gap: 4px;
  min-width: 0;
}
.ws-result-pre {
  margin: 0;
  padding: 12px 14px;
  border: 1px solid var(--code-border);
  border-radius: 10px;
  background: var(--code-bg);
  color: var(--code-text);
  font-family: var(--font-mono);
  font-size: 12px;
  line-height: 1.6;
  tab-size: 2;
  white-space: pre-wrap;
  overflow-wrap: anywhere;
  max-height: 460px;
  overflow: auto;
}
.ws-result-pre.is-compact {
  max-height: 240px;
  padding: 8px 10px;
  font-size: 11.5px;
}
.ws-result-pre mark {
  background: var(--warn-soft);
  color: inherit;
  border-radius: 2px;
  padding: 0 1px;
}
.ws-result-pre mark.is-current {
  background: var(--warn);
  color: #fff;
}
.ws-result-truncated-hint {
  margin: 0;
}
.ws-empty-inline {
  margin: 0;
  padding: 14px 12px;
  border: 1px dashed var(--border-strong);
  border-radius: var(--radius-md);
  font-size: 12px;
  color: var(--text-secondary);
  text-align: center;
}
.ws-result-headers,
.ws-resolved-headers {
  display: flex;
  flex-direction: column;
  gap: 6px;
  min-width: 0;
}
.ws-result-headers-bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  font-size: 11.5px;
}
.ws-header-table {
  display: flex;
  flex-direction: column;
  border: 1px solid var(--border);
  border-radius: var(--radius-sm);
  overflow: hidden;
  background: var(--panel);
  max-height: 260px;
  overflow-y: auto;
}
.ws-header-row {
  display: grid;
  grid-template-columns: minmax(90px, 0.55fr) minmax(0, 1.45fr);
  gap: 8px;
  padding: 4px 9px;
  border-bottom: 1px solid var(--border);
  font-size: 11.5px;
  line-height: 1.5;
  min-width: 0;
}
.ws-header-row:last-child {
  border-bottom: none;
}
.ws-header-name {
  color: var(--text-secondary);
  overflow-wrap: anywhere;
}
.ws-header-value {
  overflow-wrap: anywhere;
  white-space: pre-wrap;
}
.ws-result-preview-errors {
  padding: 9px 11px;
  border: 1px solid var(--err);
  border-radius: var(--radius-md);
  background: var(--err-soft);
  color: var(--err);
  font-size: 12px;
}
.ws-result-preview-errors-title {
  display: flex;
  align-items: center;
  gap: 5px;
  margin: 0 0 4px;
  font-weight: 600;
}
.ws-result-preview-errors ul {
  margin: 0;
  padding-left: 17px;
  display: flex;
  flex-direction: column;
  gap: 3px;
  line-height: 1.55;
}
.ws-result-preview-errors code {
  font-family: var(--font-mono);
  font-size: 10.5px;
  margin-right: 4px;
  opacity: 0.85;
}
.ws-resolved-block {
  display: flex;
  flex-direction: column;
  gap: 7px;
  padding: 10px;
  border: 1px solid var(--border);
  border-radius: var(--radius-md);
  background: var(--panel);
  min-width: 0;
}
.ws-resolved-head {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 5px;
  min-width: 0;
}
.ws-resolved-title {
  margin: 0;
  font-size: 12px;
  font-weight: 600;
}
.ws-resolved-url {
  flex: 1 1 180px;
  min-width: 0;
  font-size: 11.5px;
  overflow-wrap: anywhere;
}
.ws-resolved-meta {
  display: flex;
  flex-wrap: wrap;
  gap: 4px;
}
.ws-meta-chip {
  font-size: 10.5px;
  padding: 1px 6px;
  border-radius: 5px;
  background: var(--fill);
  color: var(--text-secondary);
  font-variant-numeric: tabular-nums;
}
.ws-sub-title {
  margin: 4px 0 2px;
  font-size: 11px;
  font-weight: 600;
  color: var(--text-secondary);
  letter-spacing: 0.02em;
}
.ws-curl-export {
  display: flex;
  flex-direction: column;
  gap: 3px;
  min-width: 0;
}
.ws-curl-export-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}
.ws-header-plan {
  display: flex;
  flex-direction: column;
  gap: 3px;
}
.ws-plan-table {
  display: flex;
  flex-direction: column;
  border: 1px solid var(--border);
  border-radius: var(--radius-sm);
  overflow: hidden;
  font-size: 11.5px;
}
.ws-plan-head,
.ws-plan-row {
  display: grid;
  grid-template-columns: minmax(140px, 1.2fr) 72px minmax(100px, 1fr);
  gap: 7px;
  padding: 4px 8px;
  align-items: start;
}
.ws-plan-head {
  background: var(--bg-secondary);
  color: var(--text-tertiary);
  font-size: 10.5px;
  text-transform: uppercase;
  letter-spacing: 0.04em;
}
.ws-plan-row {
  border-top: 1px solid var(--border);
}
.ws-plan-name {
  overflow-wrap: anywhere;
  font-size: 11px;
}
.ws-plan-action {
  justify-self: start;
}
.ws-steps {
  display: flex;
  flex-direction: column;
  gap: 5px;
}
.ws-step {
  border: 1px solid var(--border);
  border-radius: var(--radius-md);
  background: var(--panel);
  overflow: hidden;
}
.ws-step-head {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 5px 7px;
  width: 100%;
  padding: 7px 9px;
  border: none;
  background: transparent;
  color: var(--text);
  font-family: inherit;
  font-size: 12px;
  text-align: left;
  cursor: pointer;
}
.ws-step-head:hover {
  background: var(--fill);
}
.ws-step-dot {
  width: 8px;
  height: 8px;
  flex: none;
  border-radius: 50%;
  background: var(--text-tertiary);
}
.ws-step-dot.is-ok {
  background: var(--ok);
}
.ws-step-dot.is-err {
  background: var(--err);
}
.ws-step-dot.is-warn {
  background: var(--warn);
}
.ws-step-dot.is-info {
  background: var(--accent);
}
.ws-step-title {
  font-weight: 600;
  flex: none;
}
.ws-step-detail {
  flex: 1 1 160px;
  min-width: 0;
  color: var(--text-secondary);
  font-size: 11.5px;
  overflow-wrap: anywhere;
}
.ws-step-duration {
  flex: none;
}
.ws-step-chevron {
  flex: none;
  color: var(--text-tertiary);
}
.ws-step-body {
  display: flex;
  flex-direction: column;
  gap: 5px;
  padding: 4px 10px 10px;
  border-top: 1px solid var(--border);
  background: var(--bg);
  min-width: 0;
}
.ws-step-request-line {
  display: flex;
  align-items: center;
  gap: 5px;
  min-width: 0;
}
.ws-step-url {
  flex: 1 1 auto;
  min-width: 0;
  font-size: 11.5px;
  overflow-wrap: anywhere;
}
.ws-step-response-meta {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 5px;
}
</style>
