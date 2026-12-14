/**
 * 访问密码相关接口。
 *
 * 约定：
 * - 未开启密码时 `mode === 'disabled'`，界面不该出现任何登录痕迹；
 * - 只有 `mode === 'enabled' && !authenticated` 才进登录页；
 * - 会话 Cookie 由浏览器自动携带（HttpOnly），前端不碰它。
 */
import { request, postJson } from './client'

export type AuthMode = 'disabled' | 'enabled'

export interface AuthSessionInfo {
  /** token 哈希的前 8 位，只用于列表里区分会话。 */
  id: string
  createdAt: number
  lastSeenAt: number
  expiresAt: number
  ip: string | null
  userAgent: string | null
  current: boolean
  expired: boolean
}

export interface AuthStatus {
  mode: AuthMode
  authenticated: boolean
  bindSessionToIp: boolean
  passwordUpdatedAt: number | null
  session: { expiresAt: number; ip: string | null } | null
}

export function getAuthStatus(): Promise<AuthStatus> {
  return request('/api/auth/status', { timeoutMs: 5_000 })
}

/** 开启密码保护，或已登录时直接改密码（两种都走这一个接口）。 */
export function enablePassword(password: string): Promise<{ ok: boolean; mode: AuthMode }> {
  return postJson('/api/auth/enable', { password }, 30_000)
}

export function login(password: string): Promise<{ ok: boolean; mode: AuthMode }> {
  return postJson('/api/auth/login', { password }, 30_000)
}

export function logout(): Promise<{ ok: boolean }> {
  return postJson('/api/auth/logout', {}, 10_000)
}

export function changePassword(
  currentPassword: string,
  newPassword: string,
): Promise<{ ok: boolean }> {
  return postJson('/api/auth/password', { currentPassword, newPassword }, 30_000)
}

export function disablePassword(currentPassword: string): Promise<{ ok: boolean; mode: AuthMode }> {
  return postJson('/api/auth/disable', { currentPassword }, 30_000)
}

export function listSessions(): Promise<{ sessions: AuthSessionInfo[] }> {
  return request('/api/auth/sessions')
}

export function deleteSession(id: string): Promise<{ ok: boolean }> {
  return request(`/api/auth/sessions/${encodeURIComponent(id)}`, { method: 'DELETE' })
}
