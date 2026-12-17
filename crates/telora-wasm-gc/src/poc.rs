//! Minimal WasmGC bytecode builders verifying Telora value/closure/tail-call/GC representations.
use wasm_encoder::{
    AbstractHeapType, BlockType, CodeSection, CompositeInnerType, CompositeType, ExportKind,
    ExportSection, FieldType, Function, FunctionSection, HeapType, ImportSection,
    Instruction as I, Module, RefType, StorageType, StructType, SubType, TypeSection, ValType,
};

fn ref_concrete(nullable: bool, index: u32) -> ValType {
    ValType::Ref(RefType {
        nullable,
        heap_type: HeapType::Concrete(index),
    })
}

fn ref_abstract(nullable: bool, ty: AbstractHeapType) -> ValType {
    ValType::Ref(RefType {
        nullable,
        heap_type: HeapType::Abstract { shared: false, ty },
    })
}

fn final_struct(fields: Vec<FieldType>) -> SubType {
    SubType {
        is_final: true,
        supertype_idx: None,
        composite_type: CompositeType {
            inner: CompositeInnerType::Struct(StructType {
                fields: fields.into_boxed_slice(),
            }),
            shared: false,
            descriptor: None,
            describes: None,
        },
    }
}

fn f_const(val: ValType) -> FieldType {
    FieldType {
        element_type: StorageType::Val(val),
        mutable: false,
    }
}

fn f_mut(val: ValType) -> FieldType {
    FieldType {
        element_type: StorageType::Val(val),
        mutable: true,
    }
}

