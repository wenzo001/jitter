/**
 * 阶段 9 红测：Settings GET 失败时 TLS 开关不能显示为「已开启」。
 * - 加载失败（settings === null）：开关必须未选中 + 禁用（未知态，不可操作）；
 * - 正常加载 skipTlsVerify=false：未选中（对照组，防止修反）。
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { i18n } from '@/i18n'
import SettingsDialog from '@/components/dialogs/SettingsDialog.vue'

const getSettings = vi.fn()
const updateSettings = vi.fn()

vi.mock('@/api/system', () => ({
  getConfig: vi.fn().mockResolvedValue({}),
  getSettings: (...args: unknown[]) => getSettings(...args),
  updateSettings: (...args: unknown[]) => updateSettings(...args),
  getSystemInfo: vi.fn().mockResolvedValue({
    name: 'Jitter', version: '0.0.0', instance: 'test', default_instance: true,
    platform: 'win32', arch: 'x64', compiled: false, autostart: false,
  }),
  getEnvironment: vi.fn().mockResolvedValue({}),
  getHolidayStatus: vi.fn().mockResolvedValue({}),
  refreshHolidayStatus: vi.fn(),
  getHolidayMonth: vi.fn(),
  setAutostart: vi.fn(),
  quitApp: vi.fn(),
  health: vi.fn(),
  getHealth: vi.fn(),
  listRuntimeLogs: vi.fn(),
  readRuntimeLog: vi.fn(),
  cleanupPreview: vi.fn(),
  cleanupLogs: vi.fn(),
}))

vi.mock('@/api/backup', () => ({
  applyUpdate: vi.fn(),
  backupDownloadUrl: vi.fn(() => ''),
  checkUpdate: vi.fn().mockRejectedValue(new Error('offline')),
  createBackup: vi.fn(),
  deleteBackup: vi.fn(),
  getUpdateProgress: vi.fn(),
  listBackups: vi.fn().mockResolvedValue({ backups: [], backup_dir: '' }),
  restoreBackup: vi.fn(),
  uploadBackup: vi.fn(),
}))

function mountDialog() {
  const pinia = createPinia()
  setActivePinia(pinia)
  return mount(SettingsDialog, {
    props: { open: false },
    global: { plugins: [i18n, pinia] },
    attachTo: document.body,
  })
}

function tlsSwitch(): Element {
  // general tab 渲染顺序：TLS / 防休眠 / 自启，第一个即 TLS 开关
  const el = document.body.querySelector('.ant-switch')
  if (!el) throw new Error('TLS switch not rendered')
  return el
}

describe('SettingsDialog TLS 开关状态闭环', () => {
  beforeEach(() => {
    getSettings.mockReset()
    updateSettings.mockReset()
  })

  afterEach(() => {
    document.body.innerHTML = ''
  })

  it('GET 失败时开关显示为未知（未选中）且禁用', async () => {
    getSettings.mockRejectedValue(new Error('boom'))
    const wrapper = mountDialog()
    await wrapper.setProps({ open: true })
    await flushPromises()

    const sw = tlsSwitch()
    expect(sw.classList.contains('ant-switch-checked')).toBe(false)
    const disabled =
      sw.classList.contains('ant-switch-disabled') || sw.getAttribute('aria-disabled') === 'true'
    expect(disabled).toBe(true)
    wrapper.unmount()
  })

  it('正常加载 skipTlsVerify=false 时开关未选中（对照组）', async () => {
    getSettings.mockResolvedValue({
      logRetentionDays: 30,
      logMaxRowsPerTask: 0,
      skipTlsVerify: false,
      preventSleepOnAc: false,
    })
    const wrapper = mountDialog()
    await wrapper.setProps({ open: true })
    await flushPromises()

    const sw = tlsSwitch()
    expect(sw.classList.contains('ant-switch-checked')).toBe(false)
    expect(sw.classList.contains('ant-switch-disabled')).toBe(false)
    wrapper.unmount()
  })
})
