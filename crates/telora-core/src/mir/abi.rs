//! Cross-artifact ABI export/import metadata records (RFC 0329).
use super::{HirId, SymbolId};
use crate::source::Location;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AbiExportRecord {
    pub symbol: SymbolId,
    pub binding_node: HirId,
    pub marker_node: HirId,
    /// `Some(target_nominal_sym)` when declared inside an inherent `impl Target`.
    pub inherent_target: Option<SymbolId>,
    pub member_name: String,
    pub location: Location,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AbiImportSpec {
    pub symbol: SymbolId,
    pub binding_node: HirId,
    pub marker_node: HirId,
    pub op_name: String,
    /// `Some(target_nominal_sym)` when declared inside an inherent `impl Target`.
    pub inherent_target: Option<SymbolId>,
    pub location: Location,
}
