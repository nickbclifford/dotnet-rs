//! A suspended chain as heap objects: what a collection must keep and what resuming rebuilds.
//! These run without the installed framework, so they can run under Miri.
use super::*;
use crate::{
    LocalIndex,
    stack::ops::VmCallOps,
    state::SharedGlobalState,
    sync::Arc as StateArc,
    test_utils::{new_test_arena, test_gc_handle},
};
use dotnet_value::string::CLRString;
use dotnetdll::prelude::*;

/// The methods whose frames the tests install. None of their IL runs, but the `ldloca` in
/// `Caller` and `Callee` gives their first local a home.
struct Methods {
    resumer: MethodInfo<'static>,
    caller: MethodInfo<'static>,
    callee: MethodInfo<'static>,
    helper: MethodInfo<'static>,
}

fn methods(shared: &StateArc<SharedGlobalState>, continue_on: ContinueOn) -> Methods {
    let mut resolution = Resolution::new(Module::new("Chain.dll"));
    resolution.assembly = Some(Assembly::new("Chain"));
    let ty = resolution.push_type_definition(TypeDefinition::new(None, "Chain"));
    let signatures = [
        ("Resumer", msig! { static object () }),
        ("Caller", msig! { static int (object) }),
        ("Callee", msig! { static int (object) }),
        ("Helper", msig! { static int () }),
    ];
    for (name, signature) in signatures {
        resolution.push_method(
            ty,
            Method::new(
                Accessibility::Public,
                signature,
                name,
                Some(make_test_method!(
                    max_stack: 4,
                    instructions: asm! { LoadLocalAddress 0; Pop; NoOperation; NoOperation; Return; },
                    locals: vec![
                        LocalVariable::new(ctype! { int }),
                        LocalVariable::new(ctype! { object }),
                    ]
                )),
            ),
        );
    }
    let resolution = shared.loader.register_owned_assembly(resolution);
    let ty = TypeDescription::new(resolution, ty);
    let info = |index| {
        let method = MethodDescription::new(
            ty,
            GenericLookup::default(),
            MethodMemberIndex::Method(index),
        );
        shared
            .caches
            .get_method_info(method, &GenericLookup::default(), shared.clone())
            .unwrap()
    };
    let runtime_async = |index| MethodInfo {
        async_body: Some(Arc::new(AsyncBody {
            returns: AsyncReturn::TaskOf,
            await_sites: Box::new([AwaitSite {
                call: AT - 1,
                awaited: AT,
                expects: AsyncReturn::TaskOf,
                continue_on,
            }]),
            contains_jmp: false,
        })),
        ..info(index)
    };
    Methods {
        resumer: info(0),
        caller: runtime_async(1),
        callee: runtime_async(2),
        helper: info(3),
    }
}

/// The instruction the installed frames are at. In `Caller` it stands for the `Await` call.
const AT: usize = 2;

fn string<'gc>(ctx: &VesContext<'_, 'gc>, text: &str) -> StackValue<'gc> {
    StackValue::ObjectRef(ObjectRef::new(
        ctx.gc,
        HeapStorage::Str(CLRString::from(text)),
    ))
}

#[track_caller]
fn assert_string(value: StackValue<'_>, expected: &str) {
    value.as_object_ref().as_heap_storage(|storage| {
        let HeapStorage::Str(text) = storage else {
            panic!("not a string");
        };
        assert_eq!(text.as_string(), expected);
    });
}

