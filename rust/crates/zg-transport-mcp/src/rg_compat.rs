//! Compatibility for common agent-generated rg commands. No shell or processes.
use regex::{Regex, RegexBuilder};

#[derive(Default)]
pub(super) struct Display {
    pub paths_only: bool,
    pub no_heading: bool,
    pub limit: Option<usize>,
    filters: Vec<(Regex, bool)>,
}

impl Display {
    pub fn custom(&self) -> bool {
        self.paths_only || self.no_heading || !self.filters.is_empty()
    }

    pub fn keep(&self, line: &str) -> bool {
        self.filters
            .iter()
            .all(|(re, invert)| re.is_match(line) != *invert)
    }

    fn add_filter(&mut self, stage: &[String]) -> Result<(), String> {
        // Only a bounded sequence of in-memory line filters. Never treat a
        // path, a second command, or regex text as something to execute.
        let Some((cmd, args)) = stage.split_first() else {
            return Err("empty rg pipeline stage".into());
        };
        if !matches!(cmd.as_str(), "rg" | "grep") || self.filters.len() >= 4 {
            return Err("rg supports only simple rg/grep filters and a final head".into());
        }
        let Some((pattern, flags)) = args.split_last() else {
            return Err("missing filter pattern".into());
        };
        if pattern.starts_with('-') || pattern.is_empty() {
            return Err("expected a filter pattern".into());
        }
        let (mut invert, mut insensitive, mut fixed) = (false, false, false);
        for flag in flags {
            match flag.as_str() {
                "-i" => insensitive = true,
                "-v" => invert = true,
                "-F" => fixed = true,
                _ => return Err(format!("unsupported line filter option {flag:?}")),
            }
        }
        let pattern = if fixed {
            regex::escape(pattern)
        } else {
            pattern.clone()
        };
        let re = RegexBuilder::new(&pattern)
            .case_insensitive(insensitive)
            .size_limit(1 << 20)
            .build()
            .map_err(|e| e.to_string())?;
        self.filters.push((re, invert));
        Ok(())
    }
}

fn builtin_type(spec: &str) -> bool {
    let Some((name, glob)) = spec.split_once(':') else {
        return false;
    };
    let mut types = ignore::types::TypesBuilder::new();
    types.add_defaults();
    types
        .definitions()
        .iter()
        .any(|d| d.name() == name && d.globs().iter().any(|s| s == glob))
}

pub(super) fn parse(mut tokens: Vec<String>) -> Result<(Vec<String>, Display), String> {
    let mut display = Display::default();
    if let Some(i) = tokens.iter().rposition(|s| s == "\0|")
        && tokens.get(i + 1).is_some_and(|s| s == "head")
    {
        display.limit = Some(super::parse_head_limit(&tokens[i + 1..])?);
        tokens.truncate(i);
    }
    let mut stages = tokens.split(|s| s == "\0|");
    let mut first = stages.next().unwrap_or_default();
    if first.ends_with(&["2".to_owned(), "\0>".to_owned(), "/dev/null".to_owned()]) {
        first = &first[..first.len() - 3];
    }
    if first.first().map(String::as_str) != Some("rg") || first.len() < 2 {
        return Err("expected rg followed by search arguments".into());
    }
    if first.iter().any(|s| s == "\0>") {
        return Err("rg does not support output redirection".into());
    }
    for stage in stages {
        if stage.iter().any(|s| s == "\0>") {
            return Err("rg does not support output redirection".into());
        }
        display.add_filter(stage)?;
    }
    let mut args = Vec::new();
    let mut it = first[1..].iter();
    while let Some(token) = it.next() {
        match token.as_str() {
            "--" => {
                args.push(token.clone());
                args.extend(it.cloned());
                break;
            }
            "-l" | "--files-with-matches" => display.paths_only = true,
            "--no-heading" => display.no_heading = true,
            "--include" => {
                let glob = it.next().ok_or("missing --include glob")?;
                args.push(format!("--glob={glob}"));
            }
            s if s.starts_with("--include=") => args.push(format!("--glob={}", &s[10..])),
            "--type-add" => {
                let value = it.next().ok_or("missing --type-add specification")?;
                if !builtin_type(value) {
                    return Err("only already registered type definitions are supported".into());
                }
            }
            s if s.starts_with("--type-add=") && builtin_type(&s[11..]) => {}
            s if s.starts_with("->") && args.is_empty() => args.push(format!("--regexp={s}")),
            s => {
                args.push(token.clone());
                if zg_cli::takes_separate_value(s) {
                    args.push(
                        it.next()
                            .ok_or_else(|| format!("{s} requires a value"))?
                            .clone(),
                    );
                }
            }
        }
    }
    Ok((args, display))
}
