-- ADR-0073. Audit receipts survive reset and later edits. Never archive the
-- instructions here, including the bundled text supplied by the executable.
CREATE TABLE skill_changes (
    name text NOT NULL,
    revision bigint NOT NULL,
    operation text NOT NULL,
    actor_key_id bigint NOT NULL,
    actor_prefix text NOT NULL,
    actor_name text NOT NULL,
    changed_at timestamptz NOT NULL,
    preview_id text NOT NULL,
    bundled_digest text NOT NULL,
    guidance_digest text NOT NULL,
    file_digest text NOT NULL,
    CONSTRAINT skill_changes_pk PRIMARY KEY (name, revision),
    CONSTRAINT skill_changes_positive_revision CHECK (revision > 0),
    CONSTRAINT skill_changes_operation CHECK (operation IN ('publish', 'reset'))
);

-- No row is revision zero. Reset keeps the revision so a preview issued
-- before the first edit cannot become current again.
CREATE TABLE skill_guidance (
    name text NOT NULL,
    revision bigint NOT NULL,
    guidance text NOT NULL,
    CONSTRAINT skill_guidance_pk PRIMARY KEY (name),
    CONSTRAINT skill_guidance_size CHECK (octet_length(guidance) <= 16384),
    CONSTRAINT skill_guidance_receipt FOREIGN KEY (name, revision)
        REFERENCES skill_changes (name, revision) DEFERRABLE INITIALLY DEFERRED
);
