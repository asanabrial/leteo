-- A memory's full-text indexes follow its words, not every column of its row.
--
-- Both triggers were `AFTER UPDATE ON observations` with no column list, so any
-- write to the row deleted and re-inserted the body in each index. Saving a
-- memory inserts the row and then updates `review_after` for the review window,
-- so every save indexed its own text twice; a pin, a review stamp, a soft delete
-- and a deduplicated save each rewrote up to fifty kilobytes of words that had
-- not changed, inside the time budget of the hook that made the write.
--
-- The column list is the set the two indexes carry, and the `WHEN` clause keeps
-- a write that names a column without changing it from counting as a change: a
-- replicated update names every column of the row it carries. `IS NOT` and not
-- `<>` on purpose — the columns are nullable, and `<>` is null where either
-- side is null, which would read a title being cleared as no change at all.
--
-- This is the shape `obs_stems_update` already had (migration 22), for the same
-- reason, and the reason it is recreated here rather than edited there is the
-- rule migrations follow: a released file is never changed, because the
-- databases that ran it will not run it again.

DROP TRIGGER IF EXISTS obs_fts_update;

CREATE TRIGGER obs_fts_update AFTER UPDATE OF title, content, tool_name, type, project, topic_key ON observations
WHEN new.title IS NOT old.title
  OR new.content IS NOT old.content
  OR new.tool_name IS NOT old.tool_name
  OR new.type IS NOT old.type
  OR new.project IS NOT old.project
  OR new.topic_key IS NOT old.topic_key
BEGIN
    INSERT INTO observations_fts(observations_fts, rowid, title, content, tool_name, type, project, topic_key)
    VALUES ('delete', old.id, old.title, old.content, old.tool_name, old.type, old.project, old.topic_key);
    INSERT INTO observations_fts(rowid, title, content, tool_name, type, project, topic_key)
    VALUES (new.id, new.title, new.content, new.tool_name, new.type, new.project, new.topic_key);
END;

DROP TRIGGER IF EXISTS obs_exact_update;

CREATE TRIGGER obs_exact_update AFTER UPDATE OF title, content, tool_name, type, project, topic_key ON observations
WHEN new.title IS NOT old.title
  OR new.content IS NOT old.content
  OR new.tool_name IS NOT old.tool_name
  OR new.type IS NOT old.type
  OR new.project IS NOT old.project
  OR new.topic_key IS NOT old.topic_key
BEGIN
    INSERT INTO observations_exact(observations_exact, rowid, title, content, tool_name, type, project, topic_key)
    VALUES ('delete', old.id, old.title, old.content, old.tool_name, old.type, old.project, old.topic_key);
    INSERT INTO observations_exact(rowid, title, content, tool_name, type, project, topic_key)
    VALUES (new.id, new.title, new.content, new.tool_name, new.type, new.project, new.topic_key);
END;
