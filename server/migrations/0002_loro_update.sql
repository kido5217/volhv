-- Loro update log (walking-skeleton design D3): one BLOB row per committed
-- document update, replayed in `seq` order at boot. Append-only with the
-- same belt-and-braces standard as `block` — a hand-edited update row would
-- replay corruption into every future replica.

CREATE TABLE loro_update (
    seq     INTEGER PRIMARY KEY AUTOINCREMENT,
    payload BLOB NOT NULL
) STRICT;

CREATE TRIGGER loro_update_no_update BEFORE UPDATE ON loro_update
BEGIN
    SELECT RAISE(ABORT, 'loro update is append-only');
END;

CREATE TRIGGER loro_update_no_delete BEFORE DELETE ON loro_update
BEGIN
    SELECT RAISE(ABORT, 'loro update is append-only');
END;

-- INSERT OR REPLACE door, same reasoning as block_no_overwrite in 0001:
-- BEFORE INSERT runs before conflict resolution, so an explicit-seq
-- collision aborts regardless of the OR-clause; the auto-assigned seq of an
-- ordinary insert never collides (AUTOINCREMENT guarantees freshness).
CREATE TRIGGER loro_update_no_overwrite BEFORE INSERT ON loro_update
BEGIN
    SELECT RAISE(ABORT, 'loro update is append-only') FROM loro_update WHERE seq = NEW.seq;
END;
