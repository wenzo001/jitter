<script setup lang="ts">
/**
 * JSON 树编辑器（递归）。
 *
 * - 保持嵌套类型：字符串 / 数字 / 布尔 / null 可切换类型；对象与数组可增删字段。
 * - 不可变更新：每次修改通过 `update:value` 向上抛出整棵新树，父级（BodyEditor）再写回 JSON 源码。
 * - 响应 v-for 的 key 使用对象键名 / 数组下标；所有输入均受控。
 */
import { computed, ref } from 'vue'
import { useI18n } from 'vue-i18n'
import Icon from '@/components/common/Icon.vue'
import { jsonValueType } from '@/types/workspace'

defineOptions({ name: 'JsonTreeEditor' })

const props = withDefaults(
  defineProps<{
    value: unknown
    depth?: number
    disabled?: boolean
  }>(),
  { depth: 0, disabled: false },
)

const emit = defineEmits<{
  'update:value': [value: unknown]
}>()

const { t } = useI18n()

const collapsed = ref(false)

const kind = computed(() => jsonValueType(props.value))
const isObject = computed(() => kind.value === 'object')
const isArray = computed(() => kind.value === 'array')
const isContainer = computed(() => isObject.value || isArray.value)

const objectEntries = computed<Array<[string, unknown]>>(() =>
  isObject.value ? Object.entries(props.value as Record<string, unknown>) : [],
)
const arrayItems = computed<unknown[]>(() => (isArray.value ? (props.value as unknown[]) : []))

const typeOptions = computed(() => [
  { value: 'string', label: t('workspace.json.typeString') },
  { value: 'number', label: t('workspace.json.typeNumber') },
  { value: 'boolean', label: t('workspace.json.typeBoolean') },
  { value: 'null', label: t('workspace.json.typeNull') },
])

function emitValue(next: unknown): void {
  if (!props.disabled) emit('update:value', next)
}

function updateEntry(key: string, next: unknown): void {
  emitValue({ ...(props.value as Record<string, unknown>), [key]: next })
}

function removeEntry(key: string): void {
  if (props.disabled) return
  const next = { ...(props.value as Record<string, unknown>) }
  delete next[key]
  emitValue(next)
}

function renameEntry(oldKey: string, rawKey: string, event?: Event): void {
  const key = rawKey.trim()
  const source = props.value as Record<string, unknown>
  if (!key || key === oldKey) {
    if (event?.target) (event.target as HTMLInputElement).value = oldKey
    return
  }
  if (Object.prototype.hasOwnProperty.call(source, key)) {
    if (event?.target) (event.target as HTMLInputElement).value = oldKey
    return
  }
  const next: Record<string, unknown> = {}
  for (const [entryKey, entryValue] of Object.entries(source)) {
    if (entryKey === oldKey) next[key] = entryValue
    else next[entryKey] = entryValue
  }
  emitValue(next)
}

function addEntry(): void {
  if (props.disabled) return
  const source = props.value as Record<string, unknown>
  let index = 0
  let key = 'field'
  while (Object.prototype.hasOwnProperty.call(source, key)) {
    index += 1
    key = `field${index}`
  }
  emitValue({ ...source, [key]: '' })
}

function addItem(): void {
  if (props.disabled) return
  emitValue([...(props.value as unknown[]), ''])
}

function updateItem(index: number, next: unknown): void {
  const list = [...(props.value as unknown[])]
  list[index] = next
  emitValue(list)
}

function removeItem(index: number): void {
  if (props.disabled) return
  const list = [...(props.value as unknown[])]
  list.splice(index, 1)
  emitValue(list)
}

function changeType(next: string): void {
  if (props.disabled) return
  const current = props.value
  if (next === 'string') emitValue(typeof current === 'string' ? current : current === null ? '' : JSON.stringify(current))
  else if (next === 'number') {
    const parsed = typeof current === 'number' ? current : Number(current)
    emitValue(Number.isFinite(parsed) ? parsed : 0)
  } else if (next === 'boolean') emitValue(typeof current === 'boolean' ? current : true)
  else if (next === 'null') emitValue(null)
}

function onNumberBlur(event: Event): void {
  const input = event.target as HTMLInputElement
  const parsed = Number(input.value)
  if (input.value.trim() === '' || !Number.isFinite(parsed)) {
    input.value = String(props.value ?? 0)
    return
  }
  emitValue(parsed)
}

function onStringInput(value: string): void {
  emitValue(value)
}

function typeBadge(): string {
  if (isObject.value) return `{${objectEntries.value.length}}`
  if (isArray.value) return `[${arrayItems.value.length}]`
  return ''
}
</script>

