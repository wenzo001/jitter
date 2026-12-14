<script setup lang="ts">
/**
 * 登录门。
 *
 * 只有在「服务端开了访问密码 + 当前浏览器没有有效会话」时才会渲染这一页；
 * 它不加载任何业务数据（App.vue 会在渲染它之前跳过全部请求），
 * 所以未登录的人在这页上除了登录框什么都拿不到。
 */
import { computed, onBeforeUnmount, onMounted, ref } from 'vue'
import { useI18n } from 'vue-i18n'
import { useAuthStore } from '@/stores/auth'

const emit = defineEmits<{
  authenticated: []
}>()

const { t } = useI18n()
const auth = useAuthStore()

const password = ref('')
const busy = ref(false)
const error = ref('')
const hint = ref('')
/** 被限速时的倒计时（秒），> 0 时按钮禁用。 */
const cooldown = ref(0)
let timer: number | null = null

const canSubmit = computed(() => password.value.length > 0 && !busy.value && cooldown.value === 0)

function startCooldown(seconds: number): void {
  cooldown.value = Math.max(1, Math.ceil(seconds))
  if (timer !== null) window.clearInterval(timer)
  timer = window.setInterval(() => {
    cooldown.value -= 1
    if (cooldown.value <= 0) {
      cooldown.value = 0
      if (timer !== null) window.clearInterval(timer)
      timer = null
    }
  }, 1000)
}

async function submit(): Promise<void> {
  if (!canSubmit.value) return
  busy.value = true
  error.value = ''
  hint.value = ''
  try {
    await auth.login(password.value)
    password.value = ''
    emit('authenticated')
  } catch (failure) {
    const status = (failure as { status?: number }).status ?? 0
    const retryAfterMs = (failure as { retryAfterMs?: number }).retryAfterMs ?? 0
    error.value = failure instanceof Error ? failure.message : String(failure)
    const detail = (failure as { hint?: string }).hint
    if (detail) hint.value = detail
    if (status === 429) {
      // 后端把剩余锁定时间放在 retryAfterMs（也可能只在 Retry-After 头里）。
      startCooldown(retryAfterMs > 0 ? retryAfterMs / 1000 : 60)
    }
    // 失败后清空输入：内网环境里键盘被人看着的概率不低。
    password.value = ''
  } finally {
    busy.value = false
  }
}

onMounted(() => {
  // 让输入框直接可用，不用先点一下。
  const input = document.querySelector<HTMLInputElement>('.login-gate input')
  input?.focus()
})

onBeforeUnmount(() => {
  if (timer !== null) window.clearInterval(timer)
})
</script>

<template>
  <div class="login-gate">
    <div class="login-card">
      <div class="login-brand">
        <span class="brand-mark" />
        <span class="login-brand-name">Jitter</span>
      </div>
      <h1 class="login-title">{{ $t('auth.loginTitle') }}</h1>
      <p class="login-sub">{{ $t('auth.loginSubtitle') }}</p>

      <a-input-password
        v-model:value="password"
        size="large"
        :placeholder="$t('auth.passwordPlaceholder')"
        :disabled="busy"
        :status="error ? 'error' : undefined"
        @press-enter="submit"
      />

      <div v-if="error" class="login-error">{{ error }}</div>
      <div v-if="hint" class="login-hint">{{ hint }}</div>

      <a-button
        type="primary"
        size="large"
        block
        :loading="busy"
        :disabled="!canSubmit"
        @click="submit"
      >
        {{ cooldown > 0 ? $t('auth.lockedFor', { seconds: cooldown }) : $t('auth.loginAction') }}
      </a-button>

      <p class="login-foot">{{ $t('auth.loginFoot') }}</p>
    </div>
  </div>
</template>

<style scoped>
.login-gate {
  min-height: 100vh;
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 24px;
  background: var(--bg);
}

.login-card {
  width: min(420px, 100%);
  background: var(--panel);
  border: 1px solid var(--border);
  border-radius: var(--radius);
  padding: 28px 28px 22px;
  box-shadow: 0 12px 40px rgb(16 24 40 / 6%);
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.login-brand {
  display: flex;
  align-items: center;
  gap: 10px;
}

.login-brand-name {
  font-size: 17px;
  font-weight: 700;
  letter-spacing: 0.2px;
  color: var(--text);
}

.login-title {
  font-size: 20px;
  font-weight: 650;
  margin: 6px 0 0;
  color: var(--text);
}

.login-sub {
  margin: 0 0 4px;
  font-size: 13px;
  line-height: 1.7;
  color: var(--muted);
}

.login-error {
  font-size: 12.5px;
  line-height: 1.6;
  color: var(--err);
}

.login-hint {
  font-size: 12px;
  line-height: 1.6;
  color: var(--muted);
}

.login-foot {
  margin: 4px 0 0;
  font-size: 11.5px;
  line-height: 1.7;
  color: var(--muted);
  border-top: 1px solid var(--border);
  padding-top: 10px;
}
</style>
