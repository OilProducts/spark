-- Recover direct sends once, including messages sent during a running turn.
-- Without one the sidebar uses creation time. Never promote an inbox delivery.
WITH messages AS (
    SELECT conversation_id, json_extract(payload, '$.timestamp') AS sent
      FROM turns
     WHERE deleted = 0 AND role = 'user' AND kind = 'message'
       AND json_extract(payload, '$.forked') IS NOT TRUE
       AND json_type(payload, '$.inbox_events') IS NULL
    UNION ALL
    SELECT conversation_id, json_extract(payload, '$.timestamp')
      FROM segments
     WHERE deleted = 0 AND kind = 'user_message'
       AND json_type(payload, '$.inbox_events') IS NULL
), latest AS (
    SELECT conversation_id, max(sent) AS sent FROM messages
     WHERE typeof(sent) = 'text' AND sent <> '' GROUP BY conversation_id
)
UPDATE conversations AS c
   SET metadata = json_set(c.metadata, '$.last_user_activity_at', latest.sent)
  FROM latest
 WHERE c.id = latest.conversation_id AND c.scope = 'workspace' AND c.deleted = 0;

-- Existing clients need a fresh snapshot of the changed summaries.
UPDATE store_meta SET generation = lower(hex(randomblob(16))) WHERE changes() > 0;
