//! Compile-time codec attribute flags read from sealed MIR metadata.
use crate::emit::Emitter;
use telora_core::mir::{CodecAttrs, TypeConstructor as T, TypeId};
use wasm_encoder::{Instruction as I, ValType};

impl Emitter<'_> {
    fn codec_attrs_flag(&mut self, target: TypeId, select: fn(&CodecAttrs) -> bool) -> u32 {
        let enabled = match self.mir.types[target.index()].constructor {
            T::Nominal(symbol) => self.mir.codec_attrs.get(&symbol).is_some_and(select),
            _ => false,
        };
        let local = self.local(ValType::I32);
        self.extend([I::I32Const(i32::from(enabled)), I::LocalSet(local)]);
        local
    }

    pub(crate) fn codec_rename(&mut self, target: TypeId, _input: u32) -> Result<u32, String> {
        Ok(self.codec_attrs_flag(target, |attrs| attrs.rename_all))
    }

    pub(crate) fn codec_untagged(&mut self, target: TypeId) -> Result<u32, String> {
        Ok(self.codec_attrs_flag(target, |attrs| attrs.untagged))
    }
}
