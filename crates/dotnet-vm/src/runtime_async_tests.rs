//! Classification of runtime-async methods (`MethodImplAttributes.Async`, 0x2000) and the
//! failure raised when one is invoked. The C# compiler refuses the flag on a hand-attributed
//! method (CS9330), so the methods here are built as metadata.

use crate::{
    stack::ops::VmCallOps,
    state::SharedGlobalState,
    test_utils::{parameterless_i32_signature, test_gc_handle},
};
use dotnet_assemblies::AssemblyLoader;
use dotnet_types::{
    TypeDescription,
    error::{ExecutionError, TypeResolutionError, VmError},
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
        self.info(name).unwrap().async_return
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
fn invoking_an_async_method_reports_it_by_name() {
    let fixture = fixture();
    let info = fixture.info("TaskOf").unwrap();
    let mut executor = crate::Executor::new(fixture.shared.clone());
    let error = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains the live root for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                engine
                    .ves_context(gc)
                    .entrypoint_frame(info, GenericLookup::default(), vec![])
                    .unwrap_err()
            })
        })
        .unwrap();
    let VmError::Execution(ExecutionError::RuntimeAsyncNotSupported(method)) = &error else {
        panic!("{error:?}");
    };
    assert!(method.contains("Target::TaskOf"), "{method}");
    let (exception, message) = crate::dispatch::managed_exception_for(&error).unwrap();
    assert_eq!(exception, "System.PlatformNotSupportedException");
    assert!(message.contains("Target::TaskOf"), "{message}");
}
