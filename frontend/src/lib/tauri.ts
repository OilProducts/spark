export type TauriInvoke = <T>(command: string, args?: Record<string, unknown>) => Promise<T>

declare global {
    interface Window {
        __SPARK_PREVIEW__?: boolean
        __TAURI__?: {
            core?: {
                invoke?: TauriInvoke
            }
        }
    }
}

export function getTauriInvoke(): TauriInvoke | null {
    if (typeof window === 'undefined') return null
    return window.__TAURI__?.core?.invoke ?? null
}
