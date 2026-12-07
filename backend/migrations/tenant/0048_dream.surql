-- A dream (#276): one tidy-up pass an agent runs on a space with `dream`, and the undo record of what it
-- changed. A run lives 30 minutes (`ends_at`). `changes` holds one object per change made with the run id
-- (a new link: its id, ends and label; an updated field: the field with its previous and new value), at
-- most 50, appended in the same transaction as the change so the two exist together or not at all.
-- `live_key` is set while the run is open, from (user, space), and cleared on undo or when the next call
-- finds the run past `ends_at`: the unique index lets one user have one open run per space whatever
-- calls race, and many rows with no key (a finished run) coexist.
DEFINE TABLE OVERWRITE dream_run SCHEMAFULL;
DEFINE FIELD OVERWRITE vault ON dream_run TYPE record<vault>;
DEFINE FIELD OVERWRITE user ON dream_run TYPE record<user>;
DEFINE FIELD OVERWRITE started_at ON dream_run TYPE datetime DEFAULT time::now();
DEFINE FIELD OVERWRITE ends_at ON dream_run TYPE datetime;
DEFINE FIELD OVERWRITE changes ON dream_run TYPE array<object> FLEXIBLE DEFAULT [] ASSERT array::len($value) <= 50;
DEFINE FIELD OVERWRITE undone_at ON dream_run TYPE option<datetime>;
DEFINE FIELD OVERWRITE live_key ON dream_run TYPE option<string>;
DEFINE INDEX OVERWRITE dream_run_live_key_unique ON dream_run FIELDS live_key UNIQUE;
-- the hourly limit and "a run in the last 7 days" read a user's recent runs; the space's list reads its own
DEFINE INDEX OVERWRITE dream_run_user_started_idx ON dream_run FIELDS user, started_at;
DEFINE INDEX OVERWRITE dream_run_vault_started_idx ON dream_run FIELDS vault, started_at;
-- Runs go with their space: whatever deletes a vault (a person's delete, a discarded copy) takes them too.
DEFINE EVENT OVERWRITE dream_run_follows_vault ON vault
    WHEN $event = "DELETE"
    THEN (DELETE dream_run WHERE vault = $before.id);
