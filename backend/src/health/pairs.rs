//! The two text-matching checks of the space health report (#272): a fact that names an entity it is
//! not linked to, and two entities that are probably the same thing. Pure: the walk in `health.rs`
//! feeds these structures one page at a time and nothing here reads the database.
//!
//! Only entities of kind `person`, `organisation`, `location` and custom kinds are considered
//! (`repository`, `file` and `symbol` names such as `main`, `test` or `parse` would match everywhere),
//! and only their visible aliases (merge redirects are not names).
//!
//! What it holds: one [`Entry`] per considered entity (id, name, aliases), the matcher built from them,
//! and at most [`MAX_PAIRS`] pairs per check. Never whole rows, and never all the facts.

use std::collections::{HashMap, HashSet};

use aho_corasick::{AhoCorasick, MatchKind};
use chrono::{DateTime, Utc};
use surrealdb::types::RecordId;

use crate::rid::RecordIdExt;

/// Distinct pairs one check tracks in a run. On reaching it the check stops adding and reports `capped`.
pub const MAX_PAIRS: usize = 10_000;
/// A name or alias shorter than this (in characters) is never matched in fact text.
pub const MIN_NAME_CHARS: usize = 4;
/// A name that matches facts of more than this many different subjects is a common word, not a reference.
pub const MAX_SUBJECTS_PER_NAME: usize = 50;
/// A word of a name counts for the duplicate rules from this many letters.
pub const MIN_WORD_CHARS: usize = 3;
/// A word shared by more than this many entities of a kind says nothing about any two of them.
pub const MAX_WORD_SHARERS: usize = 10;

/// One considered entity, in catalogue order (its position in [`Directory`] is its rank).
#[derive(Debug, Clone)]
pub struct Entry {
    pub id: RecordId,
    /// `person`, `organisation`, `location` or a custom kind's name.
    pub kind: String,
    /// The lowercase name (the database's `name_key`).
    pub name_key: String,
    /// Visible aliases, lowercase and trimmed, no duplicates, none equal to the name.
    pub aliases: Vec<String>,
}

impl Entry {
    /// `name` and the raw `aliases` of a stored entity; merge redirects (`visible`) are the caller's to drop.
    pub fn new(id: RecordId, kind: &str, name: &str, aliases: &[String]) -> Entry {
        let name_key = name.trim().to_lowercase();
        let mut seen: HashSet<String> = HashSet::from([name_key.clone()]);
        let aliases = aliases.iter().map(|a| a.trim().to_lowercase()).filter(|a| !a.is_empty() && seen.insert(a.clone())).collect();
        Entry { id, kind: kind.to_string(), name_key, aliases }
    }
}

/// Every considered entity of the space, in catalogue order.
#[derive(Debug, Default)]
pub struct Directory {
    entries: Vec<Entry>,
    by_id: HashMap<String, usize>,
}

impl Directory {
    pub fn push(&mut self, entry: Entry) {
        self.by_id.insert(entry.id.to_string(), self.entries.len());
        self.entries.push(entry);
    }
    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
    pub fn entry(&self, rank: usize) -> &Entry {
        &self.entries[rank]
    }
    /// The catalogue rank of an entity, when it is one of the considered.
    pub fn rank(&self, id: &RecordId) -> Option<usize> {
        self.by_id.get(&id.to_string()).copied()
    }
}

/// A pair as an unordered key: smaller rank first.
pub fn ordered(a: usize, b: usize) -> (usize, usize) {
    (a.min(b), a.max(b))
}

// ---- missing links -----------------------------------------------------------------------------

/// A name found in a fact: which pattern, and so which entity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mention {
    pub pattern: usize,
    pub entity: usize,
}

/// True when the match at `start..end` of `text` is a whole word: no letter or digit on either side.
pub fn bounded(text: &str, start: usize, end: usize) -> bool {
    let before = text[..start].chars().next_back();
    let after = text[end..].chars().next();
    !before.is_some_and(char::is_alphanumeric) && !after.is_some_and(char::is_alphanumeric)
}

