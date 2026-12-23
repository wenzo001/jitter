<script setup lang="ts">
/**
 * 统一请求编辑器（接口调试主区 / TestBenchDialog 共用）。
 *
 * 不依赖 Pinia：草稿通过 `draft` 传入，任何修改以 `update:draft` 抛出完整新草稿。
 * - 参数视图：Query / Headers / Cookies / Auth / Body / 请求级变量 / 高级选项 /
 *   执行条件 / 成功判定 / 通知（后三项可用 showConditions=false 隐藏）。
 * - cURL 视图：编辑原文 → 明确「应用解析」；失败保留输入且不提交旧配置；
 *   应用/还原 / 解析动作可由父级接管（传入 curlState 并监听事件），
 *   也可不传 curlState 由本组件自行解析（便于 TestBenchDialog 直接复用）。
 */
import { computed, getCurrentInstance, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import Icon from '@/components/common/Icon.vue'
import KeyValueEditor from './KeyValueEditor.vue'
import BodyEditor from './BodyEditor.vue'
import CurlEditor from './CurlEditor.vue'
import ConditionsEditor from './ConditionsEditor.vue'
import HttpDraftEditor from './HttpDraftEditor.vue'
import { parseCurl } from '@/api/workspace'
import {
  cloneDraft,
  createDraftVariable,
  createEmptyHttpDraft,
  createKeyValueRow,
  HTTP_METHODS,
  VARIABLE_TYPES,
  type AuthDraft,
  type CurlEditorState,
  type DraftVariable,
  type Environment,
  type ExtractVariableRequest,
  type HttpDraft,
  type KeyValueRow,
  type RequestDraft,
  type VariableRow,
  type VariableType,
} from '@/types/workspace'

type EditorTab =
  | 'query'
  | 'headers'
  | 'cookies'
  | 'auth'
  | 'body'
  | 'variables'
  | 'options'
  | 'conditions'
  | 'judgment'
  | 'notify'

const props = withDefaults(
  defineProps<{
    draft: RequestDraft
    environments?: Environment[]
    environmentVariables?: VariableRow[]
    curlState?: CurlEditorState
    showConditions?: boolean
    disabled?: boolean
    /** 由父级（ApiWorkspace）接管模式切换 / 解析；不传时本组件自行处理以便复用。 */
    controlled?: boolean
    sendNotify?: boolean
    curlInputTestId?: string
    curlApplyTestId?: string
    /** 预览错误定位：传入字段路径（如 http.headers[2].value）自动切到对应页签。 */
    focusField?: string
  }>(),
  {
    environments: () => [],
    environmentVariables: () => [],
    showConditions: true,
    disabled: false,
    controlled: false,
    sendNotify: false,
    curlInputTestId: 'ws-curl-input',
    curlApplyTestId: 'ws-curl-apply',
    focusField: '',
  },
)

const emit = defineEmits<{
  'update:draft': [draft: RequestDraft]
  'update:curlText': [text: string]
  'update:sendNotify': [value: boolean]
  applyCurl: []
  resetCurl: []
  'set-mode': [mode: 'params' | 'curl']
  extract: [request: ExtractVariableRequest]
}>()

const { t } = useI18n()
const instance = getCurrentInstance()

const hasApplyListener = computed(() => Boolean(instance?.vnode.props?.onApplyCurl))
const hasSetModeListener = computed(() => Boolean(instance?.vnode.props?.onSetMode))

const tab = ref<EditorTab>('query')

/* ---------------- 本地 cURL 会话（未传 curlState 时使用） ---------------- */

const innerCurl = ref<CurlEditorState>({
  text: props.draft.http.rawCurl ?? '',
  params: [],
  warnings: [],
  errors: [],
  parsing: false,
  unapplied: false,
})

watch(
  () => props.draft.http.rawCurl,
  (raw, previous) => {
    if (props.curlState) return
    if (innerCurl.value.text === (previous ?? '') || innerCurl.value.text === '') {
      innerCurl.value = {
        ...innerCurl.value,
        text: raw ?? '',
        params: [],
        warnings: [],
        errors: [],
        unapplied: false,
      }
    }
  },
)

const curlView = computed<CurlEditorState>(() => props.curlState ?? innerCurl.value)
const curlEditedUnapplied = computed(
  () => curlView.value.text !== (props.draft.http.rawCurl ?? ''),
)

/* ---------------- 通用提交 ---------------- */

function patchDraft(patch: Partial<RequestDraft>): void {
  if (props.disabled) return
  emit('update:draft', cloneDraft({ ...props.draft, ...patch }))
}

function patchHttp(patch: Partial<HttpDraft>): void {
  if (props.disabled) return
  emit('update:draft', cloneDraft({ ...props.draft, http: { ...props.draft.http, ...patch } }))
}

function patchRows(key: 'query' | 'headers' | 'cookies', rows: KeyValueRow[]): void {
  patchHttp({ [key]: rows } as Partial<HttpDraft>)
}

function patchConditionsDraft(next: RequestDraft): void {
  if (props.disabled) return
  emit('update:draft', cloneDraft(next))
}

function commitAuth(patch: Partial<AuthDraft>): void {
  patchHttp({ auth: { ...props.draft.http.auth, ...patch } })
}

function refreshIdlePlaceholders(): void {
  // 空的 Query / Header 行由「添加」按钮创建；这里保留占位提示，不自动塞空行。
}

/* ---------------- 模式切换 ---------------- */

const editorMode = computed(() => props.draft.http.editorMode)

function setMode(mode: 'params' | 'curl'): void {
  if (props.disabled) return
  if (mode === 'curl') {
    if (editorMode.value === 'curl') return
    if (hasSetModeListener.value) {
      emit('set-mode', 'curl')
      return
    }
    emit('update:curlText', props.draft.http.rawCurl ?? '')
    patchHttp({ editorMode: 'curl' })
    return
  }
  if (editorMode.value !== 'curl') return
  if (curlEditedUnapplied.value || curlView.value.errors.length > 0) {
    // 未应用 / 解析失败时不允许切回表格，避免误以为修改已生效。
    return
  }
  if (hasSetModeListener.value) {
    emit('set-mode', 'params')
    return
  }
  patchHttp({ editorMode: 'params' })
}

/* ---------------- cURL 视图 ---------------- */

function onCurlText(text: string): void {
  if (props.disabled) return
  if (props.curlState) {
    emit('update:curlText', text)
    return
  }
  // 即使父级未接管解析，也要把未应用的输入文本上报，父级才能阻止误发旧配置。
  emit('update:curlText', text)
  innerCurl.value = { ...innerCurl.value, text, errors: [] }
}

function onCurlApply(): void {
  if (props.disabled) return
  if (props.curlState || hasApplyListener.value) {
    emit('applyCurl')
    return
  }
  void localApplyCurl()
}

function onCurlReset(): void {
  if (props.disabled) return
  if (props.curlState || hasApplyListener.value) {
    emit('resetCurl')
    return
  }
  innerCurl.value = {
    text: props.draft.http.rawCurl ?? '',
    params: [],
    warnings: [],
    errors: [],
    parsing: false,
    unapplied: false,
  }
}

/** 未接管时的本地解析（TestBenchDialog 直接复用 RequestEditor 时可用）。 */
async function localApplyCurl(): Promise<void> {
  const source = innerCurl.value.text
  innerCurl.value = { ...innerCurl.value, parsing: true, errors: [] }
  try {
    const parsed = await parseCurl(source)
    if (parsed.errors.length > 0) {
      innerCurl.value = {
        ...innerCurl.value,
        params: parsed.params,
        warnings: parsed.warnings,
        errors: parsed.errors,
        parsing: false,
      }
      return
    }
    const parsedHttp = cloneDraft(parsed.draft.http)
    const previous = props.draft
    parsedHttp.source = 'curl'
    parsedHttp.rawCurl = source
    parsedHttp.editorMode = 'curl'
    parsedHttp.environmentId = previous.http.environmentId
    parsedHttp.variables = cloneDraft(previous.http.variables)
    innerCurl.value = {
      text: source,
      params: parsed.params,
      warnings: parsed.warnings,
      errors: [],
      parsing: false,
      unapplied: false,
    }
    emit('update:curlText', source)
    emit('update:draft', cloneDraft({ ...previous, http: parsedHttp }))
  } catch (error) {
    innerCurl.value = {
      ...innerCurl.value,
      parsing: false,
      errors: [
        {
          code: 'PARSE_FAILED',
          field: 'curl',
          message: error instanceof Error ? error.message : String(error),
        },
      ],
    }
  }
}

/* ---------------- 请求级变量 ---------------- */

const typeOptions = computed(() =>
  VARIABLE_TYPES.map((type) => ({ value: type, label: t(`workspace.variable.type.${type}`) })),
)

function addRequestVar(): void {
  patchHttp({ variables: [...props.draft.http.variables, createDraftVariable()] })
}

function patchRequestVar(id: string, patch: Partial<DraftVariable>): void {
  patchHttp({
    variables: props.draft.http.variables.map((item) =>
      item.id === id ? { ...item, ...patch } : item,
    ),
  })
}

function removeRequestVar(id: string): void {
  patchHttp({ variables: props.draft.http.variables.filter((item) => item.id !== id) })
}

/** 避免模板属性表达式里直接出现双花括号字符串。 */
function variableTitle(variable: { name: string; value: string }): string {
  return '{{' + variable.name + '}} = ' + variable.value
}

/* ---------------- 高级选项 ---------------- */

function timeoutValue(): string {
  const value = props.draft.http.options.timeoutMs
  return value === null ? '' : String(value)
}

function setTimeoutValue(value: string): void {
  const trimmed = value.trim()
  if (trimmed === '') {
    patchHttp({ options: { ...props.draft.http.options, timeoutMs: null } })
    return
  }
  const parsed = Number(trimmed)
  if (Number.isFinite(parsed) && parsed >= 1) {
    patchHttp({ options: { ...props.draft.http.options, timeoutMs: Math.round(parsed) } })
  }
}

function setTimeoutBlur(event: Event): void {
  const input = event.target as HTMLInputElement
  const parsed = Number(input.value)
  if (input.value.trim() !== '' && (!Number.isFinite(parsed) || parsed < 1)) {
    input.value = timeoutValue()
  } else if (input.value.trim() === '') {
    patchHttp({ options: { ...props.draft.http.options, timeoutMs: null } })
  }
}

function redirectValue(): string {
  const value = props.draft.http.options.followRedirects
  return value === null ? '' : value ? 'true' : 'false'
}

function insecureValue(): string {
  const value = props.draft.http.options.insecure
  return value === null ? '' : value ? 'true' : 'false'
}

function setOptionBool(key: 'followRedirects' | 'insecure', raw: string): void {
  patchHttp({
    options: { ...props.draft.http.options, [key]: raw === '' ? null : raw === 'true' },
  })
}

/* ---------------- 通知 ---------------- */

const notifyEnabled = computed(() => props.draft.notifyEnabled)
const notifyDraft = computed(() => props.draft.notify)

function toggleNotify(event: Event): void {
  const checked = (event.target as HTMLInputElement).checked
  const next: Partial<RequestDraft> = { notifyEnabled: checked }
  if (checked && props.draft.notify === null) {
    next.notify = createEmptyHttpDraft({ source: 'manual' })
  }
  if (!checked && props.sendNotify) emit('update:sendNotify', false)
  patchDraft(next)
}

function addNotifyDraft(): void {
  patchDraft({ notify: createEmptyHttpDraft({ source: 'manual' }) })
}

function patchNotify(http: HttpDraft): void {
  patchDraft({ notify: http })
}

function toggleSendNotify(event: Event): void {
  emit('update:sendNotify', (event.target as HTMLInputElement).checked)
}

/* ---------------- 成功判定 ---------------- */

function patchExpect(patch: Partial<Pick<RequestDraft, 'expectStatus' | 'expectBody' | 'expectExpr'>>): void {
  patchDraft(patch)
}

/* ---------------- 页签 ---------------- */

const tabs = computed<Array<{ key: EditorTab; label: string; count?: number }>>(() => {
  const base: Array<{ key: EditorTab; label: string; count?: number }> = [
    { key: 'query', label: t('workspace.tabs.query'), count: props.draft.http.query.length },
    { key: 'headers', label: t('workspace.tabs.headers'), count: props.draft.http.headers.length },
    { key: 'cookies', label: t('workspace.tabs.cookies'), count: props.draft.http.cookies.length },
    { key: 'auth', label: t('workspace.tabs.auth') },
    { key: 'body', label: t('workspace.tabs.body') },
    {
      key: 'variables',
      label: t('workspace.tabs.variables'),
      count: props.draft.http.variables.length,
    },
    { key: 'options', label: t('workspace.tabs.options') },
  ]
  if (props.showConditions) {
    base.push(
      { key: 'conditions', label: t('workspace.tabs.conditions') },
      { key: 'judgment', label: t('workspace.tabs.judgment') },
      { key: 'notify', label: t('workspace.tabs.notify') },
    )
  }
  return base
})

const activeTab = computed<EditorTab>(() => {
  if (tab.value === 'conditions' || tab.value === 'judgment' || tab.value === 'notify') {
    return props.showConditions ? tab.value : 'query'
  }
  return tab.value
})

watch(
  () => props.focusField,
  (field) => {
    if (!field) return
    const next = fieldTab(field)
    if (next) {
      tab.value = next
      if (next === 'conditions' || next === 'judgment' || next === 'notify') {
        if (!props.showConditions) return
      }
    }
  },
  { immediate: true },
)

function fieldTab(field: string): EditorTab | null {
  if (field.startsWith('http.query') || field === 'http.url') return 'query'
  if (field.startsWith('http.headers')) return 'headers'
  if (field.startsWith('http.cookies')) return 'cookies'
  if (field.startsWith('http.auth')) return 'auth'
  if (field.startsWith('http.body')) return 'body'
  if (field.startsWith('http.options')) return 'options'
  if (field.startsWith('http.variables')) return 'variables'
  if (field.startsWith('precheck')) return 'conditions'
  if (field.startsWith('expect')) return 'judgment'
  if (field.startsWith('notify')) return 'notify'
  return null
}

function selectTab(next: EditorTab): void {
  tab.value = next
}

const authKinds = computed<Array<{ value: AuthDraft['kind']; label: string }>>(() => [
  { value: 'none', label: t('workspace.auth.kindNone') },
  { value: 'bearer', label: t('workspace.auth.kindBearer') },
  { value: 'basic', label: t('workspace.auth.kindBasic') },
  { value: 'custom', label: t('workspace.auth.kindCustom') },
])

const environmentName = computed(() => {
  const id = props.draft.http.environmentId
  if (!id) return t('workspace.environment.globalOnly')
  return props.environments.find((env) => env.id === id)?.name ?? id
})

const methodOptions = computed(() => HTTP_METHODS.map((method) => ({ value: method, label: method })))

/* 新导入的 Query / Header 行若用户直接点「添加」，走 KeyValueEditor 的 addRow（空行）。 */
void createKeyValueRow
void refreshIdlePlaceholders
void patchConditionsDraft
</script>

<template>
  <div class="request-editor" :data-testid="'ws-request-editor'">
    <!-- 视图切换：参数表格 / cURL 原文 -->
    <div class="re-mode-bar">
      <div class="re-mode-switch" role="tablist" :aria-label="t('workspace.editor.modeLabel')">
        <button
          type="button"
          role="tab"
          class="body-kind-btn"
          :class="{ 'is-active': editorMode !== 'curl' }"
          :aria-selected="editorMode !== 'curl'"
          :disabled="disabled"
          data-testid="ws-editor-mode-params"
          @click="setMode('params')"
        >
          {{ t('workspace.editor.modeParams') }}
        </button>
        <button
          type="button"
          role="tab"
          class="body-kind-btn"
          :class="{ 'is-active': editorMode === 'curl' }"
          :aria-selected="editorMode === 'curl'"
          :disabled="disabled"
          data-testid="ws-editor-mode-curl"
          @click="setMode('curl')"
        >
          {{ t('workspace.editor.modeCurl') }}
        </button>
      </div>
      <span class="re-mode-hint muted">{{ t('workspace.editor.modeHint') }}</span>
    </div>

    <!-- cURL 视图 -->
    <CurlEditor
      v-if="editorMode === 'curl'"
      :state="curlView"
      :disabled="disabled"
      :input-test-id="curlInputTestId"
      :apply-test-id="curlApplyTestId"
      @update:text="onCurlText"
      @apply="onCurlApply"
      @reset="onCurlReset"
    />

    <!-- 参数视图 -->
    <template v-else>
      <div class="re-tabs" role="tablist" :aria-label="t('workspace.tabs.label')">
        <button
          v-for="item in tabs"
          :key="item.key"
          type="button"
          role="tab"
          class="re-tab"
          :class="{ 'is-active': activeTab === item.key }"
          :aria-selected="activeTab === item.key"
          :disabled="disabled"
          :data-testid="`ws-tab-${item.key}`"
          @click="selectTab(item.key)"
        >
          {{ item.label }}
          <span v-if="item.count" class="http-tab-count">{{ item.count }}</span>
        </button>
      </div>

      <div class="re-section" role="tabpanel">
        <!-- Query -->
        <template v-if="activeTab === 'query'">
          <KeyValueEditor
            :rows="draft.http.query"
            table="query"
            :disabled="disabled"
            test-id-prefix="ws-row"
            @update:rows="patchRows('query', $event)"
            @extract="emit('extract', $event)"
          />
          <p class="field-hint">{{ t('workspace.queryHint') }}</p>
        </template>

        <!-- Headers -->
        <template v-else-if="activeTab === 'headers'">
          <KeyValueEditor
            :rows="draft.http.headers"
            table="headers"
            :disabled="disabled"
            test-id-prefix="ws-row"
            @update:rows="patchRows('headers', $event)"
            @extract="emit('extract', $event)"
          />
          <p class="field-hint">{{ t('workspace.headersHint') }}</p>
        </template>

        <!-- Cookies -->
        <template v-else-if="activeTab === 'cookies'">
          <KeyValueEditor
            :rows="draft.http.cookies"
            table="cookies"
            :disabled="disabled"
            test-id-prefix="ws-row"
            @update:rows="patchRows('cookies', $event)"
            @extract="emit('extract', $event)"
          />
          <p class="field-hint">{{ t('workspace.cookiesHint') }}</p>
        </template>

        <!-- Auth -->
        <template v-else-if="activeTab === 'auth'">
          <div class="auth-kinds" role="radiogroup" :aria-label="t('workspace.auth.kindLabel')">
            <button
              v-for="item in authKinds"
              :key="item.value"
              type="button"
              role="radio"
              class="body-kind-btn"
              :class="{ 'is-active': draft.http.auth.kind === item.value }"
              :aria-checked="draft.http.auth.kind === item.value"
              :disabled="disabled"
              :data-testid="`ws-auth-${item.value}`"
              @click="commitAuth({ kind: item.value })"
            >
              {{ item.label }}
            </button>
          </div>
          <p v-if="draft.http.auth.kind === 'none'" class="muted re-auth-none">
            {{ t('workspace.auth.noneHint') }}
          </p>
          <div v-else-if="draft.http.auth.kind === 'bearer'" class="field re-auth-field">
            <label class="field-label">{{ t('workspace.auth.token') }}</label>
            <a-input
              :value="draft.http.auth.token"
              :disabled="disabled"
              :placeholder="t('workspace.auth.tokenPlaceholder')"
              spellcheck="false"
              autocomplete="off"
              data-testid="ws-auth-token"
              @update:value="commitAuth({ token: $event })"
            />
            <p class="field-hint">{{ t('workspace.auth.bearerHint') }}</p>
          </div>
          <div v-else-if="draft.http.auth.kind === 'basic'" class="form-grid-2 re-auth-field">
            <div class="field">
              <label class="field-label">{{ t('workspace.auth.username') }}</label>
              <a-input
                :value="draft.http.auth.username"
                :disabled="disabled"
                spellcheck="false"
                autocomplete="off"
                data-testid="ws-auth-username"
                @update:value="commitAuth({ username: $event })"
              />
            </div>
            <div class="field">
              <label class="field-label">{{ t('workspace.auth.password') }}</label>
              <a-input
                :value="draft.http.auth.password"
                :disabled="disabled"
                spellcheck="false"
                autocomplete="off"
                data-testid="ws-auth-password"
                @update:value="commitAuth({ password: $event })"
              />
            </div>
            <p class="field-hint re-auth-grid-hint">{{ t('workspace.auth.basicHint') }}</p>
          </div>
          <div v-else class="form-grid-2 re-auth-field">
            <div class="field">
              <label class="field-label">{{ t('workspace.auth.customHeaderName') }}</label>
              <a-input
                :value="draft.http.auth.customHeaderName"
                :disabled="disabled"
                :placeholder="t('workspace.auth.customHeaderNamePlaceholder')"
                spellcheck="false"
                data-testid="ws-auth-header-name"
                @update:value="commitAuth({ customHeaderName: $event })"
              />
            </div>
            <div class="field">
              <label class="field-label">{{ t('workspace.auth.customHeaderValue') }}</label>
              <a-input
                :value="draft.http.auth.customHeaderValue"
                :disabled="disabled"
                spellcheck="false"
                autocomplete="off"
                data-testid="ws-auth-header-value"
                @update:value="commitAuth({ customHeaderValue: $event })"
              />
            </div>
            <p class="field-hint re-auth-grid-hint">{{ t('workspace.auth.customHint') }}</p>
          </div>
          <p class="field-hint">{{ t('workspace.auth.priorityHint') }}</p>
        </template>

        <!-- Body -->
        <template v-else-if="activeTab === 'body'">
          <BodyEditor
            :body="draft.http.body"
            :disabled="disabled"
            @update:body="patchHttp({ body: $event })"
            @extract="emit('extract', $event)"
          />
        </template>

        <!-- 请求级变量 -->
        <template v-else-if="activeTab === 'variables'">
          <div class="re-vars-head">
            <p class="field-hint re-vars-hint">{{ t('workspace.variables.requestHint') }}</p>
            <span class="re-var-env-chip" :title="t('workspace.variables.envContext')">
              <Icon name="globe" :size="12" />
              {{ t('workspace.variables.currentEnv', { name: environmentName }) }}
            </span>
          </div>
          <div class="req-vars-head">
            <span>{{ t('workspace.variables.requestTitle') }}</span>
            <button
              type="button"
              class="ws-ghost-btn is-compact"
              :disabled="disabled"
              data-testid="ws-request-var-add"
              @click="addRequestVar"
            >
              <Icon name="plus" :size="12" />
              {{ t('workspace.variables.add') }}
            </button>
          </div>
          <div v-if="draft.http.variables.length === 0" class="req-vars-empty muted">
            {{ t('workspace.variables.requestEmpty') }}
          </div>
          <div v-for="variable in draft.http.variables" :key="variable.id" class="req-var-row">
            <input
              type="checkbox"
              class="ws-check"
              :checked="variable.enabled"
              :disabled="disabled"
              :aria-label="t('workspace.variables.toggleVar', { name: variable.name || '—' })"
              data-testid="ws-request-var-enabled"
              :data-id="variable.id"
              @change="patchRequestVar(variable.id, { enabled: ($event.target as HTMLInputElement).checked })"
            />
            <input
              class="ws-inline-input is-mono"
              :value="variable.name"
              :disabled="disabled"
              :placeholder="t('workspace.variables.namePlaceholder')"
              spellcheck="false"
              autocomplete="off"
              :aria-label="t('workspace.variables.name')"
              data-testid="ws-request-var-name"
              :data-id="variable.id"
              @input="patchRequestVar(variable.id, { name: ($event.target as HTMLInputElement).value })"
            />
            <input
              class="ws-inline-input is-mono"
              :value="variable.value"
              :disabled="disabled"
              :placeholder="t('workspace.variables.valuePlaceholder')"
              spellcheck="false"
              autocomplete="off"
              :aria-label="t('workspace.variables.value')"
              data-testid="ws-request-var-value"
              :data-id="variable.id"
              @input="patchRequestVar(variable.id, { value: ($event.target as HTMLInputElement).value })"
            />
            <a-select
              size="small"
              class="req-var-type"
              :value="variable.type"
              :options="typeOptions"
              :disabled="disabled"
              :aria-label="t('workspace.variables.type')"
              data-testid="ws-request-var-type"
              :data-id="variable.id"
              @update:value="patchRequestVar(variable.id, { type: $event as VariableType })"
            />
            <button
              type="button"
              class="ws-icon-btn is-danger"
              :disabled="disabled"
              :aria-label="t('workspace.variables.remove')"
              :title="t('workspace.variables.remove')"
              data-testid="ws-request-var-delete"
              :data-id="variable.id"
              @click="removeRequestVar(variable.id)"
            >
              <Icon name="trash" :size="12" />
            </button>
          </div>
          <p class="field-hint">{{ t('workspace.variables.priorityHint') }}</p>
          <div v-if="environmentVariables.length > 0" class="re-env-vars" data-testid="ws-env-vars-hint">
            <p class="re-env-vars-title">{{ t('workspace.variables.envAvailable', { count: environmentVariables.length }) }}</p>
            <div class="re-env-var-chips">
              <span
                v-for="variable in environmentVariables.slice(0, 12)"
                :key="variable.id"
                class="ws-var-chip"
              :title="variableTitle(variable)"
              >
                {{ variable.name }}
              </span>
            </div>
          </div>
        </template>

        <!-- 高级选项 -->
        <template v-else-if="activeTab === 'options'">
          <div class="ws-options-grid">
            <div class="field">
              <label class="field-label">{{ t('workspace.options.timeout') }}</label>
              <a-input
                :value="timeoutValue()"
                :disabled="disabled"
                inputmode="numeric"
                :placeholder="t('workspace.options.inheritPlaceholder')"
                data-testid="ws-option-timeout"
                @update:value="setTimeoutValue"
                @blur="setTimeoutBlur"
              />
              <p class="field-hint">{{ t('workspace.options.timeoutHint') }}</p>
            </div>
            <div class="field">
              <label class="field-label">{{ t('workspace.options.redirect') }}</label>
              <a-select
                :value="redirectValue()"
                :disabled="disabled"
                :options="[
                  { value: '', label: t('workspace.options.inherit') },
                  { value: 'true', label: t('workspace.options.follow') },
                  { value: 'false', label: t('workspace.options.manual') },
                ]"
                data-testid="ws-option-redirect"
                @update:value="setOptionBool('followRedirects', String($event))"
              />
            </div>
            <div class="field">
              <label class="field-label">{{ t('workspace.options.insecure') }}</label>
              <a-select
                :value="insecureValue()"
                :disabled="disabled"
                :options="[
                  { value: '', label: t('workspace.options.inherit') },
                  { value: 'true', label: t('workspace.options.insecureOn') },
                  { value: 'false', label: t('workspace.options.insecureOff') },
                ]"
                data-testid="ws-option-insecure"
                @update:value="setOptionBool('insecure', String($event))"
              />
            </div>
            <div class="field">
              <label class="field-label">{{ t('workspace.options.proxy') }}</label>
              <a-input
                :value="draft.http.options.proxy"
                :disabled="disabled"
                placeholder="http://127.0.0.1:7890"
                spellcheck="false"
                data-testid="ws-option-proxy"
                @update:value="patchHttp({ options: { ...draft.http.options, proxy: $event } })"
              />
            </div>
            <div class="field">
              <label class="field-label">{{ t('workspace.options.proxyAuth') }}</label>
              <a-input
                :value="draft.http.options.proxyAuthorization"
                :disabled="disabled"
                :placeholder="t('workspace.options.proxyAuthPlaceholder')"
                autocomplete="off"
                data-testid="ws-option-proxy-auth"
                @update:value="patchHttp({ options: { ...draft.http.options, proxyAuthorization: $event } })"
              />
            </div>
          </div>
          <p class="field-hint">{{ t('workspace.options.overrideHint') }}</p>
          <p class="field-hint">{{ t('workspace.options.trialCapHint') }}</p>
        </template>

        <!-- 执行条件 / 前置 -->
        <template v-else-if="activeTab === 'conditions' && showConditions">
          <ConditionsEditor
            :draft="draft"
            :disabled="disabled"
            test-id-prefix="ws"
            @update:draft="patchConditionsDraft"
            @extract="emit('extract', $event)"
          />
        </template>

        <!-- 成功判定 -->
        <template v-else-if="activeTab === 'judgment' && showConditions">
          <div class="re-judgment">
            <p class="field-hint">{{ t('workspace.judgment.hint') }}</p>
            <div class="form-grid-2">
              <div class="field">
                <label class="field-label">{{ t('condition.expectStatus') }}</label>
                <a-input
                  :value="draft.expectStatus"
                  :disabled="disabled"
                  :placeholder="t('condition.expectStatusPlaceholder')"
                  data-testid="ws-expect-status"
                  @update:value="patchExpect({ expectStatus: $event })"
                />
                <p class="field-hint">{{ t('workspace.judgment.statusHint') }}</p>
              </div>
              <div class="field">
                <label class="field-label">{{ t('condition.expr') }}</label>
                <a-input
                  :value="draft.expectExpr"
                  :disabled="disabled"
                  :placeholder="t('condition.exprPlaceholder')"
                  data-testid="ws-expect-expr"
                  @update:value="patchExpect({ expectExpr: $event })"
                />
                <p class="field-hint">{{ t('workspace.judgment.exprHint') }}</p>
              </div>
            </div>
            <div class="field">
              <label class="field-label">{{ t('workspace.judgment.bodyLabel') }}</label>
              <a-textarea
                :value="draft.expectBody"
                :disabled="disabled"
                :auto-size="{ minRows: 3, maxRows: 10 }"
                :placeholder="t('workspace.judgment.bodyPlaceholder')"
                spellcheck="false"
                data-testid="ws-expect-body"
                @update:value="patchExpect({ expectBody: String($event ?? '') })"
              />
              <p class="field-hint">{{ t('workspace.judgment.bodyHint') }}</p>
            </div>
            <p class="field-hint">{{ t('workspace.judgment.combineHint') }}</p>
          </div>
        </template>

        <!-- 通知 -->
        <template v-else-if="activeTab === 'notify' && showConditions">
          <div class="re-notify">
            <label class="ws-switch-label re-notify-switch">
              <input
                type="checkbox"
                class="ws-check is-switch"
                :checked="notifyEnabled"
                :disabled="disabled"
                data-testid="ws-notify-enabled"
                @change="toggleNotify"
              />
              <span>
                <strong>{{ t('workspace.notify.enableTitle') }}</strong>
                <span class="muted"> · {{ t('workspace.notify.enableHint') }}</span>
              </span>
            </label>

            <template v-if="notifyEnabled">
              <label class="ws-switch-label re-notify-switch is-real" :class="{ 'is-disabled': !notifyEnabled }">
                <input
                  type="checkbox"
                  class="ws-check is-switch"
                  :checked="sendNotify && notifyEnabled"
                  :disabled="disabled || !notifyEnabled"
                  data-testid="ws-send-notify"
                  @change="toggleSendNotify"
                />
                <span>
                  <strong>{{ t('workspace.notify.sendTitle') }}</strong>
                  <span class="muted"> · {{ t('workspace.notify.sendHint') }}</span>
                </span>
              </label>
              <div class="ws-inline-warning" role="note">
                <Icon name="warning" :size="13" />
                {{ t('workspace.notify.realWarning') }}
              </div>

              <template v-if="notifyDraft">
                <HttpDraftEditor
                  :http="notifyDraft"
                  :disabled="disabled"
                  test-id-prefix="ws-notify"
                  :default-section="'headers'"
                  @update:http="patchNotify"
                  @extract="emit('extract', $event)"
                />
              </template>
              <div v-else class="re-notify-empty">
                <p class="field-hint">{{ t('workspace.notify.emptyHint') }}</p>
                <button
                  type="button"
                  class="ws-ghost-btn is-compact"
                  :disabled="disabled"
                  data-testid="ws-notify-add"
                  @click="addNotifyDraft"
                >
                  <Icon name="plus" :size="12" />
                  {{ t('workspace.notify.addDraft') }}
                </button>
              </div>
            </template>
            <p v-else class="field-hint">{{ t('workspace.notify.offHint') }}</p>
          </div>
        </template>
      </div>
    </template>
  </div>
