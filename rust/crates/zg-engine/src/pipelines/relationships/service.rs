//! Open the indexed workspace and read a consistent relationship snapshot off the async workers.

use std::path::Path;

use crate::{
    EngineError, EngineResult,
    api::relationships::{Direction, RelationshipOptions, RelationshipResult},
    domain::IndexDescriptor,
    pipelines::{
        indexing::service::WorkspaceIndexService,
        read_access::{ReadSource, acquire_read_source},
    },
    storage::{
        IndexStore,
        read_session::{ReadSessionCache, ReadSessionLease},
    },
    utils::{directory_exists, resolve_directory},
    workspace::{find_nearest_workspace, lock::LockWait, manifest::read_workspace_manifest},
};

use super::pipeline::{normalize, query_symbols};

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
        move |storage| query_symbols(storage, &name, scope.as_deref(), &request, direction),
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
        move |storage| match (file.as_ref(), options.line, symbol.as_deref()) {
            (Some(path), Some(line), hint) => super::definition::at_line(storage, path, line, hint),
            (path, None, Some(name)) => super::definition::by_symbol(storage, name, path),
            _ => Err(EngineError::invalid_argument(
                "provide symbol or both file and line",
            )),
        },
    )
    .await
}

async fn with_graph<T: Send + 'static>(
    indexing: &WorkspaceIndexService,
    root: Option<&Path>,
    read_sessions: Option<&ReadSessionCache>,
    wait: LockWait<'_>,
    query: impl Fn(&IndexStore) -> EngineResult<T> + Send + 'static,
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
            query(storage).map_err(|error| workspace_error(error, &source_root))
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
