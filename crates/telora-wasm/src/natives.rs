use crate::{abi::*, emit::Emitter};
use telora_core::mir::{HirId, HirKind, Mir, TypeConstructor as T};
use wasm_encoder::Instruction as I;

/// Native ABI dispatch requires a declaration in an admitted numeric module.
/// Aliases retain the resolved declaration identity; user names never activate it.
pub(crate) fn identity(mir: &Mir, node: HirId) -> Option<(u32, &str)> {
    if !matches!(
        mir.hir[node.index()].kind,
        HirKind::Binding {
            kind: telora_core::syntax::kinds::BindingKind::Native,
            ..
        }
    ) {
        return None;
    }
    let symbol = &mir.symbols[mir.hir_symbols[node.index()]?.index()];
    Some((
        mir.modules[symbol.module?.index()].native.as_ref()?.id,
        &symbol.name,
    ))
}

impl Emitter<'_> {
    pub fn native(&mut self) -> Result<u32, String> {
        match identity(self.mir, self.key.node) {
            Some((1, "equal")) => self.equal_native(),
            Some((39, name)) => self.pipeline_native(name),
            Some((41, "compare")) => self.map_key_compare(),
            Some((41, "order_kind")) => self.map_order_kind(),
            Some((41, name)) => self.column_map_native(name),
            Some((5, name)) => self.array_native(name),
            Some((36, "compute")) => self.sequence_compute(),
            Some((6, name)) => self.dict_native(name),
            Some((7, name)) => self.string_native(name),
            Some((27, "parse_with")) => self.parse_native(),
            Some((8, name)) => self.path_native(name),
            Some((35, name)) => self.uri_native(name),
            Some((19, name)) => self.regex_native(name),
            Some((16, name)) => self.hash_native(name),
            Some((13, "encode_with")) => self.codec_encode_native(),
            Some((13, "decode_with")) => self.codec_decode_native(),
            Some((17, name @ ("stringify" | "stringify_pretty"))) => self.json_native(name),
            Some((17, "parse_raw")) => self.data_parse_native(JSON_PARSE),
            Some((9, "parse_raw")) => self.data_parse_native(TOML_PARSE),
            Some((24, "parse_raw")) => self.data_parse_native(YAML_PARSE),
            Some((20, name)) => self.format_native(name),
            Some((26, "call_with_diagnostics")) => self.capture_diagnostics(),
            Some((26, "build_time_active")) => self.build_time_active_native(),
            Some((26, "publish_service_metadata")) => self.information_native(SERVICE_METADATA),
            Some((26, "publish_build_information")) => self.information_native(BUILD_INFORMATION),
            Some((26, "service_reply")) => self.service_reply_native(),
            Some((34, name @ ("message" | "with_message"))) => self.blame_native(name),
            Some((33, name)) => self.test_native(name),
            other => Err(format!("Wasm: native ABI not implemented: {other:?}")),
        }
    }
    fn build_time_active_native(&mut self) -> Result<u32, String> {
        let node = self.key.node;
        let args = self.mir.types[self.ty(node)?.index()].arguments.clone();
        let result = self.value_as(
            node,
            *args.last().ok_or("invalid build scope signature")?,
            SCALAR_BYTES,
        )?;
        self.extend([
            I::LocalGet(result),
            I::Call(BUILD_TIME_ACTIVE),
            I::I64ExtendI32U,
            I::I64Store(memory(DATA, 3)),
        ]);
        Ok(result)
    }

    fn information_native(&mut self, import: u32) -> Result<u32, String> {
        let node = self.key.node;
        let args = self.mir.types[self.ty(node)?.index()].arguments.clone();
        if args.len() != 3
            || args[..2]
                .iter()
                .any(|ty| self.mir.types[ty.index()].constructor != T::String)
            || self.mir.types[args[2].index()].constructor != T::Bool
        {
            return Err("Wasm: invalid Service metadata signature".into());
        }
        let name = self.parameter(0);
        let value = self.parameter(1);
        let result = self.value_as(node, args[2], SCALAR_BYTES)?;
        self.extend([
            I::LocalGet(result),
            I::LocalGet(name),
            I::LocalGet(value),
            I::Call(import),
            I::I64ExtendI32U,
            I::I64Store(memory(DATA, 3)),
        ]);
        Ok(result)
    }
}
