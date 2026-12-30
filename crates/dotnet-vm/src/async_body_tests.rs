//! Recognition of the calls whose task the next instructions await, in hand-built bodies that name
//! the installed framework's types.
use crate::{state::SharedGlobalState, sync::Arc};
use dotnet_assemblies::AssemblyLoader;
use dotnet_types::{TypeDescription, generics::GenericLookup, members::MethodDescription};
use dotnet_vm_data::{AsyncBody, AsyncReturn, AwaitSite, ContinueOn};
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
    /// The same after `ConfigureAwait`.
    await_configured: MethodRefIndex,
    await_configured_of: GenericMethodInstantiation,
    await_configured_value: MethodRefIndex,
    await_configured_value_of: GenericMethodInstantiation,
    /// `ConfigureAwait(bool)` of each task type.
    configure_task: MethodRefIndex,
    configure_task_of: MethodRefIndex,
    configure_value_task: MethodRefIndex,
    configure_value_task_of: MethodRefIndex,
    /// `Task.ConfigureAwait(ConfigureAwaitOptions)`.
    configure_options: MethodRefIndex,
    /// `Func<Task>.Invoke()`.
    func_invoke: MethodRefIndex,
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
    let value = |ty: TypeRefIndex| -> MethodType { BaseType::valuetype(ty).into() };
    let value_of = |ty: TypeRefIndex, argument: MethodType| -> MethodType {
        BaseType::valuetype(TypeSource::generic(ty, vec![argument])).into()
    };
    let configured = value(external(SERVICES, "ConfiguredTaskAwaitable"));
    let configured_of = external(SERVICES, "ConfiguredTaskAwaitable`1");
    let configured_value = value(external(SERVICES, "ConfiguredValueTaskAwaitable"));
    let configured_value_of = external(SERVICES, "ConfiguredValueTaskAwaitable`1");
    let configured_of_t = value_of(configured_of, ctype! { M0 });
    let configured_value_of_t = value_of(configured_value_of, ctype! { M0 });
    let configured_of_result = value_of(configured_of, ctype! { T0 });
    let configured_value_of_result = value_of(configured_value_of, ctype! { T0 });
    let options = value(external(TASKS, "ConfigureAwaitOptions"));
    let func = of(external("System", "Func`1"), task.clone());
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
        await_configured_of: of_int(reference(
            method_ref! { static M0 @helpers::Await<1>(@configured_of_t) },
        )),
        await_configured_value: reference(
            method_ref! { static void @helpers::Await(@configured_value) },
        ),
        await_configured_value_of: of_int(reference(
            method_ref! { static M0 @helpers::Await<1>(@configured_value_of_t) },
        )),
        configure_task: reference(method_ref! { @configured @task::ConfigureAwait(bool) }),
        configure_task_of: reference(
            method_ref! { @configured_of_result @task_of_int::ConfigureAwait(bool) },
        ),
        configure_value_task: reference(
            method_ref! { @configured_value @value_task::ConfigureAwait(bool) },
        ),
        configure_value_task_of: reference(
            method_ref! { @configured_value_of_result @value_task_of_int::ConfigureAwait(bool) },
        ),
        configure_options: reference(method_ref! { @configured @task::ConfigureAwait(@options) }),
        func_invoke: reference(method_ref! { T0 @func::Invoke() }),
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
        continue_on: ContinueOn::CapturedContext,
    }
}

/// The site of `M; ldc.i4.*; callvirt ConfigureAwait; call Await`.
fn configured_site(call: usize, expects: AsyncReturn, continue_on: ContinueOn) -> AwaitSite {
    AwaitSite {
        call,
        awaited: call + 3,
        expects,
        continue_on,
    }
}

