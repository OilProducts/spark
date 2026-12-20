import { cn } from '@/lib/utils'
import type { useUsage } from './useUsage'

export const usageTone = (percent: number) => percent >= 90 ? 'bg-destructive' : percent >= 70 ? 'bg-warning' : 'bg-primary'

/** "3d 4h", "2h 5m" or "12m" until `at`. */
export function untilText(at: string, now: number): string {
    const minutes = Math.max(0, Math.round((Date.parse(at) - now) / 60_000))
    const days = Math.floor(minutes / 1440)
    const hours = Math.floor((minutes % 1440) / 60)
    if (days > 0) return `${days}d ${hours}h`
    if (hours > 0) return `${hours}h ${minutes % 60}m`
    return `${minutes}m`
}

export function UsageLimits({ accounts }: { accounts: ReturnType<typeof useUsage>['accounts'] }) {
    const now = Date.now()

    return accounts.map(({ harness, name, entry }) => (
        <section key={harness} data-testid="usage-meter-harness" data-harness={harness} className="px-1 py-1.5">
            <h3 className="text-xs font-semibold">{name}</h3>
            {!entry ? (
                <p className="text-xs text-muted-foreground">Checking…</p>
            ) : 'error' in entry ? (
                <p role="alert" className="text-xs text-destructive">{entry.error}</p>
            ) : entry.windows.length === 0 ? (
                <p className="text-xs text-muted-foreground">No subscription plan limits reported.</p>
            ) : entry.windows.map((window) => (
                <div key={window.label} data-testid="usage-meter-window" className="mt-1.5">
                    <div className="flex flex-wrap items-baseline justify-between gap-2 text-xs">
                        <span>{window.label}</span>
                        <span className="text-muted-foreground">
                            {Math.round(window.used_percent)}% used{window.resets_at ? ` · resets in ${untilText(window.resets_at, now)}` : ''}
                        </span>
                    </div>
                    <div className="mt-0.5 h-1.5 overflow-hidden rounded-full bg-muted">
                        <div className={cn('h-full', usageTone(window.used_percent))} style={{ width: `${Math.min(100, window.used_percent)}%` }} />
                    </div>
                </div>
            ))}
        </section>
    ))
}
