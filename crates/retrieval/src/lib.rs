//! Schema retrieval.
//!
//! Text-to-SQL falls apart when the whole schema is pasted into the prompt:
//! a 200-table database does not fit the context window, and even when it
//! does, the model picks the wrong table more often. So Quarry indexes the
//! schema one column at a time and, for each question, puts only the
//! plausible tables in the prompt — plus any verified question/SQL pair that
//! looks like this one, which is the cheapest accuracy win available.
//!
//! Embeddings are optional. With `routing.embeddings` set, ranking is cosine
//! similarity over pgvector; without it, the lexical scorer in `lexical`
//! ranks on bilingual token overlap. The same code path otherwise, so an
//! air-gapped install with no embedder still gets retrieval.

pub mod index;
pub mod lexical;
pub mod search;

pub use index::SchemaIndexer;
pub use search::{Retriever, TableMatch, VerifiedExample};

/// Embedding width. Matches `vector(384)` in the migration and the mock
/// embedder used in CI; changing it needs a migration and a re-index.
pub const EMBEDDING_DIM: usize = 384;
