-- Keep the original requests and results. A legacy handoff cannot be
-- resumed as a native remote run or mission.
ALTER TABLE delegations_in RENAME TO archived_delegations_in;
ALTER TABLE delegations_out RENAME TO archived_delegations_out;

CREATE TABLE remote_owners (
    environment_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('run', 'mission')),
    target_id TEXT NOT NULL,
    project_path TEXT NOT NULL,
    caller TEXT NOT NULL,
    owner_conversation_id TEXT,
    flow_name TEXT NOT NULL,
    summary TEXT NOT NULL,
    launched_at TEXT NOT NULL,
    status TEXT NOT NULL,
    question TEXT,
    rostered INTEGER NOT NULL DEFAULT 1,
    finished INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (environment_id, kind, target_id)
) WITHOUT ROWID;
CREATE INDEX remote_roster ON remote_owners(owner_conversation_id, kind);
