//! Array constructors C# has no syntax for: lower bounds, `T[*]`, and all levels of a jagged array
//! at once. The `System.Array` members are here too, for arrays with lower bounds. Each case is a generated assembly whose exit code must match on the CLR and the VM.
use crate::integration_tests_impl::{
    diff_harness::{clr_command, fixture_output},
    harness::TestHarness,
};
use dotnetdll::{binary::signature::encoded::ArrayShape, prelude::*};
use std::{fs, path::Path};

struct Program {
    resolution: Resolution<'static>,
    core: AssemblyRefIndex,
}

impl Program {
    fn new(name: &str) -> Self {
        let mut resolution = Resolution::new(Module::new(format!("{name}.dll")));
        resolution.assembly = Some(Assembly::new(name.to_string()));
        let core = resolution.push_assembly_reference(ExternalAssemblyReference::new("mscorlib"));
        Self { resolution, core }
    }

    fn system_type(&mut self, name: &'static str) -> TypeRefIndex {
        self.resolution
            .push_type_reference(ExternalTypeReference::new(
                Some("System".into()),
                name,
                ResolutionScope::Assembly(self.core),
            ))
    }

    /// A member of `array` whose parameters are `int32s` times `int32`, then `value` if any.
    fn member(
        &mut self,
        array: &MethodType,
        name: &'static str,
        int32s: usize,
        value: Option<MethodType>,
        returns: ReturnType<MethodType>,
    ) -> UserMethod {
        let parameters = std::iter::repeat_n(int32(), int32s)
            .chain(value)
            .map(Parameter::value)
            .collect();
        UserMethod::Reference(
            self.resolution
                .push_method_reference(ExternalMethodReference {
                    parent: MethodReferenceParent::Type(array.clone()),
                    name: name.into(),
                    signature: ManagedMethod::instance(returns, parameters),
                    attributes: vec![],
                }),
        )
    }

    fn constructor(&mut self, array: &MethodType, int32s: usize) -> UserMethod {
        self.member(array, ".ctor", int32s, None, ReturnType::VOID)
    }

    /// Writes the assembly with a `Main` that runs `instructions`, which leave its exit code on
    /// the stack. If `throws` names an exception, `Main` catches it and exits with 42 instead.
    fn write(
        mut self,
        mut instructions: Vec<Instruction>,
        throws: Option<&'static str>,
    ) -> Vec<u8> {
        let object = self.system_type("Object");
        let mut data_sections = vec![];
        if let Some(exception) = throws {
            let exception = self.system_type(exception);
            let handler = instructions.len() + 2;
            let done = handler + 4;
            instructions.extend([Instruction::StoreLocal(0), Instruction::Leave(done)]);
            instructions.extend([
                Instruction::Pop,
                Instruction::LoadConstantInt32(42),
                Instruction::StoreLocal(0),
                Instruction::Leave(done),
            ]);
            instructions.push(Instruction::LoadLocal(0));
            data_sections.push(body::DataSection::ExceptionHandlers(vec![
                body::Exception {
                    kind: body::ExceptionKind::TypedException(BaseType::class(exception).into()),
                    try_offset: 0,
                    try_length: handler,
                    handler_offset: handler,
                    handler_length: done - handler,
                },
            ]));
        }
        instructions.push(Instruction::Return);
        let program = self
            .resolution
            .push_type_definition(TypeDefinition::new(None, "Program"));
        self.resolution[program].set_extends(object);
        let main = self.resolution.push_method(
            program,
            Method::new(
                Accessibility::Public,
                ManagedMethod::static_member(ReturnType::value(int32()), vec![]),
                "Main",
                Some(body::Method {
                    data_sections,
                    ..body::Method::with_locals(
                        vec![
                            LocalVariable::new(int32()),
                            LocalVariable::new(MethodType::Base(Box::new(BaseType::Object))),
                        ],
                        instructions,
                    )
                }),
            ),
        );
        self.resolution.set_entry_point(main);
        self.resolution
            .write(WriteOptions {
                is_32_bit: false,
                is_executable: true,
            })
            .expect("write array fixture")
    }
}

fn int32() -> MethodType {
    MethodType::Base(Box::new(BaseType::Int32))
}

fn vector(element: MethodType) -> MethodType {
    MethodType::Base(Box::new(BaseType::Vector(vec![], element)))
}

fn general(rank: usize) -> MethodType {
    MethodType::Base(Box::new(BaseType::Array(
        int32(),
        ArrayShape {
            rank,
            sizes: vec![],
            lower_bounds: vec![],
        },
    )))
}

