//! Recognition of the calls whose task the next instruction awaits, in hand-built bodies that name
//! the installed framework's types.
use crate::{state::SharedGlobalState, sync::Arc};
use dotnet_assemblies::AssemblyLoader;
use dotnet_types::{TypeDescription, generics::GenericLookup, members::MethodDescription};
use dotnet_vm_data::{AsyncBody, AsyncReturn, AwaitSite};
use dotnetdll::prelude::*;

/// What a test body can name.
struct Tokens {
    /// `static` methods, each returning one of the task types and none of them async.
    task: MethodIndex,
    task_of: MethodIndex,
    value_task: MethodIndex,
    value_task_of: MethodIndex,
    /// `AsyncHelpers.Await` for each of them.
    await_task: MethodRefIndex,
    await_task_of: GenericMethodInstantiation,
    await_value_task: MethodRefIndex,
    await_value_task_of: GenericMethodInstantiation,
    await_configured: MethodRefIndex,
    unsafe_await_awaiter: GenericMethodInstantiation,
    /// `Await(Task)` of a type with the same name in another namespace.
    other_await: MethodIndex,
    /// An `Await(Task)` that `AsyncHelpers` does not define.
    missing_await: MethodRefIndex,
    exception: MethodType,
}

/// Builds part of a test body from the tokens.
type With<T> = fn(&Tokens) -> T;

/// Builds `static async Task M()` with the body `build` returns and scans it.
fn scan(build: impl FnOnce(&Tokens) -> body::Method) -> AsyncBody {
    let loader = AssemblyLoader::new(
        dotnet_assemblies::find_dotnet_app_path()
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned(),
    )
    .unwrap();
    const TASKS: &str = "System.Threading.Tasks";
    const SERVICES: &str = "System.Runtime.CompilerServices";
    let (mut resolution, system_runtime, target) =
        make_test_assembly!("Shapes.dll", "Shapes", "Target");
    let mut external = |namespace: &'static str, name: &'static str| {
        resolution.push_type_reference(ExternalTypeReference::new(
            Some(namespace.into()),
            name,
            ResolutionScope::Assembly(system_runtime),
        ))
    };
    let class = |ty: TypeRefIndex| -> MethodType { BaseType::class(ty).into() };
    let of = |ty: TypeRefIndex, argument: MethodType| -> MethodType {
        BaseType::class(TypeSource::generic(ty, vec![argument])).into()
    };
    let task = class(external(TASKS, "Task"));
    let task_of = external(TASKS, "Task`1");
    let value_task = class(external(TASKS, "ValueTask"));
    let value_task_of = external(TASKS, "ValueTask`1");
    let configured = class(external(SERVICES, "ConfiguredTaskAwaitable"));
    let helpers = class(external(SERVICES, "AsyncHelpers"));
    let exception = class(external("System", "Exception"));
    let task_of_t = of(task_of, ctype! { M0 });
    let value_task_of_t = of(value_task_of, ctype! { M0 });
    let task_of_int = of(task_of, ctype! { int });
    let value_task_of_int = of(value_task_of, ctype! { int });

    // `static void Await(Task)` on a type of this assembly that only shares the short name.
    let other_helpers =
        resolution.push_type_definition(TypeDefinition::new(Some("Other".into()), "AsyncHelpers"));
    let other_await = resolution.push_method(
        other_helpers,
        Method::new(
            Accessibility::Public,
            msig! { static void (@task) },
            "Await",
            Some(make_test_method!(max_stack: 0, instructions: asm! { Return; })),
        ),
    );

    let mut callee = |name: &'static str, signature| {
        resolution.push_method(
            target,
            Method::new(
                Accessibility::Public,
                signature,
                name,
                Some(make_test_method!(max_stack: 0, instructions: asm! { Return; })),
            ),
        )
    };
    let callees = [
        callee("Task", msig! { static @task () }),
        callee("TaskOf", msig! { static @task_of_int () }),
        callee("ValueTask", msig! { static @value_task () }),
        callee("ValueTaskOf", msig! { static @value_task_of_int () }),
    ];
    let mut reference = |reference| resolution.push_method_reference(reference);
    let of_int =
        |method: MethodRefIndex| GenericMethodInstantiation::new(method, vec![ctype! { int }]);
    let tokens = Tokens {
        task: callees[0],
        task_of: callees[1],
        value_task: callees[2],
        value_task_of: callees[3],
        await_task: reference(method_ref! { static void @helpers::Await(@task) }),
        await_task_of: of_int(reference(
            method_ref! { static M0 @helpers::Await<1>(@task_of_t) },
        )),
        await_value_task: reference(method_ref! { static void @helpers::Await(@value_task) }),
        await_value_task_of: of_int(reference(
            method_ref! { static M0 @helpers::Await<1>(@value_task_of_t) },
        )),
        await_configured: reference(method_ref! { static void @helpers::Await(@configured) }),
        unsafe_await_awaiter: of_int(reference(
            method_ref! { static void @helpers::UnsafeAwaitAwaiter<1>(M0) },
        )),
        other_await,
        missing_await: reference(method_ref! { static void @helpers::Await(@task, int) }),
        exception,
    };
    let mut method = Method::new(
        Accessibility::Public,
        msig! { static @task () },
        "M",
        Some(build(&tokens)),
    );
    method.runtime_async = true;
    resolution.push_method(target, method);

    let resolution = loader.register_owned_assembly(resolution);
    #[allow(
        clippy::arc_with_non_send_sync,
        reason = "the single-thread configuration keeps shared state on its Executor's thread"
    )]
    let shared = Arc::new(SharedGlobalState::new(Arc::new(loader)));
    let target = TypeDescription::new(resolution, target);
    let method = MethodDescription::new(
        target,
        GenericLookup::default(),
        MethodMemberIndex::Method(target.definition().methods.len() - 1),
    );
    let info = shared
        .caches
        .get_method_info(method, &GenericLookup::default(), shared.clone())
        .unwrap();
    let body = info.async_body.expect("M is runtime-async");
    Arc::unwrap_or_clone(body)
}

