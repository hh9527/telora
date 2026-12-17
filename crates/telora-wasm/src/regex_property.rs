//! Validate a regex-derived property against its statically known owner.
use crate::{abi::*, emit::Emitter};
use telora_core::{
    candidate_layout::State,
    mir::{TypeConstructor as T, TypeId},
};
use wasm_encoder::{Instruction as I, ValType};

impl Emitter<'_> {
    pub(crate) fn regex_parser_init(&mut self, index: usize) -> Result<u32, String> {
        let expr = self.mir.regex_parsers[index].regex_expr;
        let regex = self.expression(expr)?;
        self.regex_validate_parser(index, regex)?;
        Ok(regex)
    }

    pub(crate) fn regex_validate_parser(
        &mut self,
        index: usize,
        regex: u32,
    ) -> Result<(), String> {
        let binding = &self.mir.regex_parsers[index];
        let node = binding.decorator;
        let owner = binding.owner;
        if !matches!(
            self.mir.types[owner.index()].constructor,
            T::Nominal(_) | T::Record(_)
        ) || !matches!(
            &self.plan.layouts[owner.index()].layout,
            State::Known { shape } if shape.table == Some("RecordTable")
        ) {
            return self.regex_property_error(
                node,
                regex,
                "std/regex.parse_by requires a struct type",
            );
        }
        let regex_id = self.read32(regex, DATA);
        let packet = self.regex_contract_packet(owner)?;
        let error = self.local(ValType::I32);
        self.extend([
            I::I32Const(3),
            I::LocalGet(regex_id),
            I::LocalGet(packet),
            I::Call(REGEX),
            I::LocalSet(error),
            I::LocalGet(error),
            I::If(wasm_encoder::BlockType::Empty),
        ]);
        let message = self.text_span_value(self.string_type()?, error)?;
        let count = self.local(ValType::I32);
        self.extend([I::I32Const(1), I::LocalSet(count)]);
        self.report(node, message, regex, count, false);
        self.emit(I::End);
        Ok(())
    }

    fn regex_property_error(
        &mut self,
        node: telora_core::mir::HirId,
        subject: u32,
        message: &str,
    ) -> Result<(), String> {
        let message = self.text_as(node, self.string_type()?, message.as_bytes())?;
        let count = self.local(ValType::I32);
        self.extend([I::I32Const(1), I::LocalSet(count)]);
        self.report(node, message, subject, count, false);
        Ok(())
    }

    pub(crate) fn regex_contract_packet(&mut self, owner: TypeId) -> Result<u32, String> {
        let members = &self.plan.layouts[owner.index()]
            .object
            .as_ref()
            .ok_or("Wasm: struct contract missing")?
            .members;
        let packet = self.alloc(4 + members.len() as u32 * 12);
        self.store32(packet, 0, members.len() as u32);
        for (index, member) in members.iter().enumerate() {
            let mut ty =
                self.plan.layouts[member.type_id.ok_or("Wasm: contract field type missing")?].id();
            let optional = self.mir.types[ty.index()].constructor == T::Option;
            if optional {
                ty = self.mir.types[ty.index()].arguments[0];
            }
            let offset = 4 + index as u64 * 12;
            let name = self.text_as(self.key.node, self.string_type()?, member.name.as_bytes())?;
            self.extend([
                I::LocalGet(packet),
                I::LocalGet(name),
                I::I32Store(memory(offset, 2)),
            ]);
            self.store32(packet, offset + 4, u32::from(optional));
            if !self.plan.parser_evidence.contains_key(&ty) {
                return Err("Wasm: regex field lacks sealed FromStr evidence".into());
            }
            self.store32(packet, offset + 8, 1);
        }
        Ok(packet)
    }
}
