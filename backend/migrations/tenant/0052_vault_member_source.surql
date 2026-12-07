-- How a shared-space membership came about (#278). NONE: by hand (the space's creator, an invitation that was
-- accepted, or an owner or admin adding someone directly). `group`: the person's sign-in provider groups gave it
-- (OIDC_SPACE_GROUPS), so leaving those groups removes it at their next sign-in. Only rows marked `group` are
-- ever removed by a group rule, and a hand change (promoting the person to owner) clears the mark.
DEFINE FIELD OVERWRITE source ON vault_member TYPE option<string> ASSERT $value = NONE OR $value IN ["group"];

-- rollback: REMOVE FIELD source ON vault_member;
