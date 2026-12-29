//! Classification of runtime-async methods (`MethodImplAttributes.Async`, 0x2000) and their
//! invocation. The C# compiler refuses the flag on a hand-attributed
//! method (CS9330), so the methods here are built as metadata.

use crate::{state::SharedGlobalState, test_utils::parameterless_i32_signature};
use dotnet_assemblies::AssemblyLoader;
use dotnet_types::{
    TypeDescription,
    error::{TypeResolutionError, VmError},
    generics::GenericLookup,
    members::MethodDescription,
};
use dotnet_vm_data::{AsyncReturn, MethodInfo};
use dotnetdll::{
    prelude::*,
    resolved::{
        signature::ReturnType,
        types::{ExternalTypeReference, ResolutionScope},
    },
};

struct Fixture {
    shared: crate::sync::Arc<SharedGlobalState>,
    target: TypeDescription,
}

impl Fixture {
    fn info(&self, name: &str) -> Result<MethodInfo<'static>, TypeResolutionError> {
        let index = self
            .target
            .definition()
            .methods
            .iter()
            .position(|method| method.name == name)
            .unwrap();
        let method = MethodDescription::new(
            self.target,
            GenericLookup::default(),
            MethodMemberIndex::Method(index),
        );
        self.shared
            .caches
            .get_method_info(method, &GenericLookup::default(), self.shared.clone())
    }

    fn async_return(&self, name: &str) -> Option<AsyncReturn> {
        self.info(name)
            .unwrap()
            .async_body
            .as_ref()
            .map(|body| body.returns)
    }
}

fn value(ty: MethodType) -> ReturnType<MethodType> {
    ReturnType(vec![], Some(ParameterType::Value(ty)))
}

fn class(source: TypeSource<MethodType>) -> MethodType {
    MethodType::Base(Box::new(BaseType::Type {
        value_kind: None,
        source,
    }))
}

fn fixture() -> Fixture {
    let loader = AssemblyLoader::new_bare("runtime_async_test".to_owned()).unwrap();
    let mut core = Resolution::new(Module::new("System.Private.CoreLib.dll"));
    core.assembly = Some(Assembly::new("System.Private.CoreLib"));
    let mut object = TypeDefinition::new(None, "Object");
    object.namespace = Some("System".into());
    let object = core.push_type_definition(object);
    for (namespace, name) in [
        ("System", "ValueType"),
        ("System", "Enum"),
        ("System", "Array"),
        ("System", "String"),
        ("System", "Exception"),
        ("System.Threading.Tasks", "Task"),
        ("System.Threading.Tasks", "Task`1"),
        ("System.Threading.Tasks", "ValueTask"),
        ("System.Threading.Tasks", "ValueTask`1"),
    ] {
        let mut ty = TypeDefinition::new(None, name);
        ty.namespace = Some(namespace.into());
        ty.extends = Some(object.into());
        core.push_type_definition(ty);
    }
    loader.register_owned_assembly(core);

    let (mut resolution, _, type_index) =
        make_test_assembly!("RuntimeAsync.dll", "RuntimeAsync", "Target");
    let core_lib = resolution.push_assembly_reference(
        dotnetdll::resolved::assembly::ExternalAssemblyReference::new("System.Private.CoreLib"),
    );
    let mut external = |name: &'static str| -> UserType {
        resolution
            .push_type_reference(ExternalTypeReference::new(
                Some("System.Threading.Tasks".into()),
                name,
                ResolutionScope::Assembly(core_lib),
            ))
            .into()
    };
    let task = external("Task");
    let task_of = external("Task`1");
    let value_task = external("ValueTask");
    let value_task_of = external("ValueTask`1");
    // Same full name as the CoreLib type, defined by the test assembly.
    let mut local_task = TypeDefinition::new(None, "Task");
    local_task.namespace = Some("System.Threading.Tasks".into());
    let local_task: UserType = resolution.push_type_definition(local_task).into();

    let int32 = || MethodType::Base(Box::new(BaseType::Int32));
    let generic = |base: UserType, argument: MethodType| {
        class(TypeSource::Generic {
            base,
            parameters: vec![argument],
        })
    };
    let user = |ty: UserType| class(TypeSource::User(ty));

    struct Case {
        name: &'static str,
        return_type: ReturnType<MethodType>,
        flagged: bool,
        synchronized: bool,
        vararg: bool,
    }
    let case = |name, return_type| Case {
        name,
        return_type,
        flagged: true,
        synchronized: false,
        vararg: false,
    };
    let cases = [
        case("Task", value(user(task))),
        case("TaskOf", value(generic(task_of, int32()))),
        case("ValueTask", value(user(value_task))),
        case("ValueTaskOf", value(generic(value_task_of, int32()))),
        // The declared type is judged before substitution: `Task<!!0>` is a task, `!!0` is not.
        case(
            "TaskOfMethodGeneric",
            value(generic(task_of, MethodType::MethodGeneric(0))),
        ),
        case("MethodGeneric", value(MethodType::MethodGeneric(0))),
        case("Int32", value(int32())),
        case("Void", ReturnType(vec![], None)),
        case("LocalTask", value(user(local_task))),
        case(
            "ByRefTask",
            ReturnType(vec![], Some(ParameterType::Ref(user(task)))),
        ),
        Case {
            flagged: false,
            ..case("Unflagged", value(user(task)))
        },
        Case {
            synchronized: true,
            ..case("Synchronized", value(user(task)))
        },
        Case {
            vararg: true,
            ..case("Vararg", value(user(task)))
        },
    ];
    for case in cases {
        let mut signature = parameterless_i32_signature();
        signature.return_type = case.return_type;
        if case.vararg {
            signature.calling_convention = CallingConvention::Vararg;
        }
        let mut definition = Method::new(
            Accessibility::Public,
            signature,
            case.name,
            Some(make_test_method!(
                max_stack: 0,
                instructions: vec![Instruction::Return]
            )),
        );
        definition.runtime_async = case.flagged;
        definition.synchronized = case.synchronized;
        resolution.push_method(type_index, definition);
    }
    let mut bodiless = parameterless_i32_signature();
    bodiless.return_type = value(user(task));
    let mut bodiless = Method::new(Accessibility::Public, bodiless, "Bodiless", None);
    bodiless.runtime_async = true;
    resolution.push_method(type_index, bodiless);

    let resolution = loader.register_owned_assembly(resolution);
    #[allow(
        clippy::arc_with_non_send_sync,
        reason = "the single-thread configuration keeps shared state on its Executor's thread"
    )]
    let shared = crate::sync::Arc::new(SharedGlobalState::new(crate::sync::Arc::new(loader)));
    Fixture {
        shared,
        target: TypeDescription::new(resolution, type_index),
    }
}

