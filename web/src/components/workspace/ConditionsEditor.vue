<script setup lang="ts">
/**
 * 执行条件编辑器：本地 / 主机条件 + 可选前置请求 + 前置成功判定。
 * 普通调试新建时默认关闭；只有用户显式开启才执行条件判断。
 */
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import Icon from '@/components/common/Icon.vue'
import HttpDraftEditor from './HttpDraftEditor.vue'
import { WEEKDAYS } from '@/utils/condition'
import {
  cloneDraft,
  createEmptyHttpDraft,
  type ConditionDraft,
  type DraftSource,
  type ExtractVariableRequest,
  type HttpDraft,
  type RequestDraft,
} from '@/types/workspace'

const props = withDefaults(
  defineProps<{
    draft: RequestDraft
    disabled?: boolean
    testIdPrefix?: string
    /** 前置请求来源标记（从历史/任务带入时保留原 source）。 */
    source?: DraftSource
  }>(),
  { disabled: false, testIdPrefix: 'ws', source: 'manual' },
)

const emit = defineEmits<{
  'update:draft': [draft: RequestDraft]
  extract: [request: ExtractVariableRequest]
}>()

const { t } = useI18n()

const conditions = computed(() => props.draft.conditions)
const weekdayOptions = computed(() =>
  WEEKDAYS.map((day) => ({ value: day.value, label: t(day.localeKey) })),
)

const dayTypeOptions = computed<Array<{ value: ConditionDraft['dayType']; label: string }>>(() => [
  { value: '', label: t('workspace.conditions.dayAny') },
  { value: 'workday', label: t('workspace.conditions.dayWorkday') },
  { value: 'offday', label: t('workspace.conditions.dayOffday') },
])

const localConditionCount = computed(() => {
  const c = conditions.value
  return [
    c.weekdays.length > 0,
    Boolean(c.timeStart || c.timeEnd),
    c.requireAc,
    c.requireNetwork,
    Boolean(c.ipPattern.trim()),
    Boolean(c.dayType),
  ].filter(Boolean).length
})

const hasAnyCondition = computed(
  () => localConditionCount.value > 0 || props.draft.precheck !== null,
)

const showEmptyWarning = computed(
  () => props.draft.precheckEnabled && !hasAnyCondition.value,
)

function patchDraft(patch: Partial<RequestDraft>): void {
  if (props.disabled) return
  emit('update:draft', { ...cloneDraft(props.draft), ...patch })
}

function patchConditions(patch: Partial<ConditionDraft>): void {
  patchDraft({ conditions: { ...conditions.value, ...patch } })
}

function togglePrecheck(event: Event): void {
  patchDraft({ precheckEnabled: (event.target as HTMLInputElement).checked })
}

function toggleWeekday(value: number, event: Event): void {
  const checked = (event.target as HTMLInputElement).checked
  const current = new Set(conditions.value.weekdays)
  if (checked) current.add(value)
  else current.delete(value)
  const order = [1, 2, 3, 4, 5, 6, 0]
  patchConditions({ weekdays: order.filter((day) => current.has(day)) })
}

function addPrecheck(): void {
  patchDraft({ precheck: createEmptyHttpDraft({ source: props.source }) })
}

function patchPrecheck(http: HttpDraft): void {
  patchDraft({ precheck: http })
}

function removePrecheck(): void {
  patchDraft({ precheck: null })
}

const prefix = computed(() => props.testIdPrefix)
</script>

