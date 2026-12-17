import { defineStore } from 'pinia'
import { computed, onScopeDispose, ref, watch } from 'vue'
import { useDocumentVisibility, useIntervalFn, type UseIntervalFnReturn } from '@vueuse/core'
import { getHealth } from '@/api/system'
import { describeError } from '@/api/client'
import { translate } from '@/locales/current'
import type { HealthInfo } from '@/types/system'

/** 服务状态：正常 / 可用但有异常 / 完全连不上。 */
export type ServiceState = 'unknown' | 'ok' | 'degraded' | 'down'

/** 一次前端捕获到的异常。 */
export interface DiagnosticEntry {
  id: number
  /** 发生时间戳（毫秒）。 */
  at: number
  /** 出问题的位置说明。 */
  source: string
  message: string
  /** 解决建议。 */
  hint: string
  stack: string
}

const MAX_ENTRIES = 60
const HEALTH_INTERVAL_MS = 15_000
/** 连续失败多少次才判定为「后台没响应」。 */
const DOWN_THRESHOLD = 2

export const useDiagnosticsStore = defineStore('diagnostics', () => {
  const health = ref<HealthInfo | null>(null)
  const serviceState = ref<ServiceState>('unknown')
  const checking = ref(false)
  const entries = ref<DiagnosticEntry[]>([])
  const lastCheckedAt = ref(0)

  let failures = 0
  /**
   * 健康检查轮次：每次 checkHealth 都会推进。请求可能重叠返回（轮询 +
   * 可见性补查），只有最新一轮的结果允许写 checking/serviceState/health，
   * 迟到的旧失败不得覆盖新成功、也不计入连续失败。
   */
  let healthGeneration = 0
  /** 最近一次成功响应的轮次：用来判断迟到的旧失败是否已被新成功覆盖。 */
  let lastSuccessGeneration = 0
  let healthTimer: UseIntervalFnReturn | undefined
  let visibilityStopWatcher: (() => void) | null = null
  let nextId = 1

  // 页面不可见时不该继续轮询（省电、省请求），回到前台补一轮即可。
  const visibility = useDocumentVisibility()

  const hasError = computed(() => entries.value.length > 0)

  /** 最近一条异常（诊断面板顶部展示）。 */
  const latest = computed(() => entries.value[0] ?? null)

  /** 服务状态的可读文案。 */
  const stateLabel = computed(() => {
    switch (serviceState.value) {
      case 'ok':
        return translate('diagnostics.stateOk')
      case 'degraded':
        return translate('diagnostics.stateDegraded')
      case 'down':
        return translate('diagnostics.stateDown')
      default:
        return translate('diagnostics.stateUnknown')
    }
  })

  /** 面向用户的下一步指引。 */
  const guidance = computed(() => {
    switch (serviceState.value) {
      case 'down':
        return translate('diagnostics.guidanceDown')
      case 'degraded':
        return translate('diagnostics.guidanceDegraded')
      case 'ok':
        return ''
      default:
        return ''
    }
  })

  function reportError(source: string, error: unknown): DiagnosticEntry {
    const described = describeError(error)
    const entry: DiagnosticEntry = {
      id: nextId,
      at: Date.now(),
      source,
      message: described.message,
      hint: described.hint,
      stack: error instanceof Error ? (error.stack ?? '') : '',
    }
    nextId += 1
    entries.value = [entry, ...entries.value].slice(0, MAX_ENTRIES)
    return entry
  }

  function clearEntries(): void {
    entries.value = []
  }

  /** 主动检测后台状态。 */
  async function checkHealth(): Promise<ServiceState> {
    const gen = (healthGeneration += 1)
    checking.value = true
    try {
      const data = await getHealth()
      // 迟到响应：更新的一轮已经发起，本轮结果整体作废。
      if (gen !== healthGeneration) return serviceState.value
      lastSuccessGeneration = gen
      health.value = data
      failures = 0
      lastCheckedAt.value = Date.now()
      if (data.dbOk === false) {
        serviceState.value = 'degraded'
      } else if (data.lastError) {
        serviceState.value = 'degraded'
      } else {
        serviceState.value = 'ok'
      }
    } catch (error) {
      // 如果已有更新一轮成功，迟到的旧失败整体作废。
      if (lastSuccessGeneration >= gen) return serviceState.value
      failures += 1
      lastCheckedAt.value = Date.now()
      if (failures >= DOWN_THRESHOLD) {
        serviceState.value = 'down'
        health.value = null
      }
      if (gen === healthGeneration) {
        reportError(translate('diagnostics.sourceHealthCheckFailed'), error)
      }
    } finally {
      if (gen === healthGeneration) checking.value = false
    }
    return serviceState.value
  }

  function startHealthPolling(intervalMs = HEALTH_INTERVAL_MS): void {
    stopHealthPolling()
    if (visibility.value !== 'hidden') void checkHealth()
    // 首查由上面显式发起；隐藏页面启动时不能借 immediate 触发一次。
    healthTimer = useIntervalFn(
      () => void checkHealth(),
      Math.max(3_000, intervalMs),
      { immediate: false },
    )
    if (visibility.value === 'hidden') healthTimer.pause()
    else healthTimer.resume()
    // 隐藏 → 暂停；可见 → 恢复并立刻补一轮（只补一轮：resume 不会触发回调，
    // 定时本身从恢复时刻重新计时）。
    const stop = watch(visibility, (state) => {
      if (state === 'hidden') {
        healthTimer?.pause()
        return
      }
      healthTimer?.resume()
      void checkHealth()
    })
    visibilityStopWatcher = () => {
      stop()
      visibilityStopWatcher = null
    }
  }

  function stopHealthPolling(): void {
    healthTimer?.pause()
    healthTimer = undefined
    visibilityStopWatcher?.()
    visibilityStopWatcher = null
  }

  // store 作用域销毁（如测试重置 / 应用卸载）时确保定时器与监听器不泄漏。
  onScopeDispose(() => stopHealthPolling())

  /** 导出诊断信息：用户可以直接复制发给维护者。 */
  function buildReport(): string {
    const lines: string[] = []
    lines.push(translate('diagnostics.reportTitle'))
    lines.push(translate('diagnostics.reportGeneratedAt', { time: new Date().toLocaleString() }))
    lines.push(translate('diagnostics.reportState', { state: stateLabel.value }))
    if (health.value) {
      lines.push(translate('diagnostics.reportVersion', { value: health.value.version }))
      lines.push(
        translate('diagnostics.reportUptime', { value: Math.round(health.value.uptimeMs / 1000) }),
      )
      lines.push(translate('diagnostics.reportDatabase', { value: health.value.dbPath }))
      lines.push(
        translate('diagnostics.reportDatabaseReadable', {
          value: health.value.dbOk ? translate('common.yes') : translate('common.no'),
        }),
      )
      lines.push(translate('diagnostics.reportLogDir', { value: health.value.logDir }))
      if (health.value.lastError) {
        lines.push(
          translate('diagnostics.reportLastError', {
            time: new Date(health.value.lastError.at).toLocaleString(),
            message: health.value.lastError.message,
          }),
        )
      }
    } else {
      lines.push(translate('diagnostics.reportNoHealth'))
    }
    lines.push(translate('diagnostics.reportUserAgent', { value: navigator.userAgent }))
    if (entries.value.length) {
      lines.push(translate('diagnostics.reportEntriesTitle'))
      for (const entry of entries.value) {
        lines.push(
          translate('diagnostics.reportEntry', {
            time: new Date(entry.at).toLocaleTimeString(),
            source: entry.source,
            message: entry.message,
          }),
        )
        if (entry.hint) lines.push(translate('diagnostics.reportHint', { hint: entry.hint }))
        // 调用栈一起带上：用户把诊断信息发出来时，维护者能直接定位到代码位置。
        if (entry.stack) {
          for (const line of entry.stack.split('\n').slice(0, 12)) {
            lines.push(`  ${line.trim()}`)
          }
        }
      }
    } else {
      lines.push(translate('diagnostics.reportNoEntries'))
    }
    return lines.join('\n')
  }

  return {
    health,
    serviceState,
    checking,
    entries,
    lastCheckedAt,
    hasError,
    latest,
    stateLabel,
    guidance,
    reportError,
    clearEntries,
    checkHealth,
    startHealthPolling,
    stopHealthPolling,
    buildReport,
  }
})