/// One case-insensitive automaton over the names and aliases that can say which entity a fact means.
pub struct Matcher {
    ac: Option<AhoCorasick>,
    /// Pattern index to the entity (its rank) that owns it.
    owner: Vec<usize>,
}

impl Matcher {
    /// Names and visible aliases of [`MIN_NAME_CHARS`] or more characters, less any string that belongs
    /// to more than one entity: it cannot say which one a fact means.
    pub fn build(dir: &Directory) -> Matcher {
        let mut holders: HashMap<&str, Vec<usize>> = HashMap::new();
        for (rank, e) in dir.entries.iter().enumerate() {
            for s in std::iter::once(&e.name_key).chain(&e.aliases) {
                if s.chars().count() >= MIN_NAME_CHARS {
                    holders.entry(s.as_str()).or_default().push(rank);
                }
            }
        }
        let mut unique: Vec<(&str, usize)> = holders.into_iter().filter(|(_, h)| h.len() == 1).map(|(s, h)| (s, h[0])).collect();
        unique.sort(); // the same space always builds the same automaton
        let owner = unique.iter().map(|(_, rank)| *rank).collect();
        let ac = if unique.is_empty() {
            None
        } else {
            AhoCorasick::builder().match_kind(MatchKind::LeftmostLongest).build(unique.iter().map(|(s, _)| *s)).ok()
        };
        Matcher { ac, owner }
    }

    pub fn is_empty(&self) -> bool {
        self.ac.is_none()
    }

    /// The entities `text` names, each match a whole word, the longest name winning ("Acme Pty" over "Acme").
    pub fn mentions(&self, text: &str) -> Vec<Mention> {
        let Some(ac) = &self.ac else { return Vec::new() };
        let lower = text.to_lowercase();
        ac.find_iter(&lower)
            .filter(|m| bounded(&lower, m.start(), m.end()))
            .map(|m| Mention { pattern: m.pattern().as_usize(), entity: self.owner[m.pattern().as_usize()] })
            .collect()
    }
}

/// A fact that names an entity its subject is not linked to.
#[derive(Debug, Clone)]
pub struct Found {
    /// The fact's subject (rank).
    pub from: usize,
    /// The entity the fact names (rank).
    pub to: usize,
    pub fact: RecordId,
    at: Option<DateTime<Utc>>,
}

/// What the missing-link check found, as the job stores it.
#[derive(Debug, Default)]
pub struct MissingLinks {
    pub total: i64,
    pub capped: bool,
    pub skipped_names: i64,
    /// The first examples in catalogue order of the fact's subject, then of the entity it names.
    pub found: Vec<Found>,
}

/// Collects missing links as facts stream past, one unordered pair once however many facts name it.
#[derive(Default)]
pub struct MissingLinkScan {
    pairs: HashMap<(usize, usize), Found>,
    /// Pattern to the subjects whose facts named it (at most one more than [`MAX_SUBJECTS_PER_NAME`]).
    subjects: HashMap<usize, HashSet<usize>>,
    /// Pattern to the pairs it produced, so a name found to be a common word can take them back.
    by_pattern: HashMap<usize, Vec<(usize, usize)>>,
    skipped: HashSet<usize>,
    capped: bool,
}

