//! A space as a folder of markdown files, in a zip (issue #273).
//!
//! `GET /api/vaults/{vault_id}/export.zip` (`routers/vaults.rs`) runs [`build`]:
//!
//! 1. **Manifest.** One keyset walk over the space's catalogue ([`pages::catalogue_scan`], the walk the
//!    MCP index uses) records every entity's id, name, kind and archive path. Links resolve against it.
//! 2. **Contents.** `README.md`, `index.md` (every manifest entity, written a chunk at a time), then
//!    `entities/{table}/{key}.md` for each, rendered by [`pages::render_entity_md_with`] with each
//!    relation link rewritten to a relative path from the manifest.
//! 3. **Loading.** [`service::load_entity_pages`] loads [`PAGE`] entities per call from batched queries
//!    (never `get_entity`); the page is dropped before the next is loaded.
//! 4. **Writing.** A blocking task owns the `ZipWriter` and the temporary file and is fed by a bounded
//!    channel, with `Stored` compression. A write failure (a full disk) ends the build with
//!    `export.storage_full` (507) and the temporary file is deleted. The finished file is streamed in
//!    fixed-size chunks by [`stream`], which deletes it when the response ends or is dropped.
//!
//! What it holds at once: the manifest and the zip's own directory (both grow with the entity count)
//! and one page of rows. A page is consistent; the archive is not a snapshot of the whole space.

use std::collections::{HashMap, HashSet};
use std::io::{Seek, Write};

use axum::body::Body;
use surrealdb::types::RecordId;
use tokio::io::AsyncReadExt;
use tokio::sync::mpsc;

use crate::entities::pages::{self, After, CatalogueEntry};
use crate::entities::service::{self, RelatedEntity, PAGE_LOAD_IDS};
use crate::error::{AppError, AppResult, ErrorCode};
use crate::pool::OrgDb;
use crate::rid::RecordIdExt;

/// Entities loaded, rendered and dropped at a time.
pub const PAGE: usize = PAGE_LOAD_IDS;
/// Entries of the index written per chunk.
const INDEX_CHUNK: usize = 500;
/// Bytes of the finished archive sent per chunk.
pub const STREAM_CHUNK: usize = 64 * 1024;
/// What an entity that is in the manifest but gone by the time its page is loaded says.
pub const CHANGED_PAGE: &str = "This entry changed while the export was being made.\n";

/// What a run did, for the audit event and the tests.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Stats {
    /// Entities in the manifest.
    pub entities: usize,
    /// Entities found without a page: a key that is not safe in a file name.
    pub left_out: usize,
    /// Entities in the manifest that had gone when their page was loaded.
    pub changed: usize,
    /// Page loads made.
    pub loads: usize,
    /// The most entities any one load was asked for.
    pub max_ids_per_load: usize,
    /// Bytes written to the archive's entries (before the zip's own directory).
    pub bytes: u64,
    /// Milliseconds spent making the manifest, and in page loads (the rest is rendering and writing).
    pub manifest_ms: u128,
    pub load_ms: u128,
}

/// A step in the build a test can act on.
#[derive(Default)]
pub struct Hooks {
    /// Runs once, after the manifest is made and before any page is loaded.
    pub after_manifest: Option<Box<dyn FnOnce() -> futures::future::BoxFuture<'static, ()> + Send>>,
}

#[derive(Debug)]
struct Entry {
    entry: CatalogueEntry,
    /// `entities/{table}/{key}.md`.
    path: String,
}

/// A part of the archive sent to the writing task: start an entry, or add bytes to the current one.
enum Part {
    Begin(String),
    Bytes(Vec<u8>),
}

/// The archive's name for `vault`: `cupel-space-{vault_key}.zip`, never the space's name.
pub fn file_name(vault: &RecordId) -> String {
    let key = crate::rid::key_string(vault.key()).unwrap_or_else(|| vault.to_string());
    let safe: String = key.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' }).collect();
    format!("cupel-space-{safe}.zip")
}

/// The path of `target` as seen from the page `from` (both under `entities/`).
fn relative(target: &str) -> String {
    format!("../{}", target.strip_prefix("entities/").unwrap_or(target))
}

