import { parseTriggerResponse } from '@/lib/api/workspaceApi'
import { ApiSchemaError } from '@/lib/api/shared'
import { describe, expect, it } from 'vitest'

const baseTriggerResponse = {
  id: 'trigger-1',
  project_path: '/project',
  name: 'Example trigger',
  enabled: true,
  protected: false,
  revision: 'revision-1',
  source_type: 'schedule',
  created_at: '2026-03-22T00:00:00Z',
  updated_at: '2026-03-22T00:00:00Z',
  action: {
    flow_name: 'example.dot',
    static_context: {},
  },
  source: {
    kind: 'interval',
    interval_seconds: 300,
  },
  state: {
    last_fired_at: null,
    last_result: null,
    last_error: null,
    next_run_at: null,
    recent_history: [],
  },
}

describe('parseTriggerResponse', () => {
  it('accepts supported trigger source types', () => {
    expect(parseTriggerResponse(baseTriggerResponse).source_type).toBe('schedule')
    expect(parseTriggerResponse(baseTriggerResponse).project_path).toBe('/project')
    expect(parseTriggerResponse({ ...baseTriggerResponse, source_type: 'poll', source: { url: 'https://example.com' } }).source_type).toBe('poll')
    expect(parseTriggerResponse({ ...baseTriggerResponse, source_type: 'webhook', source: { webhook_key: 'secret-key' } }).source_type).toBe('webhook')
    const boardReply = parseTriggerResponse({ ...baseTriggerResponse, source_type: 'board_reply', source: { topic_id: 42 } })
    expect(boardReply.source_type).toBe('board_reply')
    expect(boardReply.source).toEqual({ topic_id: 42 })
    expect(parseTriggerResponse({ ...baseTriggerResponse, source_type: 'flow_event', source: { flow_name: 'observed.dot', statuses: ['completed'] } }).source_type).toBe('flow_event')
  })

  it('parses legacy flow, mission, role, and flow_event triggers so they can be shown for rebinding or deletion', () => {
    const legacyFlow = parseTriggerResponse({ ...baseTriggerResponse, enabled: false, action: { mode: 'static', flow_name: 'nightly.dot', static_context: {} } })
    expect(legacyFlow.action.mode).toBe('static')
    expect(legacyFlow.action.flow_name).toBe('nightly.dot')

    const legacyMission = parseTriggerResponse({ ...baseTriggerResponse, enabled: false, action: { mode: 'mission', mission_id: 'mission-1' } })
    expect(legacyMission.action.mode).toBe('mission')
    expect(legacyMission.action.mission_id).toBe('mission-1')
    expect(legacyMission.action.flow_name).toBe('')

    const legacyRole = parseTriggerResponse({ ...baseTriggerResponse, enabled: false, action: { mode: 'role', role: 'chief-of-staff' } })
    expect(legacyRole.action.mode).toBe('role')
    expect(legacyRole.action.role).toBe('chief-of-staff')
    expect(legacyRole.action.flow_name).toBe('')

    const legacyMinimal = parseTriggerResponse({ ...baseTriggerResponse, enabled: false, action: {} })
    expect(legacyMinimal.action.mode).toBe('static')
    expect(legacyMinimal.action.flow_name).toBe('')
  })

  it('accepts conversation actions with or without local bindings and no flow', () => {
    const bound = parseTriggerResponse({
      ...baseTriggerResponse,
      action: { mode: 'conversation', conversation_id: 'conv-1', message: 'Check status', static_context: {} },
    })
    expect(bound.action).toEqual({
      mode: 'conversation',
      mission_id: undefined,
      role: undefined,
      conversation_id: 'conv-1',
      message: 'Check status',
      flow_name: '',
      static_context: {},
    })

    const unbound = parseTriggerResponse({
      ...baseTriggerResponse,
      enabled: false,
      action: { mode: 'conversation', static_context: {} },
    })
    expect(unbound.action.mode).toBe('conversation')
    expect(unbound.action.conversation_id).toBeUndefined()
    expect(unbound.action.message).toBeUndefined()
    expect(unbound.action.flow_name).toBe('')
    expect(unbound.action.static_context).toEqual({})
  })

  it('requires the project the trigger belongs to', () => {
    const { project_path: _projectPath, ...withoutProject } = baseTriggerResponse
    expect(() => parseTriggerResponse(withoutProject)).toThrow(ApiSchemaError)
  })

  it('rejects unsupported trigger source types', () => {
    expect(() => parseTriggerResponse({
      ...baseTriggerResponse,
      revision: 'revision-1',
      source_type: 'unsupported_source',
      source: {},
    })).toThrow(ApiSchemaError)
  })
})
