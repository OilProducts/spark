import { useCallback, useEffect, useRef, useState } from 'react'

import { fetchUsage, type UsageHarness, type UsageResponse } from '@/lib/api/usageApi'

export type HarnessUsage = UsageResponse | { error: string }

const USAGE_HARNESSES: { harness: UsageHarness; name: string; optional?: boolean }[] = [
    { harness: 'claude', name: 'Claude Code' },
    { harness: 'codex', name: 'Codex' },
    { harness: 'antigravity', name: 'Antigravity', optional: true },
]
const USAGE_HARNESS_IDS = USAGE_HARNESSES.map(({ harness }) => harness)
const REFRESH_MS = 5 * 60_000

/**
 * Each harness account's plan usage, checked on mount, every five minutes while Spark is on
 * screen, and on `check()`. Each harness fails on its own.
 */
export function useUsage() {
    const [usage, setUsage] = useState<Partial<Record<UsageHarness, HarnessUsage>>>({})
    const checkedAt = useRef(0)
    const checking = useRef(false)
    const check = useCallback(() => {
        if (checking.current) return
        checking.current = true
        checkedAt.current = Date.now()
        void Promise.all(USAGE_HARNESS_IDS.map((harness) => fetchUsage(harness).then(
            (response): [UsageHarness, HarnessUsage] => [harness, response],
            (error: unknown): [UsageHarness, HarnessUsage] => [harness, { error: error instanceof Error ? error.message : String(error) }],
        ))).then((results) => {
            checking.current = false
            setUsage(Object.fromEntries(results))
        })
    }, [])
    useEffect(() => {
        const checkIfStale = () => {
            if (!document.hidden && Date.now() - checkedAt.current >= REFRESH_MS) check()
        }
        const onSettingsEvent = (event: Event) => {
            const section = (event as CustomEvent | undefined)?.detail?.payload?.section
            if (!section || section === 'agents' || section === 'codex' || section === 'claude_code') check()
        }
        check()
        const timer = window.setInterval(checkIfStale, REFRESH_MS)
        document.addEventListener('visibilitychange', checkIfStale)
        window.addEventListener('spark:settings-live-event', onSettingsEvent)
        return () => {
            window.clearInterval(timer)
            document.removeEventListener('visibilitychange', checkIfStale)
            window.removeEventListener('spark:settings-live-event', onSettingsEvent)
        }
    }, [check])
    const accounts = USAGE_HARNESSES.flatMap(({ harness, name, optional }) => {
        const entry = usage[harness]
        if (optional && (!entry || ('windows' in entry && !entry.registered))) return []
        return [{ harness, entry, name: entry && 'windows' in entry && entry.name ? entry.name : name }]
    })
    return { accounts, check }
}
