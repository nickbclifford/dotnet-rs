//! What a native function may rely on while it runs: a hook takes the place of `ffi_call`.
use super::*;
use crate::stack::native_call::NativeCallState;
use dotnet_assemblies::AssemblyLoader;
use dotnet_types::{TypeDescription, generics::GenericLookup};
use dotnetdll::prelude::*;
use std::{cell::Cell, rc::Rc};

/// The two ways IL calls native code.
#[derive(Clone, Copy, Debug)]
enum Site {
    PInvoke,
    Calli,
}

/// Runs this program, with `hook` in place of each native function:
///
/// ```text
/// [DllImport("libc.so.6")] static extern void free(byte[] buffer);
/// static int Main() {
///     var buffer = new byte[4];
///     7 + (free(buffer), 0);   // 7 stays on the evaluation stack during the call
///     free(buffer);
///     return 7 + buffer[1];
/// }
/// ```
///
/// With [`Site::Calli`], both calls are `calli` through an address that is never called.
fn run(
    site: Site,
    hook: impl FnMut(&mut Executor, &mut dotnet_pinvoke::NativeCall) + 'static,
) -> ExecutorResult {
    let loader = AssemblyLoader::new(
        dotnet_assemblies::find_dotnet_app_path()
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned(),
    )
    .unwrap();
    let (mut resolution, _, target) =
        make_test_assembly!("NativeCalls.dll", "NativeCalls", "Target");
    let libc = resolution.push_module_reference(ExternalModuleReference::new("libc.so.6"));
    let mut free = Method::new(
        Accessibility::Public,
        msig! { static void (byte[]) },
        "free",
        None,
    );
    free.pinvoke = Some(PInvoke::new(libc, "free"));
    let free = resolution.push_method(target, free);

    let byte: MethodType = ctype! { byte };
    let mut instructions = asm! {
        LoadConstantInt32 4;
        new_array byte;
        store_local 0u16;
        LoadConstantInt32 7;
    };
    for _ in 0..2 {
        instructions.push(Instruction::load_local(0u16));
        match site {
            Site::PInvoke => instructions.push(Instruction::call(free)),
            Site::Calli => {
                let method: ManagedMethod<MethodType> = msig! { static void (byte[]) };
                instructions.extend([
                    Instruction::LoadConstantInt32(16),
                    Instruction::Convert(ConversionType::IntPtr),
                    Instruction::call_indirect(MaybeUnmanagedMethod {
                        instance: false,
                        explicit_this: false,
                        calling_convention: StandAloneCallingConvention::Cdecl,
                        parameters: method.parameters,
                        return_type: method.return_type,
                        varargs: None,
                    }),
                ]);
            }
        }
    }
    instructions.extend(asm! {
        load_local 0u16;
        LoadConstantInt32 1;
        load_element_primitive LoadType::UInt8;
        Add;
        Return;
    });
    let main = Method::new(
        Accessibility::Public,
        msig! { static int () },
        "Main",
        Some(make_test_method!(
            max_stack: 4,
            instructions: instructions,
            locals: vec![LocalVariable::new(ctype! { byte[] })]
        )),
    );
    resolution.push_method(target, main);
    let resolution = loader.register_owned_assembly(resolution);
    let main = MethodDescription::new(
        TypeDescription::new(resolution, target),
        GenericLookup::default(),
        MethodMemberIndex::Method(1),
    );

    #[allow(
        clippy::arc_with_non_send_sync,
        reason = "the single-thread configuration keeps shared state on its Executor's thread"
    )]
    let shared = Arc::new(SharedGlobalState::new(Arc::new(loader)));
    let mut executor = Executor::new(shared.clone());
    executor.entrypoint(main).unwrap();
    NATIVE_CALL_TEST_HOOK.set(Some(Box::new(hook)));
    let result = executor.run_entrypoint();
    NATIVE_CALL_TEST_HOOK.set(None);
    executor.wait_for_foreground_workers();
    shared.shutdown_workers();
    result
}

/// Calls `f` with the array that the running call has as its argument.
fn with_argument<R>(
    executor: &mut Executor,
    f: impl for<'gc> FnOnce(&gc_arena::Mutation<'gc>, dotnet_value::object::ObjectHandle<'gc>) -> R,
) -> R {
    executor
        .with_arena(|arena| {
            arena.mutate(|gc, engine| {
                let execution = &engine.stack.execution;
                assert!(matches!(
                    execution.call_state.native_call,
                    NativeCallState::Running(_)
                ));
                let Some(StackValue::ObjectRef(ObjectRef(Some(array)))) =
                    execution.evaluation_stack.stack.last()
                else {
                    panic!("the argument left the evaluation stack");
                };
                f(gc, *array)
            })
        })
        .unwrap()
}

#[test]
fn the_arena_and_the_arguments_are_free_during_a_native_call() {
    for site in [Site::PInvoke, Site::Calli] {
        let calls = Rc::new(Cell::new(0));
        let counter = Rc::clone(&calls);
        let result = run(site, move |executor, _| {
            counter.set(counter.get() + 1);
            with_argument(executor, |gc, array| {
                let mut array = dotnet_utils::gc::ThreadSafeLock::try_borrow_mut(array, gc)
                    .expect("no lock on an argument is held during the call");
                let HeapStorage::Vec(array) = &mut array.storage else {
                    panic!("not an array");
                };
                array.get_mut()[1] += 10;
            });
        });
        assert_eq!(calls.get(), 2, "{site:?}");
        assert!(
            matches!(result, ExecutorResult::Exited(27)),
            "{site:?}: {result:?}"
        );
    }
}

#[test]
fn an_argument_keeps_its_address_through_a_collection() {
    let result = run(Site::PInvoke, |executor, _| {
        let address = |executor: &mut Executor| {
            with_argument(executor, |_, array| {
                // SAFETY: F10.RawMemoryAccessValid — the address is compared, not accessed.
                unsafe { array.borrow().storage.raw_data_ptr() }.addr()
            })
        };
        let before = address(executor);
        executor.perform_full_gc().unwrap();
        assert_eq!(address(executor), before);
    });
    assert!(matches!(result, ExecutorResult::Exited(7)), "{result:?}");
}

#[test]
fn a_native_call_sees_the_errno_of_the_one_before() {
    let seen = Rc::new(Cell::new(None));
    let last = Rc::clone(&seen);
    let result = run(Site::PInvoke, move |_, call| {
        last.set(Some(call.errno));
        call.errno = 9;
    });
    assert!(matches!(result, ExecutorResult::Exited(7)), "{result:?}");
    assert_eq!(seen.get(), Some(9));
}
