-- A third role for shared spaces: `viewer` reads a space and cannot change what it holds, copy it or
-- share it. Owners give it with an invitation or a role change, like `member`.
DEFINE FIELD OVERWRITE role ON vault_member TYPE string DEFAULT "member" ASSERT $value IN ["owner","member","viewer"];

-- rollback: UPDATE vault_member SET role = "member" WHERE role = "viewer"; DEFINE FIELD OVERWRITE role ON vault_member TYPE string DEFAULT "member" ASSERT $value IN ["owner","member"];
