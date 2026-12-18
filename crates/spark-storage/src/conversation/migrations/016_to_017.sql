-- Keep every original record, including playbook snapshots, objectives,
-- closure reasons and control history. The existing chats keep their IDs.
ALTER TABLE standing_roles RENAME TO archived_standing_roles;
ALTER TABLE missions RENAME TO archived_missions;

-- A stopped role, a draft or a closed mission must never wake on upgrade.
-- Pause all migrated inboxes for review before changing how they run.
-- Match the actual stored binding, never a prefix or a deleted predecessor.
CREATE TEMP TABLE retired_bindings AS
WITH bindings(id, project, title, creator, note) AS (
    SELECT coalesce(json_extract(payload, '$.replacement_conversation_id'),
                    'role-' || project_id || '-' || name),
           json_extract(payload, '$.project_path'), name, NULL,
           'Former role ' || name || '. Existing notes remain in the project’s private memory/' || name || '/ directory.'
      FROM archived_standing_roles
    UNION ALL
    SELECT mission_id, json_extract(payload, '$.project_path'),
           json_extract(payload, '$.fields.title'), json_extract(payload, '$.source_conversation_id'),
           'Former mission. ' || coalesce(json_extract(payload, '$.fields.description'), '') ||
           coalesce(' Closed: ' || json_extract(payload, '$.closed.reason'), '')
      FROM archived_missions
)
SELECT b.*, 'turn-' || lower(hex(randomblob(16))) AS turn_id
  FROM bindings b JOIN conversations c ON c.id = b.id AND c.project_path = b.project
 WHERE c.deleted = 0 AND c.scope = 'workspace';

UPDATE conversations AS c
   SET title = coalesce(nullif(b.title, ''), c.title),
       metadata = json_set(c.metadata,
           '$.inbox_paused', json('true'),
           '$.title', coalesce(nullif(b.title, ''), c.title),
           '$.created_by_conversation_id', coalesce(json_extract(c.metadata, '$.created_by_conversation_id'), b.creator))
  FROM retired_bindings b WHERE c.id = b.id;

-- Cached live summaries predate the changed membership and pause flags.
UPDATE store_meta SET generation = lower(hex(randomblob(16))) WHERE changes() > 0;

-- The objective used to live outside the transcript. Show it to the owner
-- as history, never as a new user message or privileged instructions.
INSERT INTO turns (conversation_id, turn_id, role, kind, position, status, updated_at, revision, settled, payload)
SELECT c.id, b.turn_id, 'system', 'notice',
       coalesce((SELECT max(position) + 1 FROM turns WHERE conversation_id = c.id), 0),
       'complete', c.updated_at, c.revision, 1,
       json_object('id', b.turn_id, 'role', 'system', 'kind', 'notice', 'status', 'complete',
                   'timestamp', c.updated_at, 'content',
                   'Inbox paused on upgrade. Review instructions and model before resuming. ' || b.note)
  FROM retired_bindings b JOIN conversations c ON c.id = b.id;

DROP TABLE retired_bindings;
