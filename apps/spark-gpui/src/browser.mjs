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

export function mount(button, activate) {
    const node = document.createElement(button ? 'button' : 'div')
    node.tabIndex = -1
    if (!button) node.setAttribute('role', 'group')
    for (const type of ['keydown', 'keyup']) {
        node.addEventListener(type, event => {
            const propagate = input().dispatchEvent(new KeyboardEvent(type, event))
            // GPUI activates on release. A second, browser-generated click
            // would activate on every Enter repeat and release GPUI's key.
            if (!propagate || event.key === 'Enter' || event.key === ' ') event.preventDefault()
        })
    }
    if (button) node.onclick = () => {
        if (node.isConnected && !node.disabled) activate()
    }
    document.getElementById('controls').append(node)
    return node
}

export function unmount(node) {
    if (document.activeElement === node) focusInput()
    node.remove()
}

export function describe(node, label, disabled, focused, row) {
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
    if (disabled && document.activeElement === node) focusInput()
    if (node.disabled !== disabled) node.disabled = disabled
    if (focused && !disabled && document.activeElement !== node) node.focus({ preventScroll: true })
    if (!focused && document.activeElement === node) focusInput()
}

export function editor(label, empty, dialog) {
    const access = document.getElementById('access')
    if (dialog && access.contains(document.activeElement)) focusInput()
    if (access.inert !== dialog) access.inert = dialog
    const field = input()
    if (document.activeElement?.tagName === 'CANVAS') focusInput()
    const changed = field.getAttribute('aria-label') !== (label || 'Spark')
    if (changed) {
        field.setAttribute('aria-label', label || 'Spark')
    }
    // Programmatic draft replacement doesn't trigger GPUI's mirror update.
    if (changed || (label && empty !== !field.value)) syncInput()
}

export function syncInput() {
    queueMicrotask(() => input().dispatchEvent(new KeyboardEvent('keydown', { key: 'Unidentified' })))
}

export function announce(text) {
    const status = document.getElementById('reply')
    if (status.textContent !== (text || '')) status.textContent = text || ''
}