#[test]
fn flag_applies_to_the_four_task_return_types() {
    let fixture = fixture();
    assert_eq!(fixture.async_return("Task"), Some(AsyncReturn::Task));
    assert_eq!(fixture.async_return("TaskOf"), Some(AsyncReturn::TaskOf));
    assert_eq!(
        fixture.async_return("ValueTask"),
        Some(AsyncReturn::ValueTask)
    );
    assert_eq!(
        fixture.async_return("ValueTaskOf"),
        Some(AsyncReturn::ValueTaskOf)
    );
    assert_eq!(
        fixture.async_return("TaskOfMethodGeneric"),
        Some(AsyncReturn::TaskOf)
    );
}

#[test]
fn flag_has_no_effect_elsewhere() {
    let fixture = fixture();
    for name in [
        "MethodGeneric",
        "Int32",
        "Void",
        "LocalTask",
        "ByRefTask",
        "Unflagged",
        "Bodiless",
    ] {
        assert_eq!(fixture.async_return(name), None, "{name}");
    }
}

#[test]
fn flag_is_invalid_with_synchronized_and_vararg() {
    let fixture = fixture();
    for name in ["Synchronized", "Vararg"] {
        let error = fixture.info(name).unwrap_err();
        assert!(
            matches!(error, TypeResolutionError::InvalidAsyncMethod(_)),
            "{name}: {error:?}"
        );
        assert_eq!(
            crate::dispatch::managed_exception_for(&VmError::from(error))
                .map(|(exception, _)| exception),
            Some("System.InvalidProgramException"),
        );
    }
}

#[test]
fn body_return_shape_follows_the_task_type() {
    let fixture = fixture();
    for (name, returns_value) in [
        ("Task", false),
        ("TaskOf", true),
        ("ValueTask", false),
        ("ValueTaskOf", true),
        // Not runtime-async: the IL returns what the signature says.
        ("Unflagged", true),
        ("Void", false),
    ] {
        assert_eq!(
            fixture.info(name).unwrap().body_returns_value(),
            returns_value,
            "{name}"
        );
    }
}

