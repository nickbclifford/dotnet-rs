//! Which calls of a runtime-async method run its body for the caller's await, and which run it for
//! a task.
use crate::{
    Executor, ExecutorResult,
    stack::runtime_async::{DEFERRED_ASYNC_CALLS, DIRECT_ASYNC_CALLS},
    state::SharedGlobalState,
    sync::Arc,
};
use dotnet_assemblies::AssemblyLoader;
use dotnet_types::{TypeDescription, generics::GenericLookup, members::MethodDescription};
use dotnetdll::prelude::*;

/// Runs `Main` of the program below, whose `M` has the body `build` returns, against the
/// installed framework. Returns the bodies that `M` and its callees ran.
///
/// ```text
/// interface I { Task<int> Virtual(); }
/// class Base : I { public virtual async Task<int> Virtual() => 1; }
/// class Derived : Base { public override async Task<int> Virtual() => 42; }
/// class NotAsync : Base { public override Task<int> Virtual() => Static(); }
/// class Target {
///     static async Task<int> Static() => 42;
///     static async ValueTask Nothing() { }
///     static async ValueTask<int> Value() => 42;
///     static async Task<int> Awaits() => await Static();
///     static Task<int> NotAsync() => Static();
///     static async Task<int> Jumps() { jmp Static; }
///     static async Task<int> CatchesAndJumps() { try { } catch (Exception) { } return 1; jmp Static; }
///     static async Task<int> ThrowsObject() => throw new object();
///     static async Task<int> M() { ... }
///     static int Main() => M().Result;
/// }
/// ```
fn calls(build: impl FnOnce(&Program) -> body::Method) -> Calls {
    let loader = AssemblyLoader::new(
        dotnet_assemblies::find_dotnet_app_path()
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned(),
    )
    .unwrap();
    let (mut resolution, system_runtime, target) =
        make_test_assembly!("DirectAsync.dll", "DirectAsync", "Target");
    let Some(TypeSource::User(object)) = resolution[target].extends else {
        unreachable!("the test type extends Object");
    };
    let mut external = |namespace: &'static str, name: &'static str| {
        resolution.push_type_reference(ExternalTypeReference::new(
            Some(namespace.into()),
            name,
            ResolutionScope::Assembly(system_runtime),
        ))
    };
    let class = |ty: UserType| -> MethodType { BaseType::class(ty).into() };
    let of = |ty: TypeRefIndex, argument: MethodType| -> MethodType {
        BaseType::class(TypeSource::generic(ty, vec![argument])).into()
    };
    let task = class(external("System.Threading.Tasks", "Task").into());
    let task_of = external("System.Threading.Tasks", "Task`1");
    let value_task: MethodType =
        BaseType::valuetype(external("System.Threading.Tasks", "ValueTask")).into();
    let helpers = class(external("System.Runtime.CompilerServices", "AsyncHelpers").into());
    let func = external("System", "Func`1");
    let value_of = |ty: TypeRefIndex, argument: MethodType| -> MethodType {
        BaseType::valuetype(TypeSource::generic(ty, vec![argument])).into()
    };
    let value_task_of_int = value_of(
        external("System.Threading.Tasks", "ValueTask`1"),
        ctype! { int },
    );
    let mut service = |name: &'static str| external("System.Runtime.CompilerServices", name);
    let configured: MethodType = BaseType::valuetype(service("ConfiguredTaskAwaitable")).into();
    let configured_of = service("ConfiguredTaskAwaitable`1");
    let configured_value_of = service("ConfiguredValueTaskAwaitable`1");
    let configured_of_result = value_of(configured_of, ctype! { T0 });
    let configured_of_t = value_of(configured_of, ctype! { M0 });
    let configured_value_of_result = value_of(configured_value_of, ctype! { T0 });
    let configured_value_of_t = value_of(configured_value_of, ctype! { M0 });
    let delegate = class(external("System", "Delegate").into());
    let ty = class(external("System", "Type").into());
    let method_info = class(external("System.Reflection", "MethodInfo").into());
    let method_base = class(external("System.Reflection", "MethodBase").into());
    let type_handle: MethodType =
        BaseType::valuetype(external("System", "RuntimeTypeHandle")).into();
    let exception = class(external("System", "Exception").into());
    let invalid_program = class(external("System", "InvalidProgramException").into());
    let task_of_int = of(task_of, ctype! { int });
    let task_of_t = of(task_of, ctype! { M0 });
    let func = of(func, task_of_int.clone());

    let object_ctor = {
        let object = class(object);
        resolution.push_method_reference(method_ref! { void @object::.ctor() })
    };
    let await_task =
        resolution.push_method_reference(method_ref! { static void @helpers::Await(@task) });
    let await_value_task =
        resolution.push_method_reference(method_ref! { static void @helpers::Await(@value_task) });
    let await_of =
        resolution.push_method_reference(method_ref! { static M0 @helpers::Await<1>(@task_of_t) });
    let await_int = GenericMethodInstantiation::new(await_of, vec![ctype! { int }]);
    let await_configured_of = resolution
        .push_method_reference(method_ref! { static M0 @helpers::Await<1>(@configured_of_t) });
    let await_configured_value_of = resolution.push_method_reference(
        method_ref! { static M0 @helpers::Await<1>(@configured_value_of_t) },
    );
    let get_result =
        resolution.push_method_reference(method_ref! { T0 @task_of_int::get_Result() });

    let mut push = |ty: TypeIndex, name: &'static str, signature, runtime_async, instructions| {
        let mut method = Method::new(
            Accessibility::Public,
            signature,
            name,
            Some(make_test_method!(max_stack: 3, instructions: instructions)),
        );
        method.runtime_async = runtime_async;
        resolution.push_method(ty, method)
    };
    let static_method = push(
        target,
        "Static",
        msig! { static @task_of_int () },
        true,
        asm! { LoadConstantInt32 42; Return; },
    );
    let nothing = push(
        target,
        "Nothing",
        msig! { static @value_task () },
        true,
        asm! { Return; },
    );
    let value = push(
        target,
        "Value",
        msig! { static @value_task_of_int () },
        true,
        asm! { LoadConstantInt32 42; Return; },
    );
    let awaits = push(
        target,
        "Awaits",
        msig! { static @task_of_int () },
        true,
        asm! { call static_method; call await_int.clone(); Return; },
    );
    let not_async = push(
        target,
        "NotAsync",
        msig! { static @task_of_int () },
        false,
        asm! { call static_method; Return; },
    );
    let jump = || Instruction::Jump(MethodSource::User(static_method.into()));
    let jumps = push(
        target,
        "Jumps",
        msig! { static @task_of_int () },
        true,
        vec![jump()],
    );
    let throws_object = {
        let mut method = Method::new(
            Accessibility::Public,
            msig! { static @task_of_int () },
            "ThrowsObject",
            Some(make_test_method!(
                max_stack: 1,
                instructions: asm! { new_object object_ctor; Throw; }
            )),
        );
        method.runtime_async = true;
        resolution.push_method(target, method)
    };
    // The `jmp` is never reached, and the handler covers the first instruction.
    let catches_and_jumps = resolution.push_method(target, {
        let mut method = Method::new(
            Accessibility::Public,
            msig! { static @task_of_int () },
            "CatchesAndJumps",
            Some(make_test_method!(
                max_stack: 1,
                instructions: vec![
                    Instruction::Leave(3),
                    Instruction::Pop,
                    Instruction::Leave(3),
                    Instruction::LoadConstantInt32(1),
                    Instruction::Return,
                    jump(),
                ],
                data_sections: vec![body::DataSection::ExceptionHandlers(vec![body::Exception {
                    kind: body::ExceptionKind::TypedException(exception),
                    try_offset: 0,
                    try_length: 1,
                    handler_offset: 1,
                    handler_length: 2,
                }])]
            )),
        );
        method.runtime_async = true;
        method
    });

    let interface = resolution.push_type_definition(TypeDefinition::new(None, "I"));
    resolution[interface].flags.kind = Kind::Interface;
    resolution[interface].flags.abstract_type = true;
    let interface_method = resolution.push_method(
        interface,
        Method {
            virtual_member: true,
            abstract_member: true,
            ..Method::new(
                Accessibility::Public,
                msig! { @task_of_int () },
                "Virtual",
                None,
            )
        },
    );
    let mut push_class = |name: &'static str, extends: UserType, base_ctor: UserMethod| {
        let ty = resolution.push_type_definition(TypeDefinition::new(None, name));
        resolution[ty].extends = Some(TypeSource::User(extends));
        let mut ctor = Method::new(
            Accessibility::Public,
            msig! { void () },
            ".ctor",
            Some(make_test_method!(
                max_stack: 1,
                instructions: asm! { LoadArgument 0; call base_ctor; Return; }
            )),
        );
        ctor.special_name = true;
        ctor.runtime_special_name = true;
        (ty, resolution.push_method(ty, ctor))
    };
    let (base, base_ctor) = push_class("Base", object, object_ctor.into());
    let (derived, derived_ctor) = push_class("Derived", base.into(), base_ctor.into());
    let (plain, plain_ctor) = push_class("NotAsync", base.into(), base_ctor.into());
    resolution[base].add_implementation(interface);
    let mut push_virtual = |ty: TypeIndex, runtime_async, instructions| {
        let mut method = Method::new(
            Accessibility::Public,
            msig! { @task_of_int () },
            "Virtual",
            Some(make_test_method!(max_stack: 1, instructions: instructions)),
        );
        method.virtual_member = true;
        method.runtime_async = runtime_async;
        resolution.push_method(ty, method)
    };
    let virtual_method = push_virtual(base, true, asm! { LoadConstantInt32 1; Return; });
    push_virtual(derived, true, asm! { LoadConstantInt32 42; Return; });
    push_virtual(plain, false, asm! { call static_method; Return; });

    let mut reference = |reference| resolution.push_method_reference(reference);
    let program = Program {
        await_task,
        await_value_task,
        await_int,
        await_configured: reference(method_ref! { static void @helpers::Await(@configured) }),
        await_configured_int: GenericMethodInstantiation::new(
            await_configured_of,
            vec![ctype! { int }],
        ),
        await_configured_value_int: GenericMethodInstantiation::new(
            await_configured_value_of,
            vec![ctype! { int }],
        ),
        configure_task: reference(method_ref! { @configured @task::ConfigureAwait(bool) }),
        configure_task_of: reference(
            method_ref! { @configured_of_result @task_of_int::ConfigureAwait(bool) },
        ),
        configure_value_task_of: reference(
            method_ref! { @configured_value_of_result @value_task_of_int::ConfigureAwait(bool) },
        ),
        value_result: reference(method_ref! { T0 @value_task_of_int::get_Result() }),
        static_method,
        nothing,
        value,
        awaits,
        not_async,
        jumps,
        catches_and_jumps,
        throws_object,
        invalid_program,
        interface_method,
        virtual_method,
        derived_ctor,
        plain_ctor,
        func_ctor: reference(method_ref! { void @func::.ctor(object, nint) }),
        func_invoke: reference(method_ref! { T0 @func::Invoke() }),
        combine: reference(
            method_ref! { static @delegate @delegate::Combine(@delegate, @delegate) },
        ),
        get_type: reference(method_ref! { static @ty @ty::GetTypeFromHandle(@type_handle) }),
        get_method: reference(method_ref! { @method_info @ty::GetMethod(string) }),
        invoke: reference(method_ref! { object @method_base::Invoke(object, object[]) }),
        target: class(target.into()),
        derived: class(derived.into()),
        func,
        task_of_int: task_of_int.clone(),
        value_task_of_int: value_task_of_int.clone(),
    };

    let mut method = Method::new(
        Accessibility::Public,
        msig! { static @task_of_int () },
        "M",
        Some(build(&program)),
    );
    method.runtime_async = true;
    let method = resolution.push_method(target, method);
    resolution.push_method(
        target,
        Method::new(
            Accessibility::Public,
            msig! { static int () },
            "Main",
            Some(make_test_method!(
                max_stack: 1,
                instructions: asm! { call method; call_virtual get_result; Return; }
            )),
        ),
    );

    let resolution = loader.register_owned_assembly(resolution);
    let target = TypeDescription::new(resolution, target);
    let main = MethodDescription::new(
        target,
        GenericLookup::default(),
        MethodMemberIndex::Method(target.definition().methods.len() - 1),
    );
    #[allow(
        clippy::arc_with_non_send_sync,
        reason = "the single-thread configuration keeps shared state on its Executor's thread"
    )]
    let shared = Arc::new(SharedGlobalState::new(Arc::new(loader)));
    let mut executor = Executor::new(shared.clone());
    executor.entrypoint(main).unwrap();
    for calls in [&DIRECT_ASYNC_CALLS, &DEFERRED_ASYNC_CALLS] {
        calls.with(|calls| calls.borrow_mut().clear());
    }
    let result = executor.run_entrypoint();
    executor.wait_for_foreground_workers();
    shared.shutdown_workers();
    assert!(matches!(result, ExecutorResult::Exited(42)), "{result:?}");
    // The framework's own methods are runtime-async from .NET 11 on.
    let ours = ["Target.", "Base.", "Derived.", "NotAsync."];
    let [direct, mut deferred] = [&DIRECT_ASYNC_CALLS, &DEFERRED_ASYNC_CALLS].map(|calls| {
        let calls = calls.take();
        calls
            .into_iter()
            .filter(|call| ours.iter().any(|ty| call.starts_with(ty)))
            .collect::<Vec<_>>()
    });
    assert_eq!(
        deferred.remove(0),
        "Target.M",
        "`Main` needs the task of `M`"
    );
    Calls { direct, deferred }
}