<template>
  <div class="conditions-editor" :data-testid="`${prefix}-conditions`">
    <div class="cond-switch-row">
      <label class="ws-switch-label">
        <input
          type="checkbox"
          class="ws-check is-switch"
          :checked="draft.precheckEnabled"
          :disabled="disabled"
          :data-testid="`${prefix}-toggle-precheck`"
          @change="togglePrecheck"
        />
        <span>
          <strong>{{ t('workspace.conditions.enableTitle') }}</strong>
          <span class="muted"> · {{ t('workspace.conditions.enableHint') }}</span>
        </span>
      </label>
    </div>

    <template v-if="draft.precheckEnabled">
      <div v-if="showEmptyWarning" class="ws-inline-warning" role="status" data-testid="ws-cond-empty-warning">
        <Icon name="warning" :size="13" />
        {{ t('workspace.conditions.emptyWarning') }}
      </div>

      <!-- 本地 / 主机条件 -->
      <section class="cond-section">
        <h4 class="cond-title">{{ t('workspace.conditions.localTitle') }}</h4>
        <div class="field">
          <label class="field-label">{{ t('condition.weekdayLabel') }}</label>
          <div class="cond-weekdays">
            <label v-for="day in weekdayOptions" :key="day.value" class="cond-weekday">
              <input
                type="checkbox"
                class="ws-check"
                :checked="conditions.weekdays.includes(day.value)"
                :disabled="disabled"
                :data-testid="`${prefix}-cond-weekday`"
                :data-day="day.value"
                @change="toggleWeekday(day.value, $event)"
              />
              <span>{{ day.label }}</span>
            </label>
          </div>
          <p class="field-hint">{{ t('condition.weekdayHint') }}</p>
        </div>

        <div class="form-grid-2">
          <div class="field">
            <label class="field-label">{{ t('condition.timeStart') }}</label>
            <input
              type="time"
              class="ws-native-input"
              :value="conditions.timeStart"
              :disabled="disabled"
              :aria-label="t('condition.timeStart')"
              :data-testid="`${prefix}-cond-time-start`"
              @input="patchConditions({ timeStart: ($event.target as HTMLInputElement).value })"
            />
          </div>
          <div class="field">
            <label class="field-label">{{ t('condition.timeEnd') }}</label>
            <input
              type="time"
              class="ws-native-input"
              :value="conditions.timeEnd"
              :disabled="disabled"
              :aria-label="t('condition.timeEnd')"
              :data-testid="`${prefix}-cond-time-end`"
              @input="patchConditions({ timeEnd: ($event.target as HTMLInputElement).value })"
            />
          </div>
        </div>
        <p class="field-hint">{{ t('condition.timeHint') }}</p>

        <div class="cond-check-row">
          <label class="cond-check">
            <input
              type="checkbox"
              class="ws-check"
              :checked="conditions.requireAc"
              :disabled="disabled"
              :data-testid="`${prefix}-cond-ac`"
              @change="patchConditions({ requireAc: ($event.target as HTMLInputElement).checked })"
            />
            <span>{{ t('condition.requireAc') }}</span>
          </label>
          <label class="cond-check">
            <input
              type="checkbox"
              class="ws-check"
              :checked="conditions.requireNetwork"
              :disabled="disabled"
              :data-testid="`${prefix}-cond-network`"
              @change="patchConditions({ requireNetwork: ($event.target as HTMLInputElement).checked })"
            />
            <span>{{ t('condition.requireNetwork') }}</span>
          </label>
        </div>

        <div class="field">
          <label class="field-label">{{ t('condition.dayType') }}</label>
          <div class="cond-daytypes" role="radiogroup" :aria-label="t('condition.dayType')">
            <button
              v-for="item in dayTypeOptions"
              :key="item.value"
              type="button"
              role="radio"
              class="body-kind-btn"
              :class="{ 'is-active': conditions.dayType === item.value }"
              :aria-checked="conditions.dayType === item.value"
              :disabled="disabled"
              :data-testid="`${prefix}-cond-daytype`"
              :data-value="item.value || 'any'"
              @click="patchConditions({ dayType: item.value })"
            >
              {{ item.label }}
            </button>
          </div>
        </div>

        <div class="field">
          <label class="field-label">{{ t('condition.ipOnly') }}</label>
          <a-input
            :value="conditions.ipPattern"
            :disabled="disabled"
            :placeholder="t('condition.ipPlaceholder')"
            allow-clear
            :data-testid="`${prefix}-cond-ip`"
            @update:value="patchConditions({ ipPattern: $event })"
          />
          <p class="field-hint">{{ t('condition.ipHint') }}</p>
        </div>
      </section>

      <!-- 前置请求 -->
      <section class="cond-section">
        <div class="cond-title-row">
          <h4 class="cond-title">{{ t('workspace.conditions.precheckTitle') }}</h4>
          <button
            v-if="draft.precheck === null"
            type="button"
            class="ws-ghost-btn is-compact"
            :disabled="disabled"
            :data-testid="`${prefix}-precheck-add`"
            @click="addPrecheck"
          >
            <Icon name="plus" :size="12" />
            {{ t('workspace.conditions.addPrecheck') }}
          </button>
          <button
            v-else
            type="button"
            class="ws-ghost-btn is-compact is-danger"
            :disabled="disabled"
            :data-testid="`${prefix}-precheck-remove`"
            @click="removePrecheck"
          >
            <Icon name="trash" :size="12" />
            {{ t('workspace.conditions.removePrecheck') }}
          </button>
        </div>
        <p class="field-hint">{{ t('workspace.conditions.precheckHint') }}</p>

        <HttpDraftEditor
          v-if="draft.precheck"
          :http="draft.precheck"
          :disabled="disabled"
          test-id-prefix="ws-precheck"
          :default-section="'headers'"
          @update:http="patchPrecheck"
          @extract="emit('extract', $event)"
        />

        <div class="form-grid-2">
          <div class="field">
            <label class="field-label">{{ t('condition.expectStatus') }}</label>
            <a-input
              :value="conditions.expectStatus"
              :disabled="disabled"
              :placeholder="t('condition.expectStatusPlaceholder')"
              :data-testid="`${prefix}-precheck-expect-status`"
              @update:value="patchConditions({ expectStatus: $event })"
            />
          </div>
          <div class="field">
            <label class="field-label">{{ t('condition.expr') }}</label>
            <a-input
              :value="conditions.expr"
              :disabled="disabled"
              :placeholder="t('condition.exprPlaceholder')"
              :data-testid="`${prefix}-precheck-expr`"
              @update:value="patchConditions({ expr: $event })"
            />
          </div>
        </div>
        <p class="field-hint">{{ t('workspace.conditions.precheckExpectHint') }}</p>
      </section>
    </template>

    <p v-else class="field-hint cond-off-hint">{{ t('workspace.conditions.offHint') }}</p>
  </div>
