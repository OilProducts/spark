const TIME_FORMAT = new Intl.DateTimeFormat(undefined, { hour: 'numeric', minute: '2-digit' })
const MONTH_DAY_FORMAT = new Intl.DateTimeFormat(undefined, { month: 'short', day: 'numeric' })
const MONTH_DAY_YEAR_FORMAT = new Intl.DateTimeFormat(undefined, { month: 'short', day: 'numeric', year: 'numeric' })

/** "14:05" today, "Sep 27" this year, "Sep 27, 2025" before. */
export function formatDate(timestamp: string | null | undefined, now: number): string {
    const time = timestamp ? Date.parse(timestamp) : Number.NaN
    if (!Number.isFinite(time)) {
        return ''
    }
    const date = new Date(time)
    const today = new Date(now)
    if (date.toDateString() === today.toDateString()) {
        return TIME_FORMAT.format(date)
    }
    return (date.getFullYear() === today.getFullYear() ? MONTH_DAY_FORMAT : MONTH_DAY_YEAR_FORMAT).format(date)
}

const TIME_SECONDS_FORMAT = new Intl.DateTimeFormat(undefined, { hour: 'numeric', minute: '2-digit', second: '2-digit' })

export function formatTime(timestamp: string | null | undefined, seconds = false): string {
    const time = timestamp ? Date.parse(timestamp) : Number.NaN
    return Number.isFinite(time) ? (seconds ? TIME_SECONDS_FORMAT : TIME_FORMAT).format(time) : ''
}

/** "5.5M", "193k", "812". */
export function formatCompactCount(value: number): string {
    return new Intl.NumberFormat('en-US', { notation: 'compact', maximumFractionDigits: 1 }).format(value).replace('K', 'k')
}

export const formatElapsed = (durationMs: number): string => {
    const seconds = Math.floor(Math.max(0, durationMs) / 1000)
    if (seconds < 1) return '<1s'
    if (seconds < 60) return `${seconds}s`
    const minutes = Math.floor(seconds / 60)
    if (minutes < 60) return `${minutes}m ${String(seconds % 60).padStart(2, '0')}s`
    return `${Math.floor(minutes / 60)}h ${String(minutes % 60).padStart(2, '0')}m`
}
