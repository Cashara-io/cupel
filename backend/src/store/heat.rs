//! Statements for per-person heat (tenant 0049; `crate::heat`). See the module docs in store/mod.rs.
//!
//! The decay is written out in each statement, because it must happen in the same statement that adds
//! the increment: `score x 0.5^(seconds since updated_at / half-life) + increment`, the half-life being
//! 1,209,600 seconds (14 days). It uses only `math` and `time` functions, which the hardened server
//! allows (docker-compose.yml `--allow-funcs`). Time is read as whole seconds (`time::unix`).
//!
//! A row's id is `entity_heat:[user, entity]`, so a first and a later use hit the same row.

use super::Stmt;

/// Adds heat for one request, in one query: `$entities` and `$incs` are parallel lists (the entity,
/// and what using it adds) and `$user` the person. Each is written only if, right now, the entity
/// exists, the person is an active member of the space it is filed in, and their `personalise_ranking`
/// setting (`$settings`, their `app_settings` row; NONE counts as on) is on. Otherwise it writes
/// nothing, so a late write cannot bring back heat that a cleanup (an entity deleted or merged away,
/// the person leaving, a space deleted, the setting turned off) removed.
pub const RECORD: Stmt = Stmt::new(
    "heat.record",
    r#"BEGIN TRANSACTION;
        LET $on = (SELECT VALUE personalise_ranking FROM $settings)[0] ?? true;
        IF $on {
            FOR $i IN 0..array::len($entities) {
                LET $e = $entities[$i];
                LET $inc = $incs[$i];
                LET $vault = (SELECT VALUE vault FROM $e)[0];
                IF $vault != NONE AND array::len((SELECT VALUE id FROM vault_member WHERE vault = $vault AND user = $user AND status = "active" LIMIT 1)) > 0 {
                    UPSERT entity_heat:[$user, $e] SET user = $user, entity = $e, vault = $vault,
                        score = <float>((score ?? 0) * math::pow(0.5, math::max([0, time::unix(time::now()) - time::unix(updated_at ?? time::now())]) / 1209600.0) + $inc),
                        updated_at = time::now() RETURN NONE;
                };
            };
        };
        COMMIT TRANSACTION;"#,
);

macro_rules! load_select {
    () => {
        "SELECT entity, score, updated_at FROM entity_heat WITH INDEX entity_heat_user_vault_idx \
         WHERE user = $user AND vault IN $vaults AND entity IN $entities"
    };
}

/// What recall reads, in one query: the person's heat rows for the candidate entities (`$entities`) in
/// the spaces it searched (`$vaults`), each `entity`, `score` (as of `updated_at`) and `updated_at`,
/// which the reader decays to now, as `{ on, rows }`; `on` is false (and `rows` empty) when the person's own
/// setting (`$settings`) is off. An object, because `take` of an array as an option would take its first row. Served
/// by `entity_heat_user_vault_idx`.
pub const LOAD: Stmt = Stmt::at(
    "heat.load",
    concat!(
        "LET $on = (SELECT VALUE personalise_ranking FROM $settings)[0] ?? true; RETURN { on: $on, rows: IF $on { (",
        load_select!(),
        ") } ELSE { [] } };"
    ),
    1, // LET 0, RETURN 1
);

/// The plan of the select inside [`LOAD`], for the test that proves it is an index scan.
pub const EXPLAIN_LOAD: Stmt = Stmt::new("heat.explain_load", concat!(load_select!(), " EXPLAIN"));

/// The heat part of an entity merge, for the merge transaction: each of the loser's rows is added to
/// the winner's row for the same person (created if they have none), both decayed to now, then the
/// loser's rows go. Only in [`crate::store::entities::MERGE_ENTITIES_HEAT`]: a database without the
/// table runs [`crate::store::entities::MERGE_ENTITIES`], the same transaction without this.
macro_rules! merge_heat {
    () => {
        r#"
    FOR $h IN (SELECT * FROM entity_heat WHERE entity = $loser) {
        UPSERT entity_heat:[$h.user, $winner] SET user = $h.user, entity = $winner, vault = $h.vault,
            score = <float>((score ?? 0) * math::pow(0.5, math::max([0, time::unix(time::now()) - time::unix(updated_at ?? time::now())]) / 1209600.0)
                + $h.score * math::pow(0.5, math::max([0, time::unix(time::now()) - time::unix($h.updated_at)]) / 1209600.0)),
            updated_at = time::now() RETURN NONE;
    };
    DELETE entity_heat WHERE entity = $loser;
"#
    };
}
pub(crate) use merge_heat;

/// Data-subject erasure: the person's own rows, the rows in the spaces being deleted with them
/// (`$solo`), and the rows anyone has for an entity of theirs that erasure deletes. Runs before the
/// rows themselves go.
pub const ERASE: Stmt = Stmt::new(
    "heat.erase",
    "DELETE entity_heat WHERE user = $u OR vault IN $solo OR entity.owner = $u RETURN BEFORE",
);

/// The erasure post-check: rows still naming the person, a deleted space or an entity of theirs.
pub const RESIDUE: Stmt = Stmt::new(
    "heat.residue",
    "RETURN count((SELECT id FROM entity_heat WHERE user = $u OR vault IN $solo OR entity.owner = $u))",
);

/// The person's rows in the spaces they can read (`$readable`), for their data-subject export.
pub const EXPORT: Stmt = Stmt::new(
    "heat.export",
    "SELECT <string> entity AS entity, <string> vault AS vault, score, updated_at FROM entity_heat WHERE user = $u AND vault IN $readable ORDER BY updated_at DESC",
);

pub const ALL: &[&Stmt] = &[&RECORD, &LOAD, &EXPLAIN_LOAD, &ERASE, &RESIDUE, &EXPORT];
