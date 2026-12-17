//! Packed 64-bit source location encoding compatible with telora-core locations.

pub const SOURCE_BITS: u32 = 14;
pub const OFFSET_BITS: u32 = 25;
pub const SOURCE_LIMIT: u32 = 1 << SOURCE_BITS;
pub const OFFSET_LIMIT: u32 = 1 << OFFSET_BITS;

#[inline]
pub fn pack(source: u32, start: u32, end: u32) -> Result<i64, String> {
    if source >= SOURCE_LIMIT || start >= OFFSET_LIMIT || end >= OFFSET_LIMIT || start > end {
        return Err(format!(
            "WasmGC: source location ({source}, {start}..{end}) exceeds packed range"
        ));
    }
    let packed = ((source as u64) << (OFFSET_BITS * 2))
        | ((start as u64) << OFFSET_BITS)
        | (end as u64);
    Ok(packed as i64)
}

#[inline]
pub fn pack_loc(loc: telora_core::Loc) -> Result<i64, String> {
    pack(loc.source.get(), loc.start, loc.end)
}

#[inline]
pub fn unpack(packed: i64) -> (u32, u32, u32) {
    let raw = packed as u64;
    let mask = u64::from(OFFSET_LIMIT - 1);
    let source = (raw >> (OFFSET_BITS * 2)) as u32;
    let start = ((raw >> OFFSET_BITS) & mask) as u32;
    let end = (raw & mask) as u32;
    (source, start, end)
}
