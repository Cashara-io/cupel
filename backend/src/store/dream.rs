//! Statements for dreams (`dream.rs`, tenant migration 0048). See the module docs in store/mod.rs.
//!
//! A run is a row of `dream_run`. Every statement that checks a run and then writes (opening one, a
//! fix made with its id, an undo) does both in one transaction that also reads and updates the run
//! row, so two writers on one run conflict and the loser retries against what the winner left.

use super::Stmt;

/// Most changes one run holds. The migration asserts it too, so a statement that forgot the check
/// still cannot store a 51st.
pub const MAX_CHANGES: i64 = 50;

/// Open a run for `$user` in `$vault`, or return the one they have open, in one transaction. First it
/// clears `live_key` on the caller's run in this space when its `ends_at` has passed (nothing else
/// ever does), so the unique index on `live_key` is "one unexpired run per user per space". Then:
/// the open run when there is one (not counted again), else a new one unless `$max` runs were
/// opened since `$since`. A call that loses the race to create reads the winner when the closure is
/// retried (`with_retry_dup`). `recent` is the caller's runs since `$since`, for the refusal's note.
pub const OPEN: Stmt = Stmt::at(
    "dream.open",
    "BEGIN TRANSACTION; \
     UPDATE dream_run SET live_key = NONE WHERE live_key = $key AND ends_at <= time::now() RETURN NONE; \
     LET $live = (SELECT * FROM dream_run WHERE live_key = $key LIMIT 1); \
     LET $recent = (SELECT VALUE id FROM dream_run WHERE user = $user AND started_at > $since); \
     LET $allowed = array::len($live) > 0 OR array::len($recent) < $max; \
     LET $run = IF array::len($live) > 0 { $live } ELSE IF $allowed { \
         (CREATE dream_run SET vault = $vault, user = $user, started_at = time::now(), ends_at = time::now() + 30m, live_key = $key RETURN AFTER) \
     } ELSE { [] }; \
     RETURN { run: $run[0] ?? NONE, created: array::len($live) = 0 AND $allowed }; \
     COMMIT TRANSACTION;",
    6,
);

/// When the caller's runs since `$since` started, newest first: the sixth is the one whose end of
/// the hour frees the next slot.
pub const RECENT_STARTS: Stmt =
    Stmt::new("dream.recent_starts", "SELECT VALUE started_at FROM dream_run WHERE user = $user AND started_at > $since ORDER BY started_at DESC LIMIT $max");

/// One run.
pub const GET: Stmt = Stmt::new("dream.get", "SELECT id, vault, user, started_at, ends_at, changes, undone_at FROM $id");

/// A space's runs, newest first, for the list in the space panel.
pub const LIST: Stmt = Stmt::new(
    "dream.list",
    "SELECT id, user, started_at, ends_at, undone_at, array::len(changes) AS changes FROM dream_run WHERE vault = $vault ORDER BY started_at DESC LIMIT $limit",
);

/// A link made with a run: the link, and its undo record in the run, in one transaction. Refused
/// (`dream.run_unavailable`) unless `$run` is the caller's, in this space, not undone and not past its
/// end, and (`dream.full`) when it already holds 50 changes. A link that already existed is returned
/// and records nothing.
pub const RELATE_IN_RUN: Stmt = Stmt::at(
    "dream.relate_in_run",
    r#"BEGIN TRANSACTION;
        LET $open = (SELECT * FROM $run WHERE user = $user AND vault = $vault AND undone_at = NONE AND ends_at > time::now());
        IF array::len($open) = 0 { THROW 'dream.run_unavailable' };
        IF array::len($open[0].changes) >= 50 { THROW 'dream.full' };
        LET $existing = (SELECT * FROM relates_to WHERE in = $in AND out = $out AND (label = $label OR string::trim(label) = $label) LIMIT 1);
        LET $edge = IF array::len($existing) > 0 { $existing } ELSE {
            (RELATE $in->relates_to->$out SET label = $label, owner = $owner RETURN AFTER)
        };
        IF array::len($existing) = 0 {
            UPDATE $run SET changes += [{ kind: "link", id: $edge[0].id, in: $in, out: $out, label: $label }] RETURN NONE
        };
        RETURN { relation: $edge[0], created: array::len($existing) = 0 };
        COMMIT TRANSACTION;"#,
    7,
);

