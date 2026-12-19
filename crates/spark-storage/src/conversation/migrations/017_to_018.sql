-- Topics and their replies share a sequence. Never reuse a topic ID after
-- project removal because a trigger definition may survive in a checkout.
CREATE TABLE board_posts (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    project_path TEXT NOT NULL REFERENCES projects(project_path) ON DELETE CASCADE,
    topic_id INTEGER REFERENCES board_posts(id),
    subject TEXT,
    author TEXT NOT NULL,
    created_at TEXT NOT NULL,
    message TEXT NOT NULL,
    CHECK ((topic_id IS NULL) = (subject IS NOT NULL))
);
CREATE INDEX board_by_topic ON board_posts(project_path, topic_id, id);
