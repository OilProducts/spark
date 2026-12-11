import type { ReactNode } from 'react'
import { ChevronRight } from 'lucide-react'
import { cn } from '@/lib/utils'

/**
 * Native `<details>` summary with the app's turning chevron in place of the browser triangle.
 * ponytail: native `<details>`, not Collapsible: settings tests and smoke specs select details/summary.
 */
export function DisclosureSummary({ children, className }: { children: ReactNode; className?: string }) {
    return (
        <summary
            className={cn(
                'flex cursor-pointer list-none items-center gap-1.5 rounded py-2 text-sm font-medium text-foreground focus-visible:outline-2 [&::-webkit-details-marker]:hidden',
                className,
            )}
        >
            <ChevronRight
                aria-hidden="true"
                className="size-4 shrink-0 text-muted-foreground transition-transform [details[open]>summary>&]:rotate-90"
            />
            {children}
        </summary>
    )
}
