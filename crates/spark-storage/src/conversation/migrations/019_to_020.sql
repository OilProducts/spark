ALTER TABLE environment_links ADD COLUMN invite_origins TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(invite_origins));
ALTER TABLE environment_links ADD COLUMN peer_ip TEXT;
