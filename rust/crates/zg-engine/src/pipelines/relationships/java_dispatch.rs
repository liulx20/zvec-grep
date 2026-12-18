//! Potential Java dispatch is a query-time projection. Keep the indexed call
//! bound to its declared interface and use only resolved ancestry and matching
//! parameter types to project it to a concrete implementation.
use super::pipeline::{check_cancelled, get_entities};
use crate::{
    EngineResult,
    domain::{
        CodeMetadata, Direction, EntityId, EntityMetadata, GraphEdgeKind, Language, SymbolType,
    },
    storage::{ReadView, types::StoredEntity},
};
use std::collections::HashSet;
use tokio_util::sync::CancellationToken;

fn code(item: &StoredEntity) -> Option<&CodeMetadata> {
    match item.entity.metadata()? {
        EntityMetadata::Code(meta) if meta.language == Some(Language::Java) => Some(meta),
        _ => None,
    }
}

fn endpoints(
    view: &ReadView<'_>,
    id: &EntityId,
    direction: Direction,
    kinds: &[GraphEdgeKind],
) -> EngineResult<Vec<StoredEntity>> {
    let ids: Vec<_> = view.neighborhood(id.as_str(), direction, Some(kinds), |rows| {
        rows.map(|row| {
            row.map(|edge| {
                EntityId::from_string(if direction == Direction::In {
                    edge.source
                } else {
                    edge.target
                })
            })
        })
        .collect()
    })?;
    let mut records = get_entities(view, &ids)?;
    Ok(ids
        .into_iter()
        .filter_map(|id| records.remove(&id))
        .filter(|item| item.file.index_status().is_indexed())
        .collect())
}

pub(super) fn contracts(
    view: &ReadView<'_>,
    method: &StoredEntity,
    signal: Option<&CancellationToken>,
) -> EngineResult<Vec<StoredEntity>> {
    let mut result = Vec::new();
    let Some(meta) = code(method).filter(|m| m.symbol_type == Some(SymbolType::Function)) else {
        return Ok(result);
    };
    let owners = endpoints(
        view,
        method.entity.id(),
        Direction::In,
        &[GraphEdgeKind::Contains],
    )?;
    let [owner] = owners.as_slice() else {
        return Ok(result);
    };
    if code(owner).and_then(|m| m.symbol_type) != Some(SymbolType::Class) {
        return Ok(result);
    }
    let Some(parameters) = parameters(view, method, true)? else {
        return Ok(result);
    };
    let mut frontier = vec![owner.clone()];
    let mut seen = HashSet::from([owner.entity.id().clone()]);
    while let Some(ty) = frontier.pop() {
        check_cancelled(signal)?;
        for base in endpoints(
            view,
            ty.entity.id(),
            Direction::Out,
            &[GraphEdgeKind::Extends, GraphEdgeKind::Implements],
        )? {
            if !seen.insert(base.entity.id().clone()) {
                continue;
            }
            if code(&base).and_then(|m| m.symbol_type) == Some(SymbolType::Interface) {
                for item in endpoints(
                    view,
                    base.entity.id(),
                    Direction::Out,
                    &[GraphEdgeKind::Contains],
                )? {
                    if code(&item).is_some_and(|i| {
                        i.symbol_type == Some(SymbolType::Function)
                            && i.symbol_name == meta.symbol_name
                            && i.arity == meta.arity
                    }) && self::parameters(view, &item, false)?.as_ref() == Some(&parameters)
                    {
                        result.push(item);
                    }
                }
            }
            frontier.push(base);
        }
    }
    result.sort_by(|a, b| {
        a.file
            .relative_path()
            .cmp(b.file.relative_path())
            .then(a.entity.id().as_str().cmp(b.entity.id().as_str()))
    });
    Ok(result)
}

