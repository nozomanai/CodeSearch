//! Local text indexing and search. Only the source loader touches the filesystem.
mod config;
mod index;
pub mod mcp;
mod search;
mod service;
mod source;

pub use config::{Config, Root};
pub use index::{IndexStats, RootStats};
pub use search::{FileHits, Line, Page, SearchError, SearchRequest};
pub use service::{IndexReport, IndexStatus, Service};
pub use source::Coverage;
