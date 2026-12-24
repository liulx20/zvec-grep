//! Open the indexed workspace and read a consistent relationship snapshot off the async workers.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use crate::{
    EngineError, EngineResult,
    api::relationships::{Direction, RelationshipOptions, RelationshipResult, SymbolDefinition},
    domain::{EntityId, FileRecord, IndexDescriptor, Range, SourcePath},
    pipelines::{
        indexing::service::WorkspaceIndexService,
        read_access::{ReadSource, acquire_read_source},
    },
    storage::{
        IndexStore, ReadView,
        read_session::{ReadSessionCache, ReadSessionLease},
        types::StoredEntity,
    },
    utils::{directory_exists, resolve_directory},
    workspace::{find_nearest_workspace, lock::LockWait, manifest::read_workspace_manifest},
};

use super::pipeline::{describe, normalize, query_symbols};

pub(crate) async fn query(
    indexing: &WorkspaceIndexService,
    options: &RelationshipOptions,
    read_sessions: Option<&ReadSessionCache>,
    direction: Direction,
) -> EngineResult<RelationshipResult> {
    let (name, scope) = normalize(options)?;
    let request = options.clone();
    with_graph(
        indexing,
        options.root.as_deref(),
        read_sessions,
        LockWait::new(options.signal.as_ref(), options.lock_timeout_ms)?,
        move |storage, _| query_symbols(storage, &name, scope.as_deref(), &request, direction),
    )
    .await
}

pub(crate) async fn definition(
    indexing: &WorkspaceIndexService,
    options: crate::api::definition::DefinitionOptions,
    read_sessions: Option<&ReadSessionCache>,
) -> EngineResult<Vec<crate::api::definition::CallDefinition>> {
    options.validate()?;
    let file = options
        .file
        .map(crate::domain::SourcePath::new)
        .transpose()?;
    let symbol = options.symbol.as_deref().map(str::trim).map(str::to_owned);
    with_graph(
        indexing,
        Some(&options.root),
        read_sessions,
        LockWait::new(options.signal.as_ref(), None)?,
        move |storage, _| match (file.as_ref(), options.line, symbol.as_deref()) {
            (Some(path), Some(line), hint) => super::definition::at_line(storage, path, line, hint),
            (path, None, Some(name)) => super::definition::by_symbol(storage, name, path),
            _ => Err(EngineError::invalid_argument(
                "provide symbol or both file and line",
            )),
        },
    )
    .await
}

/// A changed file, its raw SHA-256 hex digest and one-based candidate call lines.
/// Include targets with no candidate calls so their snapshots can be checked too.
#[derive(Debug)]
pub(crate) struct ReviewFile {
    pub(crate) path: PathBuf,
    pub(crate) content_hash: String,
    pub(crate) lines: Vec<u32>,
}

#[derive(Debug)]
pub(crate) struct ReviewCall {
    pub(crate) path: PathBuf,
    pub(crate) line: u32,
    /// One-based byte column, matching call-site definition lookup.
    pub(crate) column: Option<usize>,
    pub(crate) reference: Option<String>,
    pub(crate) target: SymbolDefinition,
}

#[derive(Debug)]
pub(crate) struct ReviewGraph {
    pub(crate) calls: Vec<ReviewCall>,
    pub(crate) omitted: Vec<PathBuf>,
}

/// Read only resolved calls between the supplied revisions of changed files.
/// A missing edge is not evidence that a name-based candidate is safe to ignore.
pub(crate) async fn review_graph(
    indexing: &WorkspaceIndexService,
    root: &Path,
    files: Vec<ReviewFile>,
    read_sessions: Option<&ReadSessionCache>,
) -> EngineResult<ReviewGraph> {
    let expected_root = resolve_directory(Some(root))?;
    with_graph(
        indexing,
        Some(root),
        read_sessions,
        LockWait::new(None, None)?,
        move |storage, workspace| {
            if workspace != expected_root {
                return Err(EngineError::invalid_argument(
                    "review paths must be relative to the indexed workspace root",
                ));
            }
            read_review_graph(storage, &files)
        },
    )
    .await
}

fn read_review_graph(storage: &IndexStore, files: &[ReviewFile]) -> EngineResult<ReviewGraph> {
    let mut inputs = BTreeMap::new();
    for file in files {
        let path = SourcePath::new(file.path.clone())?;
        if file.lines.contains(&0) || inputs.insert(path, file).is_some() {
            return Err(EngineError::invalid_argument(
                "review paths must be unique and call lines must be positive",
            ));
        }
    }
    let mut calls = Vec::new();
    let mut omitted = BTreeSet::new();
    for (path, file) in &inputs {
        let mut lines = file.lines.clone();
        lines.sort_unstable();
        lines.dedup();
        // Always validate the file, even when it is only a potential target.
        // Limit lock duration and recheck both endpoints in every read snapshot.
        let mut remaining = lines.as_slice();
        loop {
            let (batch, rest) = remaining.split_at(remaining.len().min(128));
            storage.read_snapshot(|view| {
                read_review_batch(view, path, batch, &inputs, &mut calls, &mut omitted)
            })?;
            if rest.is_empty() || omitted.contains(&file.path) {
                break;
            }
            remaining = rest;
        }
    }
    // A writer can invalidate an input between batches. Discard earlier edges too.
    calls.retain(|c| !omitted.contains(&c.path) && !omitted.contains(&c.target.file_path));
    Ok(ReviewGraph {
        calls,
        omitted: omitted.into_iter().collect(),
    })
}

