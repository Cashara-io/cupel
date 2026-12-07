-- Per-person heat (#275): how much each person uses each entity. Recall ranks an entity the caller works
-- with a little higher; it never changes what recall returns, only the order. Heat is the caller's own:
-- one member's habits never change another member's ranking.
--
-- One row per (user, entity), its id derived from the pair so one statement creates or updates it
-- (heat::row_id). `score` is a decayed count (half-life 14 days), already decayed to `updated_at`: a
-- reader decays it again to now, a writer decays it and adds the increment in the same statement
-- (store::heat::RECORD). Only acts that show an entity was used add heat: opening it, a fact about it
-- cited in a reflect answer, writing a fact about it or linking it. Being returned by recall adds none.
-- No tool or route returns a score.
DEFINE TABLE OVERWRITE entity_heat SCHEMAFULL;
DEFINE FIELD OVERWRITE user ON entity_heat TYPE record<user>;
-- an entity of any kind (its own table, or `entity` for a custom kind)
DEFINE FIELD OVERWRITE entity ON entity_heat TYPE record;
-- the space the entity is filed in, so leaving or deleting a space clears the rows without a join
DEFINE FIELD OVERWRITE vault ON entity_heat TYPE record<vault>;
DEFINE FIELD OVERWRITE score ON entity_heat TYPE float;
DEFINE FIELD OVERWRITE updated_at ON entity_heat TYPE datetime;
-- recall: the caller's rows for the candidate entities of the spaces it searches
DEFINE INDEX OVERWRITE entity_heat_user_vault_idx ON entity_heat FIELDS user, vault;
-- deleting or merging an entity
DEFINE INDEX OVERWRITE entity_heat_entity_idx ON entity_heat FIELDS entity;
-- deleting a space, in the transaction that deletes it
DEFINE INDEX OVERWRITE entity_heat_vault_idx ON entity_heat FIELDS vault;

-- "Rank what I use higher": off records nothing and ranks as before (default on). A plain DEFAULT
-- applies on create only, so rows that already exist are filled in here (an UPDATE type-checks every
-- field of the row, and a NONE bool fails it).
DEFINE FIELD OVERWRITE personalise_ranking ON app_settings TYPE bool DEFAULT true;
UPDATE app_settings SET personalise_ranking = personalise_ranking ?? true WHERE personalise_ranking = NONE;
