//! Two threads access one storage location, one through the owner's path and one through an
//! integer address.
//!
//! Each test builds an assembly with two methods. `Owner` creates the storage, forms a managed
//! pointer to it, publishes the address as a native integer in a static and then reads and
//! writes through the managed pointer. `Alias` takes the integer and reads and writes through
//! it. The two loops run with no ordering between them other than the transfer guard, so under
//! Miri a VM path that omits the guard is reported as a data race. Miri explores one schedule
//! a run and reported the race in four of seven runs with the mutex disabled, so each thread
//! also counts the guards it acquired for exposed storage, which debug builds record. That
//! count fails on every run if a loop access skips the lock. Natively each thread also counts
//! the values it reads that neither thread wrote whole.
//!
//! The threads hand the address over through the `Stage` static before the loops start. The
//! loops themselves touch no static, so that no lock but the guard orders them.
use super::*;
use crate::{
    pointer_provenance_tests::{
        get_mock_loader, ldind, local, new_static_field, push_test_value_type, stind,
    },
    state::SharedGlobalState,
    test_utils::{parameterless_i32_signature, test_gc_handle},
};
use dotnet_types::{TypeDescription, generics::GenericLookup, members::MethodDescription};
use dotnet_value::StackValue;
use dotnetdll::{
    prelude::*,
    resolved::{il::Alignment, members::Method},
};
use std::{collections::HashMap, thread};

/// Accesses each thread makes in its loop.
const ROUNDS: i32 = if cfg!(miri) { 6 } else { 4000 };
/// What the owner writes. Every byte either thread writes is 1 or 2, so a read of bytes from
/// both threads still passes [`FOREIGN_BITS`].
const OWNER_VALUE: i32 = 0x0101_0101;
const ALIAS_VALUE: i32 = 0x0202_0202;
const ALIAS_WIDE_VALUE: i64 = 0x0202_0202_0202_0202;
/// Bits that no byte written by either thread has set.
const FOREIGN_BITS: i32 = 0xFCFC_FCFCu32 as i32;

const POINTER: u16 = 0;
const INDEX: u16 = 1;
const BAD: u16 = 2;
/// First local a storage kind may use for itself.
const KIND: u16 = 3;