fn constants(values: &[i32]) -> impl Iterator<Item = Instruction> {
    values
        .iter()
        .map(|&value| Instruction::LoadConstantInt32(value))
        .collect::<Vec<_>>()
        .into_iter()
}

fn call(method: UserMethod) -> Instruction {
    Instruction::Call {
        tail_call: false,
        param0: MethodSource::User(method),
    }
}

fn call_virtual(method: UserMethod) -> Instruction {
    Instruction::CallVirtual {
        skip_null_check: false,
        param0: MethodSource::User(method),
    }
}

/// Runs the assembly on the CLR and the VM and expects `expected` from both.
fn check(name: &str, bytes: Vec<u8>, expected: u8) {
    let harness = TestHarness::get();
    let reference = harness.ensure_dll(Path::new("tests/fixtures/arrays/array_0.cs"));
    let dir = std::env::temp_dir().join(format!("dotnet-rs-{name}-{}", std::process::id()));
    fs::create_dir_all(&dir).expect("create fixture directory");
    let dll = dir.join(format!("{name}.dll"));
    fs::write(&dll, bytes).expect("write array fixture");
    fs::copy(
        reference.with_extension("runtimeconfig.json"),
        dll.with_extension("runtimeconfig.json"),
    )
    .expect("copy runtime configuration");
    let clr = fixture_output(&mut clr_command(&dll), "CLR");
    assert_eq!(
        clr.status.code(),
        Some(i32::from(expected)),
        "CLR {name}: {}",
        String::from_utf8_lossy(&clr.stderr)
    );
    let (vm_exit, vm_stdout) = harness.run_cli(&dll);
    assert_eq!(vm_exit, expected, "VM {name}: {vm_stdout}");
    fs::remove_dir_all(dir).expect("remove fixture directory");
}

/// `int32[5..6, -1..1]`: indices count from the lower bounds in all three element accessors.
#[test]
fn lower_bound_constructor_offsets_element_access() {
    let mut program = Program::new("array_lower_bounds");
    let array = general(2);
    let constructor = program.constructor(&array, 4);
    let set = program.member(&array, "Set", 2, Some(int32()), ReturnType::VOID);
    let get = program.member(&array, "Get", 2, None, ReturnType::value(int32()));
    let address = program.member(&array, "Address", 2, None, ReturnType::reference(int32()));
    let lower_bound = program.member(&array, "GetLowerBound", 1, None, ReturnType::value(int32()));

    let mut code: Vec<_> = constants(&[5, 2, -1, 3]).collect();
    code.push(Instruction::NewObject(constructor));
    // The five calls below take one copy each.
    code.extend(std::iter::repeat_n(Instruction::Duplicate, 4));
    code.extend(constants(&[6, 1, 30]));
    code.push(call(set));
    code.extend(constants(&[5, -1]));
    code.push(call(address));
    code.extend([
        Instruction::LoadConstantInt32(7),
        Instruction::StoreIndirect {
            param0: StoreType::Int32,
            unaligned: None,
            volatile: false,
        },
    ]);
    // a.Get(6, 1) + a.Get(5, -1) + a.GetLowerBound(0)
    code.extend(constants(&[6, 1]));
    code.push(call_virtual(get));
    code.push(Instruction::StoreLocal(0));
    code.extend(constants(&[5, -1]));
    code.push(call(get));
    code.extend([
        Instruction::LoadLocal(0),
        Instruction::Add,
        Instruction::StoreLocal(0),
    ]);
    code.push(Instruction::LoadConstantInt32(0));
    code.push(call_virtual(lower_bound));
    code.extend([Instruction::LoadLocal(0), Instruction::Add]);
    check("array_lower_bounds", program.write(code, None), 42);
}

#[test]
fn lower_bound_constructor_failures() {
    for (name, exception, bounds, indices) in [
        (
            "array_below_lower_bound",
            "IndexOutOfRangeException",
            [5, 2, -1, 3],
            [4, 0],
        ),
        (
            "array_zero_below_lower_bound",
            "IndexOutOfRangeException",
            [5, 2, -1, 3],
            [0, 0],
        ),
        (
            "array_above_upper_bound",
            "IndexOutOfRangeException",
            [5, 2, -1, 3],
            [5, 2],
        ),
        (
            "array_negative_length",
            "OverflowException",
            [5, 2, -1, -3],
            [5, 0],
        ),
        (
            "array_upper_bound_overflow",
            "ArgumentOutOfRangeException",
            [i32::MAX, 2, 0, 1],
            [i32::MAX, 0],
        ),
        (
            "array_too_large",
            "OutOfMemoryException",
            [1, 65536, 1, 65536],
            [1, 1],
        ),
    ] {
        let mut program = Program::new(name);
        let array = general(2);
        let constructor = program.constructor(&array, 4);
        let get = program.member(&array, "Get", 2, None, ReturnType::value(int32()));
        let mut code: Vec<_> = constants(&bounds).collect();
        code.push(Instruction::NewObject(constructor));
        code.extend(constants(&indices));
        code.push(call(get));
        check(name, program.write(code, Some(exception)), 42);
    }
}

