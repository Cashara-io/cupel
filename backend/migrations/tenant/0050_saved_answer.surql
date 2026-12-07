-- Saved answers (#274): an answer kept with the facts it cites, so exploring adds up. A saved answer is
-- NOT a memory and never evidence: it is a separate record that supersede, consolidation, proof counts,
-- `reflect` and the fact arms of recall never read. Recall returns the ones whose question matches, in a
-- field of their own, and leaves out the stale ones. Anyone who can write to the space can delete one.
--
-- `cited` holds memory ids and nothing else (a save is refused with none, or when any is outside the
-- space). An answer goes `stale` when a memory it cites is deleted or changes in a way that could change
-- what the answer says (the database event below), and stays stale until it is deleted.
DEFINE TABLE OVERWRITE saved_answer SCHEMAFULL;
DEFINE FIELD OVERWRITE vault ON saved_answer TYPE record<vault>;
DEFINE FIELD OVERWRITE question ON saved_answer TYPE string;
DEFINE FIELD OVERWRITE answer ON saved_answer TYPE string;
DEFINE FIELD OVERWRITE author ON saved_answer TYPE record<user>;
DEFINE FIELD OVERWRITE cited ON saved_answer TYPE array<record<memory>>;
DEFINE FIELD OVERWRITE stale ON saved_answer TYPE bool DEFAULT false;
DEFINE FIELD OVERWRITE stale_at ON saved_answer TYPE option<datetime>;
DEFINE FIELD OVERWRITE created_at ON saved_answer TYPE datetime DEFAULT time::now();
-- the space panel's list (newest first), recall's "are there any in these spaces", and deleting a space
DEFINE INDEX OVERWRITE saved_answer_vault_idx ON saved_answer FIELDS vault, created_at;
-- the event below: the answers that cite one memory. One entry per cited memory (`cited.*`): an index on
-- the array as a whole is not used by `cited CONTAINS $id` (a table scan on every fact change).
DEFINE INDEX OVERWRITE saved_answer_cited_idx ON saved_answer FIELDS cited.*;
-- erasing a person
DEFINE INDEX OVERWRITE saved_answer_author_idx ON saved_answer FIELDS author;
-- recall matches on the question only
DEFINE INDEX OVERWRITE saved_answer_question_fts ON saved_answer FIELDS question FULLTEXT ANALYZER cache_text_analyzer BM25 CONCURRENTLY;

-- A cited memory that is deleted, or changes in text, subject, space, type, status, either date or source
-- record, no longer backs the answer: the answers citing it go stale, in the same transaction as the change.
-- Not on an embedding, a version, a proof count or any other maintenance write. Database side, so every
-- code path keeps it right.
DEFINE EVENT OVERWRITE saved_answer_follows_memory ON memory
    WHEN $event = "DELETE" OR ($event = "UPDATE" AND (
        $before.text != $after.text OR $before.subject != $after.subject OR $before.vault != $after.vault
        OR $before.type != $after.type OR $before.status != $after.status OR $before.occurred_at != $after.occurred_at
        OR $before.asserted_at != $after.asserted_at OR $before.source != $after.source))
    THEN (UPDATE saved_answer SET stale = true, stale_at = time::now() WHERE cited CONTAINS $before.id AND stale = false RETURN NONE);
