import { useState } from 'react'
import { triggerKey, updateTriggerValidated, type TriggerResponse } from '@/lib/api/workspaceApi'

type UseWebhookSecretRegenerationArgs = {
    refreshTriggers: () => Promise<void>
    selectedTrigger: TriggerResponse | null
    setError: (value: string | null) => void
    revealWebhookSecret: (triggerId: string, secret: string) => void
}

export function useWebhookSecretRegeneration({
    refreshTriggers,
    selectedTrigger,
    setError,
    revealWebhookSecret,
}: UseWebhookSecretRegenerationArgs) {
    const [isRegenerating, setIsRegenerating] = useState(false)

    const onRegenerateWebhookSecret = async () => {
        if (isRegenerating || !selectedTrigger || selectedTrigger.source_type !== 'webhook') return
        setIsRegenerating(true)
        try {
            const updated = await updateTriggerValidated(selectedTrigger.project_path, selectedTrigger.id, {
                regenerate_webhook_secret: true,
                expected_revision: selectedTrigger.revision,
            })
            if (updated.webhook_secret) {
                revealWebhookSecret(triggerKey(selectedTrigger), updated.webhook_secret)
            }
            await refreshTriggers()
        } catch (nextError) {
            setError(nextError instanceof Error ? nextError.message : 'Unable to regenerate webhook secret.')
        } finally {
            setIsRegenerating(false)
        }
    }

    return {
        isRegenerating,
        onRegenerateWebhookSecret,
    }
}