enum Item {
    Op(Instruction),
    Label(&'static str),
    Goto(&'static str),
    IfEqual(&'static str),
    IfLess(&'static str),
    IfAtLeast(&'static str),
}

/// Instructions with named branch targets.
#[derive(Default)]
struct Code(Vec<Item>);

impl Code {
    fn op(&mut self, instruction: Instruction) -> &mut Self {
        self.0.push(Item::Op(instruction));
        self
    }

    fn ops(&mut self, instructions: impl IntoIterator<Item = Instruction>) -> &mut Self {
        self.0.extend(instructions.into_iter().map(Item::Op));
        self
    }

    fn item(&mut self, item: Item) -> &mut Self {
        self.0.push(item);
        self
    }

    fn finish(self) -> Vec<Instruction> {
        let mut targets = HashMap::new();
        let mut index = 0;
        for item in &self.0 {
            match item {
                Item::Label(name) => {
                    targets.insert(*name, index);
                }
                _ => index += 1,
            }
        }
        self.0
            .into_iter()
            .filter_map(|item| {
                Some(match item {
                    Item::Op(instruction) => instruction,
                    Item::Label(_) => return None,
                    Item::Goto(name) => Instruction::Branch(targets[name]),
                    Item::IfEqual(name) => Instruction::BranchEqual(targets[name]),
                    Item::IfLess(name) => {
                        Instruction::BranchLess(NumberSign::Signed, targets[name])
                    }
                    Item::IfAtLeast(name) => {
                        Instruction::BranchGreaterOrEqual(NumberSign::Signed, targets[name])
                    }
                })
            })
            .collect()
    }
}

#[derive(Clone, Copy)]
struct Statics {
    /// The address the owner publishes, a native integer.
    address: FieldSource,
    /// 1: the address is published. 2: the alias has it. 3: both threads start their
    /// accesses. 4: the alias has finished, so the owner may release the storage.
    stage: FieldSource,
}

fn load_static(field: FieldSource) -> Instruction {
    Instruction::LoadStaticField {
        param0: field,
        volatile: false,
    }
}

fn store_static(field: FieldSource) -> Instruction {
    Instruction::StoreStaticField {
        param0: field,
        volatile: false,
    }
}

fn set_stage(code: &mut Code, statics: Statics, stage: i32) {
    code.op(Instruction::LoadConstantInt32(stage))
        .op(store_static(statics.stage));
}

/// Spins until the stage is at least `stage`. The stage only rises, so a thread that looks
/// late still sees that the step it waits for has passed.
fn await_stage(code: &mut Code, statics: Statics, stage: i32, label: &'static str) {
    code.item(Item::Label(label))
        .op(load_static(statics.stage))
        .op(Instruction::LoadConstantInt32(stage))
        .item(Item::IfLess(label));
}

/// `ROUNDS` times: write through the pointer in local 0, read an `int32` back through it and
/// count the read in local 2 if it has a bit neither thread writes.
fn access_loop(code: &mut Code, write: Vec<Instruction>, read: Instruction) {
    code.item(Item::Label("loop"))
        .op(Instruction::LoadLocal(INDEX))
        .op(Instruction::LoadConstantInt32(ROUNDS))
        .item(Item::IfAtLeast("done"))
        .op(Instruction::LoadLocal(POINTER))
        .ops(write)
        .op(Instruction::LoadLocal(POINTER))
        .op(read)
        .op(Instruction::LoadConstantInt32(FOREIGN_BITS))
        .op(Instruction::And)
        .op(Instruction::LoadConstantInt32(0))
        .item(Item::IfEqual("whole"))
        .op(Instruction::LoadLocal(BAD))
        .op(Instruction::LoadConstantInt32(1))
        .op(Instruction::Add)
        .op(Instruction::StoreLocal(BAD))
        .item(Item::Label("whole"))
        .op(Instruction::LoadLocal(INDEX))
        .op(Instruction::LoadConstantInt32(1))
        .op(Instruction::Add)
        .op(Instruction::StoreLocal(INDEX))
        .item(Item::Goto("loop"))
        .item(Item::Label("done"));
}

/// How the thread holding the integer address writes, against the owner's aligned `int32`.
#[derive(Clone, Copy)]
enum Alias {
    /// An aligned `int32` at the same address.
    SameWidth,
    /// An `int64` that covers the owner's `int32` and the four bytes after it.
    Wider,
    /// An `int32` one byte into the owner's.
    Misaligned,
}

impl Alias {
    fn write(self) -> Vec<Instruction> {
        match self {
            Alias::SameWidth => vec![
                Instruction::LoadConstantInt32(ALIAS_VALUE),
                stind(StoreType::Int32),
            ],
            Alias::Wider => vec![
                Instruction::LoadConstantInt64(ALIAS_WIDE_VALUE),
                stind(StoreType::Int64),
            ],
            Alias::Misaligned => vec![
                Instruction::LoadConstantInt32(ALIAS_VALUE),
                Instruction::StoreIndirect {
                    param0: StoreType::Int32,
                    unaligned: Some(Alignment::Byte),
                    volatile: false,
                },
            ],
        }
    }

    fn read(self) -> Instruction {
        match self {
            Alias::SameWidth | Alias::Wider => ldind(LoadType::Int32),
            Alias::Misaligned => Instruction::LoadIndirect {
                param0: LoadType::Int32,
                unaligned: Some(Alignment::Byte),
                volatile: false,
            },
        }
    }
}

/// Eight bytes of storage of one kind: the locals it adds after local 2, the type of the
/// pointer local, and the instructions that leave a pointer to the storage on the stack.
struct Storage {
    locals: Vec<LocalVariable>,
    pointer: LocalVariable,
    form: Vec<Instruction>,
}

fn byref_local(base: BaseType<MethodType>) -> LocalVariable {
    LocalVariable::Variable {
        custom_modifiers: vec![],
        pinned: false,
        by_ref: true,
        var_type: MethodType::Base(Box::new(base)),
    }
}

fn int32_type() -> MethodType {
    MethodType::Base(Box::new(BaseType::Int32))
}

fn element_address() -> Instruction {
    Instruction::LoadElementAddress {
        skip_type_check: false,
        skip_range_check: false,
        skip_null_check: false,
        param0: int32_type(),
    }
}

fn new_pair() -> [Instruction; 2] {
    [
        Instruction::LoadConstantInt32(2),
        Instruction::NewArray(int32_type()),
    ]
}

fn instance_field(res: &mut Resolution<'static>, _: TypeIndex) -> Storage {
    let (holder, holder_type, first) = push_test_value_type(res, "Holder", false, false);
    res.push_field(
        holder,
        Field {
            static_member: false,
            ..new_static_field("G", BaseType::<MemberType>::Int32)
        },
    );
    let boxed = MethodType::Base(Box::new(holder_type.clone()));
    Storage {
        locals: vec![local(holder_type), local(BaseType::Object)],
        pointer: byref_local(BaseType::Int32),
        form: vec![
            Instruction::LoadLocal(KIND),
            Instruction::BoxValue(boxed.clone()),
            Instruction::StoreLocal(KIND + 1),
            Instruction::LoadLocal(KIND + 1),
            Instruction::UnboxIntoAddress {
                param0: boxed,
                skip_type_check: false,
            },
            Instruction::LoadFieldAddress(first),
        ],
    }
}

fn array_element(_: &mut Resolution<'static>, _: TypeIndex) -> Storage {
    let [length, allocate] = new_pair();
    Storage {
        locals: vec![local(BaseType::Object)],
        pointer: byref_local(BaseType::Int32),
        form: vec![
            length,
            allocate,
            Instruction::StoreLocal(KIND),
            Instruction::LoadLocal(KIND),
            Instruction::LoadConstantInt32(0),
            element_address(),
        ],
    }
}

fn static_field(res: &mut Resolution<'static>, program: TypeIndex) -> Storage {
    let slot = FieldSource::Definition(res.push_field(
        program,
        new_static_field("Slot", BaseType::<MemberType>::Int64),
    ));
    Storage {
        locals: vec![],
        pointer: byref_local(BaseType::Int64),
        form: vec![Instruction::LoadStaticFieldAddress(slot)],
    }
}

fn homed_local(_: &mut Resolution<'static>, _: TypeIndex) -> Storage {
    Storage {
        locals: vec![local(BaseType::Int64)],
        pointer: byref_local(BaseType::Int64),
        form: vec![Instruction::LoadLocalAddress(KIND)],
    }
}

fn stack_block(_: &mut Resolution<'static>, _: TypeIndex) -> Storage {
    Storage {
        locals: vec![],
        pointer: local(BaseType::IntPtr),
        form: vec![
            Instruction::LoadConstantInt32(8),
            Instruction::Convert(ConversionType::UIntPtr),
            Instruction::LocalMemoryAllocate,
        ],
    }
}

fn counters() -> [LocalVariable; 2] {
    [local(BaseType::Int32), local(BaseType::Int32)]
}

fn owner_write() -> Vec<Instruction> {
    vec![
        Instruction::LoadConstantInt32(OWNER_VALUE),
        stind(StoreType::Int32),
    ]
}

/// The owner reaches the storage through a managed pointer and the alias through its address.
fn pointer_and_address(
    storage: fn(&mut Resolution<'static>, TypeIndex) -> Storage,
    alias: Alias,
) -> impl FnOnce(&mut Resolution<'static>, TypeIndex, Statics) -> [body::Method; 2] {
    move |res, program, statics| {
        let storage = storage(res, program);

        let mut owner = Code::default();
        owner
            .ops(storage.form)
            .op(Instruction::StoreLocal(POINTER))
            .op(Instruction::LoadLocal(POINTER))
            .op(Instruction::Convert(ConversionType::UIntPtr))
            .op(store_static(statics.address));
        set_stage(&mut owner, statics, 1);
        await_stage(&mut owner, statics, 2, "alias has the address");
        set_stage(&mut owner, statics, 3);
        access_loop(&mut owner, owner_write(), ldind(LoadType::Int32));
        await_stage(&mut owner, statics, 4, "alias has finished");
        owner
            .op(Instruction::LoadLocal(BAD))
            .op(Instruction::Return);
        let mut owner_locals = vec![storage.pointer];
        owner_locals.extend(counters());
        owner_locals.extend(storage.locals);

        let mut other = Code::default();
        await_stage(&mut other, statics, 1, "address is published");
        other.op(load_static(statics.address));
        if matches!(alias, Alias::Misaligned) {
            other
                .op(Instruction::LoadConstantInt32(1))
                .op(Instruction::Add);
        }
        other.op(Instruction::StoreLocal(POINTER));
        set_stage(&mut other, statics, 2);
        await_stage(&mut other, statics, 3, "owner is starting");
        access_loop(&mut other, alias.write(), alias.read());
        set_stage(&mut other, statics, 4);
        other
            .op(Instruction::LoadLocal(BAD))
            .op(Instruction::Return);
        let mut other_locals = vec![local(BaseType::IntPtr)];
        other_locals.extend(counters());

        [
            make_test_method!(max_stack: 4, instructions: owner.finish(), locals: owner_locals),
            make_test_method!(max_stack: 4, instructions: other.finish(), locals: other_locals),
        ]
    }
}

/// The first thread allocates an array, publishes the reference and then uses the element's
/// integer address. The second thread reaches the element through a managed pointer formed from
/// the reference, which belongs to the first thread's arena.
fn address_and_foreign_pointer(
    res: &mut Resolution<'static>,
    program: TypeIndex,
    statics: Statics,
) -> [body::Method; 2] {
    let array = FieldSource::Definition(res.push_field(
        program,
        new_static_field(
            "Array",
            BaseType::<MemberType>::Vector(vec![], MemberType::Base(Box::new(BaseType::Int32))),
        ),
    ));
    let [length, allocate] = new_pair();

    let mut first = Code::default();
    first
        .ops([length, allocate])
        .op(Instruction::StoreLocal(KIND))
        .op(Instruction::LoadLocal(KIND))
        .op(store_static(array))
        .op(Instruction::LoadLocal(KIND))
        .op(Instruction::LoadConstantInt32(0))
        .op(element_address())
        .op(Instruction::Convert(ConversionType::UIntPtr))
        .op(Instruction::StoreLocal(POINTER));
    set_stage(&mut first, statics, 1);
    await_stage(&mut first, statics, 2, "other thread has the array");
    set_stage(&mut first, statics, 3);
    access_loop(&mut first, owner_write(), ldind(LoadType::Int32));
    await_stage(&mut first, statics, 4, "other thread has finished");
    first
        .op(Instruction::LoadLocal(BAD))
        .op(Instruction::Return);
    let mut first_locals = vec![local(BaseType::IntPtr)];
    first_locals.extend(counters());
    first_locals.push(local(BaseType::Object));

    let mut second = Code::default();
    await_stage(&mut second, statics, 1, "array is published");
    second
        .op(load_static(array))
        .op(Instruction::LoadConstantInt32(0))
        .op(element_address())
        .op(Instruction::StoreLocal(POINTER));
    set_stage(&mut second, statics, 2);
    await_stage(&mut second, statics, 3, "first thread is starting");
    access_loop(
        &mut second,
        Alias::SameWidth.write(),
        Alias::SameWidth.read(),
    );
    set_stage(&mut second, statics, 4);
    second
        .op(Instruction::LoadLocal(BAD))
        .op(Instruction::Return);
    let mut second_locals = vec![byref_local(BaseType::Int32)];
    second_locals.extend(counters());

    [
        make_test_method!(max_stack: 4, instructions: first.finish(), locals: first_locals),
        make_test_method!(max_stack: 4, instructions: second.finish(), locals: second_locals),
    ]
}

fn method_of(ty: TypeDescription, name: &str) -> MethodDescription {
    let index = ty
        .definition()
        .methods
        .iter()
        .position(|method| method.name == name)
        .unwrap();
    MethodDescription::new(
        ty,
        GenericLookup::default(),
        MethodMemberIndex::Method(index),
    )
}

/// What one thread's method did.
#[derive(Debug)]
struct Outcome {
    /// The method's `int32` result.
    result: i32,
    /// Guards the thread acquired for exposed storage while the method ran.
    exposed_transfers: u64,
}

/// Runs `method` on this thread in an arena of its own.
fn run(shared: Arc<SharedGlobalState>, method: MethodDescription) -> Outcome {
    let before = exposed_transfers_on_this_thread();
    let result = run_to_result(shared, method);
    Outcome {
        result,
        exposed_transfers: exposed_transfers_on_this_thread() - before,
    }
}

#[cfg(debug_assertions)]
use dotnet_utils::sync::transfer::exposed_transfers_on_this_thread;

/// Release builds keep no count, so the tests there check only the values read.
#[cfg(not(debug_assertions))]
fn exposed_transfers_on_this_thread() -> u64 {
    0
}

fn run_to_result(shared: Arc<SharedGlobalState>, method: MethodDescription) -> i32 {
    let mut executor = Executor::new(Arc::clone(&shared));
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — engine is the live arena root and the handle
                // stays within this mutation.
                let handle = unsafe { test_gc_handle(gc, engine) };
                let info = shared
                    .caches
                    .get_method_info(method, &Default::default(), Arc::clone(&shared))
                    .unwrap();
                engine
                    .ves_context(handle)
                    .entrypoint_frame(info, Default::default(), vec![])
                    .unwrap();
            });
        })
        .unwrap();
    loop {
        let pause = executor.with_arena(run_to_pause).unwrap();
        match pause {
            Pause::Returned(value) => return value,
            Pause::NativeCall(call, detail) => executor.run_native_call(call, detail).unwrap(),
        }
    }
}

/// Why a thread stopped running managed code.
enum Pause {
    Returned(i32),
    /// Native code runs while the arena is not borrowed.
    NativeCall(dotnet_pinvoke::NativeCall, dotnet_profiler::Detail),
}

/// The other thread's progress bounds the waits, not a step count: a thread that fails
/// panics, and the test then fails on its join.
fn run_to_pause(arena: &mut GCArena) -> Pause {
    loop {
        let pause = arena.mutate_root(|gc, engine| {
            // SAFETY: F1.GcHandleRooted — engine is the live arena root and the handle stays
            // within this mutation.
            let handle = unsafe { test_gc_handle(gc, engine) };
            match engine.step_outcome(handle) {
                // The outcome carries the exit code, which is the low byte of the result.
                DriverOutcome::Completed(_) => {
                    match engine.stack.execution.evaluation_stack.pop() {
                        StackValue::Int32(value) => Some(Pause::Returned(value)),
                        other => panic!("expected an int32 result, got {other:?}"),
                    }
                }
                DriverOutcome::NativeCall(call, detail) => Some(Pause::NativeCall(call, detail)),
                DriverOutcome::HostFailure(error) => panic!("Execution error: {error}"),
                DriverOutcome::UnhandledManagedException(exception) => {
                    panic!("Unexpected managed exception: {exception}")
                }
                DriverOutcome::Runnable
                | DriverOutcome::Parked(_)
                | DriverOutcome::SafepointRequested => None,
            }
        });
        match pause {
            Some(pause) => return pause,
            None => thread::yield_now(),
        }
    }
}

/// Builds an assembly whose program type has the two statics and the methods `build` returns,
/// named in order by `names`.
fn assemble<const N: usize>(
    name: &str,
    names: [&'static str; N],
    build: impl FnOnce(&mut Resolution<'static>, TypeIndex, Statics) -> [body::Method; N],
) -> (Arc<SharedGlobalState>, [MethodDescription; N]) {
    let loader = get_mock_loader();
    let shared = Arc::new(SharedGlobalState::new(loader.clone()));
    let (mut res, _, program) = make_test_assembly!(
        format!("{name}.dll"),
        format!("{name}Assembly"),
        format!("{name}Type")
    );
    let statics = Statics {
        address: FieldSource::Definition(res.push_field(
            program,
            new_static_field("Address", BaseType::<MemberType>::IntPtr),
        )),
        stage: FieldSource::Definition(res.push_field(
            program,
            new_static_field("Stage", BaseType::<MemberType>::Int32),
        )),
    };
    let bodies = build(&mut res, program, statics);
    for (method, body) in names.into_iter().zip(bodies) {
        res.push_method(
            program,
            Method::new(
                Accessibility::Public,
                parameterless_i32_signature(),
                method,
                Some(body),
            ),
        );
    }
    let ty = TypeDescription::new(loader.register_owned_assembly(res), program);
    (shared, names.map(|method| method_of(ty, method)))
}

/// Runs the two methods `build` returns on two threads. Neither may read a value with bytes
/// that no thread wrote, and each must have taken the transfer lock for every access in its
/// loop: the storage is exposed before the loops start.
fn race(
    name: &str,
    build: impl FnOnce(&mut Resolution<'static>, TypeIndex, Statics) -> [body::Method; 2],
) {
    let (shared, methods) = assemble(name, ["First", "Second"], build);
    let [first, second] = methods.map(|method| {
        let shared = Arc::clone(&shared);
        thread::spawn(move || run(shared, method))
    });
    for outcome in [first.join().unwrap(), second.join().unwrap()] {
        assert_eq!(outcome.result, 0, "reads with bytes neither thread wrote");
        if cfg!(debug_assertions) {
            // One write and one read a round.
            assert!(
                outcome.exposed_transfers >= 2 * ROUNDS as u64,
                "an access in the loop took no transfer lock: {outcome:?}"
            );
        }
    }
}

macro_rules! storage_kinds {
    ($($kind:ident),+) => {$(
        mod $kind {
            use super::*;

            #[test]
            fn same_width() {
                race(
                    concat!(stringify!($kind), "Same"),
                    pointer_and_address($kind, Alias::SameWidth),
                );
            }

            #[test]
            fn wider_alias() {
                race(
                    concat!(stringify!($kind), "Wider"),
                    pointer_and_address($kind, Alias::Wider),
                );
            }

            #[test]
            fn misaligned_alias() {
                race(
                    concat!(stringify!($kind), "Misaligned"),
                    pointer_and_address($kind, Alias::Misaligned),
                );
            }
        }
    )+};
}

storage_kinds!(
    instance_field,
    array_element,
    static_field,
    homed_local,
    stack_block
);

#[test]
fn pointer_from_another_arena() {
    race("ForeignPointer", address_and_foreign_pointer);
}

/// What a method does with its managed pointer before it writes through it.
#[cfg(debug_assertions)]
#[derive(Clone, Copy, Debug)]
enum Use {
    /// Nothing.
    Nothing,
    /// Compares it with itself.
    Compare,
    /// Subtracts it from itself, which reads no address: the result is the difference of two
    /// offsets into one block.
    SubtractSelf,
    /// `conv.u`.
    ConvertUnsigned,
    /// `conv.i`.
    ConvertSigned,
    /// Stores it in a native-integer static.
    StoreStatic,
    /// Subtracts a managed pointer into another object from it.
    SubtractOther,
    /// `Unsafe.ByteOffset` to a managed pointer four bytes further into the same block.
    ByteOffsetWithin,
    /// `Unsafe.ByteOffset` from it to a managed pointer into another object.
    ByteOffsetToOther,
    /// `Unsafe.ByteOffset` to it from a managed pointer into another object.
    ByteOffsetFromOther,
    /// `Unsafe.AsPointer`.
    AsPointer,
    /// Passes it to a native function as a `ref` argument.
    PassToNative,
    /// Passes the object in this local, which holds the storage, to a native function.
    PassObjectToNative(u16),
}

/// A pointer into a new array.
#[cfg(debug_assertions)]
fn other_pointer() -> [Instruction; 4] {
    let [length, allocate] = new_pair();
    [
        length,
        allocate,
        Instruction::LoadConstantInt32(0),
        element_address(),
    ]
}

/// A call to the `int32` instantiation of a generic `System.Runtime.CompilerServices.Unsafe`
/// method. The VM knows the method by its name and signature and runs its own implementation.
#[cfg(debug_assertions)]
fn call_unsafe(
    res: &mut Resolution<'static>,
    program: TypeIndex,
    name: &'static str,
    references: usize,
    returns: BaseType<MethodType>,
) -> Instruction {
    let mut definition =
        TypeDefinition::new(Some("System.Runtime.CompilerServices".into()), "Unsafe");
    definition.extends = res[program].extends.clone();
    let definition = res.push_type_definition(definition);
    let mut method = Method::new(
        Accessibility::Public,
        ManagedMethod::static_member(
            ReturnType::value(returns.into()),
            vec![Parameter::reference(MethodType::MethodGeneric(0)); references],
        ),
        name,
        None,
    );
    method.generic_parameters = vec![generic::Method::new("T")];
    let method = res.push_method(definition, method);
    Instruction::call(GenericMethodInstantiation::new(method, vec![int32_type()]))
}

/// A call to libc's `strlen`, declared to take `argument`. The storage is zeroed when the
/// call runs, so `strlen` reads one byte of it.
#[cfg(debug_assertions)]
fn call_strlen(
    res: &mut Resolution<'static>,
    program: TypeIndex,
    argument: Parameter<MethodType>,
) -> Instruction {
    let libc = res.push_module_reference(ExternalModuleReference::new("libc.so.6"));
    let mut strlen = Method::new(
        Accessibility::Public,
        ManagedMethod::static_member(ReturnType::value(BaseType::UIntPtr.into()), vec![argument]),
        "strlen",
        None,
    );
    strlen.pinvoke = Some(PInvoke::new(libc, "strlen"));
    Instruction::call(res.push_method(program, strlen))
}

#[cfg(debug_assertions)]
impl Use {
    fn instructions(
        self,
        res: &mut Resolution<'static>,
        program: TypeIndex,
        statics: Statics,
    ) -> Vec<Instruction> {
        let pointer = Instruction::LoadLocal(POINTER);
        match self {
            Use::Nothing => vec![],
            Use::Compare => vec![
                pointer.clone(),
                pointer,
                Instruction::CompareEqual,
                Instruction::Pop,
            ],
            Use::SubtractSelf => vec![
                pointer.clone(),
                pointer,
                Instruction::Subtract,
                Instruction::Pop,
            ],
            Use::ConvertUnsigned => vec![
                pointer,
                Instruction::Convert(ConversionType::UIntPtr),
                Instruction::Pop,
            ],
            Use::ConvertSigned => vec![
                pointer,
                Instruction::Convert(ConversionType::IntPtr),
                Instruction::Pop,
            ],
            Use::StoreStatic => vec![pointer, store_static(statics.address)],
            Use::SubtractOther => {
                let mut code = vec![pointer];
                code.extend(other_pointer());
                code.extend([Instruction::Subtract, Instruction::Pop]);
                code
            }
            Use::ByteOffsetWithin => vec![
                pointer.clone(),
                pointer,
                Instruction::LoadConstantInt32(4),
                Instruction::Add,
                call_unsafe(res, program, "ByteOffset", 2, BaseType::IntPtr),
                Instruction::Pop,
            ],
            Use::ByteOffsetToOther => {
                let mut code = vec![pointer];
                code.extend(other_pointer());
                code.extend([
                    call_unsafe(res, program, "ByteOffset", 2, BaseType::IntPtr),
                    Instruction::Pop,
                ]);
                code
            }
            Use::ByteOffsetFromOther => {
                let mut code = other_pointer().to_vec();
                code.extend([
                    pointer,
                    call_unsafe(res, program, "ByteOffset", 2, BaseType::IntPtr),
                    Instruction::Pop,
                ]);
                code
            }
            Use::AsPointer => vec![
                pointer,
                call_unsafe(res, program, "AsPointer", 1, BaseType::VOID_PTR),
                Instruction::Pop,
            ],
            Use::PassToNative => vec![
                pointer,
                call_strlen(res, program, Parameter::reference(int32_type())),
                Instruction::Pop,
            ],
            Use::PassObjectToNative(object) => vec![
                Instruction::LoadLocal(object),
                call_strlen(res, program, Parameter::value(BaseType::Object.into())),
                Instruction::Pop,
            ],
        }
    }
}

/// Runs a method that forms a managed pointer to `storage`, uses it as `used` says and then
/// writes and reads through it. Returns the guards it acquired for exposed storage.
#[cfg(debug_assertions)]
fn exposed_transfers_after(
    name: &str,
    storage: fn(&mut Resolution<'static>, TypeIndex) -> Storage,
    used: Use,
) -> u64 {
    let (shared, [method]) = assemble(name, ["Only"], |res, program, statics| {
        let storage = storage(res, program);
        let mut locals = vec![storage.pointer];
        locals.extend(counters());
        locals.extend(storage.locals);

        let mut code = Code::default();
        code.ops(storage.form)
            .op(Instruction::StoreLocal(POINTER))
            .ops(used.instructions(res, program, statics))
            .op(Instruction::LoadLocal(POINTER))
            .ops(owner_write())
            .op(Instruction::LoadLocal(POINTER))
            .op(ldind(LoadType::Int32))
            .op(Instruction::LoadConstantInt32(OWNER_VALUE))
            .op(Instruction::Subtract)
            .op(Instruction::Return);
        [make_test_method!(max_stack: 4, instructions: code.finish(), locals: locals)]
    });
    let outcome = run(shared, method);
    assert_eq!(outcome.result, 0, "the method read back what it wrote");
    outcome.exposed_transfers
}

#[cfg(debug_assertions)]
fn assert_exposes(
    name: &str,
    storage: fn(&mut Resolution<'static>, TypeIndex) -> Storage,
    used: Use,
) {
    assert!(
        exposed_transfers_after(name, storage, used) >= 2,
        "{used:?} issues an address, so the write and the read lock"
    );
}

/// Storage stays unexposed, and its owner's accesses take no lock, until an address for it
/// is issued as an integer or to native code. Each way of issuing one sets the flag.
#[cfg(debug_assertions)]
macro_rules! exposure_of {
    ($($kind:ident),+) => {$(
        mod $kind {
            use super::super::*;

            #[test]
            fn set_only_when_an_address_is_issued() {
                for used in [
                    Use::Nothing,
                    Use::Compare,
                    Use::SubtractSelf,
                    Use::ByteOffsetWithin,
                ] {
                    assert_eq!(
                        exposed_transfers_after(stringify!($kind), $kind, used),
                        0,
                        "{used:?} issues no address"
                    );
                }
                for used in [
                    Use::ConvertUnsigned,
                    Use::ConvertSigned,
                    Use::StoreStatic,
                    Use::SubtractOther,
                    Use::ByteOffsetToOther,
                    Use::ByteOffsetFromOther,
                    Use::AsPointer,
                ] {
                    assert_exposes(stringify!($kind), $kind, used);
                }
            }

            #[test]
            #[cfg_attr(any(miri, feature = "fuzzing"), ignore = "loads and calls libc")]
            fn set_by_a_native_ref_argument() {
                assert_exposes(stringify!($kind), $kind, Use::PassToNative);
            }
        }
    )+};
}

#[cfg(debug_assertions)]
mod exposure {
    use super::*;

    exposure_of!(instance_field, array_element, static_field, homed_local);

    /// The box is the second local [`super::instance_field`] adds.
    #[test]
    #[cfg_attr(any(miri, feature = "fuzzing"), ignore = "loads and calls libc")]
    fn set_by_a_native_box_argument() {
        assert_exposes(
            "BoxArgument",
            super::instance_field,
            Use::PassObjectToNative(KIND + 1),
        );
    }

    /// The array is the first local [`super::array_element`] adds.
    #[test]
    #[cfg_attr(any(miri, feature = "fuzzing"), ignore = "loads and calls libc")]
    fn set_by_a_native_array_argument() {
        assert_exposes(
            "ArrayArgument",
            super::array_element,
            Use::PassObjectToNative(KIND),
        );
    }
}

/// `stind.i` of a managed pointer is invalid IL, and the VM rejects it with a message that
/// formats the operand. Formatting reads the object the pointer refers to, so the operand has
/// to be decoded before the transfer guard is taken.
#[test]
#[should_panic(expected = "Unexpected managed exception")]
fn rejected_operand_is_decoded_before_the_guard() {
    let (shared, [method]) = assemble("RejectedOperand", ["Only"], |res, program, _| {
        let storage = array_element(res, program);
        let mut locals = vec![storage.pointer];
        locals.extend(counters());
        locals.extend(storage.locals);
        let scratch = locals.len() as u16;
        locals.push(local(BaseType::IntPtr));

        let mut code = Code::default();
        code.ops(storage.form)
            .op(Instruction::StoreLocal(POINTER))
            .op(Instruction::LoadLocalAddress(scratch))
            .op(Instruction::LoadLocal(POINTER))
            .op(stind(StoreType::IntPtr))
            .op(Instruction::LoadConstantInt32(0))
            .op(Instruction::Return);
        [make_test_method!(max_stack: 4, instructions: code.finish(), locals: locals)]
    });
    run(shared, method);
}
