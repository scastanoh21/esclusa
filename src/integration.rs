//! Metadata passed across client boundaries. Never include a raw handle or path.
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum Source {
    HerdrCore,
    HerdrTui,
    Orca,
    Git,
    Shell,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Attribution {
    pub source: Source,
    /// Lowercase 32-digit hex digests, absent for unavailable metadata.
    pub terminal: Option<String>,
    pub parent: Option<String>,
    pub workspace: Option<String>,
    pub degraded: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Query {
    Status,
    Plan { profile: String },
    Why { ticket: u64 },
    Events { after: u64, limit: u16 },
}

impl Attribution {
    pub fn valid(&self) -> bool {
        [&self.terminal, &self.parent, &self.workspace]
            .into_iter()
            .flatten()
            .all(|s| {
                s.len() == 32
                    && s.bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            })
    }
}