/// The site of `M; stloc; ldloca; ldc.i4.*; call ConfigureAwait; call Await`.
fn configured_value_site(call: usize, expects: AsyncReturn, continue_on: ContinueOn) -> AwaitSite {
    AwaitSite {
        awaited: call + 5,
        ..configured_site(call, expects, continue_on)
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
fn a_configured_task_is_a_site() {
    use ContinueOn::{AnyContext, CapturedContext};
    let body = scan_instructions(|t| {
        asm! {
            call t.task;
            LoadConstantInt32 0;
            call_virtual t.configure_task;
            call t.await_configured;
            call t.task_of;
            LoadConstantInt32 1;
            call_virtual t.configure_task_of;
            call t.await_configured_of.clone();
            Pop;
            Return;
        }
    });
    let sites = [
        configured_site(0, AsyncReturn::Task, AnyContext),
        configured_site(4, AsyncReturn::TaskOf, CapturedContext),
    ];
    assert_eq!(*body.await_sites, sites);
    for (ip, expected) in [
        (0, None),
        (2, None),
        (3, Some(&sites[0])),
        (7, Some(&sites[1])),
    ] {
        assert_eq!(body.await_site_awaited_at(ip), expected, "{ip}");
    }
}

#[test]
fn a_task_configured_with_the_options_none_or_captured_context_is_a_site() {
    use ContinueOn::{AnyContext, CapturedContext};
    let body = scan_instructions(|t| {
        asm! {
            call t.task;
            LoadConstantInt32 0;
            call_virtual t.configure_options;
            call t.await_configured;
            call t.task;
            LoadConstantInt32 1;
            call_virtual t.configure_options;
            call t.await_configured;
            Return;
        }
    });
    let sites = [
        configured_site(0, AsyncReturn::Task, AnyContext),
        configured_site(4, AsyncReturn::Task, CapturedContext),
    ];
    assert_eq!(*body.await_sites, sites);
}

#[test]
fn a_configured_value_task_is_a_site() {
    use ContinueOn::{AnyContext, CapturedContext};
    let body = scan_instructions(|t| {
        asm! {
            call t.value_task;
            StoreLocal 0;
            LoadLocalAddress 0;
            LoadConstantInt32 1;
            call t.configure_value_task;
            call t.await_configured_value;
            call t.value_task_of;
            StoreLocal 300;
            LoadLocalAddress 300;
            LoadConstantInt32 0;
            call t.configure_value_task_of;
            call t.await_configured_value_of.clone();
            Pop;
            Return;
        }
    });
    let sites = [
        configured_value_site(0, AsyncReturn::ValueTask, CapturedContext),
        configured_value_site(6, AsyncReturn::ValueTaskOf, AnyContext),
    ];
    assert_eq!(*body.await_sites, sites);
    assert_eq!(body.await_site_awaited_at(5), Some(&sites[0]));
    assert_eq!(body.await_site_awaited_at(11), Some(&sites[1]));
}

/// CoreCLR finds the shapes within one basic block. In `await (c ? M(1) : M(2))` the second call
/// falls through to the await that the first one jumps to.
#[test]
fn a_site_is_in_one_basic_block() {
    let cases: [(&str, With<Vec<Instruction>>); 3] = [
        ("await", |t| {
            asm! {
                LoadConstantInt32 0;
                BranchTruthy skip;
                call t.task;
                Branch join;
            @skip
                call t.task;
            @join
                call t.await_task;
                Return;
            }
        }),
        ("ConfigureAwait of a task", |t| {
            asm! {
                LoadConstantInt32 0;
                BranchTruthy skip;
                call t.task;
                Branch join;
            @skip
                call t.task;
            @join
                LoadConstantInt32 0;
                call_virtual t.configure_task;
                call t.await_configured;
                Return;
            }
        }),
        ("a loop that awaits one value task again", |t| {
            asm! {
                call t.value_task;
                StoreLocal 0;
            @again
                LoadLocalAddress 0;
                LoadConstantInt32 0;
                call t.configure_value_task;
                call t.await_configured_value;
                LoadConstantInt32 0;
                BranchTruthy again;
                Return;
            }
        }),
    ];
    for (name, instructions) in cases {
        assert_eq!(*scan_instructions(instructions).await_sites, [], "{name}");
    }
    // A jump to the call itself, or to what follows the await, changes nothing.
    let body = scan_instructions(|t| {
        asm! {
        @again
            call t.task;
            call t.await_task;
            LoadConstantInt32 0;
            BranchTruthy again;
            Return;
        }
    });
    assert_eq!(*body.await_sites, [site(0, AsyncReturn::Task)]);
}

/// `ValueTask t = M(); try { await t.ConfigureAwait(false); } catch { }`: the evaluation stack is
/// empty after the store, so a protected region can begin there.
#[test]
fn a_protected_region_that_begins_inside_the_shape_rules_it_out() {
    for (try_offset, expected) in [
        (
            0,
            &[configured_value_site(
                0,
                AsyncReturn::ValueTask,
                ContinueOn::AnyContext,
            )][..],
        ),
        (2, &[]),
    ] {
        let body = scan(|t| {
            make_test_method!(
                max_stack: 2,
                instructions: asm! {
                    call t.value_task;
                    StoreLocal 0;
                    LoadLocalAddress 0;
                    LoadConstantInt32 0;
                    call t.configure_value_task;
                    call t.await_configured_value;
                    Leave end;
                    Pop;
                    Leave end;
                @end
                    Return;
                },
                data_sections: vec![body::DataSection::ExceptionHandlers(vec![body::Exception {
                    kind: body::ExceptionKind::TypedException(t.exception.clone()),
                    try_offset,
                    try_length: 7 - try_offset,
                    handler_offset: 7,
                    handler_length: 2,
                }])]
            )
        });
        assert_eq!(*body.await_sites, *expected, "{try_offset}");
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
    let cases: [(&str, With<Vec<Instruction>>); 17] = [
        ("task kept in a local", |t| {
            asm! { call t.task; StoreLocal 0; LoadLocal 0; call t.await_task; Return; }
        }),
        ("not a call", |t| {
            asm! { LoadNull; call t.await_task; Return; }
        }),
        ("another local", |t| {
            asm! {
                call t.value_task; StoreLocal 0; LoadLocalAddress 1; LoadConstantInt32 0;
                call t.configure_value_task; call t.await_configured_value; Return;
            }
        }),
        ("value task stored and not configured", |t| {
            asm! {
                call t.value_task; StoreLocal 0; LoadLocalAddress 0; call t.await_value_task;
                Return;
            }
        }),
        ("task configured through a local", |t| {
            asm! {
                call t.task; StoreLocal 0; LoadLocal 0; LoadConstantInt32 0;
                call_virtual t.configure_task; call t.await_configured; Return;
            }
        }),
        ("value task configured without a local", |t| {
            asm! {
                call t.value_task; LoadConstantInt32 0; call t.configure_value_task;
                call t.await_configured_value; Return;
            }
        }),
        ("argument not constant", |t| {
            asm! {
                call t.task; LoadLocal 0; call_virtual t.configure_task; call t.await_configured;
                Return;
            }
        }),
        ("argument not a Boolean", |t| {
            asm! {
                call t.task; LoadConstantInt32 2; call_virtual t.configure_task;
                call t.await_configured; Return;
            }
        }),
        ("ConfigureAwaitOptions.SuppressThrowing", |t| {
            asm! {
                call t.task; LoadConstantInt32 2; call_virtual t.configure_options;
                call t.await_configured; Return;
            }
        }),
        ("awaitable of another task type", |t| {
            asm! {
                call t.task; LoadConstantInt32 0; call_virtual t.configure_task;
                call t.await_configured_of.clone(); Return;
            }
        }),
        ("configured and not awaited", |t| {
            asm! {
                call t.task; LoadConstantInt32 0; call_virtual t.configure_task; Pop; Return;
            }
        }),
        ("configured after a delegate call", |t| {
            asm! {
                LoadNull; call_virtual t.func_invoke; LoadConstantInt32 0;
                call_virtual t.configure_task; call t.await_configured; Return;
            }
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
    let shapes: [With<Vec<Instruction>>; 3] = [
        |t| asm! { call t.task; call t.await_task; },
        |t| {
            asm! {
                call t.task; LoadConstantInt32 0; call_virtual t.configure_task;
                call t.await_configured;
            }
        },
        |t| {
            asm! {
                call t.value_task; StoreLocal 0; LoadLocalAddress 0; LoadConstantInt32 0;
                call t.configure_value_task; call t.await_configured_value;
            }
        },
    ];
    for shape in shapes {
        let whole = scan_instructions(shape).await_sites;
        let [site] = *whole else {
            panic!("{whole:?}");
        };
        for length in 0..=site.awaited {
            let body = scan_instructions(|t| {
                let mut instructions = shape(t);
                instructions.truncate(length);
                instructions
            });
            assert_eq!(*body.await_sites, [], "{length} of {site:?}");
        }
    }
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
fn a_configured_site_in_a_handler_is_left_out() {
    let body = scan(|t| {
        make_test_method!(
            max_stack: 2,
            instructions: asm! {
                NoOperation;
                Leave end;
                Pop;
                call t.task;
                LoadConstantInt32 0;
                call_virtual t.configure_task;
                call t.await_configured;
                call t.value_task;
                StoreLocal 0;
                LoadLocalAddress 0;
                LoadConstantInt32 0;
                call t.configure_value_task;
                call t.await_configured_value;
                Leave end;
                @end call t.task;
                LoadConstantInt32 0;
                call_virtual t.configure_task;
                call t.await_configured;
                Return;
            },
            data_sections: vec![body::DataSection::ExceptionHandlers(vec![body::Exception {
                kind: body::ExceptionKind::TypedException(t.exception.clone()),
                try_offset: 0,
                try_length: 2,
                handler_offset: 2,
                handler_length: 12,
            }])]
        )
    });
    assert_eq!(
        *body.await_sites,
        [configured_site(
            14,
            AsyncReturn::Task,
            ContinueOn::AnyContext
        )]
    );
}

#[test]
fn a_body_runs_directly_unless_it_jumps() {
    let cases: [(&str, bool, With<Vec<Instruction>>); 3] = [
        ("calls a task method", true, |t| {
            asm! { call t.task; Pop; Return; }
        }),
        ("awaits", true, |t| {
            asm! { LoadNull; call t.await_task; Return; }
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
