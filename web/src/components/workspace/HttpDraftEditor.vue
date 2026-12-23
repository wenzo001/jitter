<script setup lang="ts">
/**
 * 完整 HttpDraft 编辑器（主请求 / 前置 / 通知共用）。
 *
 * 用于前置 / 通知这类子请求：自带请求行（方法 + URL）与
 * Query / Headers / Cookies / Auth / Body / 变量 / 高级选项 分区。
 * 主请求的编辑器（RequestEditor）用同样的子组件按页签平铺，避免嵌套页签。
 */
import { computed, ref } from 'vue'
import { useI18n } from 'vue-i18n'
import Icon from '@/components/common/Icon.vue'
import KeyValueEditor from './KeyValueEditor.vue'
import BodyEditor from './BodyEditor.vue'
import {
  createDraftVariable,
  createKeyValueRow,
  HTTP_METHODS,
  VARIABLE_TYPES,
  type AuthDraft,
  type DraftVariable,
  type ExtractVariableRequest,
  type HttpDraft,
  type KeyValueRow,
  type VariableType,
} from '@/types/workspace'

export type HttpDraftSection =
  | 'query'
  | 'headers'
  | 'cookies'
  | 'auth'
  | 'body'
  | 'variables'
  | 'options'

const props = withDefaults(
  defineProps<{
    http: HttpDraft
    disabled?: boolean
    testIdPrefix?: string
    allowExtract?: boolean
    showRequestLine?: boolean
    defaultSection?: HttpDraftSection
  }>(),
  {
    disabled: false,
    testIdPrefix: 'ws-sub',
    allowExtract: true,
    showRequestLine: true,
    defaultSection: 'headers',
  },
)

const emit = defineEmits<{
  'update:http': [http: HttpDraft]
  extract: [request: ExtractVariableRequest]
}>()

const { t } = useI18n()

const section = ref<HttpDraftSection>(props.defaultSection)

const methodOptions = computed(() => HTTP_METHODS.map((method) => ({ value: method, label: method })))
const typeOptions = computed(() =>
  VARIABLE_TYPES.map((type) => ({ value: type, label: t(`workspace.variable.type.${type}`) })),
)

const sections = computed<Array<{ key: HttpDraftSection; label: string; count?: number }>>(() => [
  { key: 'query', label: t('workspace.tabs.query'), count: props.http.query.length },
  { key: 'headers', label: t('workspace.tabs.headers'), count: props.http.headers.length },
  { key: 'cookies', label: t('workspace.tabs.cookies'), count: props.http.cookies.length },
  { key: 'auth', label: t('workspace.tabs.auth') },
  { key: 'body', label: t('workspace.tabs.body') },
  { key: 'variables', label: t('workspace.tabs.variables'), count: props.http.variables.length },
  { key: 'options', label: t('workspace.tabs.options') },
])

function commit(patch: Partial<HttpDraft>): void {
  if (props.disabled) return
  emit('update:http', { ...props.http, ...patch })
}

function commitRows(key: 'query' | 'headers' | 'cookies', rows: KeyValueRow[]): void {
  commit({ [key]: rows } as Partial<HttpDraft>)
}

function patchAuth(patch: Partial<AuthDraft>): void {
  commit({ auth: { ...props.http.auth, ...patch } })
}

function setAuthKind(kind: AuthDraft['kind']): void {
  patchAuth({ kind })
}

function patchVariable(id: string, patch: Partial<DraftVariable>): void {
  commit({
    variables: props.http.variables.map((item) =>
      item.id === id ? { ...item, ...patch } : item,
    ),
  })
}

function addVariable(): void {
  commit({ variables: [...props.http.variables, createDraftVariable()] })
}

function removeVariable(id: string): void {
  commit({ variables: props.http.variables.filter((item) => item.id !== id) })
}

function timeoutValue(): string {
  return props.http.options.timeoutMs === null ? '' : String(props.http.options.timeoutMs)
}

