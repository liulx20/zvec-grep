//! MCP arguments and text output for exact symbol lookup.
use schemars::JsonSchema;
use serde::Deserialize;
use std::fmt::Write;
use zg_engine::api::definition::CallDefinition;

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct DefinitionInput {
    /// Absolute workspace root visible to the daemon.
    pub root: String,
    /// Exact short or qualified symbol name, e.g. multiImpl or PersonRepository.create.
    #[schemars(length(min = 1, max = 1024))]
    pub symbol: String,
    /// Optional repository-relative definition file to disambiguate identical names.
    #[schemars(extend("type" = "string"))]
    pub file: Option<String>,
}

pub(super) fn render(calls: &[CallDefinition]) -> String {
    use zg_engine::api::relationships::MAX_SYMBOL_MATCHES;
    if calls.is_empty() {
        return "No matching indexed definition. Check the exact name, file and revision.".into();
    }
    let mut text = String::new();
    if calls.len() > 1 {
        if calls.len() > MAX_SYMBOL_MATCHES {
            writeln!(text, "More than {MAX_SYMBOL_MATCHES} definitions. Showing {MAX_SYMBOL_MATCHES} candidates. Narrow with a qualified symbol or file.").unwrap();
        } else {
            writeln!(
                text,
                "{} matching definitions. Narrow with a qualified symbol or file.",
                calls.len()
            )
            .unwrap();
        }
        if calls.len() > 3 {
            for call in calls.iter().take(MAX_SYMBOL_MATCHES) {
                if let Some(target) = &call.target {
                    let loc = &target.location;
                    writeln!(
                        text,
                        "{}  {}:{}-{}",
                        loc.name,
                        loc.file_path.display(),
                        loc.start_line,
                        loc.end_line
                    )
                    .unwrap();
                }
            }
            return text;
        }
    }
    for call in calls {
        if !text.is_empty() {
            text.push('\n');
        }
        let Some(target) = &call.target else { continue };
        let location = &target.location;
        writeln!(
            text,
            "{}  {}:{}-{}",
            location.name,
            location.file_path.display(),
            location.start_line,
            location.end_line
        )
        .unwrap();
        for (offset, line) in target.source.iter().enumerate() {
            writeln!(text, "{}\t{line}", location.start_line + offset).unwrap();
        }
        if target.source.is_empty() {
            text.push_str("Source unavailable in the index.\n");
        }
        if let Some(next) = target.remaining_from {
            writeln!(
                text,
                "Remaining source: {}:{}-{}",
                location.file_path.display(),
                next,
                location.end_line
            )
            .unwrap();
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use zg_engine::api::{definition::DefinitionPreview, relationships::SymbolDefinition};

    #[test]
    fn definition_requires_a_name_and_rejects_line() {
        let schema = serde_json::to_value(schemars::schema_for!(DefinitionInput)).unwrap();
        assert_eq!(schema["required"], serde_json::json!(["root", "symbol"]));
        assert!(schema["properties"].get("line").is_none());
        for value in [
            serde_json::json!({"root":"/repo","file":"a.rs"}),
            serde_json::json!({"root":"/repo","file":"a.rs","line":12,"symbol":"run"}),
        ] {
            assert!(serde_json::from_value::<DefinitionInput>(value).is_err());
        }
        assert!(
            serde_json::from_value::<DefinitionInput>(
                serde_json::json!({"root":"/repo","symbol":"run"})
            )
            .is_ok()
        );
    }

    #[test]
    fn definition_lists_candidates_without_guessing_or_dumping_large_bodies() {
        let make = |i| CallDefinition {
            reference: None,
            column: None,
            target: Some(DefinitionPreview {
                location: SymbolDefinition {
                    name: format!("S{i}::run"),
                    file_path: "a.rs".into(),
                    start_line: i,
                    end_line: i,
                },
                source: vec!["fn run() {}".into()],
                remaining_from: None,
            }),
        };
        let results: Vec<_> = (1..=11).map(make).collect();
        assert_eq!(render(&results[..3]).matches("fn run()").count(), 3);
        let four = render(&results[..4]);
        assert!(four.contains("4 matching definitions") && !four.contains("fn run()"));
        let many = render(&results);
        assert!(many.contains("More than 10 definitions"));
        assert!(many.contains("S10::run") && !many.contains("S11::run"));
        assert!(render(&[]).contains("No matching indexed definition"));
    }
}