/// Verifies: boxed scalars (with loc), byte-array string slices, records,
/// enum subtyping + ref.cast + br_table, and closure dispatch via return_call_ref.
pub fn build_value_and_closure_module() -> Vec<u8> {
    const TY_BYTES: u32 = 0;
    const TY_INT: u32 = 1;
    const TY_STR: u32 = 2;
    const TY_REC: u32 = 3;
    const TY_ENUM_BASE: u32 = 4;
    const TY_ENUM_EMPTY: u32 = 5;
    const TY_ENUM_INT: u32 = 6;
    const TY_CLOSURE_FN: u32 = 7;
    const TY_CLOSURE: u32 = 8;
    const TY_ENTRY_FN: u32 = 9;
    const TY_INVOKE_FN: u32 = 10;

    let mut types = TypeSection::new();
    // 0: Bytes = (array (mut i8))
    types.ty().array(&StorageType::I8, true);
    // 1: Int = (struct (field i64) (field i64))
    types.ty().struct_([f_const(ValType::I64), f_const(ValType::I64)]);
    // 2: Str = (struct (field i64) (field (ref $Bytes)) (field i32) (field i32))
    types.ty().struct_([
        f_const(ValType::I64),
        f_const(ref_concrete(false, TY_BYTES)),
        f_const(ValType::I32),
        f_const(ValType::I32),
    ]);
    // 3: Record = (struct (field i64) (field (ref $Int)) (field (ref $Str)))
    types.ty().struct_([
        f_const(ValType::I64),
        f_const(ref_concrete(false, TY_INT)),
        f_const(ref_concrete(false, TY_STR)),
    ]);
    // 4: EnumBase = (sub (struct (field i64) (field i32)))
    types.ty().subtype(&SubType {
        is_final: false,
        supertype_idx: None,
        composite_type: CompositeType {
            inner: CompositeInnerType::Struct(StructType {
                fields: vec![f_const(ValType::I64), f_const(ValType::I32)].into_boxed_slice(),
            }),
            shared: false,
            descriptor: None,
            describes: None,
        },
    });
    // 5: EnumEmpty = (sub final $EnumBase (struct i64 i32))
    types.ty().subtype(&SubType {
        is_final: true,
        supertype_idx: Some(TY_ENUM_BASE),
        composite_type: CompositeType {
            inner: CompositeInnerType::Struct(StructType {
                fields: vec![f_const(ValType::I64), f_const(ValType::I32)].into_boxed_slice(),
            }),
            shared: false,
            descriptor: None,
            describes: None,
        },
    });
    // 6: EnumInt = (sub final $EnumBase (struct i64 i32 (ref $Int)))
    types.ty().subtype(&SubType {
        is_final: true,
        supertype_idx: Some(TY_ENUM_BASE),
        composite_type: CompositeType {
            inner: CompositeInnerType::Struct(StructType {
                fields: vec![
                    f_const(ValType::I64),
                    f_const(ValType::I32),
                    f_const(ref_concrete(false, TY_INT)),
                ]
                .into_boxed_slice(),
            }),
            shared: false,
            descriptor: None,
            describes: None,
        },
    });
    // 7: ClosureFn = (func (param (ref null any) (ref $Int)) (result (ref null $Int)))
    types.ty().function(
        [
            ref_abstract(true, AbstractHeapType::Any),
            ref_concrete(false, TY_INT),
        ],
        [ref_concrete(true, TY_INT)],
    );
    // 8: Closure = (struct (field i64) (field (ref $ClosureFn)) (field (ref null any)))
    types.ty().struct_([
        f_const(ValType::I64),
        f_const(ref_concrete(false, TY_CLOSURE_FN)),
        f_const(ref_abstract(true, AbstractHeapType::Any)),
    ]);
    // 9: Entry = (func (param i64) (result i64))
    types.ty().function([ValType::I64], [ValType::I64]);
    // 10: InvokeClosure = (func (param (ref $Closure) (ref $Int)) (result (ref null $Int)))
    types.ty().function(
        [ref_concrete(false, TY_CLOSURE), ref_concrete(false, TY_INT)],
        [ref_concrete(true, TY_INT)],
    );

    let mut funcs = FunctionSection::new();
    funcs.function(TY_CLOSURE_FN); // fn 0: add_env(env, arg) -> Int
    funcs.function(TY_ENTRY_FN); // fn 1: eval_all(n) -> i64
    funcs.function(TY_INVOKE_FN); // fn 2: tail_invoke(closure, arg) -> return_call_ref

    let mut exports = ExportSection::new();
    exports.export("eval_all", ExportKind::Func, 1);

    let mut elems = wasm_encoder::ElementSection::new();
    elems.declared(wasm_encoder::Elements::Functions(std::borrow::Cow::Borrowed(&[0])));

    let mut code = CodeSection::new();

    // fn 0: env is (ref $Int), returns new $Int(loc=99, env.val + arg.val)
    let mut f0 = Function::new([(1, ref_concrete(false, TY_INT))]);
    f0.instruction(&I::I64Const(99));
    f0.instruction(&I::LocalGet(0));
    f0.instruction(&I::RefCastNonNull(HeapType::Concrete(TY_INT)));
    f0.instruction(&I::StructGet {
        struct_type_index: TY_INT,
        field_index: 1,
    });
    f0.instruction(&I::LocalGet(1));
    f0.instruction(&I::StructGet {
        struct_type_index: TY_INT,
        field_index: 1,
    });
    f0.instruction(&I::I64Add);
    f0.instruction(&I::StructNew(TY_INT));
    f0.instruction(&I::End);
    code.function(&f0);

    // fn 1: builds Record, matches EnumInt, dispatches Closure via call_ref
    let mut f1 = Function::new([
        (1, ref_concrete(false, TY_REC)),
        (1, ref_concrete(false, TY_ENUM_BASE)),
        (1, ref_concrete(false, TY_CLOSURE)),
        (1, ValType::I64),
    ]);
    // Record { loc: 1, int: Int(2, n), str: Str(3, b"hi", 0, 2) } -> local 1
    f1.instruction(&I::I64Const(1));
    f1.instruction(&I::I64Const(2));
    f1.instruction(&I::LocalGet(0));
    f1.instruction(&I::StructNew(TY_INT));
    f1.instruction(&I::I64Const(3));
    f1.instruction(&I::I32Const(b'h' as i32));
    f1.instruction(&I::I32Const(b'i' as i32));
    f1.instruction(&I::ArrayNewFixed {
        array_type_index: TY_BYTES,
        array_size: 2,
    });
    f1.instruction(&I::I32Const(0));
    f1.instruction(&I::I32Const(2));
    f1.instruction(&I::StructNew(TY_STR));
    f1.instruction(&I::StructNew(TY_REC));
    f1.instruction(&I::LocalSet(1));

    // EnumEmpty when n < 0, EnumInt otherwise -> local 2
    f1.instruction(&I::LocalGet(0));
    f1.instruction(&I::I64Const(0));
    f1.instruction(&I::I64LtS);
    f1.instruction(&I::If(BlockType::Result(ref_concrete(false, TY_ENUM_BASE))));
    f1.instruction(&I::I64Const(4));
    f1.instruction(&I::I32Const(0));
    f1.instruction(&I::StructNew(TY_ENUM_EMPTY));
    f1.instruction(&I::Else);
    f1.instruction(&I::I64Const(4));
    f1.instruction(&I::I32Const(1));
    f1.instruction(&I::LocalGet(1));
    f1.instruction(&I::StructGet {
        struct_type_index: TY_REC,
        field_index: 1,
    });
    f1.instruction(&I::StructNew(TY_ENUM_INT));
    f1.instruction(&I::End);
    f1.instruction(&I::LocalSet(2));

    // Match EnumBase via br_table -> extract i64 payload + str len into local 4
    f1.instruction(&I::Block(BlockType::Empty)); // $done
    f1.instruction(&I::Block(BlockType::Empty)); // $case1
    f1.instruction(&I::Block(BlockType::Empty)); // $case0
    f1.instruction(&I::LocalGet(2));
    f1.instruction(&I::StructGet {
        struct_type_index: TY_ENUM_BASE,
        field_index: 1,
    });
    f1.instruction(&I::BrTable((&[0]).into(), 1));
    f1.instruction(&I::End); // end $case0
    f1.instruction(&I::I64Const(0));
    f1.instruction(&I::LocalSet(4));
    f1.instruction(&I::Br(1)); // break $done
    f1.instruction(&I::End); // end $case1
    f1.instruction(&I::LocalGet(2));
    f1.instruction(&I::RefCastNonNull(HeapType::Concrete(TY_ENUM_INT)));
    f1.instruction(&I::StructGet {
        struct_type_index: TY_ENUM_INT,
        field_index: 2,
    });
    f1.instruction(&I::StructGet {
        struct_type_index: TY_INT,
        field_index: 1,
    });
    f1.instruction(&I::LocalGet(1));
    f1.instruction(&I::StructGet {
        struct_type_index: TY_REC,
        field_index: 2,
    });
    f1.instruction(&I::StructGet {
        struct_type_index: TY_STR,
        field_index: 3,
    });
    f1.instruction(&I::I64ExtendI32S);
    f1.instruction(&I::I64Add);
    f1.instruction(&I::LocalSet(4));
    f1.instruction(&I::End); // end $done

    // Closure { loc: 5, fn: ref.func 0, env: Int(6, 10) } -> local 3
    f1.instruction(&I::I64Const(5));
    f1.instruction(&I::RefFunc(0));
    f1.instruction(&I::I64Const(6));
    f1.instruction(&I::I64Const(10));
    f1.instruction(&I::StructNew(TY_INT));
    f1.instruction(&I::StructNew(TY_CLOSURE));
    f1.instruction(&I::LocalSet(3));

    // Call tail_invoke(closure, Int(7, local 4)), return res.val
    f1.instruction(&I::LocalGet(3));
    f1.instruction(&I::I64Const(7));
    f1.instruction(&I::LocalGet(4));
    f1.instruction(&I::StructNew(TY_INT));
    f1.instruction(&I::Call(2));
    f1.instruction(&I::RefCastNonNull(HeapType::Concrete(TY_INT)));
    f1.instruction(&I::StructGet {
        struct_type_index: TY_INT,
        field_index: 1,
    });
    f1.instruction(&I::End);
    code.function(&f1);

    // fn 2: tail_invoke(closure, arg) via return_call_ref
    let mut f2 = Function::new([]);
    f2.instruction(&I::LocalGet(0));
    f2.instruction(&I::StructGet {
        struct_type_index: TY_CLOSURE,
        field_index: 2,
    });
    f2.instruction(&I::LocalGet(1));
    f2.instruction(&I::LocalGet(0));
    f2.instruction(&I::StructGet {
        struct_type_index: TY_CLOSURE,
        field_index: 1,
    });
    f2.instruction(&I::ReturnCallRef(TY_CLOSURE_FN));
    f2.instruction(&I::End);
    code.function(&f2);

    let mut module = Module::new();
    module.section(&types);
    module.section(&funcs);
    module.section(&exports);
    module.section(&elems);
    module.section(&code);
    module.finish()
}