/// The runtime-async bodies that ran below `M`, in call order.
struct Calls {
    /// For the await of their caller.
    direct: Vec<String>,
    /// For a task.
    deferred: Vec<String>,
}

impl Calls {
    #[track_caller]
    fn ran_directly(self, expected: &[&str]) {
        assert_eq!(self.direct, expected);
        assert_eq!(self.deferred, [""; 0]);
    }

    #[track_caller]
    fn produced_tasks(self, expected: &[&str]) {
        assert_eq!(self.deferred, expected);
        assert_eq!(self.direct, [""; 0]);
    }
}

struct Program {
    await_task: MethodRefIndex,
    await_value_task: MethodRefIndex,
    await_int: GenericMethodInstantiation,
    await_configured: MethodRefIndex,
    await_configured_int: GenericMethodInstantiation,
    await_configured_value_int: GenericMethodInstantiation,
    configure_task: MethodRefIndex,
    configure_task_of: MethodRefIndex,
    configure_value_task_of: MethodRefIndex,
    value_result: MethodRefIndex,
    static_method: MethodIndex,
    nothing: MethodIndex,
    value: MethodIndex,
    awaits: MethodIndex,
    not_async: MethodIndex,
    jumps: MethodIndex,
    catches_and_jumps: MethodIndex,
    throws_object: MethodIndex,
    invalid_program: MethodType,
    interface_method: MethodIndex,
    virtual_method: MethodIndex,
    derived_ctor: MethodIndex,
    plain_ctor: MethodIndex,
    func_ctor: MethodRefIndex,
    func_invoke: MethodRefIndex,
    combine: MethodRefIndex,
    get_type: MethodRefIndex,
    get_method: MethodRefIndex,
    invoke: MethodRefIndex,
    target: MethodType,
    derived: MethodType,
    func: MethodType,
    task_of_int: MethodType,
    value_task_of_int: MethodType,
}