/// Runs async methods against the installed framework and the support assembly:
///
/// ```text
/// static async Task<int> Value(int x) => x + 1;
/// static async Task Throws() => throw new Exception();
/// static int Main() => Value(41).Result + (Throws().IsFaulted ? 1 : 0);
/// ```
#[test]
fn async_methods_run_to_a_completed_or_faulted_task() {
    use crate::{Executor, ExecutorResult};
    use dotnetdll::resolved::{
        members::{ExternalMethodReference, MethodReferenceParent},
        signature::Parameter,
    };

    let loader = AssemblyLoader::new(
        dotnet_assemblies::find_dotnet_app_path()
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned(),
    )
    .unwrap();
    let (mut resolution, system_runtime, type_index) =
        make_test_assembly!("RuntimeAsyncRun.dll", "RuntimeAsyncRun", "Target");
    let mut external = |namespace: &'static str, name: &'static str| -> UserType {
        resolution
            .push_type_reference(ExternalTypeReference::new(
                Some(namespace.into()),
                name,
                ResolutionScope::Assembly(system_runtime),
            ))
            .into()
    };
    let task = external("System.Threading.Tasks", "Task");
    let task_of = external("System.Threading.Tasks", "Task`1");
    let exception = external("System", "Exception");
    let int32 = || MethodType::Base(Box::new(BaseType::Int32));
    let task_of_int = || {
        class(TypeSource::Generic {
            base: task_of,
            parameters: vec![int32()],
        })
    };
    let instance = |return_type| MethodSignature {
        instance: true,
        return_type,
        ..parameterless_i32_signature()
    };
    let mut reference = |parent: MethodType, name: &'static str, signature| {
        resolution.push_method_reference(ExternalMethodReference {
            parent: MethodReferenceParent::Type(parent),
            name: name.into(),
            signature,
            attributes: vec![],
        })
    };
    let exception_ctor = reference(
        class(TypeSource::User(exception)),
        ".ctor",
        instance(ReturnType(vec![], None)),
    );
    let get_result = reference(
        task_of_int(),
        "get_Result",
        instance(value(MethodType::TypeGeneric(0))),
    );
    let get_is_faulted = reference(
        class(TypeSource::User(task)),
        "get_IsFaulted",
        instance(value(MethodType::Base(Box::new(BaseType::Boolean)))),
    );

    let mut value_signature = parameterless_i32_signature();
    value_signature.parameters = vec![Parameter(vec![], ParameterType::Value(int32()))];
    value_signature.return_type = value(task_of_int());
    let mut value_method = Method::new(
        Accessibility::Public,
        value_signature,
        "Value",
        Some(make_test_method!(
            max_stack: 2,
            instructions: vec![
                Instruction::LoadArgument(0),
                Instruction::LoadConstantInt32(1),
                Instruction::Add,
                Instruction::Return,
            ]
        )),
    );
    value_method.runtime_async = true;
    let value_method = resolution.push_method(type_index, value_method);

    let mut throws_signature = parameterless_i32_signature();
    throws_signature.return_type = value(class(TypeSource::User(task)));
    let mut throws_method = Method::new(
        Accessibility::Public,
        throws_signature,
        "Throws",
        Some(make_test_method!(
            max_stack: 1,
            instructions: vec![
                Instruction::NewObject(UserMethod::Reference(exception_ctor)),
                Instruction::Throw,
            ]
        )),
    );
    throws_method.runtime_async = true;
    let throws_method = resolution.push_method(type_index, throws_method);

    let call = |method| Instruction::Call {
        tail_call: false,
        param0: MethodSource::User(UserMethod::Definition(method)),
    };
    let call_virtual = |method| Instruction::CallVirtual {
        skip_null_check: false,
        param0: MethodSource::User(UserMethod::Reference(method)),
    };
    let main = resolution.push_method(
        type_index,
        Method::new(
            Accessibility::Public,
            parameterless_i32_signature(),
            "Main",
            Some(make_test_method!(
                max_stack: 2,
                instructions: vec![
                    Instruction::LoadConstantInt32(41),
                    call(value_method),
                    call_virtual(get_result),
                    call(throws_method),
                    call_virtual(get_is_faulted),
                    Instruction::Add,
                    Instruction::Return,
                ]
            )),
        ),
    );

    let resolution = loader.register_owned_assembly(resolution);
    let target = TypeDescription::new(resolution, type_index);
    let main = target
        .definition()
        .methods
        .iter()
        .position(|method| std::ptr::eq(method, &resolution.definition()[main]))
        .unwrap();
    let main = MethodDescription::new(
        target,
        GenericLookup::default(),
        MethodMemberIndex::Method(main),
    );
    #[allow(
        clippy::arc_with_non_send_sync,
        reason = "the single-thread configuration keeps shared state on its Executor's thread"
    )]
    let shared = crate::sync::Arc::new(SharedGlobalState::new(crate::sync::Arc::new(loader)));
    let mut executor = Executor::new(shared.clone());
    executor.entrypoint(main).unwrap();
    let result = executor.run_entrypoint();
    executor.wait_for_foreground_workers();
    shared.shutdown_workers();
    assert!(matches!(result, ExecutorResult::Exited(43)), "{result:?}");
}

