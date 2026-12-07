-- Skills as MCP resources (#269): when true, `resources/list` lists the space's skills that an owner of the
-- space saved, as `skill://cupel/{vault_key}/{name}/SKILL.md`. NONE (every existing space) is off.
-- Set by an owner in the browser only (`POST /api/vaults/{id}/skills-as-resources`).
DEFINE FIELD OVERWRITE skills_as_resources ON vault TYPE option<bool>;

-- Rollback (only while no space has it on):
--   REMOVE FIELD skills_as_resources ON vault;
