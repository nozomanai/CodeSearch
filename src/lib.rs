//! Local text indexing and search. Only the source loader touches the filesystem.
mod config;
mod index;
pub mod mcp;
mod search;
mod service;
mod source;

pub use config::{Config, IgnoreRules, Root};
pub use index::{IndexStats, RootStats};
pub use search::{
    Block, BlockHit, FileHits, Line, Page, ResponseBudget, ScopeStatus, SearchError, SearchFormat,
    SearchRequest,
};
pub use service::{IndexReport, IndexStatus, Service};
pub use source::Coverage;
