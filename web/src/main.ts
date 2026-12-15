import { createApp, watch } from 'vue'
import { createPinia } from 'pinia'
import 'antdv-next/dist/reset.css'
import './styles.css'
// 在挂载前把主题令牌写到 <html>：解析系统/已保存的明暗，并保持与 ConfigProvider 同一份状态。
import '@/theme/appearance'
import App from './App.vue'
import { useDiagnosticsStore } from '@/stores/diagnostics'
import { useAppStore } from '@/stores/app'
import { useAuthStore } from '@/stores/auth'
import { i18n, translate } from '@/i18n'
import { registerRuntimeBridge } from './runtime'

const app = createApp(App)
const pinia = createPinia()
app.use(pinia)
app.use(i18n)

const diagnostics = useDiagnosticsStore(pinia)

/**
 * 全局错误捕获。
 *
 * 目标不是「吞掉」异常，而是把它记下来并让用户看得见：
 * 渲染错误进诊断面板，未处理的 Promise 拒绝同理，资源加载失败也会提示。
 */
app.config.errorHandler = (error, _instance, info) => {
  // 同时输出到控制台：浏览器开发者工具里能看到完整堆栈，方便用户自己排查。
  console.error('[jitter]', info ?? 'render error', error)
  diagnostics.reportError(
    info ? translate('error.renderFailedWithInfo', { info }) : translate('error.renderFailed'),
    error,
  )
}

window.addEventListener('unhandledrejection', (event) => {
  diagnostics.reportError(translate('error.unhandledRejection'), event.reason)
})

window.addEventListener('error', (event) => {
  // 资源加载失败（img / script）也会触发 error 事件，单独归类。
  const target = event.target as EventTarget | null
  if (target && target !== window) {
    const tag = (target as HTMLElement).tagName?.toLowerCase() ?? translate('error.resourceTag')
    diagnostics.reportError(
      translate('error.resourceLoadFailed', { tag }),
      event.message || translate('error.resourceRequestFailed'),
    )
    return
  }
  diagnostics.reportError(translate('error.scriptFailed'), event.error ?? event.message)
})

app.mount('#app')

// runtime v2 激活桥：拿实例身份 nonce、订阅激活与系统设置事件、卸载时释放连接。
// 托盘切换开机自启后，通过同一条 SSE 通知页面刷新设置状态。
//
// 为什么不在模块顶层直接启动：开了访问密码且还没登录时，`/api/runtime/events`
// 会回 401，而 EventSource 会自己无限重连——等于给服务端刷 401 日志。
// 这里等「登录门关闭」后再启动，只启动一次。
let runtimeBridge: ReturnType<typeof registerRuntimeBridge> | null = null

function startRuntimeBridge(): void {
  if (runtimeBridge) return
  runtimeBridge = registerRuntimeBridge({
    onSystemChange: (message) => {
      if (message.scope === 'autostart') void useAppStore().loadSystem()
    },
  })
}

// 等「认证状态已问过一次」再决定：否则访问密码刚开启时，页面会在登录前
// 就先连一次 SSE（401），白白重连到你登录为止。
watch(
  [() => useAuthStore(pinia).loaded, () => useAuthStore(pinia).gateOpen],
  ([loaded, open]) => {
    if (!loaded) return
    if (open) {
      // 会话中途失效：先断开，别让 EventSource 对着 401 一直重连。
      runtimeBridge?.stop()
      runtimeBridge = null
      return
    }
    startRuntimeBridge()
  },
  { immediate: true },
)