fn scan_instructions(build: impl FnOnce(&Tokens) -> Vec<Instruction>) -> AsyncBody {
    scan(|tokens| make_test_method!(max_stack: 2, instructions: build(tokens)))
}

fn site(call: usize, expects: AsyncReturn) -> AwaitSite {
    AwaitSite {
        call,
        awaited: call + 1,
        expects,
    }
}

#[test]
fn a_call_followed_by_its_await_is_a_site_for_each_task_type() {
    let body = scan_instructions(|t| {
        asm! {
            call t.task;
            call t.await_task;
            call t.task_of;
            call t.await_task_of.clone();
            Pop;
            call t.value_task;
            call t.await_value_task;
            call t.value_task_of;
            call t.await_value_task_of.clone();
            Pop;
            Return;
        }
    });
    let sites = [
        site(0, AsyncReturn::Task),
        site(2, AsyncReturn::TaskOf),
        site(5, AsyncReturn::ValueTask),
        site(7, AsyncReturn::ValueTaskOf),
    ];
    assert_eq!(*body.await_sites, sites);
    for (ip, expected) in [
        (0, Some(&sites[0])),
        (1, None),
        (7, Some(&sites[3])),
        (11, None),
    ] {
        assert_eq!(body.await_site_at(ip), expected, "{ip}");
    }
}

#[test]
fn every_call_instruction_can_be_a_site() {
    let source = |t: &Tokens| MethodSource::User(t.task.into());
    let calls: [fn(&Tokens, MethodSource) -> Instruction; 5] = [
        |_, method| Instruction::CallVirtual {
            skip_null_check: false,
            param0: method,
        },
        |t, method| Instruction::CallConstrained(t.exception.clone(), method),
        |t, method| Instruction::CallVirtualConstrained(t.exception.clone(), method),
        |_, method| Instruction::Call {
            tail_call: true,
            param0: method,
        },
        |_, method| Instruction::CallVirtualTail(method),
    ];
    for call in calls {
        let body = scan_instructions(|t| {
            let mut instructions = asm! { call t.await_task; Return; };
            instructions.insert(0, call(t, source(t)));
            instructions
        });
        assert_eq!(*body.await_sites, [site(0, AsyncReturn::Task)]);
    }
}

