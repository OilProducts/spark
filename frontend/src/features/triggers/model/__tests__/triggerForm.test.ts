import { describe, expect, it } from 'vitest'

import { parseTriggerResponse } from '@/lib/api/workspaceApi'

import {
    browserTimeZone,
    buildTriggerActionPayload,
    buildTriggerSourcePayload,
    createEmptyTriggerForm,
    firstIntervalRunHint,
    formatTriggerResult,
    formatTriggerTimestamp,
    intervalSeconds,
    isLegacyActionMode,
    splitInterval,
    triggerProblem,
    triggerSourceSummary,
    triggerToFormState,
    validateTriggerForm,
} from '../triggerForm'

const trigger = (source: Record<string, unknown>, action: Record<string, unknown> = { flow_name: 'nightly' }) => parseTriggerResponse({
    id: 't', project_path: '/project', name: 'T', enabled: true, protected: false, revision: 'r', source_type: 'schedule',
    created_at: '', updated_at: '', action, source, state: { recent_history: [] },
})

describe('trigger form legacy actions', () => {
    it('preserves legacy mission and role modes for rebinding and refuses saving without rebinding', () => {
        const legacyRole = parseTriggerResponse({
            id: 't-role', project_path: '/project', name: 'Failures', enabled: false, protected: false, revision: 'r', source_type: 'flow_event',
            created_at: '', updated_at: '',
            action: { mode: 'role', role: 'chief-of-staff' },
            source: { flow_name: null, statuses: ['failed', 'validation_error'] },
            state: { recent_history: [] },
        })
        const roleForm = triggerToFormState(legacyRole)
        expect(isLegacyActionMode(roleForm.actionMode)).toBe(true)
        expect(roleForm.actionMode).toBe('role')
        expect(roleForm.legacyTarget).toBe('chief-of-staff')
        expect(triggerProblem(legacyRole)).toEqual({
            label: 'Needs rebinding',
            detail: 'This trigger uses a retired action. Choose a flow or a chat to rebind it.',
        })
        expect(validateTriggerForm(roleForm).actionMode).toMatch(/retired/i)
        expect(validateTriggerForm(roleForm, true).actionMode).toMatch(/shared definition/i)
        expect(() => buildTriggerActionPayload(roleForm)).toThrow(/must be rebound/)

        const legacyMission = parseTriggerResponse({
            id: 't-mission', project_path: '/project', name: 'Watcher', enabled: false, protected: false, revision: 'r', source_type: 'schedule',
            created_at: '', updated_at: '',
            action: { mode: 'mission', mission_id: 'mission-1' },
            source: { kind: 'interval', interval_seconds: 300 },
            state: { activation_error: 'Mission actions are retired.', recent_history: [] },
        })
        const missionForm = triggerToFormState(legacyMission)
        expect(missionForm.actionMode).toBe('mission')
        expect(missionForm.legacyTarget).toBe('mission-1')
        expect(triggerProblem(legacyMission)).toEqual({
            label: 'Not running',
            detail: 'Mission actions are retired.',
        })
        expect(validateTriggerForm(missionForm).actionMode).toMatch(/retired/i)
        expect(() => buildTriggerActionPayload(missionForm)).toThrow(/must be rebound/)

        // Rebinding a disabled legacy trigger to conversation still requires a chat target.
        expect(validateTriggerForm({ ...roleForm, actionMode: 'conversation', conversationId: '', enabled: false }, false, [], true)).toEqual({
            conversationId: 'Choose a chat to send to.',
        })

        // Explicitly rebinding to a migrated chat (keeping role-/mission- IDs) works.
        const rebound = { ...roleForm, actionMode: 'conversation', conversationId: 'role-chief-of-staff', enabled: true }
        expect(validateTriggerForm(rebound, false, [], true)).toEqual({})
        expect(buildTriggerActionPayload(rebound)).toEqual({
            mode: 'conversation',
            conversation_id: 'role-chief-of-staff',
            message: '',
        })
    })
})

