//! Exact symbol lookup and call-site navigation within the selected index.
use std::path::PathBuf;

use super::relationships::SymbolDefinition;
use tokio_util::sync::CancellationToken;

#[derive(Clone, Debug)]
pub struct DefinitionOptions {
    pub root: PathBuf,
    /// Definition file for name lookup, or caller file when a line is supplied.
    pub file: Option<PathBuf>,
    /// One-based call-site line. The optional short symbol narrows nested calls.
    pub line: Option<u32>,
    pub symbol: Option<String>,
    pub signal: Option<CancellationToken>,
}

impl DefinitionOptions {
    /// Validate both modes without opening an index.
    pub fn validate(&self) -> crate::EngineResult<()> {
        if let Some(symbol) = &self.symbol {
            super::relationships::RelationshipOptions {
                symbol: symbol.clone(),
                ..Default::default()
            }
            .validate()?;
        }
        match (self.file.as_ref(), self.line, self.symbol.as_ref()) {
            (_, Some(0), _) => Err(crate::EngineError::invalid_argument(
                "line must be positive",
            )),
            (None, Some(_), _) => Err(crate::EngineError::invalid_argument(
                "line requires a call-site file",
            )),
            (_, None, None) => Err(crate::EngineError::invalid_argument(
                "provide symbol or both file and line",
            )),
            _ => Ok(()),
        }
    }
}

#[derive(Debug)]
pub struct CallDefinition {
    pub reference: Option<String>,
    /// One-based byte column of the call expression, when recorded.
    pub column: Option<usize>,
    pub target: Option<DefinitionPreview>,
}

#[derive(Debug)]
pub struct DefinitionPreview {
    pub location: SymbolDefinition,
    /// Unmodified lines from the indexed entity, starting at the definition.
    pub source: Vec<String>,
    pub remaining_from: Option<usize>,
}
