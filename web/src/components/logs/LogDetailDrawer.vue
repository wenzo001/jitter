<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import type { LogDetail, LogSummary } from '@/types/task'
import { localizeBackendMessage } from '@/api/client'
import { useLogsStore } from '@/stores/logs'
import CodeBlock from '@/components/common/CodeBlock.vue'
import CopyButton from '@/components/common/CopyButton.vue'

const props = defineProps<{
  open: boolean
  logId: number | null
}>()

const emit = defineEmits<{
  'update:open': [value: boolean]
}>()

const { t } = useI18n()

const logs = useLogsStore()
const detail = ref<LogDetail | null>(null)
const loading = ref(false)
const error = ref('')

const title = computed(() =>
  detail.value
    ? t('logDetail.titleWithId', { id: detail.value.id })
    : props.logId
      ? t('logDetail.titleWithId', { id: props.logId })
      : t('logDetail.title'),
)

// 请求代际：A→B 快速切换时，迟到的 A 响应必须被丢弃，不能覆盖 B。
let generation = 0

watch(
  () => [props.open, props.logId] as const,
  async ([open, id]) => {
    const myGeneration = ++generation
    if (!open || !id) {
      detail.value = null
      loading.value = false
      error.value = ''
      return
    }
    loading.value = true
    error.value = ''
    detail.value = null
    try {
      const data = await logs.loadDetail(id)
      if (myGeneration !== generation) return
      if (data) detail.value = data
      else error.value = t('logDetail.loadFailed')
    } catch (err) {
      if (myGeneration !== generation) return
      const message = err instanceof Error ? err.message : String(err)
      error.value = localizeBackendMessage(message)
    } finally {
      if (myGeneration === generation) loading.value = false
    }
  },
  { immediate: true },
)

defineExpose({ detail, loading, error })

function summaryOf(log: LogSummary): string {
  return `${log.request_method ?? ''} ${log.request_url ?? ''}`.trim()
}

function notifySummary(notify: LogSummary): string {
  return `${notify.request_method ?? ''} ${notify.request_url ?? ''}`.trim()
}

function notifySucceeded(notify: LogSummary): boolean {
  const status = notify.response_status
  return !notify.error && !notify.aborted && typeof status === 'number' && status >= 200 && status < 300
}
</script>

<template>
  <a-drawer
    :open="open"
    :title="title"
    size="min(680px, 92vw)"
    @update:open="emit('update:open', $event)"
  >
    <a-spin v-if="loading" />
    <a-alert v-else-if="error" type="error" :message="error" show-icon />
    <template v-else-if="detail">
      <div class="log-head" style="margin-bottom: 12px">
        <a-tag>{{ detail.kind }}</a-tag>
        <span class="muted">{{ new Date(detail.executed_at).toLocaleString() }}</span>
        <a-tag v-if="detail.response_status !== null" color="blue">{{ detail.response_status }}</a-tag>
        <span v-if="detail.duration_ms !== null" class="muted">{{ detail.duration_ms }} ms</span>
        <a-tag v-if="detail.matched" color="success">{{ $t('logDetail.matched') }}</a-tag>
        <a-tag v-else-if="detail.matched === 0" color="default">{{ $t('logDetail.notMatched') }}</a-tag>
      </div>

      <div v-if="summaryOf(detail)" class="detail-block">
        <div class="block-head">
          <h4>{{ $t('logDetail.request') }}</h4>
          <CopyButton :text="summaryOf(detail)" />
        </div>
        <pre>{{ summaryOf(detail) }}</pre>
      </div>
      <div v-if="detail.error" class="detail-block">
        <div class="block-head">
          <h4>{{ $t('logDetail.error') }}</h4>
          <CopyButton :text="detail.error" />
        </div>
        <pre style="color: var(--err)">{{ detail.error }}</pre>
      </div>
      <div v-if="detail.request_headers" class="detail-block">
        <h4>{{ $t('logDetail.requestHeaders') }}</h4>
        <CodeBlock :text="detail.request_headers" />
      </div>
      <div v-if="detail.request_body !== null" class="detail-block">
        <h4>{{ $t('logDetail.requestBody') }}</h4>
        <CodeBlock :text="detail.request_body" :empty="$t('logDetail.empty')" />
      </div>
      <div v-if="detail.response_status !== null" class="detail-block">
        <h4>{{ $t('logDetail.responseStatus') }}</h4>
        <pre>{{ detail.response_status }}</pre>
      </div>
      <div v-if="detail.response_headers" class="detail-block">
        <h4>{{ $t('logDetail.responseHeaders') }}</h4>
        <CodeBlock :text="detail.response_headers" />
      </div>
      <div v-if="detail.response_body !== null" class="detail-block">
        <h4>{{ $t('logDetail.responseBody') }}</h4>
        <CodeBlock :text="detail.response_body" :empty="$t('logDetail.empty')" />
      </div>

      <!-- 通知是另一条独立的请求，放到最后并单独分区，别和任务执行混在一起。 -->
      <section v-if="detail.notify" class="notify-section">
        <div class="notify-head">
          <span class="notify-title">{{ $t('logDetail.notifySectionTitle') }}</span>
          <a-tag :color="notifySucceeded(detail.notify) ? 'success' : 'error'" class="notify-state">
            {{ notifySucceeded(detail.notify) ? $t('logDetail.notifyStateSent') : $t('logDetail.notifyStateFailed') }}
          </a-tag>
          <span class="notify-hint muted">{{ $t('logDetail.notifySectionHint') }}</span>
        </div>
        <div v-if="notifySummary(detail.notify)" class="detail-block">
          <div class="block-head">
            <h4>{{ $t('logDetail.notifyRequest') }}</h4>
            <CopyButton :text="notifySummary(detail.notify)" />
          </div>
          <pre>{{ notifySummary(detail.notify) }}</pre>
        </div>
        <div v-if="detail.notify.error" class="detail-block">
          <div class="block-head">
            <h4>{{ $t('logDetail.notifyError') }}</h4>
            <CopyButton :text="detail.notify.error" />
          </div>
          <pre style="color: var(--err)">{{ detail.notify.error }}</pre>
        </div>
        <div v-if="detail.notify.response_status !== null" class="detail-block">
          <h4>{{ $t('logDetail.notifyResponse') }}</h4>
          <pre>{{ detail.notify.response_status }} · {{ detail.notify.duration_ms ?? 0 }} ms</pre>
        </div>
        <div v-if="detail.notify.response_body !== null && detail.notify.response_body !== undefined" class="detail-block">
          <h4>{{ $t('logDetail.notifyBody') }}</h4>
          <CodeBlock :text="detail.notify.response_body" :empty="$t('logDetail.empty')" />
        </div>
      </section>
    </template>
  </a-drawer>
</template>

<style scoped>
/* 小标题 + 右侧「复制」按钮排一行。 */
.block-head {
  display: flex;
  align-items: center;
  gap: 8px;
  margin-bottom: 4px;
}

.block-head h4 {
  margin: 0;
}

/* 通知分区：跟上面的任务执行记录明确分开。 */
.notify-section {
  margin-top: 18px;
  padding: 12px 14px 4px;
  border: 1px solid var(--border);
  border-radius: 10px;
  background: var(--bg-secondary);
}

.notify-head {
  display: flex;
  flex-direction: column;
  gap: 2px;
  margin-bottom: 10px;
}

.notify-title {
  font-size: 13px;
  font-weight: 600;
}

.notify-hint {
  font-size: 12px;
  line-height: 1.6;
}
</style>