</template>

<style scoped>
.request-editor {
  display: flex;
  flex-direction: column;
  gap: 8px;
  min-width: 0;
}
.re-mode-bar {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 6px 10px;
}
.re-mode-switch {
  display: inline-flex;
  gap: 2px;
  padding: 2px;
  border-radius: 9px;
  background: var(--fill);
}
.re-mode-hint {
  font-size: 11.5px;
}
.re-tabs {
  display: flex;
  flex-wrap: wrap;
  gap: 2px;
  border-bottom: 1px solid var(--border);
  padding-bottom: 2px;
}
.re-tab {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 5px 10px;
  min-height: 30px;
  border: none;
  border-bottom: 2px solid transparent;
  border-radius: 7px 7px 0 0;
  background: transparent;
  color: var(--text-secondary);
  font-family: inherit;
  font-size: 12px;
  cursor: pointer;
}
.re-tab:hover {
  background: var(--fill);
  color: var(--text);
}
.re-tab.is-active {
  color: var(--accent);
  border-bottom-color: var(--accent);
  font-weight: 550;
}
.re-tab:disabled {
  opacity: 0.55;
  cursor: not-allowed;
}
.re-section {
  min-width: 0;
  padding-top: 2px;
}
.auth-kinds {
  display: inline-flex;
  flex-wrap: wrap;
  gap: 2px;
  padding: 2px;
  border-radius: 9px;
  background: var(--fill);
  margin-bottom: 8px;
}
.re-auth-none {
  font-size: 12px;
  margin: 6px 0;
}
.re-auth-field {
  margin-top: 4px;
}
.re-auth-grid-hint {
  grid-column: 1 / -1;
}
.re-vars-head {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
}
.re-vars-hint {
  margin: 0;
}
.re-var-env-chip {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  font-size: 11px;
  padding: 2px 8px;
  border-radius: 999px;
  background: var(--accent-soft);
  color: var(--accent);
}
.re-env-vars {
  padding: 8px 10px;
  border: 1px solid var(--border);
  border-radius: var(--radius-sm);
  background: var(--bg-secondary);
}
.re-env-vars-title {
  margin: 0 0 5px;
  font-size: 11.5px;
  color: var(--text-secondary);
}
.re-env-var-chips {
  display: flex;
  flex-wrap: wrap;
  gap: 4px;
}
.ws-var-chip {
  font-family: var(--font-mono);
  font-size: 10.5px;
  padding: 1px 6px;
  border-radius: 5px;
  background: var(--panel);
  border: 1px solid var(--border);
  color: var(--text-secondary);
}
.re-judgment {
  display: flex;
  flex-direction: column;
  gap: 10px;
}
.re-judgment .field {
  margin: 0;
}
.re-notify {
  display: flex;
  flex-direction: column;
  gap: 10px;
}
.re-notify-switch {
  padding: 8px 10px;
  border: 1px solid var(--border);
  border-radius: var(--radius-md);
  background: var(--bg-secondary);
}
.re-notify-switch.is-real {
  border-color: var(--warn);
  background: var(--warn-soft);
}
.re-notify-empty {
  display: flex;
  flex-direction: column;
  align-items: flex-start;
  gap: 6px;
}
</style>
