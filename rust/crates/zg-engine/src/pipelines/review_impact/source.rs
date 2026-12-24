//! Bind diff and read locations to the same new-side source as the graph.
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
};

use super::{ReviewFile, syntax};
use crate::{
    EngineError, EngineResult,
    api::review_impact::ReviewImpactRequest,
    domain::SourcePath,
    utils::{file_exists, sha256_hex},
};

const MAX_FILE: u64 = 2_000_000;
const MAX_TOTAL: usize = 64 * 1024 * 1024;

#[derive(Default)]
pub(super) struct Lines {
    pub visible: BTreeSet<usize>,
    pub added: BTreeSet<usize>,
}

pub(super) struct Snapshot {
    pub locations: BTreeMap<PathBuf, Lines>,
    pub syntax: BTreeMap<PathBuf, syntax::Syntax>,
    pub omitted: Vec<PathBuf>,
}

fn mismatch(path: &Path) -> EngineError {
    EngineError::invalid_argument(format!(
        "diff or seen line does not match '{}'",
        path.display()
    ))
}

fn hunk(field: &str, sign: char) -> Option<(usize, usize)> {
    let spec = field.strip_prefix(sign)?;
    let (start, count) = spec.split_once(',').unwrap_or((spec, "1"));
    let start = start.parse().ok()?;
    let count = count.parse().ok()?;
    (start != 0 || count == 0).then_some((start, count))
}

fn diff_lines(path: &Path, diff: &str, source: &[&str]) -> EngineResult<Lines> {
    let mut output = Lines::default();
    let mut position = None;
    let (mut old, mut new) = (0_usize, 0_usize);
    for line in diff.lines() {
        if line.starts_with("@@") {
            let mut parts = line.split_whitespace();
            if old != 0 || new != 0 || parts.next() != Some("@@") {
                return Err(mismatch(path));
            }
            let (_, from) = parts
                .next()
                .and_then(|s| hunk(s, '-'))
                .ok_or_else(|| mismatch(path))?;
            let (n, to) = parts
                .next()
                .and_then(|s| hunk(s, '+'))
                .ok_or_else(|| mismatch(path))?;
            if parts.next() != Some("@@") || (to != 0 && n > source.len()) {
                return Err(mismatch(path));
            }
            (old, new) = (from, to);
            position = Some(n);
        } else if let Some(n) = position.as_mut() {
            // Some clients separate complete hunks with a blank line.
            if old == 0 && new == 0 && line.is_empty() {
                continue;
            }
            if line.starts_with("\\ No newline at end of file") {
                continue;
            }
            if line.starts_with(['-', ' ']) {
                old = old.checked_sub(1).ok_or_else(|| mismatch(path))?;
            }
            if line.starts_with(['+', ' ']) {
                new = new.checked_sub(1).ok_or_else(|| mismatch(path))?;
                if source.get(*n - 1) != Some(&&line[1..]) || !output.visible.insert(*n) {
                    return Err(mismatch(path));
                }
                if line.starts_with('+') {
                    output.added.insert(*n);
                }
                *n += 1;
            } else if !line.starts_with('-') {
                return Err(mismatch(path));
            }
        }
    }
    if position.is_none() || old != 0 || new != 0 {
        return Err(mismatch(path));
    }
    Ok(output)
}

fn load(root: &Path, path: &Path) -> EngineResult<Option<String>> {
    SourcePath::new(path)?;
    let absolute = root.join(path);
    let io_error = |error| EngineError::from_io(format!("read '{}'", path.display()), &error);
    if !file_exists(&absolute)? || absolute.canonicalize().map_err(io_error)? != absolute {
        return Err(EngineError::invalid_argument(format!(
            "invalid source path '{}'",
            path.display()
        )));
    }
    let mut bytes = Vec::new();
    fs::File::open(absolute)
        .map_err(io_error)?
        .take(MAX_FILE + 1)
        .read_to_end(&mut bytes)
        .map_err(io_error)?;
    Ok((bytes.len() as u64 <= MAX_FILE)
        .then(|| String::from_utf8(bytes).ok())
        .flatten())
}

pub(super) fn prepare(
    root: &Path,
    request: ReviewImpactRequest,
) -> EngineResult<(Snapshot, Vec<ReviewFile>)> {
    let ReviewImpactRequest { files, diffs, seen } = request;
    let paths: BTreeSet<_> = if files.is_empty() {
        diffs.keys().cloned().collect()
    } else {
        files.into_iter().collect()
    };
    if diffs.is_empty() || !diffs.keys().all(|p| paths.contains(p)) || paths.len() > 1024 {
        return Err(EngineError::invalid_argument(
            "provide diff hunks within a scope of 1 to 1024 files",
        ));
    }
    let mut reads = BTreeMap::new();
    for (p, n, text) in seen {
        SourcePath::new(&p)?;
        if n == 0 {
            return Err(mismatch(&p));
        }
        reads.entry(p).or_insert_with(Vec::new).push((n, text));
    }
    let mut snapshot = Snapshot {
        locations: BTreeMap::new(),
        syntax: BTreeMap::new(),
        omitted: Vec::new(),
    };
    let mut graph_files = Vec::new();
    let mut total = 0;
    for path in paths {
        let Some(text) = load(root, &path)? else {
            snapshot.omitted.push(path);
            continue;
        };
        total += text.len();
        if total > MAX_TOTAL {
            return Err(EngineError::invalid_argument(
                "review source exceeds 64 MiB",
            ));
        }
        let source: Vec<_> = text.lines().collect();
        let mut lines = match diffs.get(&path) {
            Some(diff) => diff_lines(&path, diff, &source)?,
            None => Lines::default(),
        };
        for (n, expected) in reads.remove(&path).unwrap_or_default() {
            // OCR file_read splits on LF and emits an extra empty row at EOF.
            // Ignore this sentinel without crediting it as a visible source line.
            if n == source.len() + 1 && expected.is_empty() && text.ends_with('\n') {
                continue;
            }
            if source.get(n - 1) != Some(&expected.as_str()) {
                return Err(mismatch(&path));
            }
            lines.visible.insert(n);
        }
        let Some(tree) = syntax::scan(&path, &text) else {
            snapshot.omitted.push(path);
            continue;
        };
        let call_lines: BTreeSet<u32> = tree
            .calls
            .iter()
            .map(|c| u32::try_from(c.line).expect("bounded file length"))
            .collect();
        graph_files.push(ReviewFile {
            path: path.clone(),
            content_hash: sha256_hex(text.as_bytes()),
            lines: call_lines.into_iter().collect(),
        });
        snapshot.locations.insert(path.clone(), lines);
        snapshot.syntax.insert(path, tree);
    }
    Ok((snapshot, graph_files))
}
