-- An unlinked host leaves its board unavailable until the owner changes it.
-- Only removing the local project removes the binding automatically.
CREATE TABLE board_bindings (
    local_project_path TEXT PRIMARY KEY REFERENCES projects(project_path) ON DELETE CASCADE,
    environment_id TEXT NOT NULL CHECK (length(environment_id) > 0),
    project_path TEXT NOT NULL CHECK (length(project_path) > 0)
) WITHOUT ROWID;

ALTER TABLE board_posts ADD COLUMN client_post_id TEXT;
CREATE UNIQUE INDEX board_by_client_post ON board_posts(project_path, author, client_post_id)
    WHERE client_post_id IS NOT NULL;
