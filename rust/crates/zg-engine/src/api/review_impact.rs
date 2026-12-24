//! Cross-file evidence for a change, independent of the review client.

use std::{collections::BTreeMap, path::PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug)]
pub struct ReviewImpactOptions {
    /// Root of an existing graph-enabled index.
    pub root: PathBuf,
    pub request: ReviewImpactRequest,
}

/// All paths are relative to the index root. Lines refer to the new checkout.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewImpactRequest {
    /// Scope of the analysis, including changed files outside this review group.
    /// Defaults to the paths in `diffs`.
    #[serde(default)]
    pub files: Vec<PathBuf>,
    /// New-side unified diff hunks, keyed by file in the current group.
    pub diffs: BTreeMap<PathBuf, String>,
    /// Additional evidence as (file, one-based line, exact line without newline).
    #[serde(default)]
    pub seen: Vec<(PathBuf, usize, String)>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ImpactStatus {
    /// Some sources were unsupported, missing from the graph or out of date.
    IncompleteIndex,
    /// No relevant resolved cross-file relationship was found.
    Unknown,
    /// At least one confirmed relationship needs an unseen source position.
    NeedsLookup,
    /// A name match outside the confirmed graph still needs investigation.
    UnverifiedCandidates,
    /// All relevant positions found within the supplied scope were visible.
    LocationsSeen,
}

/// One caller file and one candidate definition, with one-based source lines.
#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct ImpactRelation {
    pub symbol: String,
    pub caller: PathBuf,
    pub callee: PathBuf,
    pub definition_line: usize,
    pub changed_calls: Vec<usize>,
    pub changed_definition: bool,
    pub seen_calls: Vec<usize>,
    pub seen_definition: bool,
    pub missing_calls: Vec<usize>,
    pub missing_definitions: Vec<usize>,
}

/// Coverage only. No submission decision or assessment of correctness is implied.
#[derive(Debug, Serialize)]
pub struct ReviewImpactResult {
    pub status: ImpactStatus,
    pub omitted_files: Vec<PathBuf>,
    /// Resolved graph edges relevant to this diff.
    pub relations: Vec<ImpactRelation>,
    /// Name matches without a corroborating edge to that definition.
    pub unresolved_name_matches: Vec<ImpactRelation>,
    /// Matches where the short name has exactly one definition in scope.
    pub unique_name_matches: Vec<ImpactRelation>,
    /// Coverage of unique-name matches, independent of graph coverage.
    pub name_evidence: bool,
    /// Coverage of confirmed graph edges only. See `status` for outstanding candidates.
    pub graph_evidence: bool,
}