/// `T[*]::.ctor` with lower bound 0 makes a vector; with any other it does not.
#[test]
fn one_dimensional_constructor_makes_a_vector_at_lower_bound_zero() {
    for (name, arguments, is_vector) in [
        ("array_star_length", &[3][..], 1),
        ("array_star_zero", &[0, 3], 1),
        ("array_star_one", &[1, 3], 0),
    ] {
        let mut program = Program::new(name);
        let constructor = program.constructor(&general(1), arguments.len());
        let mut code: Vec<_> = constants(arguments).collect();
        code.extend([
            Instruction::NewObject(constructor),
            Instruction::IsInstance(vector(int32())),
            Instruction::LoadNull,
            Instruction::CompareGreater(NumberSign::Unsigned),
        ]);
        check(name, program.write(code, None), is_vector);
    }
}

/// `int32[][]::.ctor(3, 14)` allocates the three inner vectors as well, and
/// `int32[][]::.ctor(3)` leaves them null.
#[test]
fn jagged_constructor_allocates_the_nested_vectors() {
    let jagged = vector(vector(int32()));
    let get_inner = |program: &mut Program| {
        let inner = ReturnType::value(vector(int32()));
        program.member(&jagged, "Get", 1, None, inner)
    };

    let mut program = Program::new("array_jagged_two_lengths");
    let constructor = program.constructor(&jagged, 2);
    let get = get_inner(&mut program);
    let mut code: Vec<_> = constants(&[3, 14]).collect();
    code.extend([
        Instruction::NewObject(constructor),
        Instruction::LoadConstantInt32(2),
        call(get),
        Instruction::LoadLength,
        Instruction::Convert(ConversionType::Int32),
    ]);
    check("array_jagged_two_lengths", program.write(code, None), 14);

    let mut program = Program::new("array_jagged_one_length");
    let constructor = program.constructor(&jagged, 1);
    let get = get_inner(&mut program);
    let mut code: Vec<_> = constants(&[3]).collect();
    code.extend([
        Instruction::NewObject(constructor),
        Instruction::LoadConstantInt32(2),
        call(get),
        Instruction::LoadNull,
        Instruction::CompareEqual,
    ]);
    check("array_jagged_one_length", program.write(code, None), 1);

    // An outer length of zero leaves the inner one unchecked.
    for (name, lengths, throws, expected) in [
        (
            "array_jagged_negative",
            [3, -1],
            Some("OverflowException"),
            42,
        ),
        ("array_jagged_zero_negative", [0, -1], None, 0),
    ] {
        let mut program = Program::new(name);
        let constructor = program.constructor(&jagged, 2);
        let mut code: Vec<_> = constants(&lengths).collect();
        code.extend([
            Instruction::NewObject(constructor),
            Instruction::LoadLength,
            Instruction::Convert(ConversionType::Int32),
        ]);
        check(name, program.write(code, throws), expected);
    }
}

/// The members of `System.Array` count from the lower bound of `int32[5..7]`: each case stores
/// 1, 2 and 3 and leaves a number that only the right index gives.
#[test]
fn array_members_count_from_the_lower_bound() {
    for (name, members, expected) in [
        // GetValue(6)
        ("array_bound_get_value", Members::GetValue(6), 2),
        ("array_bound_index_of", Members::Search("IndexOf", 3), 7),
        (
            "array_bound_last_index_of",
            Members::Search("LastIndexOf", 1),
            5,
        ),
        // A search that finds nothing returns the lower bound minus 1.
        ("array_bound_not_found", Members::Search("IndexOf", 9), 4),
        (
            "array_bound_binary_search",
            Members::Search("BinarySearch", 2),
            6,
        ),
        ("array_bound_reverse", Members::ReverseThenGetValue(5), 3),
        ("array_bound_clear", Members::ClearThenSum(6, 1), 4),
        ("array_bound_copy", Members::CopyThenGetValue(5, 6, 7), 2),
    ] {
        check(name, members.program(name).write(None), expected);
    }
    for (name, members, exception) in [
        (
            "array_bound_get_value_zero",
            Members::GetValue(0),
            "IndexOutOfRangeException",
        ),
        (
            "array_bound_clear_zero",
            Members::ClearThenSum(4, 1),
            "IndexOutOfRangeException",
        ),
        (
            "array_bound_copy_zero",
            Members::CopyThenGetValue(4, 5, 5),
            "ArgumentOutOfRangeException",
        ),
    ] {
        check(name, members.program(name).write(Some(exception)), 42);
    }
}

