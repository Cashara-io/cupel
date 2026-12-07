//! Statements for the space health report (`health.rs`, `jobs::space_health`). See the module docs in store/mod.rs.
//!
//! The entity walk is a keyset page over each entity table, in catalogue order (table, then name; in
//! `entity`, kind then name). Every page query is an index range read on `(vault, name)` or
//! `(vault, kind, name)` with a limit, so it never scans the table (`tests/space_health.rs` checks the
//! plans). A name is unique per space and table (`name_key`, its lowercase copy, is under a unique index), so
//! `name > $after` never splits a run of equal names across two pages.

use super::Stmt;

/// The six built-in entity tables, each with a first page and a page after a name. The custom-kind
/// table `entity` follows, with `kind` in every filter.
macro_rules! entity_pages {
    ($($table:literal => $first:ident, $after:ident;)*) => {
        $(
            const $first: Stmt = Stmt::new(concat!("health.first_", $table), concat!("SELECT id, name, aliases FROM ", $table, " WHERE vault = $vault ORDER BY name LIMIT $limit"));
            const $after: Stmt = Stmt::new(concat!("health.after_", $table), concat!("SELECT id, name, aliases FROM ", $table, " WHERE vault = $vault AND name > $after ORDER BY name LIMIT $limit"));
        )*

        /// The statements that read `table`: its first page and a page after a name.
        pub fn pages(table: &str) -> Option<(&'static Stmt, &'static Stmt)> {
            match table {
                $($table => Some((&$first, &$after)),)*
                "entity" => Some((&ENTITY_FIRST, &ENTITY_AFTER)),
                _ => None,
            }
        }

        pub const ALL: &[&Stmt] = &[
            $(&$first, &$after,)*
            &ENTITY_FIRST, &ENTITY_AFTER, &NEXT_KIND,
            &FACTS, &PROPERTIES, &APPROVED_PROPERTIES, &RELATIONS, &MEMBERS, &VAULT_EXISTS, &VAULT_COUNTERS, &STORED_COUNTERS,
            &SAVE, &LOAD, &NAMES, &FACT_TEXTS,
        ];
    };
}

entity_pages! {
    "person" => PERSON_FIRST, PERSON_AFTER;
    "organisation" => ORGANISATION_FIRST, ORGANISATION_AFTER;
    "location" => LOCATION_FIRST, LOCATION_AFTER;
    "repository" => REPOSITORY_FIRST, REPOSITORY_AFTER;
    "file" => FILE_FIRST, FILE_AFTER;
    "symbol" => SYMBOL_FIRST, SYMBOL_AFTER;
}

const ENTITY_FIRST: Stmt =
    Stmt::new("health.first_entity", "SELECT id, name, aliases FROM entity WHERE vault = $vault AND kind = $kind ORDER BY name LIMIT $limit");
const ENTITY_AFTER: Stmt =
    Stmt::new("health.after_entity", "SELECT id, name, aliases FROM entity WHERE vault = $vault AND kind = $kind AND name > $after ORDER BY name LIMIT $limit");

/// The next custom kind after `$kind` in the space (`""` for the first): the walk's step from one kind to the next.
pub const NEXT_KIND: Stmt =
    Stmt::new("health.next_kind", "SELECT VALUE kind FROM entity WHERE vault = $vault AND kind > $kind ORDER BY kind LIMIT 1");

/// The memories of one page of entities: what the checks count, and the text the missing-link check reads.
/// A fact is `world` or `experience` and not superseded; `at` is when it was last written. Rows filed in
/// another space are left out by the caller.
pub const FACTS: Stmt = Stmt::new(
    "health.facts",
    "SELECT id, subject, vault, type, status, text, updated_at ?? created_at AS at FROM memory WHERE subject IN $ids",
);

/// Which approved property each value of one page of entities belongs to (the values are not read).
pub const PROPERTIES: Stmt = Stmt::new("health.properties", "SELECT entity, property FROM entity_property WHERE entity IN $ids AND vault = $vault");

/// The space's approved properties: a value of any other property is not one `entities_get` shows.
pub const APPROVED_PROPERTIES: Stmt =
    Stmt::new("health.approved_properties", r#"SELECT VALUE id FROM ontology_property WHERE vault = $vault AND status = "approved""#);

/// The relations of one page of entities, with the space of each end (slot 1), loaded as graph traversal does
/// (`in IN $ids` does not match union-typed endpoints reliably).
pub const RELATIONS: Stmt = Stmt::at(
    "health.relations",
    "LET $edges = array::distinct(array::flatten((SELECT VALUE array::concat(->relates_to, <-relates_to) FROM $ids))); \
     SELECT id, in, out, in.vault AS iv, out.vault AS ov FROM $edges;",
    1,
);

/// Active members of the spaces in `$vaults`, longest-standing first.
pub const MEMBERS: Stmt = Stmt::new(
    "health.members",
    r#"SELECT vault, user, role, created_at FROM vault_member WHERE vault IN $vaults AND status = "active" ORDER BY created_at"#,
);

/// A row exactly when the space exists.
pub const VAULT_EXISTS: Stmt = Stmt::new("health.vault_exists", "SELECT VALUE id FROM $vault");

/// The ontology counter of every space (a copy still being made has none to report on).
pub const VAULT_COUNTERS: Stmt =
    Stmt::new("health.vault_counters", "SELECT id, ontology_seq FROM vault WHERE status = NONE");

/// The counters each stored report was computed at.
pub const STORED_COUNTERS: Stmt = Stmt::new("health.stored_counters", "SELECT vault, change_seq, ontology_seq FROM space_health");

/// Replaces a space's report, unless the space is gone (a report never outlives its space, and a run that
/// finished after the delete must not leave one behind).
pub const SAVE: Stmt = Stmt::new(
    "health.save",
    "BEGIN TRANSACTION; \
     IF array::len((SELECT VALUE id FROM $vault)) > 0 { \
         UPSERT $id CONTENT { vault: $vault, change_seq: $change_seq, ontology_seq: $ontology_seq, computed_at: time::now(), checks: $checks } \
     }; \
     COMMIT TRANSACTION;",
);

/// A space's stored report.
pub const LOAD: Stmt = Stmt::new("health.load", "SELECT vault, change_seq, ontology_seq, computed_at, checks FROM $id");

/// Current name, kind and aliases of the entities in `$ids` that are in `$vault` (one that is gone or moved is absent).
pub const NAMES: Stmt = Stmt::new("health.names", "SELECT id, name, kind, aliases FROM $ids WHERE vault = $vault");

/// The facts in `$ids` that are in `$vault`: their text and status (one that is gone or moved is absent).
pub const FACT_TEXTS: Stmt = Stmt::new("health.fact_texts", "SELECT id, text, status FROM $ids WHERE vault = $vault");
