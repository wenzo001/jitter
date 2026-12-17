import { defineStore } from 'pinia'
import { computed, ref } from 'vue'
import {
  getAuthStatus,
  login as loginApi,
  logout as logoutApi,
  type AuthMode,
  type AuthStatus,
} from '@/api/auth'

/**
 * 访问密码状态。
 *
 * 三件事必须分清：
 * - `mode`：服务端有没有开密码（disabled 时这里的一切都该是隐形的）；
 * - `authenticated`：当前浏览器有没有有效会话；
 * - `gateOpen`：要不要显示登录页——只有「开了密码 + 没登录」才是 true。
 *
 * 不做本地缓存：会话是 HttpOnly Cookie，前端看不到也没法伪造，
 * 硬要缓存一个「已登录」标记只会让过期后的界面错位。
 */
export const useAuthStore = defineStore('auth', () => {
  const mode = ref<AuthMode>('disabled')
  const authenticated = ref(true)
  const bindSessionToIp = ref(true)
  const passwordUpdatedAt = ref<number | null>(null)
  const session = ref<AuthStatus['session']>(null)
  /** 已经问过一次服务端（避免首屏闪烁）。 */
  const loaded = ref(false)

  const enabled = computed(() => mode.value === 'enabled')
  const gateOpen = computed(() => mode.value === 'enabled' && !authenticated.value)

  function apply(status: AuthStatus): void {
    mode.value = status.mode
    authenticated.value = status.authenticated
    bindSessionToIp.value = status.bindSessionToIp
    passwordUpdatedAt.value = status.passwordUpdatedAt
    session.value = status.session
  }

  /**
   * 拉一次状态。
   *
   * 失败时保持上一次的结论而不是弹错误：服务端暂时不可达时，
   * 把人挡在登录页外面毫无意义（登录接口本身也不通）。
   */
  async function load(): Promise<void> {
    try {
      apply(await getAuthStatus())
    } catch {
      // 后端不可达：维持现状，由顶栏的状态行去提示。
    } finally {
      loaded.value = true
    }
  }

  async function login(password: string): Promise<void> {
    await loginApi(password)
    await load()
  }

  async function logout(): Promise<void> {
    try {
      await logoutApi()
    } finally {
      await load()
    }
  }

  /** 任意接口返回 401 时调用：立刻回到登录页，不再等下一次轮询。 */
  function onUnauthorized(): void {
    // 缓存可能是旧的（刚恢复带密码的备份、或另一个标签页开启了密码），
    // 这时必须按「服务端已开启密码且当前未登录」处理，否则登录门永远不出现。
    mode.value = 'enabled'
    authenticated.value = false
    session.value = null
  }

  return {
    mode,
    enabled,
    authenticated,
    gateOpen,
    loaded,
    bindSessionToIp,
    passwordUpdatedAt,
    session,
    apply,
    load,
    login,
    logout,
    onUnauthorized,
  }
})