fn instructions(build: impl FnOnce(&Program) -> Vec<Instruction>) -> Calls {
    calls(|p| make_test_method!(max_stack: 4, instructions: build(p)))
}

#[test]
fn a_static_call_runs_directly() {
    let calls = instructions(|p| {
        asm! {
            call p.nothing;
            call p.await_value_task;
            call p.static_method;
            call p.await_int.clone();
            Return;
        }
    });
    calls.ran_directly(&["Target.Nothing", "Target.Static"]);
}

#[test]
fn virtual_and_interface_calls_run_the_override_directly() {
    for method in [
        |p: &Program| p.virtual_method,
        |p: &Program| p.interface_method,
    ] {
        let calls = instructions(|p| {
            asm! {
                new_object p.derived_ctor;
                call_virtual method(p);
                call p.await_int.clone();
                Return;
            }
        });
        calls.ran_directly(&["Derived.Virtual"]);
    }
}

#[test]
fn a_constrained_call_runs_directly() {
    let calls = calls(|p| {
        make_test_method!(
            max_stack: 1,
            instructions: asm! {
                new_object p.derived_ctor;
                StoreLocal 0;
                LoadLocalAddress 0;
                call_virtual_constrained p.derived.clone(), p.interface_method;
                call p.await_int.clone();
                Return;
            },
            locals: vec![LocalVariable::new(p.derived.clone())]
        )
    });
    calls.ran_directly(&["Derived.Virtual"]);
}