/// Builds the program below against the installed framework and the support assembly, and runs
/// the `Main*` method named `main`. `AsyncHelpers.Await` is called directly, as Roslyn's
/// runtime-async lowering calls it, so the awaits can sit where C# does not allow them.
///
/// ```text
/// static void Bump(ref int x) => x++;
///
/// static async Task<int> Suspends(Task<int> t)
/// {
///     int n = 5;
///     Bump(ref n);
///     int sum = 100 + await t;       // 100 is on the evaluation stack across the await
///     Bump(ref n);
///     return sum + n;
/// }
///
/// // The same with 10 on the evaluation stack, and Suspends(t) awaited at once.
/// static async Task<int> Chain(Task<int> t) { ... }
/// // And ThroughDelegate(t).
/// static async Task<int> DelegateChain(Task<int> t) { ... }
///
/// // Not an await to the VM, which sees only a call of Invoke.
/// static async Task<int> ThroughDelegate(Task<int> t) =>
///     new Func<Task<int>, int>(AsyncHelpers.Await<int>)(t);
///
/// static async Task<int> ByrefAcross(Task<int> t)
/// {
///     int n = 0;
///     ref int r = ref n;
///     await t;
///     return r;                      // r is null after the suspension
/// }
///
/// static async Task<int> InCatch(Task<int> t)
/// {
///     try { throw new Exception(); } catch (Exception) { return await t; }
/// }
///
/// static async Task<int> InFinally(Task<int> t)
/// {
///     int n;
///     try { n = 1; } finally { n = await t; }
///     return n;
/// }
///
/// static int Outside(Task<int> t) => AsyncHelpers.Await(t);
///
/// static async Task<int> ResumesOnPool(Task t)
/// {
///     object o = new Exception();
///     int n = 5;
///     Bump(ref n);
///     await t;
///     Bump(ref n);
///     return n + (o is Exception ? 1 : 0);
/// }
///
/// static int MainResumesOnPool() => ResumesOnPool(Task.Delay(20)).Result;
///
/// static int MainSuspends()
/// {
///     var source = new TaskCompletionSource<int>();
///     Task<int> task = Suspends(source.Task);
///     int completedEarly = task.IsCompleted ? 1 : 0;
///     GC.Collect();
///     source.SetResult(41);
///     return completedEarly + task.Result;
/// }
/// // MainChain and MainDelegateChain are the same for the other two.
///
/// // MainByrefAcross, MainInCatch, MainInFinally, each for its method and exception type:
/// static int MainFaults()
/// {
///     var source = new TaskCompletionSource<int>();
///     Task<int> task = Method(source.Task);
///     source.SetResult(41);
///     return task.Exception.InnerException is TException ? 1 : 0;
/// }
///
/// static int MainOutside()
/// {
///     try { Outside(new TaskCompletionSource<int>().Task); return 0; }
///     catch (InvalidOperationException) { return 1; }
/// }
/// ```
fn run_suspension_program(main: &str) -> crate::ExecutorResult {
    use crate::Executor;
    use dotnetdll::resolved::{
        members::{ExternalMethodReference, MethodReferenceParent},
        signature::Parameter,
    };

    let loader = AssemblyLoader::new(
        dotnet_assemblies::find_dotnet_app_path()
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned(),
    )
    .unwrap();
    let (mut resolution, system_runtime, type_index) =
        make_test_assembly!("RuntimeAsyncSuspend.dll", "RuntimeAsyncSuspend", "Target");
    let mut external = |namespace: &'static str, name: &'static str| -> UserType {
        resolution
            .push_type_reference(ExternalTypeReference::new(
                Some(namespace.into()),
                name,
                ResolutionScope::Assembly(system_runtime),
            ))
            .into()
    };
    let task = external("System.Threading.Tasks", "Task");
    let task_of = external("System.Threading.Tasks", "Task`1");
    let source_of = external("System.Threading.Tasks", "TaskCompletionSource`1");
    let helpers = external("System.Runtime.CompilerServices", "AsyncHelpers");
    let exception = external("System", "Exception");
    let aggregate = external("System", "AggregateException");
    let invalid_program = external("System", "InvalidProgramException");
    let invalid_operation = external("System", "InvalidOperationException");
    let null_reference = external("System", "NullReferenceException");
    let garbage_collector = external("System", "GC");
    let func = external("System", "Func`2");

    let int32 = || MethodType::Base(Box::new(BaseType::Int32));
    let user = |ty: UserType| class(TypeSource::User(ty));
    let generic = |base: UserType, argument: MethodType| {
        class(TypeSource::Generic {
            base,
            parameters: vec![argument],
        })
    };
    let task_of_int = || generic(task_of, int32());
    let source_of_int = || generic(source_of, int32());
    let void = || ReturnType(vec![], None);
    let by_value = |ty| Parameter(vec![], ParameterType::Value(ty));
    let signature = |instance, parameters, return_type| MethodSignature {
        instance,
        parameters,
        return_type,
        ..parameterless_i32_signature()
    };
    let mut reference = |parent: MethodType, name: &'static str, signature| {
        resolution.push_method_reference(ExternalMethodReference {
            parent: MethodReferenceParent::Type(parent),
            name: name.into(),
            signature,
            attributes: vec![],
        })
    };
    let exception_ctor = reference(user(exception), ".ctor", signature(true, vec![], void()));
    let source_ctor = reference(source_of_int(), ".ctor", signature(true, vec![], void()));
    let get_task = reference(
        source_of_int(),
        "get_Task",
        signature(
            true,
            vec![],
            value(generic(task_of, MethodType::TypeGeneric(0))),
        ),
    );
    let set_result = reference(
        source_of_int(),
        "SetResult",
        signature(true, vec![by_value(MethodType::TypeGeneric(0))], void()),
    );
    let get_result = reference(
        task_of_int(),
        "get_Result",
        signature(true, vec![], value(MethodType::TypeGeneric(0))),
    );
    let get_is_completed = reference(
        user(task),
        "get_IsCompleted",
        signature(
            true,
            vec![],
            value(MethodType::Base(Box::new(BaseType::Boolean))),
        ),
    );
    let get_exception = reference(
        user(task),
        "get_Exception",
        signature(true, vec![], value(user(aggregate))),
    );
    let get_inner_exception = reference(
        user(exception),
        "get_InnerException",
        signature(true, vec![], value(user(exception))),
    );
    let await_task_of = reference(
        user(helpers),
        "Await",
        MethodSignature {
            calling_convention: CallingConvention::Generic(1),
            ..signature(
                false,
                vec![by_value(generic(task_of, MethodType::MethodGeneric(0)))],
                value(MethodType::MethodGeneric(0)),
            )
        },
    );

    let func_of_task = || {
        class(TypeSource::Generic {
            base: func,
            parameters: vec![task_of_int(), int32()],
        })
    };
    let func_ctor = reference(
        func_of_task(),
        ".ctor",
        signature(
            true,
            vec![
                by_value(MethodType::Base(Box::new(BaseType::Object))),
                by_value(MethodType::Base(Box::new(BaseType::IntPtr))),
            ],
            void(),
        ),
    );
    let func_invoke = reference(
        func_of_task(),
        "Invoke",
        signature(
            true,
            vec![by_value(MethodType::TypeGeneric(0))],
            value(MethodType::TypeGeneric(1)),
        ),
    );
    let collect = reference(
        user(garbage_collector),
        "Collect",
        signature(false, vec![], void()),
    );
    let await_task = reference(
        user(helpers),
        "Await",
        signature(false, vec![by_value(user(task))], void()),
    );
    let delay = reference(
        user(task),
        "Delay",
        signature(false, vec![by_value(int32())], value(user(task))),
    );

    let local = |by_ref, var_type| LocalVariable::Variable {
        custom_modifiers: vec![],
        pinned: false,
        by_ref,
        var_type,
    };
    let call = |method| Instruction::Call {
        tail_call: false,
        param0: MethodSource::User(UserMethod::Definition(method)),
    };
    let call_virtual = |method| Instruction::CallVirtual {
        skip_null_check: false,
        param0: MethodSource::User(UserMethod::Reference(method)),
    };
    let new_object = |method| Instruction::NewObject(UserMethod::Reference(method));
    let await_int_method = || {
        MethodSource::Generic(GenericMethodInstantiation::new(
            UserMethod::Reference(await_task_of),
            vec![int32()],
        ))
    };
    let await_int = || Instruction::Call {
        tail_call: false,
        param0: await_int_method(),
    };
    let handler = |kind, try_length, handler_length| {
        vec![body::DataSection::ExceptionHandlers(vec![
            body::Exception {
                kind,
                try_offset: 0,
                try_length,
                handler_offset: try_length,
                handler_length,
            },
        ])]
    };
    let catches = |ty: UserType| body::ExceptionKind::TypedException(user(ty));

    let bump = resolution.push_method(
        type_index,
        Method::new(
            Accessibility::Public,
            signature(
                false,
                vec![Parameter(vec![], ParameterType::Ref(int32()))],
                void(),
            ),
            "Bump",
            Some(make_test_method!(
                max_stack: 3,
                instructions: vec![
                    Instruction::LoadArgument(0),
                    Instruction::LoadArgument(0),
                    Instruction::LoadIndirect {
                        param0: LoadType::Int32,
                        unaligned: None,
                        volatile: false,
                    },
                    Instruction::LoadConstantInt32(1),
                    Instruction::Add,
                    Instruction::StoreIndirect {
                        param0: StoreType::Int32,
                        unaligned: None,
                        volatile: false,
                    },
                    Instruction::Return,
                ]
            )),
        ),
    );

    // A method `(Task<int>) -> Task<int>` or, when not async, `(Task<int>) -> int`.
    let mut awaiting_method = |name: &'static str, runtime_async: bool, body| {
        let return_type = if runtime_async {
            task_of_int()
        } else {
            int32()
        };
        let mut method = Method::new(
            Accessibility::Public,
            signature(false, vec![by_value(task_of_int())], value(return_type)),
            name,
            Some(body),
        );
        method.runtime_async = runtime_async;
        resolution.push_method(type_index, method)
    };
    // `Suspends` and `Chain`: what is awaited is the argument or a call on it.
    let homed_and_operand = |operand, awaited: Option<Instruction>| {
        let mut instructions = vec![
            Instruction::LoadConstantInt32(5),
            Instruction::StoreLocal(0),
            Instruction::LoadLocalAddress(0),
            call(bump),
            Instruction::LoadConstantInt32(operand),
            Instruction::LoadArgument(0),
        ];
        instructions.extend(awaited);
        instructions.extend([
            await_int(),
            Instruction::Add,
            Instruction::LoadLocalAddress(0),
            call(bump),
            Instruction::LoadLocal(0),
            Instruction::Add,
            Instruction::Return,
        ]);
        make_test_method!(
            max_stack: 2,
            instructions: instructions,
            locals: vec![local(false, int32())]
        )
    };
    let suspends = awaiting_method("Suspends", true, homed_and_operand(100, None));
    let chain = awaiting_method("Chain", true, homed_and_operand(10, Some(call(suspends))));
    let through_delegate = awaiting_method(
        "ThroughDelegate",
        true,
        make_test_method!(
            max_stack: 2,
            instructions: vec![
                Instruction::LoadNull,
                Instruction::LoadMethodPointer(await_int_method()),
                new_object(func_ctor),
                Instruction::LoadArgument(0),
                call_virtual(func_invoke),
                Instruction::Return,
            ]
        ),
    );
    let delegate_chain = awaiting_method(
        "DelegateChain",
        true,
        homed_and_operand(10, Some(call(through_delegate))),
    );
    let byref_across = awaiting_method(
        "ByrefAcross",
        true,
        make_test_method!(
            max_stack: 1,
            instructions: vec![
                Instruction::LoadLocalAddress(0),
                Instruction::StoreLocal(1),
                Instruction::LoadArgument(0),
                await_int(),
                Instruction::Pop,
                Instruction::LoadLocal(1),
                Instruction::LoadIndirect {
                    param0: LoadType::Int32,
                    unaligned: None,
                    volatile: false,
                },
                Instruction::Return,
            ],
            locals: vec![local(false, int32()), local(true, int32())]
        ),
    );
    let in_catch = awaiting_method(
        "InCatch",
        true,
        make_test_method!(
            max_stack: 1,
            instructions: vec![
                new_object(exception_ctor),
                Instruction::Throw,
                Instruction::Pop,
                Instruction::LoadArgument(0),
                await_int(),
                Instruction::StoreLocal(0),
                Instruction::Leave(7),
                Instruction::LoadLocal(0),
                Instruction::Return,
            ],
            locals: vec![local(false, int32())],
            data_sections: handler(catches(exception), 2, 5)
        ),
    );
    let in_finally = awaiting_method(
        "InFinally",
        true,
        make_test_method!(
            max_stack: 1,
            instructions: vec![
                Instruction::LoadConstantInt32(1),
                Instruction::StoreLocal(0),
                Instruction::Leave(7),
                Instruction::LoadArgument(0),
                await_int(),
                Instruction::StoreLocal(0),
                Instruction::EndFinally,
                Instruction::LoadLocal(0),
                Instruction::Return,
            ],
            locals: vec![local(false, int32())],
            data_sections: handler(body::ExceptionKind::Finally, 3, 4)
        ),
    );
    let outside = awaiting_method(
        "Outside",
        false,
        make_test_method!(
            max_stack: 1,
            instructions: vec![
                Instruction::LoadArgument(0),
                await_int(),
                Instruction::Return,
            ]
        ),
    );

    let mut on_pool = Method::new(
        Accessibility::Public,
        signature(false, vec![by_value(user(task))], value(task_of_int())),
        "ResumesOnPool",
        Some(make_test_method!(
            max_stack: 2,
            instructions: vec![
                new_object(exception_ctor),
                Instruction::StoreLocal(1),
                Instruction::LoadConstantInt32(5),
                Instruction::StoreLocal(0),
                Instruction::LoadLocalAddress(0),
                call(bump),
                Instruction::LoadArgument(0),
                Instruction::Call {
                    tail_call: false,
                    param0: MethodSource::User(UserMethod::Reference(await_task)),
                },
                Instruction::LoadLocalAddress(0),
                call(bump),
                Instruction::LoadLocal(0),
                Instruction::LoadLocal(1),
                Instruction::IsInstance(user(exception)),
                Instruction::LoadNull,
                Instruction::CompareGreater(NumberSign::Unsigned),
                Instruction::Add,
                Instruction::Return,
            ],
            locals: vec![
                local(false, int32()),
                local(false, MethodType::Base(Box::new(BaseType::Object))),
            ]
        )),
    );
    on_pool.runtime_async = true;
    let on_pool = resolution.push_method(type_index, on_pool);

    let main_locals = || {
        vec![
            local(false, source_of_int()),
            local(false, task_of_int()),
            local(false, int32()),
        ]
    };
    let mut push_main = |name: &'static str, body| {
        resolution.push_method(
            type_index,
            Method::new(
                Accessibility::Public,
                parameterless_i32_signature(),
                name,
                Some(body),
            ),
        );
    };
    for (name, method) in [
        ("MainSuspends", suspends),
        ("MainChain", chain),
        ("MainDelegateChain", delegate_chain),
    ] {
        push_main(
            name,
            make_test_method!(
                max_stack: 2,
                instructions: vec![
                    new_object(source_ctor),
                    Instruction::StoreLocal(0),
                    Instruction::LoadLocal(0),
                    call_virtual(get_task),
                    call(method),
                    Instruction::StoreLocal(1),
                    Instruction::LoadLocal(1),
                    call_virtual(get_is_completed),
                    Instruction::Call {
                        tail_call: false,
                        param0: MethodSource::User(UserMethod::Reference(collect)),
                    },
                    Instruction::LoadLocal(0),
                    Instruction::LoadConstantInt32(41),
                    call_virtual(set_result),
                    Instruction::LoadLocal(1),
                    call_virtual(get_result),
                    Instruction::Add,
                    Instruction::Return,
                ],
                locals: main_locals()
            ),
        );
    }
    for (name, method, thrown) in [
        ("MainByrefAcross", byref_across, null_reference),
        ("MainInCatch", in_catch, invalid_program),
        ("MainInFinally", in_finally, invalid_program),
    ] {
        push_main(
            name,
            make_test_method!(
                max_stack: 2,
                instructions: vec![
                    new_object(source_ctor),
                    Instruction::StoreLocal(0),
                    Instruction::LoadLocal(0),
                    call_virtual(get_task),
                    call(method),
                    Instruction::StoreLocal(1),
                    Instruction::LoadLocal(0),
                    Instruction::LoadConstantInt32(41),
                    call_virtual(set_result),
                    Instruction::LoadLocal(1),
                    call_virtual(get_exception),
                    call_virtual(get_inner_exception),
                    Instruction::IsInstance(user(thrown)),
                    Instruction::LoadNull,
                    Instruction::CompareGreater(NumberSign::Unsigned),
                    Instruction::Return,
                ],
                locals: main_locals()
            ),
        );
    }
    push_main(
        "MainResumesOnPool",
        make_test_method!(
            max_stack: 1,
            instructions: vec![
                Instruction::LoadConstantInt32(20),
                Instruction::Call {
                    tail_call: false,
                    param0: MethodSource::User(UserMethod::Reference(delay)),
                },
                call(on_pool),
                call_virtual(get_result),
                Instruction::Return,
            ]
        ),
    );
    push_main(
        "MainOutside",
        make_test_method!(
            max_stack: 1,
            instructions: vec![
                new_object(source_ctor),
                call_virtual(get_task),
                call(outside),
                Instruction::Pop,
                Instruction::Leave(8),
                Instruction::Pop,
                Instruction::LoadConstantInt32(1),
                Instruction::StoreLocal(2),
                Instruction::Leave(9),
                Instruction::LoadLocal(2),
                Instruction::Return,
            ],
            locals: main_locals(),
            data_sections: handler(catches(invalid_operation), 5, 4)
        ),
    );

    let resolution = loader.register_owned_assembly(resolution);
    let target = TypeDescription::new(resolution, type_index);
    let main = target
        .definition()
        .methods
        .iter()
        .position(|method| method.name == main)
        .unwrap();
    let main = MethodDescription::new(
        target,
        GenericLookup::default(),
        MethodMemberIndex::Method(main),
    );
    #[allow(
        clippy::arc_with_non_send_sync,
        reason = "the single-thread configuration keeps shared state on its Executor's thread"
    )]
    let shared = crate::sync::Arc::new(SharedGlobalState::new(crate::sync::Arc::new(loader)));
    let mut executor = Executor::new(shared.clone());
    executor.entrypoint(main).unwrap();
    let result = executor.run_entrypoint();
    executor.wait_for_foreground_workers();
    shared.shutdown_workers();
    result
}

