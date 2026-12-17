-- A fourth role for shared spaces: `contributor` reads a space and may add documents to it (and replace or delete
-- their own); it cannot change anything else. Owners give it with an invitation or a role change, like `member`.
DEFINE FIELD OVERWRITE role ON vault_member TYPE string DEFAULT "member" ASSERT $value IN ["owner","member","contributor","viewer"];

-- rollback: UPDATE vault_member SET role = "viewer" WHERE role = "contributor"; DEFINE FIELD OVERWRITE role ON vault_member TYPE string DEFAULT "member" ASSERT $value IN ["owner","member","viewer"];
