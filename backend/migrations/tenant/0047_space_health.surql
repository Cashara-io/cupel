-- The space health report (#271): what in a space needs attention, computed in the background by the
-- `space_health` job (jobs::space_health) and read back by `GET /api/vaults/{vault}/health` and the
-- `vault_health` tool. One row per space, keyed by the space's own key; a run replaces it.
-- `change_seq` and `ontology_seq` are the space's two counters when the run was queued, so the leader
-- re-checks a space only when one of them has moved. `checks` holds every check's result (ids,
-- counts and short notes, never text), so a later check adds a key there and needs no migration.
DEFINE TABLE OVERWRITE space_health SCHEMAFULL;
DEFINE FIELD OVERWRITE vault ON space_health TYPE record<vault>;
DEFINE FIELD OVERWRITE change_seq ON space_health TYPE int DEFAULT 0;
DEFINE FIELD OVERWRITE ontology_seq ON space_health TYPE int DEFAULT 0;
DEFINE FIELD OVERWRITE computed_at ON space_health TYPE datetime DEFAULT time::now();
DEFINE FIELD OVERWRITE checks ON space_health TYPE object FLEXIBLE DEFAULT {};
DEFINE INDEX OVERWRITE space_health_vault_idx ON space_health FIELDS vault UNIQUE;
-- A report goes with its space: whatever deletes a vault (a person's delete, a discarded copy) takes it too.
DEFINE EVENT OVERWRITE space_health_follows_vault ON vault
    WHEN $event = "DELETE"
    THEN (DELETE space_health WHERE vault = $before.id);