/// Installs a frame named `name`: an argument if the method takes one, a homed local holding
/// `number`, an object local and one operand. All its objects are strings that name it.
fn install(ctx: &mut VesContext<'_, '_>, method: &MethodInfo<'static>, name: &str, number: i32) {
    let base = ctx.evaluation_stack.top_of_stack();
    let arguments = method.signature.parameters.len();
    if arguments == 1 {
        let argument = string(ctx, &format!("{name} argument"));
        ctx.push(argument);
    }
    let destination = ctx.redirect_destination_for_count(arguments).unwrap();
    ctx.install_invocation_frame(
        method.clone(),
        GenericLookup::default(),
        base,
        destination,
        FrameEntry::Resumed,
    )
    .unwrap();
    ctx.set_local(LocalIndex::new(0), StackValue::Int32(number))
        .unwrap();
    let local = string(ctx, &format!("{name} local"));
    ctx.set_local(LocalIndex::new(1), local).unwrap();
    let operand = string(ctx, &format!("{name} operand"));
    ctx.push(operand);
    ctx.frame_stack.current_frame_mut().state.ip = AT;
}

/// Checks the current frame against what `install` gave it. Its operand is left in place.
#[track_caller]
fn assert_rebuilt(ctx: &VesContext<'_, '_>, name: &str, number: i32, ip: usize) {
    let frame = ctx.frame_stack.current_frame();
    assert_eq!(frame.state.ip, ip, "{name}");
    assert!(frame.state.info_handle.homes.is_some(), "{name}");
    let operand = ctx.evaluation_stack.get_slot(frame.base.stack);
    assert_string(
        ctx.get_argument(crate::ArgumentIndex::new(0)),
        &format!("{name} argument"),
    );
    assert_eq!(
        ctx.get_local(LocalIndex::new(0)),
        StackValue::Int32(number),
        "{name}"
    );
    assert_string(ctx.get_local(LocalIndex::new(1)), &format!("{name} local"));
    assert_string(operand, &format!("{name} operand"));
}

/// Contexts that only the frame or object given them keeps alive. Both name `owner`.
fn contexts<'gc>(ctx: &VesContext<'_, 'gc>, owner: &str) -> ThreadContexts<'gc> {
    ThreadContexts {
        execution: string(ctx, &format!("{owner} execution")).as_object_ref(),
        synchronization: string(ctx, &format!("{owner} synchronization")).as_object_ref(),
    }
}

#[track_caller]
fn assert_contexts(contexts: ThreadContexts<'_>, owner: &str) {
    assert_string(
        StackValue::ObjectRef(contexts.execution),
        &format!("{owner} execution"),
    );
    assert_string(
        StackValue::ObjectRef(contexts.synchronization),
        &format!("{owner} synchronization"),
    );
}

fn set_receiver<'gc>(ctx: &mut VesContext<'_, 'gc>, receiver: AsyncReceiver<'gc>) {
    ctx.frame_stack.current_frame_mut().async_entry = AsyncEntry::Body(Box::new(receiver));
}

/// Installs `Helper` above `Callee`, which `Caller` awaits directly, which `Resumer` called.
/// `Caller` owes `Resumer` a task or runs under its `Resume`.
fn install_chain(ctx: &mut VesContext<'_, '_>, methods: &Methods, owes_task: bool) {
    ctx.entrypoint_frame(
        methods.resumer.clone(),
        GenericLookup::default(),
        Vec::new(),
    )
    .unwrap();
    install(ctx, &methods.caller, "caller", 7);
    if owes_task {
        let contexts = contexts(ctx, "resumer");
        set_receiver(ctx, AsyncReceiver::Task(contexts));
    }
    install(ctx, &methods.callee, "callee", 5);
    let contexts = contexts(ctx, "caller");
    set_receiver(ctx, AsyncReceiver::Caller(contexts));
    install(ctx, &methods.helper, "helper", 1);
}

/// Suspends `Callee` in a chain that `Resume` runs. The invocation is then the resumer's operand.
fn suspend_chain(ctx: &mut VesContext<'_, '_>, methods: &Methods) {
    install_chain(ctx, methods, false);
    let awaiting = string(ctx, "awaiting").as_object_ref();
    assert_eq!(ctx.suspend_async_frames(awaiting), StepResult::Return);
    assert_eq!(ctx.frame_stack.len(), 1);
}

