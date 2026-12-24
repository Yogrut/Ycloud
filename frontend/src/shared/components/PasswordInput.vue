<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import AppIcon from './AppIcon.vue'
import { useLocale } from '../i18n'
import { STORED_PASSWORD_MASK } from '../passwordInput'

defineOptions({ inheritAttrs: false })

const props = defineProps<{ modelValue: string }>()
const emit = defineEmits<{ 'update:modelValue': [value: string] }>()
const locale = useLocale()
const revealed = ref(false)
const storedMask = computed(() => props.modelValue === STORED_PASSWORD_MASK)
const inputType = computed(() => revealed.value ? 'text' : 'password')

watch(storedMask, (masked) => { if (masked) revealed.value = false })

function onInput(event: Event): void {
  emit('update:modelValue', (event.target as HTMLInputElement).value)
}
</script>

<template>
  <span class="password-input">
    <slot name="input" :type="inputType">
      <input
        v-bind="$attrs"
        :type="inputType"
        :value="modelValue"
        @input="onInput"
      >
    </slot>
    <button
      v-if="!storedMask"
      type="button"
      class="password-input-toggle"
      :aria-label="revealed ? locale.text('隐藏密码', 'Hide password') : locale.text('显示密码', 'Show password')"
      :title="revealed ? locale.text('隐藏密码', 'Hide password') : locale.text('显示密码', 'Show password')"
      :aria-pressed="revealed"
      @click="revealed = !revealed"
    >
      <AppIcon :name="revealed ? 'eye-off' : 'eye'" :size="17" />
    </button>
  </span>
</template>

<style scoped>
.password-input { position: relative; display: block; width: 100%; min-width: 0; }
.password-input :deep(input) { padding-right: 40px; }
.password-input-toggle {
  position: absolute;
  top: 50%;
  right: 8px;
  width: 28px;
  height: 28px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  padding: 0;
  border: 0;
  border-radius: 7px;
  color: var(--muted);
  background: transparent;
  cursor: pointer;
  line-height: 1;
  transform: translateY(-50%);
}
.password-input-toggle:hover { color: var(--text); background: var(--accent-soft); }
.password-input-toggle:focus-visible { outline: 2px solid var(--accent); outline-offset: 1px; }
</style>
