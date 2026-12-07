-- The sign-up setting an instance admin changes in Settings (#279).
-- It lives on the existing `instance_setting:security` style singleton: `instance_setting:signup`.
-- Every field is optional: an absent field means "nobody has changed it, use the environment".
DEFINE FIELD OVERWRITE signup_mode ON instance_setting TYPE option<string> ASSERT $value = NONE OR $value IN ["open","invite","closed"];
DEFINE FIELD OVERWRITE signup_allowlist ON instance_setting TYPE option<array<string>>;
DEFINE FIELD OVERWRITE hide_password_form ON instance_setting TYPE option<bool>;

-- rollback: REMOVE FIELD signup_mode ON instance_setting; REMOVE FIELD signup_allowlist ON instance_setting; REMOVE FIELD hide_password_form ON instance_setting;
