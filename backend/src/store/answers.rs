//! Statements for saved answers (tenant 0050; `crate::answers`). A saved answer is its own record: no
//! statement here touches `memory`, `person` or any other table a fact lives in, and none of those
//! tables' statements names `saved_answer` (the one link is the database event in tenant 0050, which
//! only ever marks an answer stale).

use super::Stmt;

/// The columns every read returns (`answers::Row`).
macro_rules! columns {
    () => {
        "id, vault, question, answer, author, cited, stale, created_at"
    };
}

/// Saves an answer in `$vault`, in one transaction that first checks every id in `$cited` is a memory
/// of that space: any other (missing, in another space, not a memory) throws `cited_outside_space` and
/// nothing is written. The check and the insert share a transaction, so a cited fact moved or deleted
/// in between is a conflict that is retried, never an answer citing a fact outside its space.
pub const SAVE: Stmt = Stmt::at(
    "answers.save",
    "BEGIN TRANSACTION; \
     LET $found = array::len((SELECT VALUE id FROM memory WHERE id IN $cited AND vault = $vault)); \
     IF $found != array::len($cited) { THROW \"cited_outside_space\" }; \
     CREATE saved_answer SET vault = $vault, question = $question, answer = $answer, author = $author, cited = $cited RETURN AFTER; \
     COMMIT TRANSACTION;",
    3, // BEGIN 0, LET 1, IF 2, CREATE 3
);

/// One answer by id.
pub const GET: Stmt = Stmt::new("answers.get", concat!("SELECT ", columns!(), " FROM saved_answer WHERE id = $id"));

/// A space's answers, newest first (the space panel; stale ones too, so they can be deleted).
pub const LIST: Stmt = Stmt::new("answers.list", concat!("SELECT ", columns!(), " FROM saved_answer WHERE vault = $vault ORDER BY created_at DESC LIMIT $limit"));

/// The plan of [`LIST`], for the test that proves it is an index scan.
pub const EXPLAIN_LIST: Stmt = Stmt::new("answers.explain_list", concat!("SELECT ", columns!(), " FROM saved_answer WHERE vault = $vault ORDER BY created_at DESC LIMIT $limit EXPLAIN"));

pub const DELETE: Stmt = Stmt::new("answers.delete", "DELETE $id RETURN NONE");

/// Whether any live (not stale) answer is filed in these spaces: recall asks first, so a space with
/// none costs one indexed read.
pub const ANY_LIVE: Stmt = Stmt::new("answers.any_live", "SELECT VALUE id FROM saved_answer WHERE vault IN $vaults AND stale = false LIMIT 1");

/// The live answers of `$vaults` whose question matches one term (`$term`), best first. Recall runs it
/// per term of the query and fuses the lists (`answers::matching`). The question is the only column
/// matched.
pub const MATCH_TERM: Stmt = Stmt::new(
    "answers.match_term",
    "SELECT id, search::score(1) AS score FROM saved_answer WHERE question @1@ $term AND vault IN $vaults AND stale = false ORDER BY score DESC LIMIT $limit",
);

/// The plan of the select inside [`MATCH_TERM`].
pub const EXPLAIN_MATCH: Stmt = Stmt::new(
    "answers.explain_match",
    "SELECT id, search::score(1) AS score FROM saved_answer WHERE question @1@ $term AND vault IN $vaults AND stale = false EXPLAIN",
);

/// The answers that cite one memory, the lookup the database event in tenant 0050 makes.
pub const EXPLAIN_CITING: Stmt = Stmt::new("answers.explain_citing", "SELECT id FROM saved_answer WHERE cited CONTAINS $memory AND stale = false EXPLAIN");

/// Several answers by id (the matches of a recall).
pub const BY_IDS: Stmt = Stmt::new("answers.by_ids", concat!("SELECT ", columns!(), " FROM saved_answer WHERE id IN $ids"));

/// Data-subject erasure: the person's own answers and every answer in the spaces being deleted with
/// them (`$solo`). Runs before the spaces' rows go.
pub const ERASE: Stmt = Stmt::new("answers.erase", "DELETE saved_answer WHERE author = $u OR vault IN $solo RETURN BEFORE");

/// The erasure post-check: answers still naming the person or a deleted space.
pub const RESIDUE: Stmt = Stmt::new("answers.residue", "RETURN count((SELECT id FROM saved_answer WHERE author = $u OR vault IN $solo))");

/// The person's own answers in the spaces they can read (`$readable`), for their data-subject export.
pub const EXPORT: Stmt = Stmt::new(
    "answers.export",
    "SELECT <string> id AS id, <string> vault AS vault, question, answer, cited.map(|$c| <string> $c) AS cited, stale, created_at FROM saved_answer WHERE author = $u AND vault IN $readable ORDER BY created_at",
);

/// What stays in the workspace no longer carries the erased person's email address (any case): the
/// questions and answers other people saved. Returns the ids changed.
pub const SCRUB_EMAIL: Stmt = Stmt::new(
    "answers.scrub_email",
    "UPDATE saved_answer SET question = string::replace(question, <regex> $email_re, '[erased person]'), answer = string::replace(answer, <regex> $email_re, '[erased person]') \
     WHERE string::contains(string::lowercase(question), $email_lc) OR string::contains(string::lowercase(answer), $email_lc) RETURN VALUE id",
);

pub const ALL: &[&Stmt] = &[&SAVE, &GET, &LIST, &EXPLAIN_LIST, &DELETE, &ANY_LIVE, &MATCH_TERM, &EXPLAIN_MATCH, &EXPLAIN_CITING, &BY_IDS, &ERASE, &RESIDUE, &EXPORT, &SCRUB_EMAIL];