function setTimeoutValue(value: string): void {
  const trimmed = value.trim()
  if (trimmed === '') {
    commit({ options: { ...props.http.options, timeoutMs: null } })
    return
  }
  const parsed = Number(trimmed)
  if (Number.isFinite(parsed) && parsed >= 1) {
    commit({ options: { ...props.http.options, timeoutMs: Math.round(parsed) } })
  }
}

function setTimeoutBlur(event: Event): void {
  const input = event.target as HTMLInputElement
  const parsed = Number(input.value)
  if (input.value.trim() !== '' && (!Number.isFinite(parsed) || parsed < 1)) {
    input.value = timeoutValue()
  } else if (input.value.trim() === '') {
    commit({ options: { ...props.http.options, timeoutMs: null } })
  }
}

function redirectValue(): string {
  return props.http.options.followRedirects === null ? '' : props.http.options.followRedirects ? 'true' : 'false'
}

function insecureValue(): string {
  return props.http.options.insecure === null ? '' : props.http.options.insecure ? 'true' : 'false'
}

function setOptionBool(key: 'followRedirects' | 'insecure', raw: string): void {
  commit({
    options: {
      ...props.http.options,
      [key]: raw === '' ? null : raw === 'true',
    },
  })
}

function onExtract(request: ExtractVariableRequest): void {
  emit('extract', request)
}

const authKinds = computed<Array<{ value: AuthDraft['kind']; label: string }>>(() => [
  { value: 'none', label: t('workspace.auth.kindNone') },
  { value: 'bearer', label: t('workspace.auth.kindBearer') },
  { value: 'basic', label: t('workspace.auth.kindBasic') },
  { value: 'custom', label: t('workspace.auth.kindCustom') },
])

const prefix = computed(() => props.testIdPrefix)
</script>