/// Verifies tail-call allocation loops (`return_call`) and cyclic object graph reclamation.
pub fn build_tail_call_and_cycle_module() -> Vec<u8> {
    const TY_INT: u32 = 0;
    const TY_NODE: u32 = 1;
    const TY_TAIL: u32 = 2;
    const TY_DRIVER: u32 = 3;

    let mut types = TypeSection::new();
    // Put Int and recursive Node cleanly in type section
    types.ty().rec([
        final_struct(vec![f_const(ValType::I64), f_const(ValType::I64)]), // 0: Int
        final_struct(vec![f_mut(ref_concrete(true, TY_NODE)), f_const(ValType::I64)]), // 1: Node
    ]);
    // 2: (i64, (ref $Int)) -> (ref $Int)
    types.ty().function(
        [ValType::I64, ref_concrete(false, TY_INT)],
        [ref_concrete(false, TY_INT)],
    );
    // 3: (i64) -> i64
    types.ty().function([ValType::I64], [ValType::I64]);

    let mut funcs = FunctionSection::new();
    funcs.function(TY_TAIL); // fn 0: tail_loop(n, acc) -> Int
    funcs.function(TY_DRIVER); // fn 1: run_tail_sum(n) -> i64
    funcs.function(TY_DRIVER); // fn 2: alloc_cycles(count) -> i64

    let mut exports = ExportSection::new();
    exports.export("run_tail_sum", ExportKind::Func, 1);
    exports.export("alloc_cycles", ExportKind::Func, 2);

    let mut code = CodeSection::new();

    // fn 0: if n == 0 { acc } else { tail_loop(n - 1, Int(0, acc.val + n)) }
    let mut f0 = Function::new([]);
    f0.instruction(&I::LocalGet(0));
    f0.instruction(&I::I64Eqz);
    f0.instruction(&I::If(BlockType::Empty));
    f0.instruction(&I::LocalGet(1));
    f0.instruction(&I::Return);
    f0.instruction(&I::End);
    f0.instruction(&I::LocalGet(0));
    f0.instruction(&I::I64Const(1));
    f0.instruction(&I::I64Sub);
    f0.instruction(&I::I64Const(0));
    f0.instruction(&I::LocalGet(1));
    f0.instruction(&I::StructGet {
        struct_type_index: TY_INT,
        field_index: 1,
    });
    f0.instruction(&I::LocalGet(0));
    f0.instruction(&I::I64Add);
    f0.instruction(&I::StructNew(TY_INT));
    f0.instruction(&I::ReturnCall(0));
    f0.instruction(&I::End);
    code.function(&f0);

    // fn 1: call tail_loop(n, Int(0, 0)), return .val
    let mut f1 = Function::new([]);
    f1.instruction(&I::LocalGet(0));
    f1.instruction(&I::I64Const(0));
    f1.instruction(&I::I64Const(0));
    f1.instruction(&I::StructNew(TY_INT));
    f1.instruction(&I::Call(0));
    f1.instruction(&I::StructGet {
        struct_type_index: TY_INT,
        field_index: 1,
    });
    f1.instruction(&I::End);
    code.function(&f1);

    // fn 2: loop `count` times creating 2-node reference cycles: a.next = b; b.next = a; sum += 1
    let mut f2 = Function::new([
        (1, ValType::I64),
        (1, ref_concrete(false, TY_NODE)),
        (1, ref_concrete(false, TY_NODE)),
    ]);
    f2.instruction(&I::I64Const(0));
    f2.instruction(&I::LocalSet(1));
    f2.instruction(&I::Loop(BlockType::Empty));
    f2.instruction(&I::LocalGet(0));
    f2.instruction(&I::I64Const(0));
    f2.instruction(&I::I64GtS);
    f2.instruction(&I::If(BlockType::Empty));
    // a = Node(null, 1)
    f2.instruction(&I::RefNull(HeapType::Concrete(TY_NODE)));
    f2.instruction(&I::I64Const(1));
    f2.instruction(&I::StructNew(TY_NODE));
    f2.instruction(&I::LocalSet(2));
    // b = Node(a, 2)
    f2.instruction(&I::LocalGet(2));
    f2.instruction(&I::I64Const(2));
    f2.instruction(&I::StructNew(TY_NODE));
    f2.instruction(&I::LocalSet(3));
    // a.next = b
    f2.instruction(&I::LocalGet(2));
    f2.instruction(&I::LocalGet(3));
    f2.instruction(&I::StructSet {
        struct_type_index: TY_NODE,
        field_index: 0,
    });
    // sum += 1; count -= 1; br loop
    f2.instruction(&I::LocalGet(1));
    f2.instruction(&I::I64Const(1));
    f2.instruction(&I::I64Add);
    f2.instruction(&I::LocalSet(1));
    f2.instruction(&I::LocalGet(0));
    f2.instruction(&I::I64Const(1));
    f2.instruction(&I::I64Sub);
    f2.instruction(&I::LocalSet(0));
    f2.instruction(&I::Br(1));
    f2.instruction(&I::End); // end if
    f2.instruction(&I::End); // end loop
    f2.instruction(&I::LocalGet(1));
    f2.instruction(&I::End);
    code.function(&f2);

    let mut module = Module::new();
    module.section(&types);
    module.section(&funcs);
    module.section(&exports);
    module.section(&code);
    module.finish()
}

