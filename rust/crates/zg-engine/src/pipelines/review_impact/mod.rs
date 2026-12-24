//! Compare source positions, without imposing a client-specific review policy.

mod source;
mod syntax;

#[cfg(test)]
mod tests;

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use self::source::Snapshot;
use super::{
    indexing::service::WorkspaceIndexService,
    relationships::service::{ReviewCall, ReviewFile, ReviewGraph, review_graph},
};
use crate::{
    EngineError, EngineResult,
    api::review_impact::{ImpactRelation, ImpactStatus, ReviewImpactOptions, ReviewImpactResult},
    storage::read_session::ReadSessionCache,
    utils::resolve_directory,
};

pub(crate) async fn check(
    indexing: &WorkspaceIndexService,
    options: ReviewImpactOptions,
    sessions: Option<&ReadSessionCache>,
) -> EngineResult<ReviewImpactResult> {
    let root = resolve_directory(Some(&options.root))?;
    let checkout = root.clone();
    let (snapshot, files) =
        tokio::task::spawn_blocking(move || source::prepare(&checkout, options.request))
            .await
            .map_err(|e| EngineError::internal(format!("review source worker failed: {e}")))??;
    let graph = review_graph(indexing, &root, files, sessions).await?;
    tokio::task::spawn_blocking(move || coverage(&snapshot, &graph))
        .await
        .map_err(|e| EngineError::internal(format!("review coverage worker failed: {e}")))?
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
struct Link<'a> {
    caller: &'a Path,
    callee: &'a Path,
    name: &'a str,
    start: usize,
    end: usize,
}

type Sites<'a> = BTreeMap<Link<'a>, BTreeSet<usize>>;

impl Link<'_> {
    fn changed_definition(self, snapshot: &Snapshot) -> bool {
        snapshot.locations[self.callee]
            .added
            .range(self.start..=self.end)
            .next()
            .is_some()
    }
}

fn describe(snapshot: &Snapshot, sites: Sites<'_>) -> Vec<ImpactRelation> {
    sites
        .into_iter()
        .filter_map(|(key, calls)| {
            let changes = &snapshot.locations[key.caller];
            let changed_calls: Vec<_> = changes.added.intersection(&calls).copied().collect();
            let changed_definition = key.changed_definition(snapshot);
            if !changed_definition && changed_calls.is_empty() {
                return None;
            }
            let seen_definition = snapshot.locations[key.callee].visible.contains(&key.start);
            let missing_definitions = if !changed_calls.is_empty() && !seen_definition {
                vec![key.start]
            } else {
                Vec::new()
            };
            Some(ImpactRelation {
                symbol: key.name.to_owned(),
                caller: key.caller.to_owned(),
                callee: key.callee.to_owned(),
                definition_line: key.start,
                changed_definition,
                changed_calls,
                seen_definition,
                seen_calls: calls.intersection(&changes.visible).copied().collect(),
                missing_calls: if changed_definition {
                    calls.difference(&changes.visible).copied().collect()
                } else {
                    Vec::new()
                },
                missing_definitions,
            })
        })
        .collect()
}

fn short_name(symbol: &str) -> &str {
    symbol.rsplit([':', '.', '>']).next().unwrap_or(symbol)
}

fn confirms(edge: &ReviewCall, call: &syntax::Call, link: Link<'_>, repeated: bool) -> bool {
    let target = &edge.target;
    // The graph may start a declaration at a doc comment or decorator.
    // A line alone cannot disambiguate two calls of the same name.
    target.file_path == link.callee
        && target.start_line <= link.start
        && link.start <= target.end_line
        && short_name(&target.name) == call.name
        && edge
            .reference
            .as_deref()
            .is_none_or(|name| short_name(name) == call.name)
        && (!repeated || edge.column == Some(call.column))
}

fn coverage(snapshot: &Snapshot, graph: &ReviewGraph) -> EngineResult<ReviewImpactResult> {
    let mut resolved = Sites::new();
    let mut edges = BTreeMap::new();
    for edge in &graph.calls {
        let target = &edge.target;
        let key = Link {
            caller: &edge.path,
            callee: &target.file_path,
            name: &target.name,
            start: target.start_line,
            end: target.end_line,
        };
        let line = edge.line as usize;
        resolved.entry(key).or_default().insert(line);
        edges
            .entry((edge.path.as_path(), line))
            .or_insert_with(Vec::new)
            .push(edge);
    }

    let (unique, pending) = name_candidates(snapshot, &edges)?;
    let mut omitted_files = snapshot.omitted.clone();
    omitted_files.extend_from_slice(&graph.omitted);
    omitted_files.sort();
    omitted_files.dedup();
    let relations = describe(snapshot, resolved);
    let unique_name_matches = describe(snapshot, unique);
    let unresolved_name_matches = describe(snapshot, pending);
    let covered =
        |r: &ImpactRelation| r.missing_calls.is_empty() && r.missing_definitions.is_empty();
    let name_evidence = omitted_files.is_empty()
        && !unique_name_matches.is_empty()
        && unique_name_matches.iter().all(covered);
    let graph_evidence =
        omitted_files.is_empty() && !relations.is_empty() && relations.iter().all(covered);
    let status = if !omitted_files.is_empty() {
        ImpactStatus::IncompleteIndex
    } else if relations.is_empty() {
        ImpactStatus::Unknown
    } else if !graph_evidence {
        ImpactStatus::NeedsLookup
    } else if !unresolved_name_matches.iter().all(covered) {
        ImpactStatus::UnverifiedCandidates
    } else {
        ImpactStatus::LocationsSeen
    };
    Ok(ReviewImpactResult {
        status,
        omitted_files,
        relations,
        unresolved_name_matches,
        unique_name_matches,
        name_evidence,
        graph_evidence,
    })
}

fn name_candidates<'a>(
    snapshot: &'a Snapshot,
    edges: &BTreeMap<(&Path, usize), Vec<&ReviewCall>>,
) -> EngineResult<(Sites<'a>, Sites<'a>)> {
    let mut defs = BTreeMap::new();
    for (path, tree) in &snapshot.syntax {
        for decl in &tree.definitions {
            defs.entry(&decl.name)
                .or_insert_with(Vec::new)
                .push((path, decl));
        }
    }
    let mut unique = Sites::new();
    let mut pending = Sites::new();
    let mut pairs = 0;
    for (caller, tree) in &snapshot.syntax {
        let mut occurrences = BTreeMap::new();
        for call in &tree.calls {
            *occurrences.entry((call.line, &call.name)).or_insert(0) += 1;
        }
        for call in &tree.calls {
            let Some(targets) = defs.get(&call.name) else {
                continue;
            };
            let repeated = occurrences[&(call.line, &call.name)] > 1;
            for &(callee, decl) in targets {
                if caller == callee {
                    continue;
                }
                pairs += 1;
                if pairs > 100_000 {
                    return Err(EngineError::invalid_argument(
                        "too many name candidates, narrow the review scope",
                    ));
                }
                let key = Link {
                    caller,
                    callee,
                    name: &decl.name,
                    start: decl.start,
                    end: decl.end,
                };
                if !snapshot.locations[caller].added.contains(&call.line)
                    && !key.changed_definition(snapshot)
                {
                    continue;
                }
                if targets.len() == 1 {
                    unique.entry(key).or_default().insert(call.line);
                }
                let confirmed = edges
                    .get(&(caller.as_path(), call.line))
                    .is_some_and(|row| row.iter().any(|e| confirms(e, call, key, repeated)));
                if !confirmed {
                    pending.entry(key).or_default().insert(call.line);
                }
            }
        }
    }

    Ok((unique, pending))
}