impl MissingLinkScan {
    /// One name found in one fact of `subject`. `linked` holds the linked pairs of this page's subjects.
    /// A pair already linked, a name of the subject itself and a name too common to mean anything add nothing.
    pub fn add(&mut self, subject: usize, fact: &RecordId, at: Option<DateTime<Utc>>, mention: Mention, linked: &HashSet<(usize, usize)>) {
        if mention.entity == subject || self.skipped.contains(&mention.pattern) {
            return;
        }
        let subjects = self.subjects.entry(mention.pattern).or_default();
        subjects.insert(subject);
        if subjects.len() > MAX_SUBJECTS_PER_NAME {
            self.skipped.insert(mention.pattern);
            self.subjects.remove(&mention.pattern);
            for key in self.by_pattern.remove(&mention.pattern).unwrap_or_default() {
                self.pairs.remove(&key);
            }
            return;
        }
        let key = ordered(subject, mention.entity);
        if linked.contains(&key) {
            return;
        }
        let found = Found { from: subject, to: mention.entity, fact: fact.clone(), at };
        if let Some(old) = self.pairs.get_mut(&key) {
            if at > old.at {
                *old = found; // the newest fact is the example
            }
        } else if self.pairs.len() >= MAX_PAIRS {
            self.capped = true;
        } else {
            self.pairs.insert(key, found);
            self.by_pattern.entry(mention.pattern).or_default().push(key);
        }
    }

    pub fn finish(self, examples: usize) -> MissingLinks {
        let mut found: Vec<Found> = self.pairs.into_values().collect();
        found.sort_by_key(|f| (f.from, f.to));
        MissingLinks { total: found.len() as i64, capped: self.capped, skipped_names: self.skipped.len() as i64, found: found.into_iter().take(examples).collect() }
    }
}

// ---- likely duplicates -------------------------------------------------------------------------

/// The distinct words of a name key: 3 or more letters or digits, in any order.
pub fn words(name_key: &str) -> Vec<String> {
    let mut w: Vec<String> =
        name_key.split(|c: char| !c.is_alphanumeric()).filter(|w| w.chars().count() >= MIN_WORD_CHARS).map(str::to_string).collect();
    w.sort();
    w.dedup();
    w
}

/// Whether two names read as the same thing by words: the same words in another order, or one's words a
/// strict subset of the other's with at least two in common. (One shared word is not enough: "John Smith"
/// and "John Doe".)
pub fn same_by_words(a: &[String], b: &[String]) -> bool {
    if a.is_empty() || b.is_empty() {
        return false;
    }
    let shared = a.iter().filter(|w| b.binary_search(w).is_ok()).count();
    if a == b {
        return true;
    }
    shared >= 2 && (shared == a.len() || shared == b.len())
}

/// What the duplicate check found, as the job stores it.
#[derive(Debug, Default)]
pub struct Duplicates {
    pub total: i64,
    pub capped: bool,
    /// `(left, right)`: left has the smaller id. In catalogue order of the left entity, then the right.
    pub pairs: Vec<(usize, usize)>,
}