<template>
  <div class="json-tree" :class="{ 'is-root': depth === 0 }" :data-depth="depth">
    <!-- 容器：对象 / 数组 -->
    <template v-if="isContainer">
      <div class="json-tree-head">
        <button
          type="button"
          class="json-collapse"
          :aria-expanded="!collapsed"
          :aria-label="collapsed ? t('workspace.json.expand') : t('workspace.json.collapse')"
          @click="collapsed = !collapsed"
        >
          <Icon :name="collapsed ? 'chevron-right' : 'chevron-down'" :size="12" />
        </button>
        <span class="json-type-badge">{{ typeBadge() }}</span>
        <span class="json-kind muted">{{ isArray ? t('workspace.json.array') : t('workspace.json.object') }}</span>
        <span class="json-tree-spacer" />
        <button
          v-if="!disabled"
          type="button"
          class="json-mini-btn"
          :title="isArray ? t('workspace.json.addItem') : t('workspace.json.addField')"
          :aria-label="isArray ? t('workspace.json.addItem') : t('workspace.json.addField')"
          :data-testid="isArray ? 'ws-json-add-item' : 'ws-json-add-field'"
          @click="isArray ? addItem() : addEntry()"
        >
          <Icon name="plus" :size="12" />
        </button>
      </div>

      <div v-show="!collapsed" class="json-children">
        <!-- 对象 -->
        <template v-if="isObject">
          <div v-for="[key, entryValue] in objectEntries" :key="key" class="json-row">
            <input
              class="json-key-input"
              :value="key"
              :disabled="disabled"
              :aria-label="t('workspace.json.key')"
              spellcheck="false"
              @change="renameEntry(key, ($event.target as HTMLInputElement).value, $event)"
            />
            <div class="json-value">
              <JsonTreeEditor
                v-if="entryValue !== null && typeof entryValue === 'object'"
                :value="entryValue"
                :depth="depth + 1"
                :disabled="disabled"
                @update:value="updateEntry(key, $event)"
              />
              <div v-else class="json-primitive">
                <a-input
                  v-if="typeof entryValue === 'string'"
                  size="small"
                  :value="entryValue"
                  :disabled="disabled"
                  :aria-label="key"
                  @update:value="updateEntry(key, $event)"
                />
                <a-input
                  v-else-if="typeof entryValue === 'number'"
                  size="small"
                  class="json-number-input"
                  :value="String(entryValue)"
                  :disabled="disabled"
                  :aria-label="key"
                  inputmode="decimal"
                  @blur="onNumberBlur"
                  @press-enter="onNumberBlur"
                />
                <a-switch
                  v-else-if="typeof entryValue === 'boolean'"
                  size="small"
                  :checked="entryValue"
                  :disabled="disabled"
                  @update:checked="updateEntry(key, $event)"
                />
                <span v-else class="json-null muted">null</span>
                <a-select
                  size="small"
                  class="json-type-select"
                  :value="jsonValueType(entryValue)"
                  :disabled="disabled"
                  :options="typeOptions"
                  :aria-label="t('workspace.json.valueType')"
                  @update:value="changeType(String($event ?? ''))"
                />
              </div>
            </div>
            <button
              v-if="!disabled"
              type="button"
              class="json-mini-btn is-danger"
              :title="t('workspace.json.removeField')"
              :aria-label="t('workspace.json.removeField')"
              @click="removeEntry(key)"
            >
              <Icon name="trash" :size="12" />
            </button>
          </div>
          <p v-if="objectEntries.length === 0" class="json-empty muted">{{ t('workspace.json.emptyObject') }}</p>
        </template>

        <!-- 数组 -->
        <template v-else>
          <div v-for="(item, index) in arrayItems" :key="index" class="json-row">
            <span class="json-index">{{ index }}</span>
            <div class="json-value">
              <JsonTreeEditor
                v-if="item !== null && typeof item === 'object'"
                :value="item"
                :depth="depth + 1"
                :disabled="disabled"
                @update:value="updateItem(index, $event)"
              />
              <div v-else class="json-primitive">
                <a-input
                  v-if="typeof item === 'string'"
                  size="small"
                  :value="item"
                  :disabled="disabled"
                  :aria-label="`${index}`"
                  @update:value="updateItem(index, $event)"
                />
                <a-input
                  v-else-if="typeof item === 'number'"
                  size="small"
                  class="json-number-input"
                  :value="String(item)"
                  :disabled="disabled"
                  :aria-label="`${index}`"
                  inputmode="decimal"
                  @blur="onNumberBlur"
                  @press-enter="onNumberBlur"
                />
                <a-switch
                  v-else-if="typeof item === 'boolean'"
                  size="small"
                  :checked="item"
                  :disabled="disabled"
                  @update:checked="updateItem(index, $event)"
                />
                <span v-else class="json-null muted">null</span>
                <a-select
                  size="small"
                  class="json-type-select"
                  :value="jsonValueType(item)"
                  :disabled="disabled"
                  :options="typeOptions"
                  :aria-label="t('workspace.json.valueType')"
                  @update:value="changeType(String($event ?? ''))"
                />
              </div>
            </div>
            <button
              v-if="!disabled"
              type="button"
              class="json-mini-btn is-danger"
              :title="t('workspace.json.removeItem')"
              :aria-label="t('workspace.json.removeItem')"
              @click="removeItem(index)"
            >
              <Icon name="trash" :size="12" />
            </button>
          </div>
          <p v-if="arrayItems.length === 0" class="json-empty muted">{{ t('workspace.json.emptyArray') }}</p>
        </template>
      </div>
    </template>

    <!-- 根节点是原始值 -->
    <div v-else class="json-primitive json-root-primitive">
      <a-input
        v-if="typeof value === 'string'"
        size="small"
        :value="value"
        :disabled="disabled"
        @update:value="onStringInput"
      />
      <a-input
        v-else-if="typeof value === 'number'"
        size="small"
        class="json-number-input"
        :value="String(value)"
        :disabled="disabled"
        inputmode="decimal"
        @blur="onNumberBlur"
        @press-enter="onNumberBlur"
      />
      <a-switch
        v-else-if="typeof value === 'boolean'"
        size="small"
        :checked="value"
        :disabled="disabled"
        @update:checked="emitValue"
      />
      <span v-else class="json-null muted">null</span>
      <a-select
        size="small"
        class="json-type-select"
        :value="kind"
        :disabled="disabled"
        :options="typeOptions"
        :aria-label="t('workspace.json.valueType')"
        @update:value="changeType(String($event ?? ''))"
      />
    </div>
  </div>