<template>
  <div class="http-draft-editor" :data-testid="`${prefix}-editor`">
    <div v-if="showRequestLine" class="http-request-line">
      <a-select
        :value="http.method"
        :options="methodOptions"
        :disabled="disabled"
        class="http-method-select"
        :aria-label="t('workspace.request.method')"
        :data-testid="`${prefix}-method`"
        @update:value="commit({ method: String($event) })"
      />
      <input
        class="ws-inline-input is-mono http-url-input"
        :value="http.url"
        :disabled="disabled"
        :placeholder="t('workspace.request.urlPlaceholder')"
        :aria-label="t('workspace.request.url')"
        spellcheck="false"
        autocomplete="off"
        :data-testid="`${prefix}-url`"
        @input="commit({ url: ($event.target as HTMLInputElement).value })"
      />
    </div>

    <div class="http-tabs" role="tablist" :aria-label="t('workspace.tabs.label')">
      <button
        v-for="item in sections"
        :key="item.key"
        type="button"
        role="tab"
        class="http-tab"
        :class="{ 'is-active': section === item.key }"
        :aria-selected="section === item.key"
        :disabled="disabled"
        :data-testid="`${prefix}-section-${item.key}`"
        @click="section = item.key"
      >
        {{ item.label }}
        <span v-if="item.count" class="http-tab-count">{{ item.count }}</span>
      </button>
    </div>

    <div class="http-section" role="tabpanel">
      <!-- Query -->
      <template v-if="section === 'query'">
        <KeyValueEditor
          :rows="http.query"
          table="query"
          :disabled="disabled"
          :allow-extract="allowExtract"
          :test-id-prefix="`${prefix}-query-row`"
          @update:rows="commitRows('query', $event)"
          @extract="onExtract"
        />
        <p class="field-hint">{{ t('workspace.queryHint') }}</p>
      </template>

      <!-- Headers -->
      <template v-else-if="section === 'headers'">
        <KeyValueEditor
          :rows="http.headers"
          table="headers"
          :disabled="disabled"
          :allow-extract="allowExtract"
          :test-id-prefix="`${prefix}-header-row`"
          @update:rows="commitRows('headers', $event)"
          @extract="onExtract"
        />
        <p class="field-hint">{{ t('workspace.headersHint') }}</p>
      </template>

      <!-- Cookies -->
      <template v-else-if="section === 'cookies'">
        <KeyValueEditor
          :rows="http.cookies"
          table="cookies"
          :disabled="disabled"
          :allow-extract="allowExtract"
          :test-id-prefix="`${prefix}-cookie-row`"
          @update:rows="commitRows('cookies', $event)"
          @extract="onExtract"
        />
        <p class="field-hint">{{ t('workspace.cookiesHint') }}</p>
      </template>

      <!-- Auth -->
      <template v-else-if="section === 'auth'">
        <div class="auth-kinds" role="radiogroup" :aria-label="t('workspace.auth.kindLabel')">
          <button
            v-for="item in authKinds"
            :key="item.value"
            type="button"
            role="radio"
            class="body-kind-btn"
            :class="{ 'is-active': http.auth.kind === item.value }"
            :aria-checked="http.auth.kind === item.value"
            :disabled="disabled"
            :data-testid="`${prefix}-auth-${item.value}`"
            @click="setAuthKind(item.value)"
          >
            {{ item.label }}
          </button>
        </div>

        <div v-if="http.auth.kind === 'none'" class="auth-none muted">
          {{ t('workspace.auth.noneHint') }}
        </div>
        <div v-else-if="http.auth.kind === 'bearer'" class="field">
          <label class="field-label">{{ t('workspace.auth.token') }}</label>
          <a-input
            :value="http.auth.token"
            :disabled="disabled"
            :placeholder="t('workspace.auth.tokenPlaceholder')"
            autocomplete="off"
            spellcheck="false"
            :data-testid="`${prefix}-auth-token`"
            @update:value="patchAuth({ token: $event })"
          />
          <p class="field-hint">{{ t('workspace.auth.bearerHint') }}</p>
        </div>
        <div v-else-if="http.auth.kind === 'basic'" class="form-grid-2">
          <div class="field">
            <label class="field-label">{{ t('workspace.auth.username') }}</label>
            <a-input
              :value="http.auth.username"
              :disabled="disabled"
              autocomplete="off"
              spellcheck="false"
              :data-testid="`${prefix}-auth-username`"
              @update:value="patchAuth({ username: $event })"
            />
          </div>
          <div class="field">
            <label class="field-label">{{ t('workspace.auth.password') }}</label>
            <a-input
              :value="http.auth.password"
              :disabled="disabled"
              autocomplete="off"
              spellcheck="false"
              :data-testid="`${prefix}-auth-password`"
              @update:value="patchAuth({ password: $event })"
            />
          </div>
          <p class="field-hint auth-hint">{{ t('workspace.auth.basicHint') }}</p>
        </div>
        <div v-else class="form-grid-2">
          <div class="field">
            <label class="field-label">{{ t('workspace.auth.customHeaderName') }}</label>
            <a-input
              :value="http.auth.customHeaderName"
              :disabled="disabled"
              :placeholder="t('workspace.auth.customHeaderNamePlaceholder')"
              spellcheck="false"
              :data-testid="`${prefix}-auth-header-name`"
              @update:value="patchAuth({ customHeaderName: $event })"
            />
          </div>
          <div class="field">
            <label class="field-label">{{ t('workspace.auth.customHeaderValue') }}</label>
            <a-input
              :value="http.auth.customHeaderValue"
              :disabled="disabled"
              autocomplete="off"
              spellcheck="false"
              :data-testid="`${prefix}-auth-header-value`"
              @update:value="patchAuth({ customHeaderValue: $event })"
            />
          </div>
          <p class="field-hint auth-hint">{{ t('workspace.auth.customHint') }}</p>
        </div>
      </template>

      <!-- Body -->
      <template v-else-if="section === 'body'">
        <BodyEditor
          :body="http.body"
          :disabled="disabled"
          :form-test-id-prefix="`${prefix}-form-row`"
          @update:body="commit({ body: $event })"
          @extract="onExtract"
        />
      </template>

      <!-- 请求级变量 -->
      <template v-else-if="section === 'variables'">
        <div class="req-vars">
          <div class="req-vars-head">
            <span>{{ t('workspace.variables.requestTitle') }}</span>
            <button
              type="button"
              class="ws-ghost-btn is-compact"
              :disabled="disabled"
              :data-testid="`${prefix}-var-add`"
              @click="addVariable"
            >
              <Icon name="plus" :size="12" />
              {{ t('workspace.variables.add') }}
            </button>
          </div>
          <p class="field-hint">{{ t('workspace.variables.requestHint') }}</p>
          <div v-if="http.variables.length === 0" class="req-vars-empty muted">
            {{ t('workspace.variables.requestEmpty') }}
          </div>
          <div v-for="variable in http.variables" :key="variable.id" class="req-var-row">
            <input
              type="checkbox"
              class="ws-check"
              :checked="variable.enabled"
              :disabled="disabled"
              :aria-label="t('workspace.variables.toggleVar', { name: variable.name || '—' })"
              :data-testid="`${prefix}-var-enabled`"
              :data-id="variable.id"
              @change="patchVariable(variable.id, { enabled: ($event.target as HTMLInputElement).checked })"
            />
            <input
              class="ws-inline-input is-mono"
              :value="variable.name"
              :disabled="disabled"
              :placeholder="t('workspace.variables.namePlaceholder')"
              spellcheck="false"
              autocomplete="off"
              :aria-label="t('workspace.variables.name')"
              :data-testid="`${prefix}-var-name`"
              :data-id="variable.id"
              @input="patchVariable(variable.id, { name: ($event.target as HTMLInputElement).value })"
            />
            <input
              class="ws-inline-input is-mono"
              :value="variable.value"
              :disabled="disabled"
              :placeholder="t('workspace.variables.valuePlaceholder')"
              spellcheck="false"
              autocomplete="off"
              :aria-label="t('workspace.variables.value')"
              :data-testid="`${prefix}-var-value`"
              :data-id="variable.id"
              @input="patchVariable(variable.id, { value: ($event.target as HTMLInputElement).value })"
            />
            <a-select
              size="small"
              class="req-var-type"
              :value="variable.type"
              :options="typeOptions"
              :disabled="disabled"
              :aria-label="t('workspace.variables.type')"
              :data-testid="`${prefix}-var-type`"
              :data-id="variable.id"
              @update:value="patchVariable(variable.id, { type: $event as VariableType })"
            />
            <button
              type="button"
              class="ws-icon-btn is-danger"
              :disabled="disabled"
              :aria-label="t('workspace.variables.remove')"
              :title="t('workspace.variables.remove')"
              :data-testid="`${prefix}-var-delete`"
              :data-id="variable.id"
              @click="removeVariable(variable.id)"
            >
              <Icon name="trash" :size="12" />
            </button>
          </div>
        </div>
      </template>

      <!-- 高级选项 -->
      <template v-else>
        <div class="ws-options-grid">
          <div class="field">
            <label class="field-label">{{ t('workspace.options.timeout') }}</label>
            <a-input
              :value="timeoutValue()"
              :disabled="disabled"
              inputmode="numeric"
              :placeholder="t('workspace.options.inheritPlaceholder')"
              :data-testid="`${prefix}-timeout`"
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
              :data-testid="`${prefix}-redirect`"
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
              :data-testid="`${prefix}-insecure`"
              @update:value="setOptionBool('insecure', String($event))"
            />
          </div>
          <div class="field">
            <label class="field-label">{{ t('workspace.options.proxy') }}</label>
            <a-input
              :value="http.options.proxy"
              :disabled="disabled"
              placeholder="http://127.0.0.1:7890"
              spellcheck="false"
              :data-testid="`${prefix}-proxy`"
              @update:value="commit({ options: { ...http.options, proxy: $event } })"
            />
          </div>
          <div class="field">
            <label class="field-label">{{ t('workspace.options.proxyAuth') }}</label>
            <a-input
              :value="http.options.proxyAuthorization"
              :disabled="disabled"
              :placeholder="t('workspace.options.proxyAuthPlaceholder')"
              autocomplete="off"
              :data-testid="`${prefix}-proxy-auth`"
              @update:value="commit({ options: { ...http.options, proxyAuthorization: $event } })"
            />
          </div>
        </div>
        <p class="field-hint">{{ t('workspace.options.overrideHint') }}</p>
      </template>
    </div>
  </div>
