-- ADR-0073. The name survives retirement. A receipt identifies a particular
-- preview even when another publisher has since changed the same skill.
CREATE TABLE custom_skill_changes (
    name text COLLATE "C" NOT NULL,
    revision bigint NOT NULL,
    operation text NOT NULL,
    actor_key_id bigint NOT NULL,
    actor_prefix text NOT NULL,
    actor_name text NOT NULL,
    changed_at timestamptz NOT NULL,
    preview_id text NOT NULL,
    file_digest text NOT NULL,
    CONSTRAINT custom_skill_changes_pk PRIMARY KEY (name, revision),
    CONSTRAINT custom_skill_changes_revision CHECK (revision > 0),
    CONSTRAINT custom_skill_changes_operation CHECK (operation IN ('create', 'edit', 'retire', 'restore'))
);

CREATE TABLE custom_skills (
    name text COLLATE "C" NOT NULL,
    revision bigint NOT NULL,
    description text NOT NULL,
    body text NOT NULL,
    retired boolean NOT NULL,
    CONSTRAINT custom_skills_pk PRIMARY KEY (name),
    CONSTRAINT custom_skills_name CHECK (
        octet_length(name) BETWEEN 1 AND 64 AND name ~ '^[a-z0-9]+(-[a-z0-9]+)*$'
        AND name NOT LIKE 'trawl-%'
    ),
    CONSTRAINT custom_skills_description CHECK (char_length(description) BETWEEN 1 AND 1024),
    CONSTRAINT custom_skills_body CHECK (octet_length(body) BETWEEN 1 AND 32768),
    CONSTRAINT custom_skills_receipt FOREIGN KEY (name, revision)
        REFERENCES custom_skill_changes (name, revision) DEFERRABLE INITIALLY DEFERRED
);

CREATE INDEX custom_skills_listing ON custom_skills (retired, name);
