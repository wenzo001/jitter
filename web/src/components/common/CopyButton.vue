<script setup lang="ts">
/**
 * 通用「一键复制」按钮。
 *
 * 优先 `navigator.clipboard.writeText`（纯文本复制最简单的路径），
 * 权限受限 / 非安全上下文时降级到 `document.execCommand('copy')`；
 * 两者都失败就静默返回，不弹错误、不影响页面。
 * 复制成功后 1.5 秒内按钮文案变成「已复制」。
 * `text` 为空时不渲染按钮，避免出现点了没反应的按钮。
 */
import { computed, onScopeDispose, ref } from 'vue'
import { useI18n } from 'vue-i18n'
import Icon from './Icon.vue'

const props = defineProps<{
  /** 要复制的内容。 */
  text: string | null | undefined
  /** 悬停提示；默认「复制内容」。 */
  title?: string
}>()

const { t } = useI18n()
const copied = ref(false)
let resetTimer: ReturnType<typeof setTimeout> | undefined

const enabled = computed(
  () => typeof props.text === 'string' && props.text.trim() !== '',
)

function clearResetTimer(): void {
  if (resetTimer !== undefined) {
    clearTimeout(resetTimer)
    resetTimer = undefined
  }
}

onScopeDispose(clearResetTimer)

async function writeToClipboard(value: string): Promise<boolean> {
  try {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(value)
      return true
    }
  } catch {
    // 权限被拒 / 非安全上下文：继续尝试旧接口，不打断用户操作。
  }
  try {
    const area = document.createElement('textarea')
    area.value = value
    area.setAttribute('readonly', '')
    area.style.position = 'absolute'
    area.style.opacity = '0'
    document.body.appendChild(area)
    area.select()
    const ok = document.execCommand('copy')
    area.remove()
    return ok
  } catch {
    return false
  }
}

async function onCopy(): Promise<void> {
  if (!enabled.value) return
  if (!(await writeToClipboard(props.text as string))) return
  copied.value = true
  clearResetTimer()
  resetTimer = setTimeout(() => {
    copied.value = false
    resetTimer = undefined
  }, 1500)
}
</script>

<template>
  <a-button
    v-if="enabled"
    size="small"
    type="text"
    class="copy-button"
    :title="title ?? $t('common.copyContent')"
    @click="onCopy"
  >
    <Icon :name="copied ? 'check' : 'copy'" :size="13" />
    {{ copied ? $t('common.copied') : $t('common.copy') }}
  </a-button>
</template>

<style scoped>
.copy-button {
  flex: none;
  font-size: 12px;
  padding: 0 6px;
  height: 24px;
  color: var(--text-secondary);
}
.copy-button:hover {
  color: var(--text);
}
</style>