/// `Caller` awaits `Callee` directly, and `Callee` suspends. Both frames go into objects that only
/// the resumer's operand keeps alive, survive collections, and are rebuilt one at a time.
#[test]
fn suspended_chain_survives_collection() {
    check_suspended_chain(|arena, methods| {
        arena.mutate_root(|gc, engine| {
            // SAFETY: F1.GcHandleRooted — the engine is the live arena root for this mutation.
            let gc = unsafe { test_gc_handle(gc, engine) };
            let mut ctx = engine.ves_context(gc);
            suspend_chain(&mut ctx, methods);
        });
    });
}

/// The same chain below a caller that needs a task. Collections run while it is on the stack, when
/// only the frame of `Caller` keeps the contexts of its call alive, and after it was detached.
#[test]
fn deferred_chain_survives_collection() {
    check_suspended_chain(|arena, methods| {
        arena.mutate_root(|gc, engine| {
            // SAFETY: F1.GcHandleRooted — the engine is the live arena root for this mutation.
            let gc = unsafe { test_gc_handle(gc, engine) };
            let mut ctx = engine.ves_context(gc);
            install_chain(&mut ctx, methods, true);
        });
        arena.finish_cycle();
        arena.finish_cycle();
        arena.mutate_root(|gc, engine| {
            // SAFETY: F1.GcHandleRooted — the engine is the live arena root for this mutation.
            let gc = unsafe { test_gc_handle(gc, engine) };
            let mut ctx = engine.ves_context(gc);
            let resumer = &ctx.frame_stack.frames[0];
            let resumer = FrameAddress {
                segment: resumer.segment,
                frame: resumer.identity,
            };
            let awaiting = string(&ctx, "awaiting").as_object_ref();
            let base = ctx.suspension_base().ok().unwrap();
            assert_eq!(base, 1);
            // Making the task needs CoreLib, so the part of the suspension that does is left out.
            let DetachedChain { suspended, owed } = ctx.detach_chain(base, awaiting).unwrap();
            assert_eq!(ctx.frame_stack.len(), 1);
            let (task, contexts) = owed.unwrap();
            assert_eq!(task.returns, AsyncReturn::TaskOf);
            assert_eq!(task.argument_base, ctx.top_of_stack());
            assert!(matches!(
                task.destination,
                FrameReturnDestination::Caller { address, .. } if address == resumer
            ));
            assert_contexts(contexts, "resumer");
            ctx.push(StackValue::ObjectRef(suspended));
        });
    });
}

