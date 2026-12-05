-- Which memories a session went on to use, as numbers and nothing else.
--
-- What was wrong. The opening block is paid on every session start and after
-- every compaction, and nothing recorded whether the titles it lists are the
-- ones a session then needed (#519). A `mem_search` reply, a
-- `mem_get_observation` reply and the memories the prompt hint names left no
-- trace, so the question could only be answered from a sample labelled by hand
-- and kept nowhere, which cannot be run again.
--
-- What this adds. `memory_uses`, one row per memory a tool returned or a hint
-- named: the session, the memory's local `id`, the kind of use (`search` for
-- an id on a `mem_search` page, `fetch` for the id `mem_get_observation`
-- returned, `hint` for an id the prompt hook named) and when. `session_id` is
-- empty where the read resolved none, which a search or a fetch usually does.
-- Ids only: nothing in the table is text a person typed, so a row can be
-- joined back to a memory and carries nothing of it.
--
-- No foreign key. A use is a measurement, and the hard-delete paths remove a
-- memory's rows themselves in the same transaction as the memory, so that a
-- forgotten memory leaves nothing here; a cascade would have been the one rule
-- for all of them but would also have refused a row for an id the store no
-- longer holds, which a late write from a second process can name.
--
-- Backfill. None. Nothing recorded a use before this, and inventing one would
-- turn an unknown into a measurement.
--
-- Replicated. No. The table is local to the machine that measured it: no
-- mutation payload carries it and the sync paths do not read it. Rows older
-- than `MEMORY_USE_RETENTION_DAYS` are deleted when a session starts.
--
-- No full-text index carries the table, so nothing is rebuilt.

CREATE TABLE IF NOT EXISTS memory_uses (
    id INTEGER PRIMARY KEY,
    session_id TEXT NOT NULL DEFAULT '',
    observation_id INTEGER NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('search', 'fetch', 'hint')),
    used_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_memory_uses_session ON memory_uses(session_id);
CREATE INDEX IF NOT EXISTS idx_memory_uses_used_at ON memory_uses(used_at);
