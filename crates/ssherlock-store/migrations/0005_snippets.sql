-- Snippets, the packages they're kept in, and their tags (Phase 6).
--
-- Deleting a package moves its snippets out of it rather than deleting them. Hosts and groups
-- point at a startup snippet from their JSON `settings`, so the store clears that reference when
-- the snippet is deleted rather than a foreign key.

CREATE TABLE snippet_packages (
    id          TEXT PRIMARY KEY NOT NULL,
    name        TEXT NOT NULL,
    created_at  TEXT NOT NULL,
    updated_at  TEXT NOT NULL
) STRICT;

CREATE TABLE snippets (
    id           TEXT PRIMARY KEY NOT NULL,
    label        TEXT NOT NULL,
    script       TEXT NOT NULL,
    description  TEXT NOT NULL DEFAULT '',
    package_id   TEXT REFERENCES snippet_packages (id) ON DELETE SET NULL,
    created_at   TEXT NOT NULL,
    updated_at   TEXT NOT NULL
) STRICT;

CREATE INDEX snippets_package ON snippets (package_id);

CREATE TABLE snippet_tags (
    snippet_id  TEXT NOT NULL REFERENCES snippets (id) ON DELETE CASCADE,
    tag         TEXT NOT NULL,
    PRIMARY KEY (snippet_id, tag)
) STRICT, WITHOUT ROWID;

CREATE INDEX snippet_tags_tag ON snippet_tags (tag);