/// Runs `suspend`, which leaves the suspended `Callee` as the resumer's only operand, collects,
/// and resumes the chain.
fn check_suspended_chain(suspend: impl FnOnce(&mut crate::GCArena, &Methods)) {
    #[allow(
        clippy::arc_with_non_send_sync,
        reason = "the test keeps shared state on its own thread"
    )]
    let shared = StateArc::new(SharedGlobalState::new(StateArc::new(
        dotnet_assemblies::AssemblyLoader::new_bare("mock_root_chain".to_string()).unwrap(),
    )));
    let methods = methods(&shared, ContinueOn::CapturedContext);
    let mut arena = new_test_arena(&shared);

    suspend(&mut arena, &methods);
    arena.finish_cycle();
    arena.finish_cycle();

    arena.mutate_root(|gc, engine| {
        // SAFETY: F1.GcHandleRooted — the engine is the live arena root for this mutation.
        let gc = unsafe { test_gc_handle(gc, engine) };
        let mut ctx = engine.ves_context(gc);
        let suspended = ctx.pop().as_object_ref();
        let awaiting = ctx.awaiting_of(suspended).unwrap();
        assert_string(StackValue::ObjectRef(awaiting), "awaiting");
        let caller = ctx.caller_of(suspended).unwrap();
        assert!(ctx.set_scheduler_return(caller, awaiting));
        assert_eq!(ctx.caller_of(caller), Some(ObjectRef(None)));

        assert_eq!(ctx.resume_async_callee(suspended), StepResult::FramePushed);
        assert_eq!(ctx.frame_stack.len(), 3);
        assert_eq!(ctx.frame_stack.current_frame().state.ip, AT + 1);
        assert_string(ctx.pop(), "helper operand");
        ctx.push(StackValue::Int32(41));
        assert_eq!(ctx.return_frame(), StepResult::Continue);
        // The dispatch loop steps past the call after the return.
        assert_rebuilt(&ctx, "callee", 5, AT);
        assert_eq!(ctx.pop(), StackValue::Int32(41));

        // The callee's caller has no frame to return to: the resumer gets what goes on next.
        assert_string(ctx.pop(), "callee operand");
        ctx.push(StackValue::Int32(42));
        assert_eq!(ctx.return_frame(), StepResult::Continue);
        assert_eq!(ctx.frame_stack.len(), 1);
    });
    arena.finish_cycle();
    arena.finish_cycle();

    arena.mutate_root(|gc, engine| {
        // SAFETY: F1.GcHandleRooted — the engine is the live arena root for this mutation.
        let gc = unsafe { test_gc_handle(gc, engine) };
        let mut ctx = engine.ves_context(gc);
        let ready = ctx.pop().as_object_ref();
        assert_eq!(ctx.caller_of(ready), Some(ObjectRef(None)));
        let contexts = ctx.contexts_of(ready).unwrap();
        assert_contexts(contexts, "caller");
        let captured = ctx.captured_context_of(ready).unwrap();
        assert_string(StackValue::ObjectRef(captured), "awaiting");

        assert_eq!(ctx.resume_async_frames(ready), StepResult::FramePushed);
        assert_rebuilt(&ctx, "caller", 7, AT + 1);
        assert_eq!(ctx.pop(), StackValue::Int32(42));
        assert!(matches!(
            ctx.frame_stack.current_frame().async_entry,
            AsyncEntry::None
        ));
        assert!(matches!(
            ctx.resume_async_callee(ready),
            StepResult::Error(_)
        ));
    });
}

/// What a caller is to continue on: its `SynchronizationContext`, unless it is at an await with
/// `ConfigureAwait(false)`. Its execution context is kept either way.
#[test]
fn a_suspended_caller_has_a_captured_context_only_if_it_asked_for_it() {
    for (continue_on, expected) in [
        (ContinueOn::CapturedContext, Some("caller synchronization")),
        (ContinueOn::AnyContext, None),
    ] {
        #[allow(
            clippy::arc_with_non_send_sync,
            reason = "the test keeps shared state on its own thread"
        )]
        let shared = StateArc::new(SharedGlobalState::new(StateArc::new(
            dotnet_assemblies::AssemblyLoader::new_bare("mock_root_chain".to_string()).unwrap(),
        )));
        let methods = methods(&shared, continue_on);
        let mut arena = new_test_arena(&shared);
        arena.mutate_root(|gc, engine| {
            // SAFETY: F1.GcHandleRooted — the engine is the live arena root for this mutation.
            let gc = unsafe { test_gc_handle(gc, engine) };
            let mut ctx = engine.ves_context(gc);
            suspend_chain(&mut ctx, &methods);
            let suspended = ctx.pop().as_object_ref();
            let caller = ctx.caller_of(suspended).unwrap();
            assert_eq!(
                ctx.continues_on_captured_context(caller),
                Some(expected.is_some())
            );
            assert_eq!(ctx.continues_on_captured_context(suspended), None);

            let ready = ctx.returned_to_suspended_caller(caller, None);
            let captured = ctx.captured_context_of(ready).unwrap();
            match expected {
                Some(name) => assert_string(StackValue::ObjectRef(captured), name),
                None => assert!(captured.0.is_none()),
            }
            let contexts = ctx.contexts_of(ready).unwrap();
            assert_contexts(contexts, "caller");
        });
    }
}
