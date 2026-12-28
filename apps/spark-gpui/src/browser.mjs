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
