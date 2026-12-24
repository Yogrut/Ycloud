import { readFileSync } from 'node:fs'
import { describe, expect, it } from 'vitest'

const theme = readFileSync('src/shared/styles/theme.css', 'utf8')
const layout = readFileSync('src/shared/styles/settings-layout.css', 'utf8')
const adminView = readFileSync('src/apps/admin/AdminView.vue', 'utf8')
const browserView = readFileSync('src/apps/browser/BrowserView.vue', 'utf8')
const settingsDrawer = readFileSync('src/shared/components/SettingsDrawer.vue', 'utf8')

function value(css, selector) {
  const match = css.match(selector)
  if (!match) throw new Error(`missing ${selector}`)
  return Number(match[1])
}

function media(css, width) {
  const match = css.match(new RegExp(`@media \\(max-width: ${width}px\\) \\{([\\s\\S]*?)\\n\\}`))
  if (!match) throw new Error(`missing @media (max-width: ${width}px) block`)
  return match[1]
}

const width = value(theme, /--scrollbar-w:\s*(\d+)px/)
const gap = value(theme, /--scrollbar-gap:\s*(\d+)px/)

describe('shared inset scrollbar', () => {
  it('defines the inset once and applies it to the file list, admin content and settings drawer', () => {
    expect(theme.match(/margin-right:\s*calc\(-1 \* \(var\(--scrollbar-w\) \+ var\(--scrollbar-gap\)\)\);/g)).toHaveLength(1)
    expect(theme.match(/padding-right:\s*var\(--scrollbar-gap\);/g)).toHaveLength(1)
    expect(theme).toMatch(/\.scrollbar-inset,\s*\n\.file-list-body\s*\{[^}]*--scrollbar-w:/s)
    expect(theme).toMatch(/\.scrollbar-inset::-webkit-scrollbar\s*\{\s*width:\s*var\(--scrollbar-w\);/)

    expect(adminView).toContain('class="admin-content scrollbar-inset"')
    expect(settingsDrawer).toContain('class="settings-drawer-content scrollbar-inset"')
    const bodies = browserView.match(/class="[^"]*file-list-body[^"]*"/g) ?? []
    expect(bodies.length).toBeGreaterThan(0)
    for (const className of bodies) expect(className).toContain('scrollbar-inset')
  })

  it('fits the file list bar inside the file panel padding on desktop and narrow screens', () => {
    const desktop = value(theme, /\.file-panel\s*\{[^}]*padding:\s*14px\s+(\d+)px\s+14px;/)
    const narrow = value(media(theme, 760), /\.file-panel\s*\{\s*padding:\s*10px\s+(\d+)px\s+12px;/)
    expect(desktop).toBeGreaterThan(width + gap)
    expect(narrow).toBeGreaterThan(width + gap)
  })

  it('fits the admin content bar inside the workspace padding while it scrolls', () => {
    const padding = value(theme, /\.admin-workspace\s*\{[^}]*padding-right:\s*(\d+)px/)
    expect(padding).toBeGreaterThan(width + gap)
  })

  it('removes the inset and gutter from admin content at the narrow breakpoint where it no longer scrolls', () => {
    const narrow = media(theme, 760)
    expect(narrow).toMatch(/\.admin-content\s*\{[^}]*overflow:\s*visible;/)
    expect(narrow).toMatch(/\.admin-workspace\s*\{\s*padding-right:\s*0;\s*\}/)
    expect(narrow).toMatch(/\.admin-content\.scrollbar-inset\s*\{\s*margin-right:\s*0;\s*padding-right:\s*0;\s*scrollbar-gutter:\s*auto;\s*\}/)
  })

  it('fits the settings drawer bar inside its outer padding at both breakpoints', () => {
    const padding = value(layout, /\.settings-drawer\s*\{[^}]*padding-right:\s*(\d+)px/)
    expect(padding).toBeGreaterThan(width + gap)
    const narrow = media(layout, 760)
    // The 760px block styles the inner form and must not shrink the outer scrollbar slot.
    expect(narrow).not.toMatch(/\.settings-drawer\s*\{[^}]*padding-right/)
    expect(narrow).toMatch(/\.settings-drawer \.modal,\s*\.settings-drawer \.drawer-form\s*\{\s*padding:\s*22px\s+18px\s+0;/)
  })
})
