-- Append-only block log (server-block-store design D3).
-- TEXT primary key keeps the ULID as identity; the implicit rowid stays the
-- commit-sequence authority (history reads ORDER BY rowid, never `created` —
-- timestamps tie and go backwards; `created` is display metadata only).

CREATE TABLE block (
    id         TEXT NOT NULL PRIMARY KEY,
    parent_id  TEXT REFERENCES block(id),
    kind       TEXT NOT NULL,
    payload    TEXT NOT NULL,
    provenance TEXT,
    created    INTEGER NOT NULL
) STRICT;

CREATE INDEX block_parent_idx ON block(parent_id);

-- Immutability, belt-and-braces with the Rust API (design D7): no in-place
-- change, no removal.
CREATE TRIGGER block_no_update BEFORE UPDATE ON block
BEGIN
    SELECT RAISE(ABORT, 'block is append-only');
END;

CREATE TRIGGER block_no_delete BEFORE DELETE ON block
BEGIN
    SELECT RAISE(ABORT, 'block is append-only');
END;

-- Load-bearing against INSERT OR REPLACE: conflict resolution deletes the
-- conflicting row, and SQLite fires delete triggers for REPLACE-induced
-- deletes only when recursive_triggers is ON (default OFF,
-- sqlite.org/lang_conflict.html). A BEFORE INSERT trigger runs before
-- conflict resolution, so a duplicate id aborts with the same message
-- regardless of the OR-clause. The rowid side of that door (REPLACE with an
-- explicit rowid, where id = NEW.id sees no collision) is closed by
-- PRAGMA recursive_triggers=ON, set on every pooled connection in
-- store/mod.rs, which routes REPLACE-induced deletes through block_no_delete.
CREATE TRIGGER block_no_overwrite BEFORE INSERT ON block
BEGIN
    SELECT RAISE(ABORT, 'block is append-only') FROM block WHERE id = NEW.id;
END;