/// An entity edit made with a run: the edit, and one undo record per field it changed (previous and
/// new value), in one transaction. The same refusals as [`RELATE_IN_RUN`]; a call that would take the
/// run past 50 changes is refused whole. Only the fields flagged (`$set_name`, `$set_aliases`,
/// `$set_summary`) are written, and a flagged field whose value is the current one records nothing.
/// Aliases are compared and stored as the visible ones (the merge redirects are never part of a dream),
/// sorted and without repeats. Returns the entity as it is after.
pub const UPDATE_IN_RUN: Stmt = Stmt::at(
    "dream.update_in_run",
    r#"BEGIN TRANSACTION;
        LET $open = (SELECT * FROM $run WHERE user = $user AND vault = $vault AND undone_at = NONE AND ends_at > time::now());
        IF array::len($open) = 0 { THROW 'dream.run_unavailable' };
        LET $cur = (SELECT * FROM $id WHERE vault = $vault);
        IF array::len($cur) = 0 { THROW 'dream.entity_gone' };
        LET $seen = $cur[0].aliases.filter(|$a| !string::starts_with($a, $merge_prefix));
        LET $want = array::sort(array::distinct($aliases ?? []));
        LET $recs = array::concat(
            array::concat(
                IF $set_name AND $name != $cur[0].name { [{ kind: "field", id: $id, table: $table, entity_kind: $cur[0].kind, field: "name", prev: $cur[0].name, new: $name }] } ELSE { [] },
                IF $set_summary AND $summary != ($cur[0].summary ?? "") { [{ kind: "field", id: $id, table: $table, entity_kind: $cur[0].kind, field: "summary", prev: $cur[0].summary ?? "", new: $summary }] } ELSE { [] }
            ),
            IF $set_aliases AND $want != array::sort(array::distinct($seen)) { [{ kind: "field", id: $id, table: $table, entity_kind: $cur[0].kind, field: "aliases", prev: $seen, new: $want }] } ELSE { [] }
        );
        IF array::len($open[0].changes) + array::len($recs) > 50 { THROW 'dream.full' };
        LET $after = IF array::len($recs) > 0 {
            (UPDATE $id SET
                name = IF $set_name { $name } ELSE { name },
                aliases = IF $set_aliases { array::union($aliases ?? [], $cur[0].aliases.filter(|$a| string::starts_with($a, $merge_prefix))) } ELSE { aliases },
                summary = IF $set_summary { $summary } ELSE { summary },
                updated_at = time::now()
             RETURN AFTER)
        } ELSE { $cur };
        IF array::len($recs) > 0 { UPDATE $run SET changes += $recs RETURN NONE };
        RETURN { entity: $after[0], changed: array::len($recs) };
        COMMIT TRANSACTION;"#,
    11,
);

/// How many current facts (raw, not superseded) each of `$ids` has. The only measure of use there is until
/// the heat issue (#275) lands: `dream::use_scores` is the one place that reads it.
pub const FACT_COUNTS: Stmt = Stmt::new(
    "dream.fact_counts",
    r#"SELECT subject, count() AS n FROM memory WHERE subject IN $ids AND type IN ["world", "experience"] AND status != "superseded" GROUP BY subject"#,
);

/// Runs older than `$before`, removed by the per-org slow tick.
pub const PRUNE: Stmt = Stmt::new("dream.prune", "DELETE dream_run WHERE started_at < $before RETURN NONE");

/// Stored missing-link and likely-duplicate totals of the spaces in `$vaults`: the first of the two queries
/// `recall` makes for its `tidy_hint`.
pub const HINT_REPORTS: Stmt = Stmt::new(
    "dream.hint_reports",
    "SELECT vault, vault.name AS name, checks.missing_link.total AS missing, checks.likely_duplicate.total AS duplicates FROM space_health WHERE vault IN $vaults",
);

/// The spaces the caller opened a run in since `$since`: the second.
pub const HINT_RECENT: Stmt = Stmt::new("dream.hint_recent", "SELECT VALUE vault FROM dream_run WHERE user = $user AND started_at > $since");

/// A user's runs, for the data-subject export.
pub const EXPORT: Stmt = Stmt::new(
    "dream.export",
    "SELECT <string> id AS id, <string> vault AS vault, started_at, ends_at, undone_at, changes FROM dream_run WHERE user = $u ORDER BY started_at",
);

/// Erasure of a person: their runs (their undo records name entities and carry nothing else of theirs, but
/// the run is theirs). Run on its own, only on an org with the table, because `ERASE_OWNED` also runs on one
/// schema behind.
pub const ERASE: Stmt = Stmt::new("dream.erase", "DELETE dream_run WHERE user = $u RETURN BEFORE");

/// The erasure post-check for the table: runs still naming the person. Must be 0.
pub const RESIDUE: Stmt = Stmt::new("dream.residue", "RETURN count((SELECT id FROM dream_run WHERE user = $u))");

pub const ALL: &[&Stmt] = &[&OPEN, &RECENT_STARTS, &GET, &LIST, &RELATE_IN_RUN, &UPDATE_IN_RUN, &FACT_COUNTS, &PRUNE, &HINT_REPORTS, &HINT_RECENT, &EXPORT, &ERASE, &RESIDUE];
