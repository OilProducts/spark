// The URL names a view. As in the shipping UI, a chat selection changes the
// current entry in place. Keep its path and ID out of the URL and restore on reload.
export function parse(hash) {
    const [path, query] = hash.split('?')
    if (!path.startsWith('#/')) return null
    const params = new URLSearchParams(query)
    const env = params.get('env') || null
    const project = params.get('project')
    let view, id
    try {
        [view, id] = path.slice(2).split('/').filter(Boolean).map(decodeURIComponent)
    } catch {
        return null
    }
    if (view === 'triggers') return project === '' ? { view, env } : { view, id, project, env }
    if ((view === 'missions' || view === 'roles') && project === '') return null
    if (view === 'missions' && id) return { view: 'chats', id, project, env }
    if (view === 'roles' || view === 'missions') return { view: 'project', project, env }
    if (view === 'home') view = 'chats'
    return ['overview', 'chats', 'board', 'settings'].includes(view) ? { view, env } : null
}

function hashOf({ view, env, project, id }) {
    const trigger = view === 'triggers' && id
    const params = []
    if (trigger) params.push('project=' + encodeURIComponent(project))
    if (env) params.push('env=' + encodeURIComponent(env))
    return '#/' + view + (trigger ? '/' + encodeURIComponent(id) : '') +
        (params.length ? '?' + params.join('&') : '')
}

let last, pending, foreign = false

export function watch(wake) {
    const link = parse(location.hash)
    pending = history.state?.spark ?? link ?? {}
    addEventListener('hashchange', () => {
        pending = parse(location.hash) ?? {}
        // Measure any later user move from where this link starts, even if
        // handling Back first has to close the reader or cancel a lookup.
        if (pending.env === last?.env) last = null
        wake(!!pending.view && !pending.env)
    })
}

// One observer per workspace reports the visible place. A cold link can wait
// for the first project or chat list. A subsequent user move supersedes it.
export function sync(view, env, project, id, applied) {
    const now = { view, env: env || null, project, id }
    const changed = !last || last.view !== view || last.env !== now.env ||
        last.project !== project || last.id !== id
    let push = false
    if (applied) {
        pending = null
    } else if (pending && (!last || !changed)) {
        if (!pending.view) pending = null
        else if (pending.env === now.env) {
            last = now
            return JSON.stringify(pending)
        } else {
            // A link never switches machines. Only an explicit switch can do so.
            pending = null
            if (last) {
                foreign = true
                return
            }
            push = !!history.state?.spark
        }
    } else {
        if (!changed) return
        pending = null
        push = !!last && (foreign || last.env !== now.env || last.view !== view ||
            (view === 'triggers' && !!id))
    }
    if (push) history.pushState({ spark: now }, '', hashOf(now))
    else history.replaceState({ spark: now }, '', hashOf(now))
    foreign = false
    last = now
}

// One keyboard path. The canvas platform listens only on its IME textarea.
// Focus follows GPUI and an accessibility click uses the same Enter binding.
const input = () => document.querySelector('textarea')
const focusInput = () => input().focus({ preventScroll: true })

let syncing = false

// ponytail: insert new controls in render order. Existing controls keep their
// DOM positions so focus and IME composition survive updates.
let cursor
export function begin() { cursor = null }

function visited(node) {
    if (node.parentNode === document.getElementById('controls')) cursor = node
}

export function mount(role, dialog, activate) {
    const button = role === 'button'
    const node = document.createElement(button ? 'button' : 'div')
    node.tabIndex = -1
    if (!button) node.setAttribute('role', role)
    const parent = document.getElementById(dialog ? 'dialog-controls' : 'controls')
    if (dialog) parent.setAttribute('aria-label', dialog)
    for (const type of ['keydown', 'keyup']) {
        node.addEventListener(type, event => {
            const propagate = input().dispatchEvent(new KeyboardEvent(type, event))
            // GPUI activates on release. A second, browser-generated click
            // would activate on every Enter repeat and release GPUI's key.
            if (!propagate || event.key === 'Enter' || event.key === ' ') event.preventDefault()
        })
    }
    const enabled = () => node.isConnected && !node.disabled && !node.closest('[inert],[hidden]')
    node.onfocus = () => {
        if (!syncing && enabled()) activate(false)
    }
    node.onclick = () => {
        if (enabled()) {
            node.focus({ preventScroll: true })
            activate(true)
        }
    }
    if (dialog) parent.append(node)
    else if (cursor) cursor.after(node)
    else parent.prepend(node)
    return node
}

export function unmount(node) {
    if (cursor === node) cursor = null
    if (document.activeElement === node) focusInput()
    node.remove()
}

function aria(node, name, value) {
    if (value == null) node.removeAttribute(name)
    else if (node.getAttribute(name) !== String(value)) node.setAttribute(name, value)
}

export function describe(node, label, disabled, focused, row, pressed, expanded) {
    // GPUI lays out a list following the tail from the bottom up.
    if (row != null && node.dataset.row !== String(row)) {
        node.dataset.row = row
        const parent = document.getElementById('messages')
        const next = Array.from(parent.children).find(n => Number(n.dataset.row) > row)
        parent.insertBefore(node, next || null)
    }
    if (node.textContent !== label) {
        node.textContent = label
        if (node.tagName === 'DIV') node.setAttribute('aria-label', label)
    }
    // Selected choices are toggle buttons. aria-selected is invalid on button.
    aria(node, 'aria-pressed', pressed)
    aria(node, 'aria-expanded', expanded)
    if (disabled && document.activeElement === node) focusInput()
    if (node.disabled !== disabled) node.disabled = disabled
    if (focused && !disabled && document.activeElement !== node) {
        syncing = true
        try { node.focus({ preventScroll: true }) } finally { syncing = false }
    }
    if (!focused && document.activeElement === node) focusInput()
    // Wait until transcript rows have moved to #messages before advancing.
    visited(node)
}

// Keep inactive editors discoverable without copying their contents. Only the
// focused field uses GPUI's own IME textarea, including its masked text mirror.
export function field(node, label, focused, empty, masked, readonly, multiline) {
    const name = masked ? label + ' · Secret, masked' : label
    const target = focused ? input() : node
    const changed = target.getAttribute('aria-label') !== name
    aria(target, 'aria-label', name)
    aria(target, 'aria-readonly', readonly)
    aria(target, 'aria-multiline', multiline)
    if (focused) {
        if (document.activeElement === node) focusInput()
        if (!node.hidden || changed || empty !== !target.value) syncInput()
    }
    if (node.hidden !== focused) node.hidden = focused
    visited(node)
}

export function editor(opening, editing, dialog) {
    const access = document.getElementById('access')
    const modal = document.getElementById('dialog-controls')
    const active = document.activeElement
    if (active?.tagName === 'CANVAS' || (dialog ? access : modal).contains(active)) focusInput()
    if (access.inert !== dialog) access.inert = dialog
    if (modal.hidden === dialog) modal.hidden = !dialog
    const field = input()
    if (!editing && field.getAttribute('aria-label') !== (opening || 'Spark')) {
        field.setAttribute('aria-label', opening || 'Spark')
        field.removeAttribute('aria-readonly')
        field.removeAttribute('aria-multiline')
        syncInput()
    }
}

export function syncInput() {
    queueMicrotask(() => input().dispatchEvent(new KeyboardEvent('keydown', { key: 'Unidentified' })))
}

export function announce(text) {
    const status = document.getElementById('reply')
    if (status.textContent !== (text || '')) status.textContent = text || ''
}