#[test]
fn a_delegate_with_one_target_runs_it_directly() {
    let open_static = instructions(|p| {
        asm! {
            LoadNull;
            load_method_pointer p.static_method;
            new_object p.func_ctor;
            call_virtual p.func_invoke;
            call p.await_int.clone();
            Return;
        }
    });
    open_static.ran_directly(&["Target.Static"]);
    let closed_virtual = instructions(|p| {
        asm! {
            new_object p.derived_ctor;
            Duplicate;
            load_virtual_method_pointer p.virtual_method;
            new_object p.func_ctor;
            call_virtual p.func_invoke;
            call p.await_int.clone();
            Return;
        }
    });
    closed_virtual.ran_directly(&["Derived.Virtual"]);
}

/// The results of a multicast delegate's targets go to the VM's loop over them.
#[test]
fn a_multicast_delegate_produces_tasks() {
    let calls = instructions(|p| {
        asm! {
            LoadNull;
            load_method_pointer p.static_method;
            new_object p.func_ctor;
            Duplicate;
            call p.combine;
            cast_class p.func.clone();
            call_virtual p.func_invoke;
            call p.await_int.clone();
            Return;
        }
    });
    calls.produced_tasks(&["Target.Static", "Target.Static"]);
}

#[test]
fn a_reflection_call_produces_a_task() {
    let calls = instructions(|p| {
        asm! {
            LoadTokenType p.target.clone();
            call p.get_type;
            load_string "Static";
            call p.get_method;
            LoadNull;
            LoadNull;
            call_virtual p.invoke;
            cast_class p.task_of_int.clone();
            call p.await_int.clone();
            Return;
        }
    });
    calls.produced_tasks(&["Target.Static"]);
}