/// `Task t = M(); await t;` where `M` returns `Task<int>`: the site records what the await takes,
/// so the call does not match it.
#[test]
fn a_site_expects_the_type_the_await_takes() {
    let body = scan_instructions(|t| {
        asm! { call t.task_of; call t.await_task; Return; }
    });
    assert_eq!(*body.await_sites, [site(0, AsyncReturn::Task)]);
}

#[test]
fn other_shapes_are_not_sites() {
    let cases: [(&str, With<Vec<Instruction>>); 7] = [
        ("task kept in a local", |t| {
            asm! { call t.task; StoreLocal 0; LoadLocal 0; call t.await_task; Return; }
        }),
        ("not a call", |t| {
            asm! { LoadNull; call t.await_task; Return; }
        }),
        ("configured awaitable", |t| {
            asm! { call t.task; call t.await_configured; Return; }
        }),
        ("awaiter", |t| {
            asm! { call t.task; call t.unsafe_await_awaiter.clone(); Return; }
        }),
        ("another type named AsyncHelpers", |t| {
            asm! { call t.task; call t.other_await; Return; }
        }),
        ("unresolvable overload", |t| {
            asm! { call t.task; call t.missing_await; Return; }
        }),
        ("await not called", |t| {
            asm! { call t.task; load_method_pointer t.await_task; Return; }
        }),
    ];
    for (name, instructions) in cases {
        assert_eq!(*scan_instructions(instructions).await_sites, [], "{name}");
    }
}

#[test]
fn a_pattern_cut_off_by_the_end_of_the_body_is_not_a_site() {
    let body = scan_instructions(|t| asm! { call t.task; });
    assert_eq!(*body.await_sites, []);
    assert_eq!(*scan_instructions(|_| vec![]).await_sites, []);
}

/// One protected region at 0..3 whose handler, or filter and handler, follows it. Only the site
/// in the region itself and the one after the handler count.
#[test]
fn a_site_in_a_handler_or_filter_is_left_out() {
    use body::ExceptionKind;
    let kinds: [(&str, With<ExceptionKind>, usize); 4] = [
        (
            "catch",
            |t| ExceptionKind::TypedException(t.exception.clone()),
            3,
        ),
        ("finally", |_| ExceptionKind::Finally, 3),
        ("fault", |_| ExceptionKind::Fault, 3),
        // The filter block is 3..6 and its handler 6..9.
        ("filter", |_| ExceptionKind::Filter { offset: 3 }, 6),
    ];
    for (name, kind, handler_offset) in kinds {
        let body = scan(|t| {
            let instructions = asm! {
                call t.task;
                call t.await_task;
                NoOperation;
                call t.task;
                call t.await_task;
                NoOperation;
                call t.task;
                call t.await_task;
                NoOperation;
                call t.task;
                call t.await_task;
                Return;
            };
            make_test_method!(
                max_stack: 1,
                instructions: instructions,
                data_sections: vec![body::DataSection::ExceptionHandlers(vec![body::Exception {
                    kind: kind(t),
                    try_offset: 0,
                    try_length: 3,
                    handler_offset,
                    handler_length: 9 - handler_offset,
                }])]
            )
        });
        assert_eq!(
            *body.await_sites,
            [site(0, AsyncReturn::Task), site(9, AsyncReturn::Task)],
            "{name}"
        );
    }
}

#[test]
fn a_body_runs_directly_unless_it_names_async_helpers_or_jumps() {
    let cases: [(&str, bool, With<Vec<Instruction>>); 6] = [
        ("calls a task method", true, |t| {
            asm! { call t.task; Pop; Return; }
        }),
        ("another type named AsyncHelpers", true, |t| {
            asm! { LoadNull; call t.other_await; Return; }
        }),
        ("awaits", false, |t| {
            asm! { LoadNull; call t.await_task; Return; }
        }),
        ("awaits an awaiter", false, |t| {
            asm! { LoadConstantInt32 0; call t.unsafe_await_awaiter.clone(); Return; }
        }),
        ("takes the address of an await", false, |t| {
            asm! { load_method_pointer t.await_task; Pop; Return; }
        }),
        ("jumps", false, |t| {
            vec![Instruction::Jump(MethodSource::User(t.task.into()))]
        }),
    ];
    for (name, direct, instructions) in cases {
        assert_eq!(
            scan_instructions(instructions).runs_directly,
            direct,
            "{name}"
        );
    }
}