/// What a case does with the array in local 1.
#[derive(Clone, Copy)]
enum Members {
    GetValue(i32),
    /// A static `(Array, object) : int32` member, called with a boxed value.
    Search(&'static str, i32),
    ReverseThenGetValue(i32),
    /// `Clear(array, index, length)`, then the sum of the elements.
    ClearThenSum(i32, i32),
    /// Copies two elements from one index to another, then reads at a third.
    CopyThenGetValue(i32, i32, i32),
}

struct MembersProgram {
    program: Program,
    code: Vec<Instruction>,
}

impl MembersProgram {
    fn write(self, throws: Option<&'static str>) -> Vec<u8> {
        self.program.write(self.code, throws)
    }
}

impl Members {
    fn program(self, name: &str) -> MembersProgram {
        let mut program = Program::new(name);
        let system_array: MethodType = BaseType::class(program.system_type("Array")).into();
        let object = || MethodType::Base(Box::new(BaseType::Object));
        let int32_type = program.system_type("Int32");
        let int32_box: MethodType = BaseType::valuetype(int32_type).into();

        let vector_of_bounds = general(1);
        let constructor = program.constructor(&vector_of_bounds, 2);
        let set = program.member(&vector_of_bounds, "Set", 1, Some(int32()), ReturnType::VOID);
        let get_value = program.member(
            &system_array,
            "GetValue",
            1,
            None,
            ReturnType::value(object()),
        );
        let mut static_member = |name: &'static str, parameters: Vec<MethodType>, returns| {
            UserMethod::Reference(program.resolution.push_method_reference(
                ExternalMethodReference {
                    parent: MethodReferenceParent::Type(system_array.clone()),
                    name: name.into(),
                    signature: ManagedMethod::static_member(
                        returns,
                        parameters.into_iter().map(Parameter::value).collect(),
                    ),
                    attributes: vec![],
                },
            ))
        };
        let read = |index| {
            [
                Instruction::LoadLocal(1),
                Instruction::LoadConstantInt32(index),
                call_virtual(get_value),
                Instruction::UnboxIntoValue(int32_box.clone()),
            ]
        };

        let mut code: Vec<_> = constants(&[5, 3]).collect();
        code.extend([
            Instruction::NewObject(constructor),
            Instruction::StoreLocal(1),
        ]);
        for (index, value) in [(5, 1), (6, 2), (7, 3)] {
            code.push(Instruction::LoadLocal(1));
            code.extend(constants(&[index, value]));
            code.push(call(set));
        }
        match self {
            Self::GetValue(index) => code.extend(read(index)),
            Self::Search(member, value) => {
                let search = static_member(
                    member,
                    vec![system_array.clone(), object()],
                    ReturnType::value(int32()),
                );
                code.extend([
                    Instruction::LoadLocal(1),
                    Instruction::LoadConstantInt32(value),
                    Instruction::BoxValue(int32_box.clone()),
                    call(search),
                ]);
            }
            Self::ReverseThenGetValue(index) => {
                let reverse =
                    static_member("Reverse", vec![system_array.clone()], ReturnType::VOID);
                code.extend([Instruction::LoadLocal(1), call(reverse)]);
                code.extend(read(index));
            }
            Self::ClearThenSum(index, length) => {
                let clear = static_member(
                    "Clear",
                    vec![system_array.clone(), int32(), int32()],
                    ReturnType::VOID,
                );
                code.push(Instruction::LoadLocal(1));
                code.extend(constants(&[index, length]));
                code.push(call(clear));
                code.extend(read(5));
                for index in [6, 7] {
                    code.extend(read(index));
                    code.push(Instruction::Add);
                }
            }
            Self::CopyThenGetValue(from, to, index) => {
                let copy = static_member(
                    "Copy",
                    vec![
                        system_array.clone(),
                        int32(),
                        system_array.clone(),
                        int32(),
                        int32(),
                    ],
                    ReturnType::VOID,
                );
                code.extend([
                    Instruction::LoadLocal(1),
                    Instruction::LoadConstantInt32(from),
                ]);
                code.extend([
                    Instruction::LoadLocal(1),
                    Instruction::LoadConstantInt32(to),
                ]);
                code.extend([Instruction::LoadConstantInt32(2), call(copy)]);
                code.extend(read(index));
            }
        }
        MembersProgram { program, code }
    }
}
