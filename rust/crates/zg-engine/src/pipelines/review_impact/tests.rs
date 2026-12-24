use super::*;
use crate::api::{relationships::SymbolDefinition, review_impact::ReviewImpactRequest};
use std::{fs, path::PathBuf};

const APP: &str = "from service import clean\ndef run(x):\n    clean(x)\n    return clean(x)\n";
const SERVICE: &str = "def clean(x):\n    return x.strip()\n";
const CHANGE: &str = "@@ -1,2 +1,2 @@\n def clean(x):\n-    return x\n+    return x.strip()";

fn prepare(diff: (&str, &str), seen: &[(&str, usize, &str)]) -> EngineResult<Snapshot> {
    let dir = tempfile::tempdir().expect("workspace");
    let root = dir.path().canonicalize().expect("root");
    fs::write(root.join("service.py"), SERVICE).expect("write service");
    fs::write(root.join("app.py"), APP).expect("write app");
    let request = ReviewImpactRequest {
        files: vec!["service.py".into(), "app.py".into()],
        diffs: BTreeMap::from([(diff.0.into(), diff.1.into())]),
        seen: seen
            .iter()
            .map(|&(p, n, text)| (p.into(), n, text.into()))
            .collect(),
    };
    source::prepare(&root, request).map(|v| v.0)
}

fn graph(lines: &[u32]) -> ReviewGraph {
    ReviewGraph {
        calls: lines
            .iter()
            .map(|&line| ReviewCall {
                path: "app.py".into(),
                line,
                column: None,
                reference: Some("clean".into()),
                target: SymbolDefinition {
                    name: "clean".into(),
                    file_path: "service.py".into(),
                    start_line: 1,
                    end_line: 2,
                },
            })
            .collect(),
        omitted: vec![],
    }
}

#[test]
fn ignore_only_the_empty_row_after_a_final_newline() {
    let src = prepare(
        ("service.py", CHANGE),
        &[("app.py", 4, "    return clean(x)"), ("app.py", 5, "")],
    )
    .expect("an OCR read through EOF");
    let lines = &src.locations[&PathBuf::from("app.py")].visible;
    assert_eq!(lines.iter().copied().collect::<Vec<_>>(), [4]);
    assert!(prepare(("service.py", CHANGE), &[("app.py", 5, "wrong")]).is_err());
    assert!(prepare(("service.py", CHANGE), &[("app.py", 6, "")]).is_err());
    assert!(prepare(("service.py", CHANGE), &[("app.py", 4, "")]).is_err());
}

#[test]
fn changed_body_requires_every_call_site() {
    let src = prepare(("service.py", CHANGE), &[("app.py", 3, "    clean(x)")]).expect("prepare");
    let result = coverage(&src, &graph(&[3, 4])).expect("check");
    assert_eq!(result.status, ImpactStatus::NeedsLookup);
    assert_eq!(result.relations[0].missing_calls, [4]);
    assert_eq!(result.relations[0].seen_calls, [3]);
    let partial = coverage(&src, &graph(&[3])).expect("partial");
    assert!(partial.graph_evidence);
    assert!(!partial.name_evidence);
    assert_eq!(partial.status, ImpactStatus::UnverifiedCandidates);
    assert_eq!(partial.unresolved_name_matches[0].missing_calls, [4]);
    let no_edges = coverage(&src, &graph(&[])).expect("unknown");
    assert_eq!(no_edges.status, ImpactStatus::Unknown);
    assert!(!no_edges.graph_evidence);
}

#[test]
fn changed_call_requires_definition_and_omitted_file_blocks_coverage() {
    let diff = ("app.py", "@@ -3,0 +4 @@\n+    return clean(x)");
    let src = prepare(diff, &[]).expect("prepare");
    let mut edges = graph(&[3, 4]);
    let result = coverage(&src, &edges).expect("check");
    assert_eq!(result.relations[0].missing_definitions, [1]);
    assert!(result.relations[0].missing_calls.is_empty());
    let src = prepare(diff, &[("service.py", 1, "def clean(x):")]).expect("seen");
    let result = coverage(&src, &edges).expect("check");
    assert_eq!(result.status, ImpactStatus::LocationsSeen);
    assert!(result.name_evidence && result.graph_evidence);
    edges.omitted.push(PathBuf::from("other.py"));
    let stale = coverage(&src, &edges).expect("incomplete");
    assert_eq!(stale.status, ImpactStatus::IncompleteIndex);
    assert!(!stale.name_evidence && !stale.graph_evidence);
}

#[test]
fn ignores_removed_lines_and_rejects_unverifiable_inputs() {
    let src = prepare(("service.py", "@@ -3 +2,0 @@\n-old()\n\n"), &[]).expect("deletion");
    assert_eq!(
        coverage(&src, &graph(&[3, 4])).expect("check").status,
        ImpactStatus::Unknown
    );
    for diff in [
        "@@ -1 +1 @@\n-def old(x):\n+wrong",
        "@@ -1,0 +0,0 @@\n+unexpected",
        "no hunk",
    ] {
        assert!(prepare(("service.py", diff), &[]).is_err());
    }
    assert!(prepare(("service.py", CHANGE), &[("app.py", 3, "old")]).is_err());
    assert!(prepare(("service.py", CHANGE), &[("../s.py", 1, "old")]).is_err());
}