</template>

<style scoped>
.json-tree {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
}
.json-tree:not(.is-root) {
  border-left: 1px dashed var(--border);
  padding-left: 8px;
}
.json-tree-head {
  display: flex;
  align-items: center;
  gap: 4px;
  min-height: 26px;
}
.json-collapse {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 20px;
  height: 20px;
  padding: 0;
  border: none;
  border-radius: 5px;
  background: transparent;
  color: var(--text-secondary);
  cursor: pointer;
}
.json-collapse:hover {
  background: var(--fill);
  color: var(--text);
}
.json-type-badge {
  font-family: var(--font-mono);
  font-size: 10px;
  color: var(--accent);
  background: var(--accent-soft);
  border-radius: 5px;
  padding: 0 5px;
  line-height: 17px;
}
.json-kind {
  font-size: 11px;
}
.json-tree-spacer {
  flex: 1;
}
.json-mini-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 22px;
  height: 22px;
  padding: 0;
  border: 1px solid transparent;
  border-radius: 6px;
  background: transparent;
  color: var(--text-secondary);
  cursor: pointer;
}
.json-mini-btn:hover {
  background: var(--fill);
  color: var(--text);
}
.json-mini-btn.is-danger:hover {
  background: var(--err-soft);
  color: var(--err);
}
.json-children {
  display: flex;
  flex-direction: column;
  gap: 4px;
  margin-left: 9px;
  padding-left: 8px;
  border-left: 1px solid var(--border);
}
.json-row {
  display: flex;
  align-items: flex-start;
  gap: 6px;
  min-width: 0;
}
.json-key-input {
  flex: 0 0 96px;
  width: 96px;
  min-width: 0;
  height: 24px;
  padding: 0 6px;
  border: 1px solid var(--border);
  border-radius: 6px;
  background: var(--bg);
  color: var(--text);
  font-family: var(--font-mono);
  font-size: 11.5px;
  outline: none;
}
.json-key-input:focus {
  border-color: var(--accent);
  box-shadow: 0 0 0 2px var(--focus-ring);
}
.json-index {
  flex: 0 0 20px;
  width: 20px;
  text-align: right;
  font-family: var(--font-mono);
  font-size: 10.5px;
  line-height: 24px;
  color: var(--text-tertiary);
}
.json-value {
  flex: 1 1 auto;
  min-width: 0;
}
.json-primitive {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
}
.json-primitive :deep(.ant-input) {
  min-width: 40px;
}
.json-number-input {
  flex: 0 1 110px;
  font-family: var(--font-mono);
}
.json-type-select {
  flex: none;
  width: 84px;
}
.json-null {
  font-family: var(--font-mono);
  font-size: 11.5px;
  padding: 0 4px;
}
.json-empty {
  font-size: 11.5px;
  margin: 2px 0;
}
.json-root-primitive {
  padding: 4px 0;
}
</style>