#[test]
fn a_stored_task_is_produced() {
    let calls = calls(|p| {
        make_test_method!(
            max_stack: 1,
            instructions: asm! {
                call p.static_method;
                StoreLocal 0;
                LoadLocal 0;
                call p.await_int.clone();
                Return;
            },
            locals: vec![LocalVariable::new(p.task_of_int.clone())]
        )
    });
    calls.produced_tasks(&["Target.Static"]);
}

/// `Task t = Static(); await t;`: the `Await` overload takes `Task`, the method returns
/// `Task<int>`. CoreCLR 11.0.1 throws `InvalidProgramException` here; the VM keeps the task.
#[test]
fn a_discarded_result_awaited_as_task_is_produced() {
    let calls = instructions(|p| {
        asm! {
            call p.static_method;
            call p.await_task;
            LoadConstantInt32 42;
            Return;
        }
    });
    calls.produced_tasks(&["Target.Static"]);
}

/// Neither callee is a runtime-async body, so each one's own call of `Static` returns a task to
/// a caller that is not at an await.
#[test]
fn a_callee_that_is_not_async_produces_its_task() {
    let calls = instructions(|p| {
        asm! { call p.not_async; call p.await_int.clone(); Return; }
    });
    calls.produced_tasks(&["Target.Static"]);
    let calls = instructions(|p| {
        asm! {
            new_object p.plain_ctor;
            call_virtual p.virtual_method;
            call p.await_int.clone();
            Return;
        }
    });
    calls.produced_tasks(&["Target.Static"]);
}

