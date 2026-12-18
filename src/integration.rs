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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<Box<crate::origin::Origin>>,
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
    Grouped {
        group_by: String,
        agent: Option<String>,
        session: Option<String>,
        project: Option<String>,
        worktree: Option<String>,
        after: u64,
        limit: u16,
    },
    Plan {
        profile: String,
    },
    Why {
        ticket: u64,
    },
    Events {
        after: u64,
        limit: u16,
    },
}

impl Attribution {
    pub fn valid(&self) -> bool {
        self.origin.as_ref().is_none_or(|o| o.valid())
            && [&self.terminal, &self.parent, &self.workspace]
                .into_iter()
                .flatten()
                .all(|s| {
                    s.len() == 32
                        && s.bytes()
                            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                })
    }
}
