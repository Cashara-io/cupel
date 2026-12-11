# Release notes

## 2.5.1

### Fixes

- **Connecting Composio on an install without a domain.** After you approved
  Cupel in Composio, the browser landed on the API's port (8001) and showed
  "page not found". It now returns to the page you started from, so the
  connection finishes. Installs with a domain were not affected.
- **More embedding models work.** Cupel now asks the embedding endpoint for
  1536-number vectors (the `dimensions` field), so models whose own length is
  different, such as Google's `gemini-embedding-001` and Qwen3-Embedding, can
  be used through any OpenAI-compatible endpoint. An endpoint that does not
  accept the field is asked again without it, as before.
- **Recall says when it searched by words only.** Without an embedding model,
  a `recall` result now carries `semantic: "off"` and a short note, so the AI
  app can tell you that a fact worded differently from your question may have
  been missed, instead of returning little or nothing without saying why.
- **Pocket set-up link.** The link in the PocketAI connector's instructions
  went to a site that does not exist; it now goes to heypocket.com.

## 2.5.0

### Memory as files

- **A page per entity.** Connected AI apps can list and read a markdown page for
  each person, organisation or topic, and an index per space, as MCP resources.
- **Skills as resources.** A space's owner can let connected apps load the skills
  saved in it (`skill://` resources). It is off until an owner turns it on in the
  space's panel.
- **Download a space.** An owner can download a space as a zip of markdown files
  from its panel (`GET /api/vaults/{id}/export.zip`). The files are plain text:
  anyone who has them can read everything in the space.
- **Mount it as a folder.** Cupel works with mcpfs, so a space can be read with
  ordinary file tools. The connect guide has the steps. Tools accept
  `deadline_ms` and refuse cleanly when there is not enough time. On newer
  Ubuntu, `cat` prints nothing the first time a page is read; use `dd`, as the
  guide says.

### Keeping a space tidy

- **Space health.** Each space has a report of what needs attention: entities
  with no links, entities with a single fact, summaries that are stuck, facts
  that name an entity their subject is not linked to, and likely duplicates. It
  is in the space's panel, at `GET /api/vaults/{id}/health` and in the
  `vault_health` tool. A background job makes it; reading it never scans.
- **Tidy-ups you can undo.** The `dream` tool gives an AI app a worklist from
  that report. Links and edits it makes under the run are recorded, and
  `dream_undo`, or Undo in the space's panel, reverts them. A merge is never
  part of a tidy-up, and no fact is created, edited or deleted by one.

### Recall

- **What you use ranks higher.** Entities a person opens, cites, writes to or
  links gain heat that halves every 14 days, and recall ranks them higher for
  that person only. "Rank what I use higher" in Settings turns it off, and so
  does `personalise: false` on a call.
- **Saved answers.** `answer_save` keeps an answer with the memories it cites.
  A saved answer is not a memory and is never used as evidence. `recall` returns
  matches in a separate `saved_answers` field, and an answer goes stale when a
  memory it cites changes or is deleted.
- **Optional metered decision labels** for the check that decides whether a new
  fact replaces an old one.

### Accounts and access

- **Sign-up in Settings.** The operator chooses who can create an account
  (anyone, a list of email addresses, or no one) in Settings, People. `SIGNUP`
  and `SIGNUP_ALLOWLIST` give the starting value, and `SIGNUP_LOCKED=1` pins it.
  With single sign-on set up, the email and password form can be hidden.
- **Admins from provider groups.** `OIDC_ADMIN_GROUPS` makes members of the
  named single sign-on groups instance admins (`OIDC_GROUPS_CLAIM` names the
  claim, `groups` by default). Leaving the group removes only the rights the
  group gave.
- **Shared spaces without invitations.** An owner or an admin can add an
  existing person to a shared space directly ("Add directly", or the
  `vault_add_member` tool). `OIDC_SPACE_GROUPS` gives members of the named
  groups access to shared spaces at their next sign-in.
- **Connecting with a token.** Home links to Settings, Tokens, which now shows
  this server's MCP address and three steps for connecting an app that should
  reach only one space or only read.

### Search

- **A search page.** Search (Ctrl+K, or Cmd+K on a Mac) still shows a few matches
  of each kind; its new last row, "See all results", opens a page with every
  match. The page has tabs for people and topics, memories, and documents and
  saved items, and filters for the memory space, the kind of person or topic,
  and a date range. The search is in the page's address, so a result page can be
  reloaded, bookmarked or gone back to.
- **Chats are searchable.** The search page has a Chats tab that finds your own
  conversations by title and by what was said, shows the text around the match
  and opens that conversation. Chat has a magnifier that goes straight to it.
  Only your own chats are searched. `GET /api/chat/search?q=` returns the same
  results.
- **Filter boxes on Documents and Memory spaces.** Documents has a "Filter by
  name" box once there is more than one file; when no name matches it offers to
  search inside the documents instead. Memory spaces gets the same box once
  there are six or more shared spaces.
- **`recall` names the entity a memory is about.** Each memory hit now carries
  `entity` (its id) and `entity_name`, so an AI app can go from a recalled fact
  to `entities_get` without a second search. The fields are left out when the
  entity is gone.

### Backups

- **Settings shows the last backup.** Settings, Backups now says when the last
  backup ran and how big it was, when one last failed, how many are kept, and
  whether the backup key is in `.env` or was generated beside the backups (with
  the command to copy it somewhere safe). The backup service writes one small
  status file (times, sizes and counts, never the backups or the key) to a new
  volume, `eunomia-backup-status`, that the backend mounts read-only. Until the
  backup service has restarted on this release the page says it cannot tell, as
  before. `GET /api/settings/backups` (admins) returns the same report.

