-- Keep every original record, including playbook snapshots, objectives,
-- closure reasons and control history. The existing chats keep their IDs.
ALTER TABLE standing_roles RENAME TO archived_standing_roles;
ALTER TABLE missions RENAME TO archived_missions;

-- A stopped role, a draft or a closed mission must never wake on upgrade.
-- Pause all migrated inboxes for review before changing how they run.
-- Match the actual stored binding, never a prefix or a deleted predecessor.
WITH bindings(id, project, title, creator) AS (
    SELECT coalesce(json_extract(payload, '$.replacement_conversation_id'),
                    'role-' || project_id || '-' || name),
           json_extract(payload, '$.project_path'), name, NULL
      FROM archived_standing_roles
    UNION ALL
    SELECT mission_id, json_extract(payload, '$.project_path'),
           json_extract(payload, '$.fields.title'), json_extract(payload, '$.source_conversation_id')
      FROM archived_missions
)
UPDATE conversations AS c
   SET title = coalesce(nullif(b.title, ''), c.title),
       metadata = json_set(c.metadata,
           '$.inbox_paused', json('true'),
           '$.title', coalesce(nullif(b.title, ''), c.title),
           '$.created_by_conversation_id', coalesce(json_extract(c.metadata, '$.created_by_conversation_id'), b.creator))
  FROM bindings b
 WHERE c.id = b.id AND c.project_path = b.project AND c.deleted = 0 AND c.scope = 'workspace';

-- Cached live summaries predate the changed membership and pause flags.
UPDATE store_meta SET generation = lower(hex(randomblob(16))) WHERE changes() > 0;
