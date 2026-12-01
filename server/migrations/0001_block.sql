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

-- A row may supply its own parent key and pass the immediate FK check even
-- with foreign_keys=ON (the check runs at end of statement, so the row is
-- already present; verified on this SQLite 2026-12-01). That would plant a
-- self-parent and spin a recursive ancestry walk forever. The WHEN clause
-- evaluates per row with no dependency on existing table content (a SELECT
-- ... FROM block body would fire zero times while the table is empty), so
-- this closes the door the FK check leaves open. Longer cycles cannot be
-- planted one row at a time (each parent would have to pre-exist), but a
-- single multi-row statement can plant a mutual pair past the FK check —
-- ancestors() carries the read-side guard for that shape.
CREATE TRIGGER block_no_self_parent BEFORE INSERT ON block
WHEN NEW.parent_id IS NOT NULL AND NEW.parent_id = NEW.id
BEGIN
    SELECT RAISE(ABORT, 'a block cannot be its own parent');
END;