/// Verifies Host <-> WasmGC interop (`regex_compile`, `regex_is_match`, `json_parse_int` returning nullable StructRef).
pub fn build_host_interop_module() -> Vec<u8> {
    const TY_BYTES: u32 = 0;
    const TY_INT: u32 = 1;
    const TY_RE_COMPILE: u32 = 2;
    const TY_RE_MATCH: u32 = 3;
    const TY_JSON_PARSE_INT: u32 = 4;
    const TY_RUN: u32 = 5;

    let mut types = TypeSection::new();
    // 0: Bytes = (array (mut i8))
    types.ty().array(&StorageType::I8, true);
    // 1: Int = (struct (field i64) (field i64)) -- final standalone rec group matches StructType::new!
    types.ty().struct_([f_const(ValType::I64), f_const(ValType::I64)]);
    // 2: ((ref array), i32, i32, i64) -> i32
    types.ty().function(
        [
            ref_abstract(false, AbstractHeapType::Array),
            ValType::I32,
            ValType::I32,
            ValType::I64,
        ],
        [ValType::I32],
    );
    // 3: (i32, (ref array), i32, i32) -> i32
    types.ty().function(
        [
            ValType::I32,
            ref_abstract(false, AbstractHeapType::Array),
            ValType::I32,
            ValType::I32,
        ],
        [ValType::I32],
    );
    // 4: ((ref array), i32, i32, i64) -> (ref null struct)
    types.ty().function(
        [
            ref_abstract(false, AbstractHeapType::Array),
            ValType::I32,
            ValType::I32,
            ValType::I64,
        ],
        [ref_abstract(true, AbstractHeapType::Struct)],
    );
    // 5: () -> i64
    types.ty().function([], [ValType::I64]);

    let mut imports = ImportSection::new();
    imports.import(
        "telora_host",
        "regex_compile",
        wasm_encoder::EntityType::Function(TY_RE_COMPILE),
    );
    imports.import(
        "telora_host",
        "regex_is_match",
        wasm_encoder::EntityType::Function(TY_RE_MATCH),
    );
    imports.import(
        "telora_host",
        "parse_int",
        wasm_encoder::EntityType::Function(TY_JSON_PARSE_INT),
    );

    let mut funcs = FunctionSection::new();
    funcs.function(TY_RUN); // fn 3 (imports are 0, 1, 2)

    let mut exports = ExportSection::new();
    exports.export("run_interop", ExportKind::Func, 3);

    let push_bytes = |f: &mut Function, s: &[u8]| {
        for &b in s {
            f.instruction(&I::I32Const(i32::from(b)));
        }
        f.instruction(&I::ArrayNewFixed {
            array_type_index: TY_BYTES,
            array_size: s.len() as u32,
        });
        f.instruction(&I::I32Const(0));
        f.instruction(&I::I32Const(s.len() as i32));
    };

    let mut f = Function::new([(1, ValType::I32), (1, ref_abstract(true, AbstractHeapType::Struct)), (1, ValType::I64)]);
    // 1. Compile regex "^code-[0-9]+$" -> local 0
    push_bytes(&mut f, b"^code-[0-9]+$");
    f.instruction(&I::I64Const(0));
    f.instruction(&I::Call(0));
    f.instruction(&I::LocalSet(0));

    // 2. Match "code-42" (expect 1) and "nope" (expect 0): m1*1000 + m2*100 -> 1000
    f.instruction(&I::LocalGet(0));
    push_bytes(&mut f, b"code-42");
    f.instruction(&I::Call(1));
    f.instruction(&I::I64ExtendI32S);
    f.instruction(&I::I64Const(1000));
    f.instruction(&I::I64Mul);

    f.instruction(&I::LocalGet(0));
    push_bytes(&mut f, b"nope");
    f.instruction(&I::Call(1));
    f.instruction(&I::I64ExtendI32S);
    f.instruction(&I::I64Const(100));
    f.instruction(&I::I64Mul);
    f.instruction(&I::I64Add);
    f.instruction(&I::LocalSet(2));

    // 3. json_parse_int("777") -> cast to (ref $Int) -> add .val (777)
    push_bytes(&mut f, b"777");
    f.instruction(&I::I64Const(12345));
    f.instruction(&I::Call(2));
    f.instruction(&I::RefCastNonNull(HeapType::Concrete(TY_INT)));
    f.instruction(&I::StructGet {
        struct_type_index: TY_INT,
        field_index: 1,
    });
    f.instruction(&I::LocalGet(2));
    f.instruction(&I::I64Add);
    f.instruction(&I::LocalSet(2));

    // 4. json_parse_int("bad") -> expect null (adds 100_000 on null)
    push_bytes(&mut f, b"bad");
    f.instruction(&I::I64Const(12346));
    f.instruction(&I::Call(2));
    f.instruction(&I::RefIsNull);
    f.instruction(&I::If(BlockType::Result(ValType::I64)));
    f.instruction(&I::I64Const(100_000));
    f.instruction(&I::Else);
    f.instruction(&I::I64Const(0));
    f.instruction(&I::End);
    f.instruction(&I::LocalGet(2));
    f.instruction(&I::I64Add);
    f.instruction(&I::End);

    let mut code = CodeSection::new();
    code.function(&f);

    let mut module = Module::new();
    module.section(&types);
    module.section(&imports);
    module.section(&funcs);
    module.section(&exports);
    module.section(&code);
    module.finish()
}
