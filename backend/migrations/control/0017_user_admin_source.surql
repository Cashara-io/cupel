-- How an account's `admin` flag was granted (OIDC_ADMIN_GROUPS, routers/oidc.rs, oidc_groups.rs):
--   hand   an admin made them one in Settings > People
--   group  the sign-in provider's groups did, and they are removed again when the person leaves the groups
--   both   a hand grant on top of a group grant: leaving the group leaves the flag (it becomes `hand`)
-- NONE on an account that is not an admin by flag. An account that is an admin (`admin = true`) with NONE here
-- was made one by hand before this field existed, and reads as `hand`: group sync never touches it.
DEFINE FIELD OVERWRITE admin_source ON user TYPE option<string> ASSERT $value = NONE OR $value IN ["hand", "group", "both"];

-- ROLLBACK (not applied automatically): REMOVE FIELD admin_source ON user;