fn assert_suspension_program_exits(main: &str, code: i32) {
    let result = run_suspension_program(main);
    assert!(
        matches!(result, crate::ExecutorResult::Exited(exit) if i32::from(exit) == code),
        "{main}: {result:?}"
    );
}

/// The method's local (reached through its home), its operand and its argument survive a
/// suspension, and the task is incomplete until the awaited one completes: 100 + 41 + 7.
#[test]
fn suspended_method_resumes_with_its_locals_and_operands() {
    assert_suspension_program_exits("MainSuspends", 148);
}

/// The same in each of two methods that suspend together: 10 + 148 + 7.
#[test]
fn suspended_chain_resumes_each_method_with_its_locals_and_operands() {
    assert_suspension_program_exits("MainChain", 165);
}

/// The method that suspends has no await site of its own: 10 + 41 + 7.
#[test]
fn await_through_a_delegate_suspends_the_chain() {
    assert_suspension_program_exits("MainDelegateChain", 58);
}

#[test]
fn managed_pointer_local_is_null_after_a_suspension() {
    assert_suspension_program_exits("MainByrefAcross", 1);
}

#[test]
fn suspension_inside_a_catch_handler_is_an_invalid_program() {
    assert_suspension_program_exits("MainInCatch", 1);
}

#[test]
fn suspension_inside_a_finally_handler_is_an_invalid_program() {
    assert_suspension_program_exits("MainInFinally", 1);
}

#[test]
fn suspension_outside_an_async_method_is_an_invalid_operation() {
    assert_suspension_program_exits("MainOutside", 1);
}

/// The first half of the method runs on the main thread and the second on the timer's pool
/// thread, in another arena: the object local and the homed local arrive there, 7 + 1.
#[cfg(feature = "multithreading")]
#[test]
fn suspended_method_resumes_on_a_pool_thread() {
    assert_suspension_program_exits("MainResumesOnPool", 8);
}
