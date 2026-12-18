//! Resolve exact names or a selected call site in one graph/entity snapshot.
use super::pipeline::{describe, get_entities, load_symbols, select_symbols, split_symbol};
use crate::{
    EngineError, EngineResult,
    api::definition::{CallDefinition, DefinitionPreview},
    api::relationships::MAX_SYMBOL_MATCHES,
    domain::{Content, EntityId, EntityMetadata, SourcePath},
    storage::{
        IndexStore,
        types::{StorageSearchFilter, StoredEntity},
    },
};

const PREVIEW_LINES: usize = 30;

/// Resolve canonical names directly, without visiting call edges. Filter by exact
/// indexed file ID before limiting results, including for paths containing glob characters.
pub(super) fn by_symbol(
    store: &IndexStore,
    symbol: &str,
    file: Option<&SourcePath>,
) -> EngineResult<Vec<CallDefinition>> {
    store.read_snapshot(|view| {
        view.ensure_graph()?;
        let filter = if let Some(path) = file {
            let id = view.file_at_path(path)?.ok_or_else(|| {
                EngineError::not_found(format!("file is not in this index: {}", path.display()))
            })?;
            Some(StorageSearchFilter { file_ids: Some(vec![id]), ..Default::default() })
        } else {
            None
        };
        let select = |key: &str| {
            let (name, scope) = split_symbol(key);
            select_symbols(view, &name, scope.as_deref(), filter.as_ref(), MAX_SYMBOL_MATCHES + 1)
        };
        let mut ids = select(symbol)?;
        // A literal dotted name takes precedence over a qualified name.
        if ids.is_empty() && symbol.rsplit_once('.').is_some_and(|(s,n)| !s.is_empty() && !n.is_empty()) {
            ids = select(&symbol.replace('.', "::"))?;
        }
        let entries = load_symbols(view, ids)?;
        let mut matched: Vec<_> = entries.iter().filter_map(|entry| {
            let location = describe(entry)?;
            let declaration = matches!(entry.entity.metadata(), Some(EntityMetadata::Code(m)) if m.is_declaration);
            Some((entry, location, declaration))
        }).collect();
        // Prefer a body to its prototype, but keep unrelated scopes and overloads.
        if matched.len() <= MAX_SYMBOL_MATCHES {
            let bodies: std::collections::HashSet<_> = matched.iter()
                .filter(|(_, _, declaration)| !declaration)
                .map(|(_, loc, _)| loc.name.clone()).collect();
            matched.retain(|(_, loc, declaration)| !declaration || !bodies.contains(&loc.name));
        }
        matched.sort_by(|(_,a,_), (_,b,_)| (&a.file_path,a.start_line,&a.name).cmp(&(&b.file_path,b.start_line,&b.name)));
        Ok(matched.into_iter().map(|(entry, location, _)| CallDefinition {
            reference: None, column: None, target: Some(preview(entry, location)),
        }).collect())
    })
}

pub(super) fn at_line(
    store: &IndexStore,
    file: &SourcePath,
    line: u32,
    symbol: Option<&str>,
) -> EngineResult<Vec<CallDefinition>> {
    store.read_snapshot(|view| {
        view.ensure_graph()?;
        let id = view.file_at_path(file)?.ok_or_else(|| {
            EngineError::not_found(format!("file is not in this index: {}", file.display()))
        })?;
        let calls = view.calls_at_line(id, line)?;
        let targets: Vec<_> = calls
            .iter()
            .filter_map(|call| call.target.clone().map(EntityId::from_string))
            .collect();
        let entities = get_entities(view, &targets)?;
        let mut results = Vec::new();
        for call in calls {
            let stored = call
                .target
                .map(EntityId::from_string)
                .and_then(|id| entities.get(&id));
            let location = stored.and_then(describe);
            if let Some(wanted) = symbol {
                let matches = call
                    .reference
                    .as_deref()
                    .into_iter()
                    .chain(location.as_ref().map(|d| d.name.as_str()))
                    .any(|name| name == wanted || name.rsplit([':', '.']).next() == Some(wanted));
                if !matches {
                    continue;
                }
            }
            let target = stored
                .zip(location)
                .map(|(stored, location)| preview(stored, location));
            results.push(CallDefinition {
                reference: call.reference,
                column: call.column.map(|c| c + 1),
                target,
            });
        }
        Ok(results)
    })
}

fn preview(
    stored: &StoredEntity,
    mut location: crate::api::relationships::SymbolDefinition,
) -> DefinitionPreview {
    // Indexed entity text is the definition's byte range from this revision.
    // Reading the live file could mix an old edge with a newer function body.
    let text = match stored.entity.content() {
        Content::Code(text) | Content::Text(text) => text.as_str(),
        Content::Image(_) => "",
    };
    let mut lines = text.lines();
    let source: Vec<_> = lines
        .by_ref()
        .take(PREVIEW_LINES)
        .map(str::to_owned)
        .collect();
    // The stored range is half-open; an end at column zero belongs to the next line.
    if let crate::domain::Range::Text(range) = stored.entity.source_range()
        && range.end_byte_column() == 0
        && location.end_line > location.start_line
    {
        location.end_line -= 1;
    }
    let remaining_from = lines.next().map(|_| location.start_line + source.len());
    DefinitionPreview {
        location,
        source,
        remaining_from,
    }
}