fn readme(space: &str, entities: usize, left_out: usize) -> String {
    let word = if entities == 1 { "entity" } else { "entities" };
    let mut out = format!(
        "# {}\n\nA copy of this space as plain markdown files, made {}.\n\n{entities} {word}: [index.md](index.md) lists them, and each has a page under `entities/`.\n\n## What is not here\n\n\
         - Source records and uploaded documents.\n- Chat.\n- Settings.\n- Facts that were superseded, beyond the {} most recent on a page.\n- Anything told or changed after the export began.\n",
        pages::escape_md(space),
        chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        pages::HISTORY_LIMIT,
    );
    if left_out > 0 {
        let noun = if left_out == 1 { "entity whose id cannot be written as a file name" } else { "entities whose ids cannot be written as file names" };
        out.push_str(&format!("- {left_out} {noun}.\n"));
    }
    out
}

/// Walks the space's catalogue once and records every entity that has a page.
async fn manifest(db: &OrgDb, vault: &RecordId) -> AppResult<(Vec<Entry>, usize)> {
    let mut entries: Vec<Entry> = Vec::new();
    let mut paths: HashSet<String> = HashSet::new();
    let mut left_out = 0;
    let mut after: Option<After> = None;
    loop {
        let scan = pages::catalogue_scan(db, vault, after.as_ref(), PAGE).await?;
        left_out += scan.unrenderable;
        for entry in scan.entries {
            let Some(path) = pages::entry_path(&entry.id) else {
                left_out += 1;
                continue;
            };
            // an entity table and an injective encoding make a clash impossible; never write two entries of one name
            if !paths.insert(path.clone()) {
                left_out += 1;
                continue;
            }
            entries.push(Entry { entry, path });
        }
        if scan.seen < PAGE || scan.next.is_none() {
            break;
        }
        after = scan.next;
    }
    Ok((entries, left_out))
}

fn storage_full(e: impl std::fmt::Display) -> AppError {
    AppError::coded(ErrorCode::ExportStorageFull, "The server could not write the export. Free some disk space on it and try again.").with_source(e.to_string())
}

/// The blocking half: writes the parts it is sent into `sink` as a zip and hands the sink back.
fn write_zip<W: Write + Seek>(sink: W, mut rx: mpsc::Receiver<Part>) -> Result<(W, u64), std::io::Error> {
    let options = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored).unix_permissions(0o644);
    let mut zip = zip::ZipWriter::new(sink);
    let mut bytes = 0u64;
    while let Some(part) = rx.blocking_recv() {
        match part {
            Part::Begin(name) => zip.start_file(name, options).map_err(std::io::Error::other)?,
            Part::Bytes(data) => {
                zip.write_all(&data)?;
                bytes += data.len() as u64;
            }
        }
    }
    let sink = zip.finish().map_err(std::io::Error::other)?;
    Ok((sink, bytes))
}

/// Builds the archive of `vault` (named `space_name`, which only the README carries) into a fresh
/// temporary file, rewound and ready to stream. The caller has checked that the user may export it.
pub async fn build(db: &OrgDb, vault: &RecordId, space_name: &str, hooks: Hooks) -> AppResult<(tempfile::NamedTempFile, Stats)> {
    let file = tempfile::NamedTempFile::new().map_err(storage_full)?;
    let (mut file, stats) = build_to(db, vault, space_name, hooks, file).await?;
    file.rewind().map_err(storage_full)?;
    Ok((file, stats))
}

/// [`build`] into any seekable sink. On an error the sink is dropped (a temporary file is deleted).
pub async fn build_to<W: Write + Seek + Send + 'static>(db: &OrgDb, vault: &RecordId, space_name: &str, hooks: Hooks, sink: W) -> AppResult<(W, Stats)> {
    let (tx, rx) = mpsc::channel::<Part>(16);
    let writer = tokio::task::spawn_blocking(move || write_zip(sink, rx));
    // the producer's outcome, joined with the writer's: a writer that failed is the cause of a closed channel
    let produced = produce(db, vault, space_name, hooks, &tx).await;
    drop(tx);
    let written = writer.await.map_err(|_| AppError::internal("The export writer stopped."))?;
    let (sink, bytes) = written.map_err(storage_full)?;
    let mut stats = produced?;
    stats.bytes = bytes;
    Ok((sink, stats))
}

/// Sends one entry's whole text.
async fn send(tx: &mpsc::Sender<Part>, name: &str, text: String) -> Result<(), ()> {
    tx.send(Part::Begin(name.to_string())).await.map_err(|_| ())?;
    tx.send(Part::Bytes(text.into_bytes())).await.map_err(|_| ())
}