#[test]
fn a_callee_that_awaits_runs_directly() {
    let calls = instructions(|p| {
        asm! { call p.awaits; call p.await_int.clone(); Return; }
    });
    calls.ran_directly(&["Target.Awaits", "Target.Static"]);
}

#[test]
fn a_configured_task_runs_directly() {
    for continue_on_captured_context in [0, 1] {
        let calls = instructions(|p| {
            asm! {
                call p.awaits;
                LoadConstantInt32 continue_on_captured_context;
                call_virtual p.configure_task_of;
                call p.await_configured_int.clone();
                Return;
            }
        });
        calls.ran_directly(&["Target.Awaits", "Target.Static"]);
    }
}

/// The local that would hold the value task keeps its value, here the default: 42 + 0.
#[test]
fn a_configured_value_task_runs_directly_and_leaves_its_local() {
    for continue_on_captured_context in [0, 1] {
        let calls = calls(|p| {
            make_test_method!(
                max_stack: 2,
                instructions: asm! {
                    call p.value;
                    StoreLocal 0;
                    LoadLocalAddress 0;
                    LoadConstantInt32 continue_on_captured_context;
                    call p.configure_value_task_of;
                    call p.await_configured_value_int.clone();
                    LoadLocalAddress 0;
                    call p.value_result;
                    Add;
                    Return;
                },
                locals: vec![LocalVariable::new(p.value_task_of_int.clone())]
            )
        });
        calls.ran_directly(&["Target.Value"]);
    }
}

/// CoreCLR matches no await shape after a delegate call.
#[test]
fn a_configured_delegate_call_produces_a_task() {
    let calls = instructions(|p| {
        asm! {
            LoadNull;
            load_method_pointer p.static_method;
            new_object p.func_ctor;
            call_virtual p.func_invoke;
            LoadConstantInt32 0;
            call_virtual p.configure_task_of;
            call p.await_configured_int.clone();
            Return;
        }
    });
    calls.produced_tasks(&["Target.Static"]);
}

/// `Task t = Static(); await t.ConfigureAwait(false);`, as `a_discarded_result_awaited_as_task_is_produced`.
#[test]
fn a_discarded_result_awaited_as_configured_task_is_produced() {
    let calls = instructions(|p| {
        asm! {
            call p.static_method;
            LoadConstantInt32 0;
            call_virtual p.configure_task;
            call p.await_configured;
            LoadConstantInt32 42;
            Return;
        }
    });
    calls.produced_tasks(&["Target.Static"]);
}

