<script setup lang="ts">
/**
 * 运行日志面板：后台的运行日志按天落盘，这里可以随时回看、复制内容。
 *
 * 大文件按字节偏移分页读取（服务端限制单次最多 512KB），
 * 「加载更多」继续往后读，「回到开头」重新读第一段。
 */
import { computed, nextTick, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { useClipboard } from '@vueuse/core'
import { listRuntimeLogs, readRuntimeLog } from '@/api/system'
import type { LogFileInfo } from '@/types/system'
import Icon from '@/components/common/Icon.vue'

const props = defineProps<{ open: boolean }>()
const emit = defineEmits<{ 'update:open': [value: boolean] }>()

const { t } = useI18n()
const { copy } = useClipboard()

const CHUNK_BYTES = 64 * 1024
/** 分块读取总量上限：再愿意翻也不能把几十 MB 全拖进浏览器。 */
const MAX_TOTAL_BYTES = 2 * 1024 * 1024

const dir = ref('')
const retentionDays = ref(0)
const files = ref<LogFileInfo[]>([])
const current = ref('')
const content = ref('')
const nextOffset = ref(0)
const totalSize = ref(0)
const loading = ref(false)
const reading = ref(false)
const error = ref('')
const truncated = ref(false)
const logView = ref<HTMLElement | null>(null)

/**
 * 在途读取失效（阶段 9）：关闭弹窗 / 切换文件都会推进 epoch，
 * 晚到的分块发现自己已经不是当前轮次，直接丢弃，不再 append。
 */
let readEpoch = 0

/**
 * 列表请求轮次：每次 loadFiles（打开 / 刷新）都会推进，关闭弹窗同样推进。
 * 晚到的列表响应发现已不是当前轮次，就不再写状态、不再触发读取，
 * 防止关闭重开或连续刷新时旧响应覆盖当前状态。
 */
let loadGeneration = 0

const currentFile = computed(() => files.value.find((file) => file.name === current.value) ?? null)

const hasMore = computed(
  () => !truncated.value && nextOffset.value > 0 && nextOffset.value < totalSize.value,
)

function formatSize(size: number): string {
  if (size < 1024) return `${size} B`
  if (size < 1024 * 1024) return `${(size / 1024).toFixed(1)} KB`
  return `${(size / 1024 / 1024).toFixed(2)} MB`
}

function formatTime(ms: number): string {
  if (!ms) return '—'
  return new Date(ms).toLocaleString()
}

async function loadFiles(): Promise<void> {
  const gen = (loadGeneration += 1)
  loading.value = true
  error.value = ''
  try {
    const data = await listRuntimeLogs()
    // 迟到列表响应：弹窗已关闭重开 / 又发起了新一轮加载，这一轮作废。
    if (gen !== loadGeneration) return
    dir.value = data.dir ?? ''
    retentionDays.value = data.retentionDays ?? 0
    files.value = data.files ?? []
    const keep = files.value.find((file) => file.name === current.value)
    const next = keep?.name ?? files.value[0]?.name ?? ''
    if (next !== current.value && next) {
      // 交给 watch(current) 统一做失效 + 重读，避免双路读取互相作废。
      current.value = next
    } else if (next) {
      await readFrom(0)
    } else {
      readEpoch += 1
      reading.value = false
      content.value = ''
      nextOffset.value = 0
      totalSize.value = 0
      truncated.value = false
    }
  } catch (e) {
    if (gen !== loadGeneration) return
    error.value = e instanceof Error ? e.message : String(e)
  } finally {
    if (gen === loadGeneration) loading.value = false
  }
}

async function readFrom(offset: number): Promise<void> {
  if (!current.value) return
  if (offset >= MAX_TOTAL_BYTES) {
    truncated.value = true
    return
  }
  if (offset === 0) {
    readEpoch += 1
    truncated.value = false
  }
  const epoch = readEpoch
  const name = current.value
  reading.value = true
  error.value = ''
  try {
    const chunk = await readRuntimeLog(name, offset, CHUNK_BYTES)
    // 迟到响应：弹窗已关 / 已切到别的文件，这一轮作废。
    if (epoch !== readEpoch || current.value !== name) return
    content.value = offset === 0 ? chunk.content : content.value + chunk.content
    // 重新读取第一页（打开弹窗 / 切换文件 / 刷新）时回到顶部。
    if (offset === 0) {
      void nextTick(() => {
        if (logView.value) logView.value.scrollTop = 0
      })
    }
    nextOffset.value = Math.min(chunk.next_offset, MAX_TOTAL_BYTES)
    totalSize.value = chunk.size
    if (nextOffset.value >= MAX_TOTAL_BYTES && nextOffset.value < chunk.size) {
      truncated.value = true
    }
  } catch (e) {
    if (epoch !== readEpoch) return
    error.value = e instanceof Error ? e.message : String(e)
  } finally {
    if (epoch === readEpoch) reading.value = false
  }
}

async function loadMore(): Promise<void> {
  if (!hasMore.value) return
  await readFrom(nextOffset.value)
}

async function reload(): Promise<void> {
  await loadFiles()
}

async function copyAll(): Promise<void> {
  // 剪贴板不可用时忽略：内容仍在框里，用户可以手动选中。
  await copy(content.value)
}

watch(
  () => props.open,
  (open) => {
    if (open) {
      readEpoch += 1
      void loadFiles()
      return
    }
    // 关闭即作废在途读取与在途列表请求，并复位 spinner，避免重开时卡在转圈。
    loadGeneration += 1
    readEpoch += 1
    reading.value = false
    loading.value = false
  },
)

watch(current, (name, previous) => {
  if (!name || name === previous) return
  readEpoch += 1
  reading.value = false
  content.value = ''
  nextOffset.value = 0
  truncated.value = false
  void readFrom(0)
})

/** 下拉框的值可能是 undefined，统一转成字符串。 */
function onSelectChange(value: unknown): void {
  current.value = typeof value === 'string' ? value : ''
}
</script>

<template>
  <a-modal
    :open="open"
    :title="$t('runtimeLogs.title')"
    width="min(980px, 96vw)"
    :footer="null"
    wrap-class-name="jit-modal-sheet runtime-logs-modal"
    @update:open="emit('update:open', $event)"
  >
    <div class="runtime-logs-body">
      <div class="log-toolbar">
        <a-select
          :value="current"
          :options="files.map((file) => ({ value: file.name, label: `${file.name}（${formatSize(file.size)}）` }))"
          :placeholder="t('runtimeLogs.placeholder')"
          style="min-width: 260px"
          :loading="loading"
          :disabled="!files.length"
          @update:value="onSelectChange"
        />
        <span class="muted">
          {{ $t('runtimeLogs.summary', { count: files.length, days: retentionDays }) }}
          <template v-if="currentFile">
            · {{ $t('runtimeLogs.lastModified', { time: formatTime(currentFile.modified_at) }) }}
          </template>
        </span>
        <div class="log-toolbar-actions">
          <a-button size="small" @click="reload">
            <Icon name="refresh" :size="13" />
            {{ $t('common.refresh') }}
          </a-button>
          <a-button size="small" :disabled="!content" @click="copyAll">
            <Icon name="copy" :size="13" />
            {{ $t('runtimeLogs.copyContent') }}
          </a-button>
        </div>
      </div>

      <div class="log-dir muted">
        <span class="mono">{{ $t('runtimeLogs.logDir', { dir: dir || '—' }) }}</span>
      </div>

      <a-alert v-if="error" type="error" show-icon :message="error" style="margin-bottom: 10px" />

      <div class="log-view-wrap">
        <a-spin :spinning="loading || reading">
          <pre ref="logView" class="log-view">{{ content || $t('runtimeLogs.empty') }}</pre>
        </a-spin>
      </div>

      <div class="log-footer">
        <span class="muted">
          {{ $t('runtimeLogs.readProgress', { read: formatSize(nextOffset), total: formatSize(totalSize) }) }}
          <!-- 达到读取上限的记号（文案文件不在改动范围，用语言中性符号提示截断） -->
          <template v-if="truncated"> · ⋯</template>
        </span>
        <a-button size="small" :disabled="!hasMore" :loading="reading" @click="loadMore">
          {{ $t('runtimeLogs.loadMore') }}
        </a-button>
      </div>
    </div>
  </a-modal>
</template>

<style scoped>
.runtime-logs-body {
  display: flex;
  flex: 1 1 auto;
  flex-direction: column;
  min-height: 0;
  height: 100%;
}

.log-toolbar {
  display: flex;
  flex: none;
  align-items: center;
  gap: 12px;
  flex-wrap: wrap;
  margin-bottom: 8px;
}

.log-toolbar-actions {
  display: flex;
  flex: none;
  gap: 6px;
  margin-left: auto;
}

.log-dir {
  flex: none;
  font-size: 12px;
  margin-bottom: 10px;
  word-break: break-all;
}

.log-view-wrap {
  display: flex;
  flex: 1 1 auto;
  min-height: 0;
}

.log-view-wrap :deep(.ant-spin),
.log-view-wrap :deep(.ant-spin-nested-loading),
.log-view-wrap :deep(.ant-spin-container) {
  display: flex;
  flex: 1 1 auto;
  min-height: 0;
  width: 100%;
}

.log-view {
  flex: 1 1 auto;
  min-height: 0;
  margin: 0;
  max-height: none;
  overflow: auto;
  overscroll-behavior: contain;
  padding: 12px 14px;
  background: var(--terminal-bg);
  color: var(--terminal-text);
  border: 1px solid var(--border);
  border-radius: 12px;
  font-family: var(--font-mono);
  font-size: 12px;
  line-height: 1.6;
  white-space: pre-wrap;
  word-break: break-word;
}

.log-footer {
  display: flex;
  flex: none;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  margin-top: 10px;
}

@media (max-width: 720px) {
  .log-toolbar {
    align-items: stretch;
  }

  .log-toolbar .ant-select {
    width: 100%;
    min-width: 0 !important;
  }

  .log-toolbar-actions {
    margin-left: 0;
  }

}
</style>