async fn produce(db: &OrgDb, vault: &RecordId, space_name: &str, hooks: Hooks, tx: &mpsc::Sender<Part>) -> AppResult<Stats> {
    // a closed channel means the writer failed; its error is the one reported
    let closed = || AppError::internal("The export writer stopped.");
    let started = std::time::Instant::now();
    let (entries, left_out) = manifest(db, vault).await?;
    let mut stats = Stats { entities: entries.len(), left_out, manifest_ms: started.elapsed().as_millis(), ..Stats::default() };
    if let Some(hook) = hooks.after_manifest {
        hook().await;
    }

    send(tx, "README.md", readme(space_name, entries.len(), left_out)).await.map_err(|_| closed())?;

    // the index: every manifest entity, a chunk at a time
    tx.send(Part::Begin("index.md".into())).await.map_err(|_| closed())?;
    let space = pages::escape_md(space_name);
    let head = format!("# {space}: index\n\nPeople and topics in {space}. Each entry links to its page.\n");
    tx.send(Part::Bytes(head.into_bytes())).await.map_err(|_| closed())?;
    let mut kind = None;
    for chunk in entries.chunks(INDEX_CHUNK) {
        let listed: Vec<CatalogueEntry> = chunk.iter().map(|e| e.entry.clone()).collect();
        let paths: HashMap<String, &str> = chunk.iter().map(|e| (e.entry.id.to_string(), e.path.as_str())).collect();
        let text = pages::index_lines(&listed, &mut kind, &|e| paths.get(&e.id.to_string()).map(|p| (*p).to_string()));
        tx.send(Part::Bytes(text.into_bytes())).await.map_err(|_| closed())?;
    }
    let word = if entries.len() == 1 { "entity" } else { "entities" };
    tx.send(Part::Bytes(format!("\n{} {word} in this space.\n", entries.len()).into_bytes())).await.map_err(|_| closed())?;

    // what a relation may link to, and where
    let by_id: HashMap<String, usize> = entries.iter().enumerate().map(|(i, e)| (e.entry.id.to_string(), i)).collect();
    let known: HashMap<String, RelatedEntity> = entries
        .iter()
        .map(|e| (e.entry.id.to_string(), RelatedEntity { id: e.entry.id.clone(), kind: e.entry.kind.clone(), name: e.entry.name.clone() }))
        .collect();

    for chunk in entries.chunks(PAGE) {
        let ids: Vec<RecordId> = chunk.iter().map(|e| e.entry.id.clone()).collect();
        stats.loads += 1;
        stats.max_ids_per_load = stats.max_ids_per_load.max(ids.len());
        let started = std::time::Instant::now();
        let loaded = service::load_entity_pages(db, vault, &ids, &known).await?;
        stats.load_ms += started.elapsed().as_millis();
        for (entry, (_, page)) in chunk.iter().zip(loaded) {
            let text = match page {
                Some(page) => pages::render_entity_md_with(&page, &|id| by_id.get(&id.to_string()).map(|i| relative(&entries[*i].path))),
                None => {
                    stats.changed += 1;
                    CHANGED_PAGE.to_string()
                }
            };
            send(tx, &entry.path, text).await.map_err(|_| closed())?;
        }
    }
    Ok(stats)
}

/// The response body of a finished archive: the file in [`STREAM_CHUNK`]-byte pieces. The file is
/// held by the stream and deleted when it completes or is dropped (a client that went away).
pub fn stream(file: tempfile::NamedTempFile) -> AppResult<Body> {
    let reader = tokio::fs::File::from_std(file.reopen().map_err(storage_full)?);
    let stream = futures::stream::try_unfold((reader, file), |(mut reader, file)| async move {
        let mut bytes = vec![0u8; STREAM_CHUNK];
        let n = reader.read(&mut bytes).await?;
        if n == 0 {
            return Ok::<_, std::io::Error>(None);
        }
        bytes.truncate(n);
        Ok(Some((bytes, (reader, file))))
    });
    Ok(Body::from_stream(stream))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_name_is_the_key_not_the_name() {
        assert_eq!(file_name(&RecordId::new("vault", "abc123")), "cupel-space-abc123.zip");
        assert_eq!(file_name(&RecordId::new("vault", "a/b c\"d")), "cupel-space-a-b-c-d.zip");
    }

    #[test]
    fn links_are_relative_to_the_entities_folder() {
        assert_eq!(relative("entities/person/p1.md"), "../person/p1.md");
    }

    #[test]
    fn the_readme_says_when_what_and_what_is_left_out() {
        let text = readme("Team *1*", 3, 1);
        assert!(text.starts_with("# Team \\*1\\*\n"), "{text}");
        assert!(text.contains("3 entities") && text.contains("Source records and uploaded documents") && text.contains("1 entity whose id cannot be written"), "{text}");
        assert!(!readme("Team", 1, 0).contains("cannot be written"));
    }
}
