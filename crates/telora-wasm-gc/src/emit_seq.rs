//! Fused WasmGC execution of std::seq / std::sink pipeline plans.
use crate::{
    emit::Emitter,
    types::{TY_BOOL, ref_concrete},
};
use telora_core::mir::{TypeConstructor as T, TypeId};
use wasm_encoder::{BlockType, Instruction as I, ValType};

#[derive(Clone)]
struct SeqStage {
    kind: String,
    callback: u32,
    callback_ty: TypeId,
    output: TypeId,
}

enum SeqConsumer {
    Both {
        left: Box<Self>,
        right: Box<Self>,
        output: TypeId,
    },
    Adapt {
        stage: SeqStage,
        next: Box<Self>,
    },
    Leaf {
        kind: String,
        output: TypeId,
        callback: Option<(u32, TypeId)>,
        state: u32,
        done: u32,
        count: u32,
        capacity: u32,
    },
}

impl Emitter<'_> {
    fn sequence_name(&self, ty: TypeId, module: u32) -> Result<String, String> {
        let T::Nominal(id) = self.mir.types[ty.index()].constructor else {
            return Err("WasmGC: sequence plan requires a trusted nominal type".into());
        };
        let symbol = &self.mir.symbols[id.index()];
        let admitted = symbol
            .module
            .and_then(|m| self.mir.modules[m.index()].native.as_ref());
        if admitted.map(|m| m.id) != Some(module) {
            return Err("WasmGC: sequence plan is not declared by std::seq/std::sink".into());
        }
        Ok(symbol.name.clone())
    }

    fn sequence_field(&mut self, value: u32, ty: TypeId, name: &str) -> Result<(u32, TypeId), String> {
        let lay = &self.types.layouts[ty.index()];
        let struct_w = lay
            .wasm_type
            .ok_or("WasmGC: sequence plan lacks struct layout")?;
        let idx = lay
            .field_names
            .iter()
            .position(|f| f == name)
            .ok_or_else(|| format!("WasmGC: missing sequence plan field {name}"))?;
        let field_ty = lay.field_types[idx];
        let out = self.local_val(field_ty);
        self.push_local(value);
        self.extend([
            I::StructGet {
                struct_type_index: struct_w,
                field_index: idx as u32 + 1,
            },
            I::LocalSet(out),
        ]);
        Ok((out, field_ty))
    }

    fn sequence_stage(&mut self, value: u32, ty: TypeId, kind: String) -> Result<SeqStage, String> {
        let (callback, callback_ty) = self.sequence_field(value, ty, "callback")?;
        let output = *self.mir.types[callback_ty.index()]
            .arguments
            .last()
            .ok_or("WasmGC: sequence callback has no result")?;
        Ok(SeqStage {
            kind,
            callback,
            callback_ty,
            output,
        })
    }

    fn sequence_source(
        &mut self,
        value: u32,
        ty: TypeId,
        stages: &mut Vec<SeqStage>,
        depth: usize,
    ) -> Result<(u32, TypeId), String> {
        if depth > 128 {
            return Err("WasmGC: sequence plan nesting exceeds 128".into());
        }
        if self.sequence_name(ty, 36)? != "Seq" {
            return Err("WasmGC: expected Seq plan".into());
        }
        let (plan, plan_ty) = self.sequence_field(value, ty, "plan")?;
        if self.mir.types[plan_ty.index()].constructor == T::Array {
            return Ok((plan, plan_ty));
        }
        let kind = self.sequence_name(plan_ty, 36)?;
        if !matches!(kind.as_str(), "Map" | "Filter" | "FilterMap") {
            return Err("WasmGC: unsupported sequence stage".into());
        }
        let (source, source_ty) = self.sequence_field(plan, plan_ty, "source")?;
        let base = self.sequence_source(source, source_ty, stages, depth + 1)?;
        stages.push(self.sequence_stage(plan, plan_ty, kind)?);
        Ok(base)
    }

    fn sequence_consumer(
        &mut self,
        value: u32,
        ty: TypeId,
        depth: usize,
    ) -> Result<SeqConsumer, String> {
        if depth > 128 {
            return Err("WasmGC: consumer plan nesting exceeds 128".into());
        }
        if self.sequence_name(ty, 37)? != "Sink" {
            return Err("WasmGC: expected Sink plan".into());
        }
        let args = self.mir.types[ty.index()].arguments.clone();
        let (input, output) = (args[0], args[1]);
        let (plan, plan_ty) = self.sequence_field(value, ty, "plan")?;
        let kind = self.sequence_name(plan_ty, 37)?;
        if kind == "Both" {
            let (left, left_ty) = self.sequence_field(plan, plan_ty, "left")?;
            let left = Box::new(self.sequence_consumer(left, left_ty, depth + 1)?);
            let (right, right_ty) = self.sequence_field(plan, plan_ty, "right")?;
            let right = Box::new(self.sequence_consumer(right, right_ty, depth + 1)?);
            return Ok(SeqConsumer::Both {
                left,
                right,
                output,
            });
        }
        if matches!(kind.as_str(), "Map" | "Filter" | "FilterMap") {
            let stage = self.sequence_stage(plan, plan_ty, kind)?;
            let (next, next_ty) = self.sequence_field(plan, plan_ty, "downstream")?;
            return Ok(SeqConsumer::Adapt {
                stage,
                next: Box::new(self.sequence_consumer(next, next_ty, depth + 1)?),
            });
        }
        let callback = if matches!(kind.as_str(), "Fold" | "Any" | "All" | "Find") {
            let (cb, cb_ty) = self.sequence_field(plan, plan_ty, "callback")?;
            Some((cb, cb_ty))
        } else {
            None
        };
        let done = self.local(ValType::I32);
        let count = self.local(ValType::I32);
        let capacity = self.local(ValType::I32);
        self.extend([
            I::I32Const(0),
            I::LocalSet(done),
            I::I32Const(0),
            I::LocalSet(count),
            I::I32Const(0),
            I::LocalSet(capacity),
        ]);
        let state = match kind.as_str() {
            "Collect" => {
                let arr_w = self.types.layouts[output.index()]
                    .backing_arr
                    .ok_or("WasmGC: Collect Array lacks backing array")?;
                let back = self.local(ref_concrete(true, arr_w));
                self.extend([
                    I::I32Const(0),
                    I::ArrayNewDefault(arr_w),
                    I::LocalSet(back),
                ]);
                back
            }
            "Count" => {
                let c = self.local(ValType::I64);
                self.extend([I::I64Const(0), I::LocalSet(c)]);
                c
            }
            "Any" | "All" => {
                let b = self.local(ValType::I32);
                self.extend([I::I32Const(i32::from(kind == "All")), I::LocalSet(b)]);
                b
            }
            "Find" => self.local_val(input),
            "Fold" => {
                let (initial, init_ty) = self.sequence_field(plan, plan_ty, "initial")?;
                let initial = self.adapt(self.key.node, init_ty, output, initial)?;
                let st = self.local_val(output);
                self.push_local_raw(initial);
                self.emit(I::LocalSet(st));
                st
            }
            _ => return Err("WasmGC: unsupported consumer plan".into()),
        };
        Ok(SeqConsumer::Leaf {
            kind,
            output,
            callback,
            state,
            done,
            count,
            capacity,
        })
    }

    pub fn native_sequence_compute(&mut self) -> Result<u32, String> {
        let args = self.mir.types[self.ty(self.key.node)?.index()]
            .arguments
            .clone();
        let source = self.param(0);
        let sink = self.param(1);
        let mut stages = Vec::new();
        let (array, array_ty) = self.sequence_source(source, args[0], &mut stages, 0)?;
        let elem_ty = self.mir.types[array_ty.index()].arguments[0];
        let (view_w, arr_w, start, len) = self.array_len_parts(array, array_ty);
        let back = self.local(ref_concrete(true, arr_w));
        self.push_local(array);
        self.extend([
            I::StructGet {
                struct_type_index: view_w,
                field_index: 1,
            },
            I::LocalSet(back),
        ]);
        let consumer = self.sequence_consumer(sink, args[1], 0)?;

        let index = self.local(ValType::I32);
        self.extend([
            I::I32Const(0),
            I::LocalSet(index),
            I::Block(BlockType::Empty),
            I::Loop(BlockType::Empty),
            I::LocalGet(index),
            I::LocalGet(len),
            I::I32GeU,
            I::BrIf(1),
        ]);
        self.consumer_done(&consumer);
        self.emit(I::BrIf(1));

        let mut item = self.local_val(elem_ty);
        self.push_local(back);
        self.extend([
            I::LocalGet(start),
            I::LocalGet(index),
            I::I32Add,
            I::ArrayGet(arr_w),
            I::LocalSet(item),
        ]);
        let mut guards = 0;
        for stage in &stages {
            let (value, guarded) = self.sequence_transform(stage, item)?;
            item = value;
            guards += usize::from(guarded);
        }
        self.consumer_step(&consumer, item)?;
        for _ in 0..guards {
            self.emit(I::End);
        }
        self.extend([
            I::LocalGet(index),
            I::I32Const(1),
            I::I32Add,
            I::LocalSet(index),
            I::Br(0),
            I::End,
            I::End,
        ]);
        self.consumer_finish(&consumer)
    }

    fn sequence_transform(&mut self, stage: &SeqStage, item: u32) -> Result<(u32, bool), String> {
        let result = self.invoke_closure(self.key.node, stage.callback, &[item], stage.callback_ty)?;
        match stage.kind.as_str() {
            "Map" => Ok((result, false)),
            "Filter" => {
                self.push_local(result);
                self.extend([
                    I::StructGet {
                        struct_type_index: TY_BOOL,
                        field_index: 1,
                    },
                    I::If(BlockType::Empty),
                ]);
                Ok((item, true))
            }
            "FilterMap" => {
                let base_w = self
                    .types
                    .wasm_type(stage.output)
                    .ok_or("WasmGC: FilterMap Option lacks wasm_type")?;
                self.push_local(result);
                self.extend([
                    I::StructGet {
                        struct_type_index: base_w,
                        field_index: 1,
                    },
                    I::I32Const(1),
                    I::I32Eq,
                    I::If(BlockType::Empty),
                ]);
                let payload = self.enum_payload(stage.output, 1, result)?;
                Ok((payload, true))
            }
            _ => Err("WasmGC: unsupported sequence transform".into()),
        }
    }

    fn consumer_done(&mut self, consumer: &SeqConsumer) {
        match consumer {
            SeqConsumer::Both { left, right, .. } => {
                self.consumer_done(left);
                self.consumer_done(right);
                self.emit(I::I32And);
            }
            SeqConsumer::Adapt { next, .. } => self.consumer_done(next),
            SeqConsumer::Leaf { done, .. } => self.emit(I::LocalGet(*done)),
        }
    }

    fn consumer_step(&mut self, consumer: &SeqConsumer, item: u32) -> Result<(), String> {
        self.consumer_done(consumer);
        self.extend([I::I32Eqz, I::If(BlockType::Empty)]);
        match consumer {
            SeqConsumer::Both { left, right, .. } => {
                self.consumer_step(left, item)?;
                self.consumer_step(right, item)?;
            }
            SeqConsumer::Adapt { stage, next } => {
                let (value, guarded) = self.sequence_transform(stage, item)?;
                self.consumer_step(next, value)?;
                if guarded {
                    self.emit(I::End);
                }
            }
            SeqConsumer::Leaf {
                kind,
                output,
                callback,
                state,
                done,
                count,
                capacity,
                ..
            } => match kind.as_str() {
                "Collect" => {
                    let arr_w = self.types.layouts[output.index()]
                        .backing_arr
                        .ok_or("WasmGC: Collect Array lacks backing array")?;
                    self.sequence_append(*state, *count, *capacity, arr_w, item);
                }
                "Count" => {
                    self.extend([
                        I::LocalGet(*state),
                        I::I64Const(1),
                        I::I64Add,
                        I::LocalSet(*state),
                    ]);
                }
                "Fold" => {
                    let (cb, cb_ty) = callback.unwrap();
                    let result = self.invoke_closure(self.key.node, cb, &[*state, item], cb_ty)?;
                    let ret_ty = *self.mir.types[cb_ty.index()].arguments.last().unwrap();
                    let result = self.adapt(self.key.node, ret_ty, *output, result)?;
                    self.push_local_raw(result);
                    self.emit(I::LocalSet(*state));
                }
                "Any" | "All" | "Find" => {
                    let (cb, cb_ty) = callback.unwrap();
                    let result = self.invoke_closure(self.key.node, cb, &[item], cb_ty)?;
                    self.push_local(result);
                    self.emit(I::StructGet {
                        struct_type_index: TY_BOOL,
                        field_index: 1,
                    });
                    if kind == "All" {
                        self.emit(I::I32Eqz);
                    }
                    self.emit(I::If(BlockType::Empty));
                    self.extend([I::I32Const(1), I::LocalSet(*done)]);
                    if kind == "Find" {
                        self.push_local_raw(item);
                        self.emit(I::LocalSet(*state));
                    } else {
                        self.extend([I::I32Const(i32::from(kind == "Any")), I::LocalSet(*state)]);
                    }
                    self.emit(I::End);
                }
                _ => unreachable!(),
            },
        }
        self.emit(I::End);
        Ok(())
    }

    fn sequence_append(&mut self, back: u32, count: u32, capacity: u32, arr_w: u32, item: u32) {
        let new_cap = self.local(ValType::I32);
        let dbl = self.local(ValType::I32);
        let nback = self.local(ref_concrete(true, arr_w));
        self.extend([
            I::LocalGet(count),
            I::LocalGet(capacity),
            I::I32Eq,
            I::If(BlockType::Empty),
            I::LocalGet(capacity),
            I::I32Const(1),
            I::I32Shl,
            I::LocalTee(dbl),
            I::I32Const(4),
            I::I32GtU,
            I::If(BlockType::Result(ValType::I32)),
            I::LocalGet(dbl),
            I::Else,
            I::I32Const(4),
            I::End,
            I::LocalTee(new_cap),
            I::ArrayNewDefault(arr_w),
            I::LocalSet(nback),
        ]);
        self.push_local(nback);
        self.emit(I::I32Const(0));
        self.push_local(back);
        self.extend([
            I::I32Const(0),
            I::LocalGet(count),
            I::ArrayCopy {
                array_type_index_dst: arr_w,
                array_type_index_src: arr_w,
            },
        ]);
        self.push_local(nback);
        self.extend([
            I::LocalSet(back),
            I::LocalGet(new_cap),
            I::LocalSet(capacity),
            I::End,
        ]);
        self.push_local(back);
        self.emit(I::LocalGet(count));
        self.push_local(item);
        self.extend([
            I::ArraySet(arr_w),
            I::LocalGet(count),
            I::I32Const(1),
            I::I32Add,
            I::LocalSet(count),
        ]);
    }

    fn consumer_finish(&mut self, consumer: &SeqConsumer) -> Result<u32, String> {
        let node = self.key.node;
        match consumer {
            SeqConsumer::Both {
                left,
                right,
                output,
            } => {
                let l = self.consumer_finish(left)?;
                let r = self.consumer_finish(right)?;
                self.build_struct_from_locals(node, *output, &[l, r])
            }
            SeqConsumer::Adapt { next, .. } => self.consumer_finish(next),
            SeqConsumer::Leaf {
                kind,
                output,
                state,
                done,
                count,
                ..
            } => match kind.as_str() {
                "Collect" => {
                    let zero = self.local(ValType::I32);
                    self.extend([I::I32Const(0), I::LocalSet(zero)]);
                    self.finish_array_view(node, *output, *state, zero, *count)
                }
                "Count" => self.scalar_int_from(node, *state),
                "Any" | "All" => self.scalar_bool_from(node, *state),
                "Find" => {
                    let result = self.local_val(*output);
                    self.extend([I::LocalGet(*done), I::If(BlockType::Empty)]);
                    let found = self.enum_value(node, *output, 1, Some(*state))?;
                    self.push_local_raw(found);
                    self.extend([I::LocalSet(result), I::Else]);
                    let missing = self.enum_value(node, *output, 0, None)?;
                    self.push_local_raw(missing);
                    self.extend([I::LocalSet(result), I::End]);
                    Ok(result)
                }
                "Fold" => Ok(*state),
                _ => unreachable!(),
            },
        }
    }
}
