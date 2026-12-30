#![allow(
    clippy::chunks_exact_to_as_chunks,
    clippy::large_enum_variant,
    clippy::result_large_err,
    clippy::too_many_arguments,
    clippy::type_complexity
)]

pub mod auto_impl;
pub mod candidate_layout;
pub mod cst;
pub mod entry_plan;
pub mod test_plan;
mod test_protocol;
pub mod type_image;
pub use telora_data::{data_plan, document, json, source};
pub use test_protocol::{TestContext, TestHost, TestLimits, TestSource};
pub mod hir_lower;
pub mod lexer_rt;
pub mod meta_lower;
pub mod mir;
pub mod mir_query;
pub mod module_format;
pub mod module_resolve;
pub mod options;
#[cfg(feature = "fs")]
pub mod package;
pub mod parser_rt;
pub mod source_fix;
pub mod source_format;
pub mod static_sources;
pub mod symbol_resolve;
pub mod type_resolve;
pub use options::{CompilerOptions, RuntimeOptions};
pub mod query;
pub mod runtime_host;
pub mod syntax;

pub use document::{
    DocumentSnapshot, DocumentText, DocumentVersion, PositionEncoding, TextEdit, TextPosition,
};
pub use module_format::{ModuleFormat, ModuleFormatError};
#[cfg(feature = "fs")]
pub use package::{
    CONFIG_FILE, CRATE_FILE, CrateManifest, LOCK_FILE, LockedPackage, LockedSource,
    ModuleDeclaration, PackageError, RemoteSource, ResolvedWorkspace, WorkspaceConfig,
    WorkspaceLock, WorkspaceSpec,
};
pub use query::{CancellationToken, QueryContext, QueryError, Revision, RevisionClock};
pub use runtime_host::{DataLimits, ServiceSource, SystemDataFormat, SystemDataSource};
pub use source::{
    Diagnostic, Loc, Located, Location, Origin, SourceDatabase, SourceId, TextRange, WithOrigin,
};
#[cfg(test)]
mod test_graph;