/// The parameter name and final modifier are not part of a Java signature.
/// For now project only simple declared types and primitives; ambiguous imports,
/// type variables, varargs, arrays and generic substitutions need additional evidence.
fn parameters(
    view: &ReadView<'_>,
    item: &StoredEntity,
    implementation: bool,
) -> EngineResult<Option<Vec<String>>> {
    let Some(meta) = code(item) else {
        return Ok(None);
    };
    let Some(signature) = meta.signature.as_deref() else {
        return Ok(None);
    };
    let source = format!(
        "class Holder {{ {} {{}} }}",
        signature.trim_end_matches(';').trim()
    );
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_java::LANGUAGE.into())
        .expect("Java grammar");
    let Some(tree) = parser
        .parse(&source, None)
        .filter(|t| !t.root_node().has_error())
    else {
        return Ok(None);
    };
    let Some(method) = tree
        .root_node()
        .named_child(0)
        .and_then(|c| c.child_by_field_name("body"))
        .and_then(|b| b.named_child(0))
        .filter(|n| n.kind() == "method_declaration")
    else {
        return Ok(None);
    };
    if method.child_by_field_name("type_parameters").is_some() {
        return Ok(None);
    }
    let modifiers = method
        .named_child(0)
        .filter(|n| n.kind() == "modifiers")
        .map_or("", |n| &source[n.byte_range()]);
    if modifiers
        .split_whitespace()
        .any(|m| matches!(m, "private" | "static"))
        || implementation
            && (!modifiers.split_whitespace().any(|m| m == "public")
                || modifiers.split_whitespace().any(|m| m == "abstract"))
    {
        return Ok(None);
    }
    let Some(params) = method.child_by_field_name("parameters") else {
        return Ok(None);
    };
    let mut result = Vec::new();
    let mut cursor = params.walk();
    for param in params.named_children(&mut cursor) {
        let Some(ty) = param.child_by_field_name("type") else {
            return Ok(None);
        };
        if param.kind() != "formal_parameter" || param.child_by_field_name("dimensions").is_some() {
            return Ok(None);
        }
        let name = &source[ty.byte_range()];
        let canonical = match ty.kind() {
            "integral_type" | "floating_point_type" | "boolean_type" => name.to_owned(),
            "type_identifier" => {
                let Some(ty) = named_type(view, item, name)? else {
                    return Ok(None);
                };
                ty
            }
            // A qualified type still needs an indexed declaration; Outer.Inner
            // can be relative to an import or the declaring package.
            "scoped_type_identifier" => {
                let ids =
                    view.find_symbol_entity_ids(name.rsplit('.').next().unwrap_or(name), None)?;
                let records = view.fetch_code_metadata(&ids)?;
                if !records.values().any(|(_, m)| {
                    m.declares_type
                        && m.package
                            .as_ref()
                            .zip(m.symbol_name.as_ref())
                            .is_some_and(|(p, s)| {
                                format!("{p}.{s}") == name
                                    && m.scope.as_deref().unwrap_or("").is_empty()
                            })
                }) {
                    return Ok(None);
                }
                name.to_owned()
            }
            _ => return Ok(None),
        };
        result.push(canonical);
    }
    Ok(Some(result))
}

fn named_type(
    view: &ReadView<'_>,
    item: &StoredEntity,
    name: &str,
) -> EngineResult<Option<String>> {
    let imports = view.java_imports(item.entity.file_id())?;
    let explicit: HashSet<_> = imports
        .iter()
        .filter(|s| s.rsplit('.').next() == Some(name))
        .collect();
    if explicit.len() == 1 {
        return Ok(explicit.into_iter().next().cloned());
    }
    if !explicit.is_empty() {
        return Ok(None);
    }
    let Some(pkg) = code(item).and_then(|m| m.package.as_deref()) else {
        return Ok(None);
    };
    let ids = view.find_symbol_entity_ids(name, None)?;
    let records = view.fetch_code_metadata(&ids)?;
    let matching: Vec<_> = records
        .values()
        .filter(|(_, m)| m.declares_type && m.package.as_deref() == Some(pkg))
        .collect();
    if let [(_, m)] = matching.as_slice()
        && m.scope.as_deref().unwrap_or("").is_empty()
    {
        return Ok(Some(if pkg.is_empty() {
            name.to_owned()
        } else {
            format!("{pkg}.{name}")
        }));
    }
    Ok(None)
}