/// `await (c ? Static() : Static())`: neither call is in the basic block of the await.
#[test]
fn an_await_that_two_calls_reach_gets_a_task() {
    let calls = instructions(|p| {
        asm! {
            LoadConstantInt32 0;
            BranchTruthy other;
            call p.static_method;
            Branch join;
            @other call p.static_method;
            @join call p.await_int.clone();
            Return;
        }
    });
    calls.produced_tasks(&["Target.Static"]);
    let calls = instructions(|p| {
        asm! {
            LoadConstantInt32 1;
            BranchTruthy other;
            call p.static_method;
            Branch join;
            @other call p.static_method;
            @join call p.await_int.clone();
            Return;
        }
    });
    calls.produced_tasks(&["Target.Static"]);
}

/// Awaits a jumping method inside `catch (InvalidProgramException)`, which makes `M` return 42.
/// Without the exception `M` returns 0. With `stored`, the call is made and its task kept before
/// the protected region, so an exception from the call itself is unhandled.
fn awaits_a_jumping_method(callee: fn(&Program) -> MethodIndex, stored: bool) -> Calls {
    calls(|p| {
        let callee = callee(p);
        let await_int = p.await_int.clone();
        let mut code = if stored {
            asm! { call callee; StoreLocal 1; }
        } else {
            vec![]
        };
        let try_offset = code.len();
        code.extend(if stored {
            asm! { LoadLocal 1; }
        } else {
            asm! { call callee; }
        });
        code.extend(asm! { call await_int; Pop; });
        let handler_offset = code.len() + 1;
        let end = handler_offset + 4;
        code.extend([
            Instruction::Leave(end),
            Instruction::Pop,
            Instruction::LoadConstantInt32(42),
            Instruction::StoreLocal(0),
            Instruction::Leave(end),
        ]);
        code.extend(asm! { LoadLocal 0; Return; });
        make_test_method!(
            max_stack: 1,
            instructions: code,
            locals: vec![
                LocalVariable::new(ctype! { int }),
                LocalVariable::new(p.task_of_int.clone()),
            ],
            data_sections: vec![body::DataSection::ExceptionHandlers(vec![body::Exception {
                kind: body::ExceptionKind::TypedException(p.invalid_program.clone()),
                try_offset,
                try_length: handler_offset - try_offset,
                handler_offset,
                handler_length: end - handler_offset,
            }])]
        )
    })
}

type Callee = fn(&Program) -> MethodIndex;
const JUMPING: [(Callee, &str); 2] = [
    (|p| p.jumps, "Target.Jumps"),
    (|p| p.catches_and_jumps, "Target.CatchesAndJumps"),
];

/// The call returns a task, and awaiting it throws. The body's own handler does not see the
/// exception.
#[test]
fn a_jumping_method_returns_a_faulted_task() {
    for (callee, name) in JUMPING {
        awaits_a_jumping_method(callee, true).produced_tasks(&[name]);
    }
}

#[test]
fn a_directly_awaited_jumping_method_throws_at_the_await() {
    for (callee, name) in JUMPING {
        awaits_a_jumping_method(callee, false).ran_directly(&[name]);
    }
}

/// A thrown object that is no `Exception` is wrapped in a `RuntimeWrappedException`, so it
/// ends in a faulted task like any exception, and the caller's handler does not run.
#[test]
fn an_object_that_is_no_exception_faults_the_task_of_a_body_that_owes_one() {
    let calls = calls(|p| {
        make_test_method!(
            max_stack: 1,
            instructions: vec![
                Instruction::call(p.throws_object),
                Instruction::Pop,
                Instruction::Leave(5),
                Instruction::Pop,
                Instruction::Leave(7),
                Instruction::LoadConstantInt32(42),
                Instruction::Return,
                Instruction::LoadConstantInt32(0),
                Instruction::Return,
            ],
            data_sections: vec![body::DataSection::ExceptionHandlers(vec![body::Exception {
                kind: body::ExceptionKind::TypedException(ctype! { object }),
                try_offset: 0,
                try_length: 3,
                handler_offset: 3,
                handler_length: 2,
            }])]
        )
    });
    calls.produced_tasks(&["Target.ThrowsObject"]);
}
