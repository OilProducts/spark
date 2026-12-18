import { expect, it } from 'vitest'

import type { AttentionItem } from '@/lib/api/attentionApi'

import { activityDots } from '../ActivityBar'
import { attentionTimes } from '../useAttention'
import { formatDate, formatTime } from '@/lib/format'

const item = (kind: AttentionItem['kind']): AttentionItem => ({ kind, id: kind, title: '', project_path: '/p', updated_at: '' })

it('marks a view waiting when something there needs you, else running while work is in flight', () => {
    expect(activityDots([])).toEqual({ home: null })
    expect(activityDots([], true)).toMatchObject({ home: 'running' })
    // A chat waiting on your answer is waiting, though its turn is still in flight.
    expect(activityDots([item('chat_question')], true)).toMatchObject({ home: 'waiting' })
    expect(activityDots([{ ...item('user_request'), conversation_id: 'c1' }])).toEqual({ home: 'waiting' })
})

it('times repeated items of one title that share a minute to the second, and others to the minute', () => {
    const now = new Date(2026, 10, 12, 9, 0).getTime()
    const at = (minute: number, second: number) => new Date(2026, 10, 12, 0, minute, second).toISOString()
    const question = (id: string, title: string, updated_at: string): AttentionItem => ({ kind: 'chat_question', id, title, project_path: '/p', updated_at })
    const items = [question('a', 'Forecast', at(52, 7)), question('b', 'Forecast', at(52, 31)), question('c', 'Release', at(52, 40)), question('d', 'Forecast', at(53, 0))]
    const timeOf = attentionTimes(items, now)
    expect(timeOf(items[0])).not.toBe(timeOf(items[1]))
    expect(timeOf(items[0])).toBe(formatTime(items[0].updated_at, true))
    expect(timeOf(items[2])).toBe(formatDate(items[2].updated_at, now))
    expect(timeOf(items[3])).toBe(formatDate(items[3].updated_at, now))
})