describe('trigger form conversation actions', () => {
    it('builds a conversation action with trimmed string bindings and no flow or static context', () => {
        const form = {
            ...createEmptyTriggerForm('/project'),
            name: 'Reminder',
            actionMode: 'conversation',
            conversationId: ' conv-1 ',
            conversationMessage: ' Follow up ',
            scheduleKind: 'once' as const,
            scheduleRunAt: '2030-01-01T10:00',
        }
        expect(validateTriggerForm(form)).toEqual({})
        expect(buildTriggerActionPayload(form)).toEqual({
            mode: 'conversation',
            conversation_id: 'conv-1',
            message: 'Follow up',
        })
        expect(buildTriggerActionPayload({ ...form, conversationId: '', conversationMessage: '   ' })).toEqual({
            mode: 'conversation',
            conversation_id: '',
            message: '',
        })
    })

    it('loads bound and unbound conversation triggers back into the form and allows saving unbound inactive', () => {
        const bound = triggerToFormState(trigger(
            { kind: 'once', run_at: '2030-01-01T10:00:00Z' },
            { mode: 'conversation', conversation_id: 'conv-1', message: 'Check in', static_context: {} },
        ))
        expect(bound.actionMode).toBe('conversation')
        expect(bound.conversationId).toBe('conv-1')
        expect(bound.conversationMessage).toBe('Check in')
        expect(buildTriggerActionPayload(bound)).toEqual({
            mode: 'conversation',
            conversation_id: 'conv-1',
            message: 'Check in',
        })

        const unbound = triggerToFormState(parseTriggerResponse({
            id: 't', project_path: '/project', name: 'Imported', enabled: false, protected: false, revision: 'r', source_type: 'schedule',
            created_at: '', updated_at: '',
            action: { mode: 'conversation', static_context: {} },
            source: { kind: 'interval', interval_seconds: 300 },
            state: { recent_history: [] },
        }))
        expect(unbound.conversationId).toBe('')
        expect(unbound.conversationMessage).toBe('')
        expect(validateTriggerForm(unbound)).toEqual({})
        expect(validateTriggerForm({ ...unbound, enabled: true })).toEqual({
            conversationId: 'Choose a chat to send to.',
        })
    })
})

describe('trigger form intervals', () => {
    it('shows seconds in the largest unit that divides them, and saves them back as seconds', () => {
        expect(splitInterval(300)).toEqual({ value: '5', unit: 60 })
        expect(splitInterval(7200)).toEqual({ value: '2', unit: 3600 })
        expect(splitInterval(86400)).toEqual({ value: '1', unit: 86400 })
        expect(splitInterval(90)).toEqual({ value: '90', unit: 1 })
        expect(intervalSeconds('1.5', 3600)).toBe(5400)
        for (const bad of ['', '0', '-1', 'soon']) expect(intervalSeconds(bad, 60)).toBeNull()

        const form = triggerToFormState(trigger({ kind: 'interval', interval_seconds: 7200 }))
        expect([form.scheduleInterval, form.scheduleIntervalUnit]).toEqual(['2', 3600])
        expect(buildTriggerSourcePayload(form)).toEqual({ kind: 'interval', interval_seconds: 7200 })
    })

    it('round-trips a one-time run through the local date picker', () => {
        const form = triggerToFormState(trigger({ kind: 'once', run_at: '2030-01-01T10:00:00Z' }))
        expect(form.scheduleRunAt).toMatch(/^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}$/)
        expect(buildTriggerSourcePayload(form)).toEqual({ kind: 'once', run_at: '2030-01-01T10:00:00Z' })
    })
})

describe('trigger form weekly schedules', () => {
    const here = browserTimeZone()
    const elsewhere = here === 'Asia/Tokyo' ? 'Europe/Paris' : 'Asia/Tokyo'
    const weekly = (source: Record<string, unknown>) => trigger({ kind: 'weekly', weekdays: ['fri'], hour: 18, minute: 30, ...source })

    it('saves a new trigger\'s days and time in the browser\'s time zone', () => {
        const form = { ...createEmptyTriggerForm('/project'), scheduleKind: 'weekly' as const, scheduleWeekdays: ['mon', 'wed'], scheduleTime: '07:05' }
        expect(form.scheduleTimezone).toBe(here)
        expect(buildTriggerSourcePayload(form)).toEqual({ kind: 'weekly', weekdays: ['mon', 'wed'], hour: 7, minute: 5, timezone: here })
    })

    it('keeps a saved trigger in its own zone, and reads one saved without a zone as UTC', () => {
        const saved = triggerToFormState(weekly({ timezone: elsewhere }))
        expect([saved.scheduleWeekdays, saved.scheduleTime, saved.scheduleTimezone]).toEqual([['fri'], '18:30', elsewhere])
        expect(buildTriggerSourcePayload(saved)).toEqual({ kind: 'weekly', weekdays: ['fri'], hour: 18, minute: 30, timezone: elsewhere })
        expect(triggerToFormState(weekly({})).scheduleTimezone).toBe('UTC')
        expect(triggerToFormState(trigger({ kind: 'interval', interval_seconds: 60 })).scheduleTimezone).toBe(here)
    })

    it('summarizes the days and time, naming the zone only when it is not the browser\'s', () => {
        const summary = (source: Record<string, unknown>) => triggerSourceSummary(weekly(source)).replace(/\s/g, ' ')
        expect(summary({ weekdays: ['mon', 'wed', 'fri'], hour: 9, minute: 0, timezone: here })).toBe('Mon, Wed, Fri at 9:00 AM')
        expect(summary({ weekdays: ['mon', 'tue', 'wed', 'thu', 'fri', 'sat', 'sun'], timezone: elsewhere })).toBe(`Every day at 6:30 PM (${elsewhere})`)
    })
})