</template>

<style scoped>
.http-draft-editor {
  display: flex;
  flex-direction: column;
  gap: 8px;
  min-width: 0;
}
.http-request-line {
  display: flex;
  gap: 6px;
  align-items: center;
  min-width: 0;
}
.http-method-select {
  flex: none;
  width: 104px;
}
.http-url-input {
  flex: 1 1 auto;
  min-width: 0;
  height: 32px;
  font-size: 12px;
}
.http-tabs {
  display: flex;
  flex-wrap: wrap;
  gap: 2px;
  padding-bottom: 2px;
  border-bottom: 1px solid var(--border);
}
.http-tab {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 5px 9px;
  border: none;
  border-radius: 7px 7px 0 0;
  background: transparent;
  color: var(--text-secondary);
  font-family: inherit;
  font-size: 12px;
  cursor: pointer;
  border-bottom: 2px solid transparent;
  min-height: 30px;
}
.http-tab:hover {
  color: var(--text);
  background: var(--fill);
}
.http-tab.is-active {
  color: var(--accent);
  border-bottom-color: var(--accent);
  font-weight: 550;
}
.http-tab:disabled {
  opacity: 0.55;
  cursor: not-allowed;
}
.http-tab-count {
  font-size: 10px;
  min-width: 16px;
  padding: 0 4px;
  border-radius: 999px;
  background: var(--fill);
  color: var(--text-secondary);
  font-variant-numeric: tabular-nums;
}
.http-tab.is-active .http-tab-count {
  background: var(--accent-soft);
  color: var(--accent);
}
.http-section {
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
.auth-none {
  font-size: 12px;
  padding: 8px 0;
}
.auth-hint {
  grid-column: 1 / -1;
}
.req-vars {
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.req-vars-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  font-size: 12px;
  font-weight: 550;
}
.req-vars-empty {
  font-size: 12px;
  padding: 8px 10px;
  border: 1px dashed var(--border-strong);
  border-radius: var(--radius-sm);
}
.req-var-row {
  display: grid;
  grid-template-columns: 22px minmax(80px, 0.7fr) minmax(110px, 1.3fr) 86px 26px;
  gap: 5px;
  align-items: center;
  min-width: 0;
}
.req-var-type {
  width: 86px;
}
.ws-options-grid {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(190px, 1fr));
  gap: 10px 12px;
}
.ws-options-grid .field {
  margin: 0;
}
@media (max-width: 640px) {
  .req-var-row {
    grid-template-columns: 22px minmax(0, 1fr) 80px 26px;
    grid-template-areas:
      'enabled name type delete'
      'enabled value value delete';
    row-gap: 4px;
  }
  .req-var-row > :nth-child(1) {
    grid-area: enabled;
  }
  .req-var-row > :nth-child(2) {
    grid-area: name;
  }
  .req-var-row > :nth-child(3) {
    grid-area: value;
  }
  .req-var-row > :nth-child(4) {
    grid-area: type;
  }
  .req-var-row > :nth-child(5) {
    grid-area: delete;
  }
}
</style>