</template>

<style scoped>
.conditions-editor {
  display: flex;
  flex-direction: column;
  gap: 10px;
  min-width: 0;
}
.cond-switch-row {
  padding: 8px 10px;
  border: 1px solid var(--border);
  border-radius: var(--radius-md);
  background: var(--bg-secondary);
}
.ws-switch-label {
  display: flex;
  align-items: flex-start;
  gap: 8px;
  font-size: 12px;
  line-height: 1.5;
  cursor: pointer;
}
.ws-switch-label .ws-check {
  margin-top: 2px;
}
.cond-section {
  display: flex;
  flex-direction: column;
  gap: 9px;
  padding: 11px 12px;
  border: 1px solid var(--border);
  border-radius: var(--radius-md);
  background: var(--panel);
  min-width: 0;
}
.cond-title {
  margin: 0;
  font-size: 12px;
  font-weight: 600;
  letter-spacing: 0.01em;
}
.cond-title-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  flex-wrap: wrap;
}
.cond-weekdays {
  display: flex;
  flex-wrap: wrap;
  gap: 4px 10px;
}
.cond-weekday {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  font-size: 12px;
  cursor: pointer;
}
.cond-check-row {
  display: flex;
  flex-wrap: wrap;
  gap: 8px 18px;
}
.cond-check {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  font-size: 12px;
  cursor: pointer;
}
.cond-daytypes {
  display: inline-flex;
  flex-wrap: wrap;
  gap: 2px;
  padding: 2px;
  border-radius: 9px;
  background: var(--fill);
}
.cond-off-hint {
  margin: 0;
}
.ws-native-input {
  width: 100%;
  height: 32px;
  padding: 0 9px;
  border: 1px solid var(--border);
  border-radius: var(--radius-sm);
  background: var(--panel);
  color: var(--text);
  font-family: inherit;
  font-size: 12px;
  color-scheme: light dark;
}
.ws-native-input:focus {
  outline: none;
  border-color: var(--accent);
  box-shadow: 0 0 0 3px var(--focus-ring);
}
.conditions-editor :deep(.field) {
  margin: 0;
}
</style>