describe('trigger status wording', () => {
    // A Wednesday. Times print with a narrow space before AM/PM on newer ICU.
    const now = Date.parse('2026-11-11T20:13:47')
    const plain = (text: string) => text.replace(/\s/g, ' ')
    const when = (value: string | null) => plain(formatTriggerTimestamp(value, now))

    it('names nearby days, drops seconds, and adds the year only when it is not this year', () => {
        expect(when('2026-11-11T20:13:47')).toBe('Today at 8:13 PM')
        expect(when('2026-11-12T09:00:00')).toBe('Tomorrow at 9:00 AM')
        expect(when('2026-11-10T23:59:00')).toBe('Yesterday at 11:59 PM')
        expect(when('2026-11-16T20:13:00')).toBe('Mon, Nov 16 at 8:13 PM')
        expect(when('2027-01-04T08:00:00')).toBe('Mon, Jan 4, 2027 at 8:00 AM')
        expect(when(null)).toBe('Never')
    })

    it('words a result as a capitalized word', () => {
        expect(formatTriggerResult('success')).toBe('Succeeded')
        expect(formatTriggerResult('failed')).toBe('Failed')
        expect(formatTriggerResult('failure')).toBe('Failed')
        expect(formatTriggerResult('validation_error')).toBe('Validation error')
        expect(formatTriggerResult(null)).toBe('Never')
    })

    it('says a new interval trigger first runs one interval after it is saved', () => {
        expect(plain(firstIntervalRunHint(86400, now))).toBe('First run in 1 day (Tomorrow at 8:13 PM), then every day.')
        expect(plain(firstIntervalRunHint(300, now))).toBe('First run in 5 minutes (Today at 8:18 PM), then every 5 minutes.')
        expect(firstIntervalRunHint(1e20 * 86400, now)).toMatch(/^First run in [^(]+, then every [^(]+\.$/)
    })
})

describe('trigger form validation', () => {
    const valid = { ...createEmptyTriggerForm('/project'), name: 'Nightly', flowName: 'nightly' }

    it('accepts an empty static context as optional, and keeps a saved one', () => {
        expect(validateTriggerForm(valid)).toEqual({})
        expect(buildTriggerActionPayload(valid)).toEqual({ flow_name: 'nightly', static_context: {} })
        expect(triggerToFormState(trigger({ kind: 'interval', interval_seconds: 60 })).staticContextText).toBe('')
        const saved = triggerToFormState(trigger({ kind: 'interval', interval_seconds: 60 }, { flow_name: 'nightly', static_context: { branch: 'main' } }))
        expect(buildTriggerActionPayload(saved)).toEqual({ flow_name: 'nightly', static_context: { branch: 'main' } })
    })

    it('names each field to fix in plain words', () => {
        for (const staticContextText of ['{branch: main}', '[1]', '"main"']) {
            expect(validateTriggerForm({ ...valid, staticContextText }).staticContextText).toMatch(/^This isn't a valid JSON object\./)
        }
        expect(validateTriggerForm({ ...valid, name: ' ', flowName: '' })).toEqual({ name: 'Give the trigger a name.', flowName: 'Choose the flow to start.' })
        expect(validateTriggerForm({ ...valid, scheduleKind: 'weekly', scheduleWeekdays: [], scheduleTime: '' }))
            .toEqual({ scheduleWeekdays: 'Pick at least one day.', scheduleTime: 'Pick a time.' })
        expect(Object.keys(validateTriggerForm({ ...valid, sourceType: 'poll', pollUrl: 'example.com', pollHeadersText: '{', pollInterval: '0' })))
            .toEqual(['pollUrl', 'pollInterval', 'pollHeadersText'])
    })

    it('checks only the name and flow of a protected trigger, which edits nothing else', () => {
        expect(validateTriggerForm({ ...valid, flowName: '', staticContextText: '{', scheduleInterval: '0' }, true)).toEqual({ flowName: 'Choose the flow to start.' })
    })
})