fn read_review_batch(
    view: &ReadView<'_>,
    path: &SourcePath,
    lines: &[u32],
    inputs: &BTreeMap<SourcePath, &ReviewFile>,
    calls: &mut Vec<ReviewCall>,
    omitted: &mut BTreeSet<PathBuf>,
) -> EngineResult<()> {
    view.ensure_graph()?;
    let matches = |record: &FileRecord, file: &ReviewFile| {
        record.index_status().is_indexed()
            && record.relative_path().as_path() == file.path
            && record.snapshot().content_hash.as_ref() == Some(&file.content_hash)
    };
    let Some(id) = view.file_at_path(path)? else {
        omitted.insert(path.to_path_buf());
        return Ok(());
    };
    if !view
        .fetch_files(&[id])?
        .get(&id)
        .is_some_and(|r| matches(r, inputs[path]))
    {
        omitted.insert(path.to_path_buf());
        return Ok(());
    }
    let mut sites = Vec::new();
    let mut targets = BTreeSet::new();
    for &line in lines {
        for call in view.calls_at_line(id, line)? {
            if let Some(target) = call.target {
                let target = EntityId::from_string(target);
                targets.insert(target.clone());
                sites.push((line, call.column, call.reference, target));
            }
        }
    }
    if targets.is_empty() {
        return Ok(());
    }
    // Resolve ownership through the index, never from an entity ID prefix. Load
    // bodies only for eligible endpoints, not dependencies outside the review.
    let mut owners = view.visible_endpoint_files(&targets.into_iter().collect::<Vec<_>>())?;
    owners.retain(|_, record| {
        let Some(file) = inputs.get(record.relative_path()) else {
            return false;
        };
        if !matches(record, file) {
            omitted.insert(file.path.clone());
            return false;
        }
        record.id() != id
    });
    let mut definitions = BTreeMap::new();
    for (key, entity) in view.fetch_entities(&owners.keys().cloned().collect::<Vec<_>>())? {
        let Some(file) = owners.remove(&key) else {
            continue;
        };
        let stored = StoredEntity { entity, file };
        let Some(mut definition) = describe(&stored) else {
            continue;
        };
        if let Range::Text(range) = stored.entity.source_range()
            && range.end_byte_column() == 0
            && definition.end_line > definition.start_line
        {
            definition.end_line -= 1;
        }
        definitions.insert(key, definition);
    }
    for (line, column, reference, key) in sites {
        if let Some(target) = definitions.get(&key) {
            calls.push(ReviewCall {
                path: path.to_path_buf(),
                line,
                column: column.map(|c| c + 1),
                reference,
                target: target.clone(),
            });
        }
    }
    Ok(())
}

async fn with_graph<T: Send + 'static>(
    indexing: &WorkspaceIndexService,
    root: Option<&Path>,
    read_sessions: Option<&ReadSessionCache>,
    wait: LockWait<'_>,
    query: impl Fn(&IndexStore, &Path) -> EngineResult<T> + Send + 'static,
) -> EngineResult<T> {
    wait.check_cancelled()?;
    let requested = resolve_directory(root)?;
    let (source_root, layout) = find_nearest_workspace(&requested)?.ok_or_else(missing_index)?;
    let workspace = read_workspace_manifest(&source_root, &layout)?.ok_or_else(missing_index)?;
    if !workspace.index_enabled() {
        return Err(missing_index());
    }
    // Reject disabled workspaces before waiting for a reader or borrowing a writer.
    // Storage still uses the current configuration after admission, since a rebuild may intervene.
    if !workspace
        .index()
        .descriptor()
        .is_some_and(IndexDescriptor::graph_indexing)
    {
        return Err(workspace_error(
            EngineError::unsupported("graph support is disabled")
                .with_help("Rebuild the index with `zg --index --rebuild --graph`."),
            &source_root,
        ));
    }
    let source = acquire_read_source(
        &source_root,
        &layout,
        &wait,
        "relationships",
        Some(&indexing.writers),
        |_| Ok(Some(())),
    )
    .await?;
    let read_sessions = read_sessions.cloned();
    // The blocking task owns admission and storage leases. Aborting the async
    // caller must not release them while native reads are still running.
    let result = tokio::task::spawn_blocking(move || {
        let run = |storage: &IndexStore| {
            query(storage, &source_root).map_err(|error| workspace_error(error, &source_root))
        };
        let _lock = match source {
            ReadSource::Writer { lease, .. } => return run(&lease.session.storage),
            ReadSource::Read(lock) => lock,
        };
        let workspace =
            read_workspace_manifest(&source_root, &layout)?.ok_or_else(missing_index)?;
        if !workspace.index_enabled() || !directory_exists(workspace.layout().index_dir())? {
            return Err(missing_index());
        }
        let graph_enabled = workspace
            .index()
            .descriptor()
            .is_some_and(IndexDescriptor::graph_indexing);
        let storage = match read_sessions {
            Some(cache) => cache.acquire(
                &layout,
                workspace.layout().index_dir(),
                workspace
                    .storage_generation()
                    .expect("published index generation"),
                graph_enabled,
            )?,
            None => ReadSessionLease::open(workspace.layout().index_dir(), graph_enabled)?,
        };
        let result = run(storage.storage());
        let close = storage.close();
        let result = result?;
        close?;
        Ok(result)
    })
    .await
    .map_err(|error| {
        EngineError::internal(format!("relationship query worker failed: {error}"))
    })??;
    wait.check_cancelled()?;
    Ok(result)
}

fn workspace_error(error: EngineError, root: &Path) -> EngineError {
    let help = error
        .help()
        .map(|help| format!("{help} Run this command in workspace '{}'.", root.display()));
    let error = if let Some(help) = help {
        error.with_help(help)
    } else {
        error
    };
    error.with_workspace_root(root)
}

fn missing_index() -> EngineError {
    EngineError::not_found("workspace index is unavailable; run `zg --index` first")
}
