/** 数据展示（模板看板）的接口封装。 */
import { postJson, request } from './client'
import type { TaskView, ViewTemplateRow } from '@/types/view'

/** 看板数据；`fresh` 只用于标记（后端暂不缓存看板结果）。 */
export function getTaskView(taskId: string, fresh = false): Promise<TaskView> {
  const suffix = fresh ? '?fresh=1' : ''
  return request<TaskView>(`/api/tasks/${encodeURIComponent(taskId)}/view${suffix}`)
}

export interface PreviewRequest {
  templateId?: string
  template?: string
  logId?: number
}

/** 用给定模板渲染（不落库），模板编辑器实时预览用。 */
export function previewTaskView(taskId: string, body: PreviewRequest): Promise<TaskView> {
  return postJson<TaskView>(`/api/tasks/${encodeURIComponent(taskId)}/view/preview`, body)
}

export interface TemplatesResponse {
  templates: ViewTemplateRow[]
  createdId?: string
}

export function listViewTemplates(): Promise<TemplatesResponse> {
  return request<TemplatesResponse>('/api/view/templates')
}

export function createViewTemplate(body: {
  name: string
  description?: string
  template: string
}): Promise<TemplatesResponse> {
  return postJson<TemplatesResponse>('/api/view/templates', body)
}

export function updateViewTemplate(
  id: string,
  body: { name: string; description?: string; template: string },
): Promise<TemplatesResponse> {
  return request<TemplatesResponse>(`/api/view/templates/${encodeURIComponent(id)}`, {
    method: 'PUT',
    body: JSON.stringify(body),
  })
}

export function deleteViewTemplate(
  id: string,
): Promise<{ deleted: boolean; affectedTasks: string[] }> {
  return request(`/api/view/templates/${encodeURIComponent(id)}`, { method: 'DELETE' })
}

export function duplicateViewTemplate(id: string): Promise<TemplatesResponse> {
  return postJson<TemplatesResponse>(
    `/api/view/templates/${encodeURIComponent(id)}/duplicate`,
    {},
  )
}

export function resetViewTemplate(id: string): Promise<TemplatesResponse> {
  return postJson<TemplatesResponse>(`/api/view/templates/${encodeURIComponent(id)}/reset`, {})
}

export function inferViewTemplate(logId: number): Promise<{ template: string }> {
  return postJson<{ template: string }>('/api/view/infer', { logId })
}