/// Likely duplicates among entities of the same kind. One pass builds, per kind, a map from each word of a
/// name to the entities that have it (ignoring a word more than [`MAX_WORD_SHARERS`] entities share) and a
/// map from each alias to its entities; then two entities are paired when one's name is an alias of the
/// other, or they share a word and read as the same by [`same_by_words`].
pub fn likely_duplicates(dir: &Directory, examples: usize) -> Duplicates {
    let mut pairs: HashSet<(usize, usize)> = HashSet::new();
    let mut capped = false;
    let mut add = |a: usize, b: usize| {
        if a == b {
            return;
        }
        if pairs.len() >= MAX_PAIRS && !pairs.contains(&ordered(a, b)) {
            capped = true;
            return;
        }
        pairs.insert(ordered(a, b));
    };
    let mut kinds: HashMap<&str, Vec<usize>> = HashMap::new();
    for (rank, e) in dir.entries.iter().enumerate() {
        kinds.entry(e.kind.as_str()).or_default().push(rank);
    }
    let mut kinds: Vec<(&str, Vec<usize>)> = kinds.into_iter().collect();
    kinds.sort();
    for (_, members) in kinds {
        let mut by_alias: HashMap<&str, Vec<usize>> = HashMap::new();
        let mut by_word: HashMap<String, Vec<usize>> = HashMap::new();
        let mut word_sets: HashMap<usize, Vec<String>> = HashMap::new();
        for &rank in &members {
            let e = &dir.entries[rank];
            for a in &e.aliases {
                by_alias.entry(a.as_str()).or_default().push(rank);
            }
            let w = words(&e.name_key);
            for word in &w {
                by_word.entry(word.clone()).or_default().push(rank);
            }
            word_sets.insert(rank, w);
        }
        // (a) one's name is an alias of the other
        for &rank in &members {
            for &other in by_alias.get(dir.entries[rank].name_key.as_str()).into_iter().flatten() {
                add(rank, other);
            }
        }
        // (b) and (c): entities that share a word
        let mut shared: Vec<(&String, &Vec<usize>)> = by_word.iter().filter(|(_, h)| h.len() > 1 && h.len() <= MAX_WORD_SHARERS).collect();
        shared.sort();
        for (_, holders) in shared {
            for (i, &a) in holders.iter().enumerate() {
                for &b in &holders[i + 1..] {
                    if same_by_words(&word_sets[&a], &word_sets[&b]) {
                        add(a, b);
                    }
                }
            }
        }
    }
    let mut pairs: Vec<(usize, usize)> = pairs
        .into_iter()
        .map(|(a, b)| if dir.entries[a].id.to_string() <= dir.entries[b].id.to_string() { (a, b) } else { (b, a) })
        .collect();
    pairs.sort();
    Duplicates { total: pairs.len() as i64, capped, pairs: pairs.into_iter().take(examples).collect() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(entities: &[(&str, &str, &[&str])]) -> Directory {
        let mut d = Directory::default();
        for (i, (kind, name, aliases)) in entities.iter().enumerate() {
            let aliases: Vec<String> = aliases.iter().map(|a| a.to_string()).collect();
            d.push(Entry::new(RecordId::new(*kind, format!("e{i:03}")), kind, name, &aliases));
        }
        d
    }
    fn fact(n: usize) -> RecordId {
        RecordId::new("memory", format!("m{n}"))
    }
    fn names(d: &Directory, m: &Matcher, text: &str) -> Vec<String> {
        m.mentions(text).iter().map(|x| d.entry(x.entity).name_key.clone()).collect()
    }

    #[test]
    fn a_match_must_be_a_whole_word() {
        let d = dir(&[("person", "Mark", &[])]);
        let m = Matcher::build(&d);
        assert_eq!(names(&d, &m, "Alice works with Mark."), ["mark"]);
        assert_eq!(names(&d, &m, "(mark) and Mark's"), ["mark", "mark"]);
        assert!(names(&d, &m, "Alice joined Marketing").is_empty(), "inside a longer word");
        assert!(names(&d, &m, "Alice joined Denmark").is_empty(), "ending a longer word");
        assert!(names(&d, &m, "Mark2 and 2Mark").is_empty(), "digits are word characters");
        assert!(bounded("a mark b", 2, 6));
        assert!(!bounded("amark b", 1, 5));
    }

    #[test]
    fn short_and_shared_names_are_never_matched() {
        let d = dir(&[("person", "Ann", &[]), ("person", "Bob Roberts", &["Bobby"]), ("organisation", "Roberts Pty", &["Bobby"]), ("person", "Ruth", &["Ru"])]);
        let m = Matcher::build(&d);
        assert!(names(&d, &m, "Ann met Ru").is_empty(), "three and two characters");
        assert!(names(&d, &m, "Bobby came").is_empty(), "an alias two entities hold");
        assert_eq!(names(&d, &m, "Ruth and Bob Roberts"), ["ruth", "bob roberts"]);
    }

    #[test]
    fn the_longest_name_wins_and_case_does_not_matter() {
        let d = dir(&[("organisation", "Acme", &[]), ("organisation", "Acme Pty", &[])]);
        let m = Matcher::build(&d);
        assert_eq!(names(&d, &m, "Alice works with ACME PTY today"), ["acme pty"]);
        assert_eq!(names(&d, &m, "acme is big"), ["acme"]);
    }

    #[test]
    fn an_alias_names_its_entity() {
        let d = dir(&[("person", "Robert", &["Bobby T"])]);
        let m = Matcher::build(&d);
        assert_eq!(names(&d, &m, "Met bobby t at lunch"), ["robert"]);
    }

    #[test]
    fn a_pair_is_reported_once_with_its_newest_fact_unless_linked() {
        let d = dir(&[("person", "Alice", &[]), ("organisation", "Acme Pty", &[])]);
        let m = Matcher::build(&d);
        let mention = m.mentions("works with Acme Pty")[0];
        let day = |n: i64| Some("2026-12-01T00:00:00Z".parse::<DateTime<Utc>>().unwrap() + chrono::TimeDelta::days(n));
        let mut scan = MissingLinkScan::default();
        let none = HashSet::new();
        scan.add(0, &fact(1), day(1), mention, &none);
        scan.add(0, &fact(3), day(3), mention, &none);
        scan.add(0, &fact(2), day(2), mention, &none);
        let r = scan.finish(200);
        assert_eq!((r.total, r.capped, r.skipped_names), (1, false, 0));
        assert_eq!(r.found[0].fact, fact(3), "the newest fact");
        assert_eq!((r.found[0].from, r.found[0].to), (0, 1));
        // linked in either direction: nothing
        let mut scan = MissingLinkScan::default();
        scan.add(0, &fact(1), day(1), mention, &HashSet::from([(0, 1)]));
        assert_eq!(scan.finish(200).total, 0);
    }

    #[test]
    fn a_fact_naming_its_own_subject_is_not_a_finding() {
        let d = dir(&[("person", "Alice Smith", &[])]);
        let m = Matcher::build(&d);
        let mut scan = MissingLinkScan::default();
        scan.add(0, &fact(1), None, m.mentions("Alice Smith likes tea")[0], &HashSet::new());
        assert_eq!(scan.finish(200).total, 0);
    }

    #[test]
    fn a_name_in_the_facts_of_more_than_fifty_subjects_is_a_common_word() {
        let mut entities: Vec<(&str, String, Vec<&str>)> = vec![("organisation", "Acme".to_string(), vec![])];
        for i in 0..60 {
            entities.push(("person", format!("Person {i:02}"), vec![]));
        }
        let mut d = Directory::default();
        for (i, (kind, name, _)) in entities.iter().enumerate() {
            d.push(Entry::new(RecordId::new(*kind, format!("e{i:03}")), kind, name, &[]));
        }
        let m = Matcher::build(&d);
        let mention = m.mentions("works at Acme")[0];
        for subjects in [50usize, 51] {
            let mut scan = MissingLinkScan::default();
            for s in 1..=subjects {
                scan.add(s, &fact(s), None, mention, &HashSet::new());
            }
            let r = scan.finish(200);
            if subjects == 50 {
                assert_eq!((r.total, r.skipped_names), (50, 0), "fifty subjects is still a reference");
            } else {
                assert_eq!((r.total, r.skipped_names), (0, 1), "fifty-one is a common word, and takes back what it found");
            }
        }
    }

    #[test]
    fn a_check_stops_adding_at_the_pair_cap() {
        let mut d = Directory::default();
        for i in 0..(MAX_PAIRS + 3) {
            d.push(Entry::new(RecordId::new("person", format!("p{i}")), "person", &format!("name{i:05}"), &[]));
        }
        let mut scan = MissingLinkScan::default();
        for i in 0..(MAX_PAIRS + 2) {
            // each subject i names entity i + 1 (a distinct pattern each time, so no name is "common")
            scan.add(i, &fact(i), None, Mention { pattern: i, entity: i + 1 }, &HashSet::new());
        }
        let r = scan.finish(200);
        assert_eq!((r.total as usize, r.capped, r.found.len()), (MAX_PAIRS, true, 200));
    }

    fn pairs(d: &Directory) -> Vec<(String, String)> {
        likely_duplicates(d, 200).pairs.iter().map(|(a, b)| (d.entry(*a).name_key.clone(), d.entry(*b).name_key.clone())).collect()
    }

    #[test]
    fn a_name_that_is_another_entitys_alias_is_a_duplicate() {
        let d = dir(&[("person", "Robert", &["Bob"]), ("person", "Bob", &[])]);
        assert_eq!(pairs(&d), [("robert".to_string(), "bob".to_string())]);
    }

    #[test]
    fn the_same_words_in_another_order_are_a_duplicate() {
        let d = dir(&[("person", "Smith John", &[]), ("person", "John Smith", &[])]);
        assert_eq!(pairs(&d).len(), 1);
    }

    #[test]
    fn a_strict_subset_of_two_or_more_shared_words_is_a_duplicate() {
        let d = dir(&[("organisation", "Acme Pty Ltd", &[]), ("organisation", "Acme Pty", &[])]);
        assert_eq!(pairs(&d).len(), 1);
        let one = dir(&[("person", "John Smith", &[]), ("person", "John", &[])]);
        assert!(pairs(&one).is_empty(), "one shared word is not enough");
    }

    #[test]
    fn one_shared_word_alone_is_not_a_duplicate() {
        let d = dir(&[("person", "John Smith", &[]), ("person", "John Doe", &[])]);
        assert!(pairs(&d).is_empty());
    }

    #[test]
    fn only_entities_of_the_same_kind_are_compared() {
        let d = dir(&[("person", "Acme Pty", &[]), ("organisation", "Acme Pty Ltd", &[]), ("db", "Acme Pty", &[]), ("db", "Acme Pty Ltd", &[])]);
        let p = likely_duplicates(&d, 200).pairs;
        assert_eq!(p.len(), 1, "only the two `db` entities");
        assert_eq!((d.entry(p[0].0).kind.as_str(), d.entry(p[0].1).kind.as_str()), ("db", "db"));
    }

    #[test]
    fn a_word_shared_by_eleven_entities_pairs_none_of_them() {
        let names: Vec<String> = (0..11).map(|i| format!("Alpha Team{i}")).collect();
        let eleven: Vec<(&str, &str, &[&str])> = names.iter().map(|n| ("person", n.as_str(), &[][..])).collect();
        assert!(pairs(&dir(&eleven)).is_empty(), "alpha is shared by 11, and the rest is different");
        // the same words in another order are still found through the word that few entities share
        let mut ten: Vec<(&str, &str, &[&str])> = names.iter().take(10).map(|n| ("person", n.as_str(), &[][..])).collect();
        ten.push(("person", "Team0 Alpha", &[]));
        assert_eq!(pairs(&dir(&ten)).len(), 1, "alpha is shared by 11; team0 by 2");
    }

    #[test]
    fn a_pair_has_the_smaller_id_first_and_appears_once() {
        let d = dir(&[("person", "Acme Pty", &["Acme Pty Ltd"]), ("person", "Acme Pty Ltd", &[])]);
        let r = likely_duplicates(&d, 200);
        assert_eq!((r.total, r.pairs.len()), (1, 1), "found by the alias rule and the word rule, listed once");
        assert!(d.entry(r.pairs[0].0).id.to_string() < d.entry(r.pairs[0].1).id.to_string());
    }

    #[test]
    fn words_are_three_letters_or_more_in_any_case_and_order() {
        assert_eq!(words("o'neil, mary-ann ab"), ["ann", "mary", "neil"]);
        assert!(!same_by_words(&words("b a c"), &words("c b a")), "one letter words do not count");
        assert!(same_by_words(&words("abc def"), &words("def abc")));
    }
}
