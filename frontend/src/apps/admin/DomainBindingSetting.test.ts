import { createApp, nextTick } from 'vue'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { DomainBindingView } from '../../shared/api/admin'
import { useLocale } from '../../shared/i18n'
import DomainBindingSetting from './DomainBindingSetting.vue'

const setLocation = (url: string) => (window as unknown as { happyDOM: { setURL(url: string): void } }).happyDOM.setURL(url)
beforeEach(() => setLocation('https://cloud.example.com/admin/account'))

const empty: DomainBindingView = { binding: null, source: 'none' }
const binding = { public_url: 'https://cloud.example.com' }
const response = (body: unknown) => new Response(JSON.stringify(body), { headers: { 'Content-Type': 'application/json' } })
const settle = async () => { await new Promise(resolve => setTimeout(resolve, 0)); await nextTick() }

afterEach(() => { vi.unstubAllGlobals(); document.body.replaceChildren(); useLocale().set('zh-CN') })

function mount(initial = empty, onSaved?: (message: string) => void) {
  const host = document.createElement('div'); document.body.append(host)
  const app = createApp(DomainBindingSetting, { initial, onSaved }); app.mount(host)
  return { app, host }
}

describe('DomainBindingSetting', () => {
  it('places trusted proxy IPs below the address and submits both fields together', async () => {
    const saved = { ...binding, trusted_proxy_ips: ['192.0.2.10'] }
    const fetch = vi.fn().mockResolvedValueOnce(response({ binding: saved, source: 'settings' }))
      .mockResolvedValueOnce(response({ binding: saved, source: 'settings' }))
    vi.stubGlobal('fetch', fetch)
    const { app, host } = mount()
    try {
      host.querySelector<HTMLButtonElement>('.setting-row button')!.click()
      await settle()
      const labels = [...host.querySelectorAll('.domain-binding-form > label')]
      expect(labels.map(label => label.textContent)).toEqual(['访问地址', '可信代理 IP'])
      const proxy = labels[1]!.querySelector<HTMLInputElement>('input')!
      expect(proxy.value).toBe('192.0.2.10')
      proxy.value = ''
      proxy.dispatchEvent(new Event('input'))
      host.querySelector('form')!.dispatchEvent(new Event('submit', { cancelable: true }))
      await settle()
      expect(fetch).toHaveBeenLastCalledWith('/api/admin/domain-binding', expect.objectContaining({ method: 'PUT', body: JSON.stringify({ public_url: binding.public_url, trusted_proxy_ips: [] }) }))
    } finally { app.unmount() }
  })
  it('disables confirmation while reading and aborts only that read when unmounted', async () => {
    const fetch = vi.fn().mockImplementation(() => new Promise<Response>(() => {}))
    vi.stubGlobal('fetch', fetch)
    const { app, host } = mount()
    let mounted = true
    try {
      host.querySelector<HTMLButtonElement>('.setting-row button')!.click()
      await nextTick()
      expect([...host.querySelectorAll<HTMLButtonElement>('.modal-actions button')].every(button => button.disabled)).toBe(true)
      expect(host.querySelector<HTMLButtonElement>('.drawer-close')!.disabled).toBe(true)
      host.querySelector('form')!.dispatchEvent(new Event('submit', { cancelable: true }))
      expect(fetch).toHaveBeenCalledTimes(1)
      const signal = fetch.mock.calls[0]![1].signal as AbortSignal
      expect(signal.aborted).toBe(false)
      app.unmount()
      mounted = false
      await settle()
      expect(signal.aborted).toBe(true)
      expect(document.querySelector('.app-toast')).toBeNull()
    } finally { if (mounted) app.unmount() }
  })

  it.each([
    { operation: 'save', outcome: 'success' },
    { operation: 'save', outcome: 'failure' },
    { operation: 'remove', outcome: 'success' },
    { operation: 'remove', outcome: 'failure' },
  ] as const)('does not cancel an accepted $operation or show a late $outcome after unmounting', async ({ operation, outcome }) => {
    let finish!: (value: Response) => void
    const fetch = vi.fn().mockResolvedValueOnce(response({ binding, source: 'settings' })).mockImplementationOnce(() => new Promise<Response>(resolve => { finish = resolve }))
    vi.stubGlobal('fetch', fetch)
    const { app, host } = mount({ binding, source: 'settings' })
    let mounted = true
    try {
      host.querySelector<HTMLButtonElement>('.setting-row button')!.click()
      await settle()
      const input = host.querySelector<HTMLInputElement>('input[type="url"]')!
      input.value = operation === 'remove' ? '' : 'https://other.example.com'
      input.dispatchEvent(new Event('input'))
      const form = host.querySelector('form')!
      form.dispatchEvent(new Event('submit', { cancelable: true }))
      form.dispatchEvent(new Event('submit', { cancelable: true }))
      await nextTick()
      expect(fetch).toHaveBeenCalledTimes(2)
      expect(fetch.mock.calls[1]![1].method).toBe(operation === 'save' ? 'PUT' : 'DELETE')
      expect([...host.querySelectorAll<HTMLButtonElement>('.modal-actions button')].every(button => button.disabled)).toBe(true)
      expect(host.querySelector('.domain-remove')).toBeNull()
      const signal = fetch.mock.calls[1]![1].signal as AbortSignal
      app.unmount()
      mounted = false
      expect(signal.aborted).toBe(false)
      finish(outcome === 'success' ? response(operation === 'save' ? { binding, source: 'settings' } : empty)
        : new Response(JSON.stringify({ error: { message: 'Persistence failed' } }), { status: 400, headers: { 'Content-Type': 'application/json' } }))
      await settle()
      expect(signal.aborted).toBe(false)
      expect(fetch).toHaveBeenCalledTimes(2)
      expect(document.querySelector('.app-toast')).toBeNull()
    } finally { if (mounted) app.unmount() }
  })

  it('keeps a rejected URL draft for explicit retry and displays the confirmed normalized binding', async () => {
    const fetch = vi.fn().mockResolvedValueOnce(response(empty))
      .mockResolvedValueOnce(new Response(JSON.stringify({ error: { message: 'Persistence rejected' } }), { status: 400, headers: { 'Content-Type': 'application/json' } }))
      .mockResolvedValueOnce(response({ binding, source: 'settings' }))
    vi.stubGlobal('fetch', fetch)
    const { app, host } = mount()
    try {
      host.querySelector<HTMLButtonElement>('.setting-row button')!.click()
      await settle()
      const input = host.querySelector<HTMLInputElement>('input[type="url"]')!
      input.value = '  https://CLOUD.example.com:443/  '
      input.dispatchEvent(new Event('input'))
      const form = host.querySelector('form')!
      form.dispatchEvent(new Event('submit', { cancelable: true }))
      await settle()
      expect(input.value).toBe('https://CLOUD.example.com:443/')
      expect(fetch).toHaveBeenCalledTimes(2)
      expect(document.querySelector('.app-toast.error')?.textContent).toContain('Persistence rejected')
      expect(host.querySelector('.domain-open-link')).toBeNull()
      expect(host.querySelector<HTMLButtonElement>('.modal-actions .btn:not(.secondary)')!.disabled).toBe(false)
      form.dispatchEvent(new Event('submit', { cancelable: true }))
      await settle()
      expect(fetch).toHaveBeenCalledTimes(3)
      expect(fetch).toHaveBeenLastCalledWith('/api/admin/domain-binding', expect.objectContaining({ method: 'PUT', body: JSON.stringify({ public_url: 'https://CLOUD.example.com:443/', trusted_proxy_ips: [] }) }))
      expect(host.querySelector('.settings-drawer')).toBeNull()
      expect(host.querySelector('.setting-row')?.textContent).toContain(binding.public_url)
      expect(host.querySelector('.domain-open-link')).toBeNull()
      expect(host.querySelector('.domain-binding-notice')).toBeNull()
    } finally { app.unmount() }
  })

  it('opens one read even when the edit action is clicked twice before rendering', async () => {
    let finish!: (value: Response) => void
    const fetch = vi.fn().mockImplementation(() => new Promise<Response>(resolve => { finish = resolve }))
    vi.stubGlobal('fetch', fetch)
    const { app, host } = mount()
    try {
      const edit = host.querySelector<HTMLButtonElement>('.setting-row button')!
      edit.click()
      edit.click()
      expect(fetch).toHaveBeenCalledTimes(1)
      finish(response(empty))
      await settle()
      expect(host.querySelector<HTMLInputElement>('input[type="url"]')?.value).toBe('')
    } finally { app.unmount() }
  })

  it('saves an HTTPS domain immediately with one confirmation', async () => {
    const saved: DomainBindingView = { binding, source: 'settings' }
    const fetch = vi.fn().mockResolvedValueOnce(response(empty)).mockResolvedValueOnce(response(saved))
    vi.stubGlobal('fetch', fetch)
    const { app, host } = mount()
    expect(fetch).not.toHaveBeenCalled()
    host.querySelector<HTMLButtonElement>('.setting-row button')!.click(); await settle()
    expect(host.querySelector('.settings-drawer-head')?.textContent).not.toContain('返回')
    expect(host.querySelector('details')).toBeNull()
    expect(host.querySelector('summary')).toBeNull()
    expect(host.textContent).toContain('清空后确认即可解除绑定')
    expect(host.textContent).not.toContain('验证期')
    const inputs = host.querySelectorAll<HTMLInputElement>('.domain-binding-form input')
    expect(inputs).toHaveLength(2)
    inputs[0]!.value = binding.public_url; inputs[0]!.dispatchEvent(new Event('input'))
    await nextTick()
    expect(fetch).toHaveBeenCalledTimes(1)
    host.querySelector('form')!.dispatchEvent(new Event('submit', { cancelable: true })); await settle()
    expect(fetch).toHaveBeenCalledTimes(2)
    expect(fetch).toHaveBeenLastCalledWith('/api/admin/domain-binding', expect.objectContaining({
      method: 'PUT', body: JSON.stringify({ public_url: binding.public_url, trusted_proxy_ips: [] }),
    }))
    expect(document.querySelector('.app-toast.success')).toBeNull()
    expect(host.querySelector('.settings-drawer')).toBeNull()
    expect(host.querySelector('input[type="url"]')).toBeNull()
    expect(host.querySelector('.domain-open-link')).toBeNull()
    expect(host.querySelector('.domain-binding-notice')).toBeNull()
    app.unmount()
  })

  it('cancel and close discard drafts without sending a mutation', async () => {
    const saved: DomainBindingView = { binding, source: 'settings' }
    const fetch = vi.fn().mockImplementation(() => Promise.resolve(response(saved)))
    vi.stubGlobal('fetch', fetch)
    const { app, host } = mount(saved)
    host.querySelector<HTMLButtonElement>('.setting-row button')!.click(); await settle()
    expect(host.querySelector('details')).toBeNull()
    const input = host.querySelector<HTMLInputElement>('input[type="url"]')!
    input.value = 'https://other.example.com'; input.dispatchEvent(new Event('input')); await nextTick()
    host.querySelector<HTMLButtonElement>('.modal-actions .secondary')!.click(); await nextTick()
    expect(host.querySelector('.settings-drawer')).toBeNull()
    expect(fetch).toHaveBeenCalledTimes(1)
    host.querySelector<HTMLButtonElement>('.setting-row button')!.click(); await settle()
    expect(host.querySelector<HTMLInputElement>('input[type="url"]')?.value).toBe(binding.public_url)
    host.querySelector<HTMLButtonElement>('.drawer-close')!.click(); await nextTick()
    expect(fetch).toHaveBeenCalledTimes(2)
    expect(fetch.mock.calls.every(call => call[1] === undefined || call[1].method === undefined)).toBe(true)
    app.unmount()
  })

  it('removes a persisted binding by clearing the address and confirming once', async () => {
    const saved: DomainBindingView = { binding, source: 'settings' }
    const fetch = vi.fn().mockResolvedValueOnce(response(saved)).mockResolvedValueOnce(response(empty))
    vi.stubGlobal('fetch', fetch)
    const { app, host } = mount(saved)
    host.querySelector<HTMLButtonElement>('.setting-row button')!.click(); await settle()
    expect(host.querySelector('.domain-remove')).toBeNull()
    const input = host.querySelector<HTMLInputElement>('input[type="url"]')!
    expect(input.required).toBe(false)
    input.value = '   '; input.dispatchEvent(new Event('input')); await nextTick()
    expect(fetch).toHaveBeenCalledTimes(1)
    expect(host.querySelector('.setting-row')?.textContent).toContain(binding.public_url)
    host.querySelector('form')!.dispatchEvent(new Event('submit', { cancelable: true })); await settle()
    expect(fetch).toHaveBeenLastCalledWith('/api/admin/domain-binding', expect.objectContaining({ method: 'DELETE' }))
    expect(document.querySelector('.app-toast.success')).toBeNull()
    expect(input.value).toBe('')
    expect(host.querySelector('.setting-row')?.textContent).toContain('未设置')
    expect(host.querySelector('.domain-open-link')).toBeNull()
    app.unmount()
  })

  it('keeps the committed binding and empty draft when removal fails', async () => {
    const saved: DomainBindingView = { binding, source: 'settings' }
    const fetch = vi.fn().mockResolvedValueOnce(response(saved))
      .mockResolvedValueOnce(new Response(JSON.stringify({ error: { message: 'Removal rejected' } }), { status: 400, headers: { 'Content-Type': 'application/json' } }))
    vi.stubGlobal('fetch', fetch)
    const { app, host } = mount(saved)
    try {
      host.querySelector<HTMLButtonElement>('.setting-row button')!.click(); await settle()
      const input = host.querySelector<HTMLInputElement>('input[type="url"]')!
      input.value = ''; input.dispatchEvent(new Event('input'))
      host.querySelector('form')!.dispatchEvent(new Event('submit', { cancelable: true })); await settle()
      expect(fetch).toHaveBeenCalledTimes(2)
      expect(input.value).toBe('')
      expect(host.querySelector('.setting-row')?.textContent).toContain(binding.public_url)
      expect(document.querySelector('.app-toast.error')?.textContent).toContain('Removal rejected')
      expect(document.querySelector('.app-toast.success')).toBeNull()
    } finally { app.unmount() }
  })

  it('shows failed persistence or validation without claiming the binding succeeded', async () => {
    const fetch = vi.fn().mockResolvedValueOnce(response(empty)).mockRejectedValueOnce(new Error('配置保存失败'))
    vi.stubGlobal('fetch', fetch)
    const { app, host } = mount()
    host.querySelector<HTMLButtonElement>('.setting-row button')!.click(); await settle()
    host.querySelector('form')!.dispatchEvent(new Event('submit', { cancelable: true })); await settle()
    expect(document.querySelector('.app-toast.error[role="alert"]')?.textContent).toContain('配置保存失败')
    expect(host.querySelector('.domain-open-link')).toBeNull()
    app.unmount()
  })
  it('closes the drawer and emits a page-level success notice for a same-origin binding', async () => {
    const saved: DomainBindingView = { binding, source: 'settings' }
    const fetch = vi.fn().mockResolvedValueOnce(response(empty)).mockResolvedValueOnce(response(saved))
    vi.stubGlobal('fetch', fetch)
    const onSaved = vi.fn()
    const { app, host } = mount(empty, onSaved)
    try {
      host.querySelector<HTMLButtonElement>('.setting-row button')!.click(); await settle()
      const input = host.querySelector<HTMLInputElement>('input[type="url"]')!
      input.value = binding.public_url; input.dispatchEvent(new Event('input'))
      host.querySelector('form')!.dispatchEvent(new Event('submit', { cancelable: true })); await settle()
      expect(host.querySelector('.settings-drawer')).toBeNull()
      expect(host.querySelector('.domain-binding-notice')).toBeNull()
      expect(onSaved).toHaveBeenCalledWith('域名绑定已立即生效，请使用绑定域名访问。')
      expect(document.querySelector('.app-toast.success')).toBeNull()
    } finally { app.unmount() }
  })

  it('shows the new-origin notice and link without reloading or assigning', async () => {
    setLocation('https://old.example.com/admin/account')
    const saved: DomainBindingView = { binding, source: 'settings' }
    const fetch = vi.fn().mockResolvedValueOnce(response(empty)).mockResolvedValueOnce(response(saved))
    vi.stubGlobal('fetch', fetch)
    const onSaved = vi.fn()
    const reload = vi.spyOn(window.location, 'reload').mockImplementation(() => {})
    const assign = vi.spyOn(window.location, 'assign').mockImplementation(() => {})
    const { app, host } = mount(empty, onSaved)
    try {
      host.querySelector<HTMLButtonElement>('.setting-row button')!.click(); await settle()
      const input = host.querySelector<HTMLInputElement>('input[type="url"]')!
      input.value = binding.public_url; input.dispatchEvent(new Event('input'))
      host.querySelector('form')!.dispatchEvent(new Event('submit', { cancelable: true })); await settle()
      expect(host.querySelector('.settings-drawer')).toBeNull()
      const notice = host.querySelector<HTMLElement>('.domain-binding-notice')!
      expect(notice.textContent?.replace(/\s+/g, ' ').trim()).toBe('绑定已生效，请使用 https://cloud.example.com 访问')
      const link = notice.querySelector<HTMLAnchorElement>('a')!
      expect(link.getAttribute('href')).toBe(binding.public_url)
      expect(link.textContent).toBe(binding.public_url)
      expect(onSaved).not.toHaveBeenCalled()
      expect(reload).not.toHaveBeenCalled()
      expect(assign).not.toHaveBeenCalled()
      expect(document.querySelector('.app-toast.success')).toBeNull()
    } finally { app.unmount() }
  })

  it('renders the new-origin notice in English', async () => {
    useLocale().set('en')
    setLocation('https://old.example.com/admin/account')
    const saved: DomainBindingView = { binding, source: 'settings' }
    const fetch = vi.fn().mockResolvedValueOnce(response(empty)).mockResolvedValueOnce(response(saved))
    vi.stubGlobal('fetch', fetch)
    const { app, host } = mount()
    try {
      host.querySelector<HTMLButtonElement>('.setting-row button')!.click(); await settle()
      const input = host.querySelector<HTMLInputElement>('input[type="url"]')!
      input.value = binding.public_url; input.dispatchEvent(new Event('input'))
      host.querySelector('form')!.dispatchEvent(new Event('submit', { cancelable: true })); await settle()
      const notice = host.querySelector<HTMLElement>('.domain-binding-notice')!
      expect(notice.textContent?.replace(/\s+/g, ' ').trim()).toBe('Binding is active. Please use https://cloud.example.com to access.')
      expect(notice.querySelector('a')?.getAttribute('href')).toBe(binding.public_url)
      expect(document.querySelector('.app-toast.success')).toBeNull()
    } finally { app.unmount() }
  })
  it('treats an unparseable binding URL as an ordinary success without a link', async () => {
    const fetch = vi.fn().mockResolvedValueOnce(response(empty))
      .mockResolvedValueOnce(response({ binding: { public_url: 'not a valid url' }, source: 'settings' }))
    vi.stubGlobal('fetch', fetch)
    const onSaved = vi.fn()
    const { app, host } = mount(empty, onSaved)
    try {
      host.querySelector<HTMLButtonElement>('.setting-row button')!.click(); await settle()
      const input = host.querySelector<HTMLInputElement>('input[type="url"]')!
      input.value = binding.public_url; input.dispatchEvent(new Event('input'))
      host.querySelector('form')!.dispatchEvent(new Event('submit', { cancelable: true })); await settle()
      expect(host.querySelector('.domain-binding-notice')).toBeNull()
      expect(onSaved).toHaveBeenCalledWith('域名绑定已立即生效，请使用绑定域名访问。')
      expect(document.querySelector('.app-toast.success')).toBeNull()
    } finally { app.unmount() }
  })

  it('keeps the drawer open with the error after a failed submission', async () => {
    const fetch = vi.fn().mockResolvedValueOnce(response(empty))
      .mockResolvedValueOnce(new Response(JSON.stringify({ error: { message: 'Persistence rejected' } }), { status: 400, headers: { 'Content-Type': 'application/json' } }))
    vi.stubGlobal('fetch', fetch)
    const onSaved = vi.fn()
    const { app, host } = mount(empty, onSaved)
    try {
      host.querySelector<HTMLButtonElement>('.setting-row button')!.click(); await settle()
      host.querySelector('form')!.dispatchEvent(new Event('submit', { cancelable: true })); await settle()
      expect(host.querySelector('.settings-drawer')).not.toBeNull()
      expect(document.querySelector('.app-toast.error')?.textContent).toContain('Persistence rejected')
      expect(onSaved).not.toHaveBeenCalled()
    } finally { app.unmount() }
  })
})
