//! Packed 64-bit source location encoding compatible with telora-core locations.
pub use telora_host_core::loc::{OFFSET_BITS, OFFSET_LIMIT, SOURCE_BITS, SOURCE_LIMIT, pack, unpack};

#[inline]
pub fn pack_loc(loc: telora_core::Loc) -> Result<i64, String> {
    pack(loc.source.get(), loc.start, loc.end)
}
