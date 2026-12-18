import { ATTENTION_CHANGED_EVENT } from '@/lib/api/attentionApi'

const listeners = new Set<() => void>()
let live = false
let fallback: number | undefined

function refresh() {
    listeners.forEach(listener => listener())
}

// Older servers ignore include_peers. Share one timer until the stream sends its first peer event.
function syncFallback() {
    if (!live && listeners.size) {
        fallback ??= window.setInterval(refresh, 15_000)
    } else if (fallback !== undefined) {
        window.clearInterval(fallback)
        fallback = undefined
    }
}

export function subscribePeerChanges(listener: () => void) {
    listeners.add(listener)
    syncFallback()
    return () => {
        listeners.delete(listener)
        syncFallback()
    }
}

export function peerStreamClosed() {
    live = false
    syncFallback()
}

export function notifyPeerChanges(attentionChanged: boolean) {
    live = true
    syncFallback()
    refresh()
    if (attentionChanged) window.dispatchEvent(new Event(ATTENTION_CHANGED_EVENT))
}
