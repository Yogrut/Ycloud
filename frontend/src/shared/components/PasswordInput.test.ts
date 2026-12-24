import { createApp, h, nextTick, ref, type App } from 'vue'
import { afterEach, describe, expect, it, vi } from 'vitest'
import PasswordInput from './PasswordInput.vue'
import { STORED_PASSWORD_MASK } from '../passwordInput'

const apps: App[] = []
afterEach(() => {
  apps.splice(0).forEach(app => app.unmount())
  document.body.replaceChildren()
})

function mount(initial: string, props: Record<string, unknown> = {}) {
  const host = document.createElement('div')
  document.body.append(host)
  const value = ref(initial)
  const app = createApp({
    setup() {
      return () => h(PasswordInput, {
        ...props,
        modelValue: value.value,
        'onUpdate:modelValue': (next: string) => { value.value = next },
      })
    },
  })
  apps.push(app)
  app.mount(host)
  return { host, value }
}

describe('PasswordInput', () => {
  it('toggles between password and text and reflects the state in the button', async () => {
    const { host } = mount('secret')
    const input = host.querySelector<HTMLInputElement>('input')!
    const toggle = host.querySelector<HTMLButtonElement>('.password-input-toggle')!
    expect(input.type).toBe('password')
    expect(toggle.getAttribute('aria-label')).toBe('显示密码')
    expect(toggle.getAttribute('aria-pressed')).toBe('false')
    toggle.click(); await nextTick()
    expect(input.type).toBe('text')
    expect(toggle.getAttribute('aria-label')).toBe('隐藏密码')
    expect(toggle.getAttribute('aria-pressed')).toBe('true')
    toggle.click(); await nextTick()
    expect(input.type).toBe('password')
    expect(toggle.getAttribute('aria-pressed')).toBe('false')
  })

  it('hides the toggle while the value is the stored password mask', async () => {
    const { host, value } = mount(STORED_PASSWORD_MASK)
    expect(host.querySelector('.password-input-toggle')).toBeNull()
    value.value = 'typed'
    await nextTick()
    expect(host.querySelector('.password-input-toggle')).not.toBeNull()
  })

  it('passes v-model, attributes and the focus handler through to the input', async () => {
    const focus = vi.fn()
    const { host, value } = mount('', {
      autocomplete: 'new-password',
      required: true,
      minlength: 12,
      maxlength: 64,
      class: 'input custom-control',
      placeholder: 'New password',
      'aria-describedby': 'password-hint',
      onFocus: focus,
    })
    const input = host.querySelector<HTMLInputElement>('input')!
    expect(input.className).toContain('input')
    expect(input.className).toContain('custom-control')
    expect(input.autocomplete).toBe('new-password')
    expect(input.required).toBe(true)
    expect(input.minLength).toBe(12)
    expect(input.maxLength).toBe(64)
    expect(input.placeholder).toBe('New password')
    expect(input.getAttribute('aria-describedby')).toBe('password-hint')
    input.dispatchEvent(new FocusEvent('focus'))
    expect(focus).toHaveBeenCalledOnce()
    input.value = 'typed-password'
    input.dispatchEvent(new Event('input'))
    await nextTick()
    expect(value.value).toBe('typed-password')
  })
})