Update from Settings, Updates. Control migrations 0017 and 0018 and tenant
migrations 0047 to 0052 run at start-up. There are no required new environment
settings. Back up before updating, and use the pre-update backup if rolling back
to 2.4.0.

## 2.4.0

### Eunomia is now Cupel

The product has been renamed Cupel, because the old name collides with someone
else's trademark filing. Everything a person reads (the app, emails, the
connection details AI apps see, the API reference and the documentation) now says
Cupel.

Nothing an install depends on changed. Settings (`EUNOMIA_*`), paths such as
`/opt/eunomia` and `.eunomia/`, Docker images, services and volumes, database
names, API routes, cookies, MCP tool names, the `eunomia` name AI apps use for the
server, share codes and this repository's address keep their existing names. An
existing install updates in place from Settings, Updates (or the auto-update) and
comes back with its settings, data and connected apps intact. No migration runs
and no setting needs changing.

The release notes below describe releases that were published as Eunomia and are
left as written.

### Accounts, organisations and compliance

People can turn on two-step sign-in with an authenticator app and recovery codes,
and an organisation can require it. "Forgot password?" and emailed invitations work
once outgoing email is set (`SMTP_HOST` and the other `SMTP_*` settings; off while
they are empty). On a host with several organisations, owners invite people by
email and run their own administration.

The security log is now hash-chained, so an admin can check it has not been altered,
download it and run an access review. A person can export everything held about
them, and an erasure request is verified after it runs.

### Memory, recall and chat

Facts carry the date they were true, and the fact told last is the current one.
In recall, `time_range` is a filter and results from every space are ranked
together. Chat turns are ordered by the database, so two replies can no longer
interleave in one conversation.

### Connecting AI apps

ChatGPT can now connect as a custom MCP connector: its client metadata document
is accepted because it lists `none` among its sign-in methods. Each connect guide
(ChatGPT, Claude Code, Codex, other apps) has a step that copies the AI
instructions and says where to paste them in that app.

### Running a hosted service

A host can run Cupel as a paid service: plans and limits, a monthly AI allowance
with usage metering, an organisation's own model key, and an operator API for a
billing service (`EUNOMIA_OPERATOR_TOKEN`, `EUNOMIA_MAX_ORGS`, `EUNOMIA_BILLING_URL`).
All of it is off on a self-hosted install, which has no operator routes, no plans
and no limits.

### Also

Single sign-on asks before linking to an account that already has a password.
The project is now under the MIT License.

Update from Settings, Updates. Control migrations 0009 to 0016 and tenant
migrations 0043 to 0046 run at start-up. There are no required new environment
settings. Back up before updating, and use the pre-update backup if rolling back
to 2.3.0.

## 2.3.0

### Ontology, chat diagrams and Composio

The Ontology workspace now includes a landscape overview, object directory and
profiles, a connections canvas, owner review and saved activity with receipts.
Chat can display server-resolved ontology diagrams alongside its checked numbers
and charts. The shared type scale applies across these screens.

Composio lets each person sign in, select supported app accounts and sync their
content into the chosen space. Sync progress reports partial results and rate
limits. Disconnect revokes and deletes the saved tokens. Projects, shared spaces,
the change log and CLI tools remain part of the same installation.

This release also improves large CSV imports, preserves ontology identity during
merges, fixes stale memory rebuilds and adds private diagnostic downloads in
Settings. It includes the Next.js security updates already on main.

Backup verification now stops counting at the next table schema, so nested
schema definitions cannot be mistaken for saved rows and block a future update.

Update from Settings, Updates. Tenant migrations 0040 to 0042 run at start-up.
There are no required new environment settings. Back up before updating, and use
the pre-update backup if rolling back to 2.2.0.

The chat turn ordering and number scale fixes in open PRs #238 and #236 are not
included in this release.


### What changed for scripts

New name-only API token requests now receive 90 days, Personal-only access and
read/write memory scopes. Renew these tokens before day 90. For broader access,
explicitly send `vault_id: null` and the scopes needed. To opt in to unlimited
lifetime, explicitly send `expires_at: null`. Empty expiry or space strings are
invalid. Extension account APIs require explicit all-space access, and extension
management also needs `connectors`.

New peer share-code requests without `role` now grant read-only access. Send
`role: "edit"` explicitly for collaboration. Existing tokens, share codes and
peer links keep their stored permissions and lifetime. There is no migration,
backfill, revocation or narrowing. Space deletion keeps its existing browser
name-confirmation guard and API contract.

Hosts now record expired, used and malformed peer-join reasons in their admin
audit log. Public refusals stay generic and the peer protocol remains compatible.

OAuth connections deliberately keep access to every space the signed-in user
belongs to, with the scopes approved at interactive consent. This supports
cross-space recall in ChatGPT and Claude. Consent now states this plainly,
including Personal and team spaces. OAuth access tokens remain 15 minutes and
rotating refresh tokens remain 30 days. These differ from the new Personal-only,
90-day personal access token defaults. Space selection at consent is tracked in
[issue 217](https://github.com/Cashara-io/cupel/issues/217).

Agent skill installation and the Claude SessionStart hook now read the existing
MCP skill resource with `memory:read`; they no longer need account settings
access. Upgrade fixtures explicitly request the space administration they use.
Peer refusals use the same owner lookup and audit write for unknown, used and
expired codes, with identical public status, body and headers.

Vault-bound tokens now use their bound space for unqualified record reads,
including `list`, `search`, `get` and `links`. The former blanket record-tool
refusal blocked the new default Personal tokens even for their own documents and
synced records. The existing vault filters now enforce those reads. Required
vault arguments also default to the token's binding, and MCP advertises that
argument as optional for bound credentials. Explicit space arguments, scopes,
membership checks and administrative refusals remain enforced.
