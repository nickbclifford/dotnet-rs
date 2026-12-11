use super::{
    VesContext,
    context::{
        NativeActivation, NativeFutureOwner, NativeOutput, PendingInvocation,
        PendingSyncInvocation, SelectedSyncBackend,
    },
    exception_ops_impl::ExceptionStringField,
    ops::*,
};
use crate::StepResult;
use crate::sync::SyncBlockOps;
use crate::threading::ThreadManagerOps;
use dotnet_intrinsics_threading::MonitorHost;
use dotnet_runtime_memory::ops::BaseMemoryOps;
use dotnet_runtime_resolver::resolution::{TypeResolutionExt, ValueResolution};
use dotnet_types::{
    TypeDescription, WellKnown, error::VmError, generics::GenericLookup, members::MethodDescription,
};
use dotnet_value::{
    CLRString, StackValue,
    layout::HasLayout,
    object::{HeapStorage, ObjectRef},
};
use dotnet_vm_ops::SupportSlotOps;
use dotnet_vm_ops::effects::{
    NativeBackend, NativeCall, NativeControl, NativeDispatchMode, NativeEffect, NativeFailure,
    NativeFamilyOperation, NativeFuture, NativeInitClaim, NativeInitProbe, NativeIntrinsicHost,
    NativeInvocation, NativeOperandView, NativeOperationRoots, NativePrepareError, NativeRegion,
    NativeResult, NativeSelection, NativeSelector, NativeSyncHandler, NativeValue, RootedValue,
    VmEffects, poll_native, poll_native_continuation,
};
use dotnetdll::prelude::{BaseType, MethodType, ParameterType};
use gc_arena::DynamicRootSet;
use std::task::Poll;

#[cfg(all(test, feature = "multithreading"))]
thread_local! {
    pub(crate) static CANONICAL_TOKEN_ARRAY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(crate) static CLOSE_CANONICAL_BEFORE_TOKEN_PROBE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
thread_local! {
    pub(crate) static NATIVE_DRIVER_MAX_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static INVOCATION_ALLOCATIONS: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) };
    pub(crate) static COMMITTED_CALL_TRANSFERS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static COMMITTED_TARGET_TRANSFERS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static COMMITTED_INITIALIZER_TRANSFERS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static COMMITTED_REFLECTION_TRANSFERS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static COMMITTED_CALL_STOP_AFTER_TRANSFER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(crate) static PENDING_INVOCATION_STOP_AFTER_INITIALIZER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(crate) static SYNC_TARGET_STOP_AT_SAFEPOINT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(crate) static SYNC_TARGET_SAFEPOINT_CHECKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static SYNC_INVOCATION_SELECTIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static SYNC_INVOCATION_IP_ADVANCES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static NATIVE_DRIVER_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
struct NativeDriverDepthGuard;

#[cfg(test)]
impl NativeDriverDepthGuard {
    fn enter() -> Self {
        let depth = NATIVE_DRIVER_DEPTH.with(|current| {
            let depth = current.get() + 1;
            current.set(depth);
            depth
        });
        NATIVE_DRIVER_MAX_DEPTH.with(|maximum| maximum.set(maximum.get().max(depth)));
        Self
    }
}

#[cfg(test)]
impl Drop for NativeDriverDepthGuard {
    fn drop(&mut self) {
        NATIVE_DRIVER_DEPTH.with(|current| current.set(current.get() - 1));
    }
}

// A transient start request moved once into `start_native_inner`; boxing the initializer's
// retained invocation would only add an allocation to the initialization slow path.
#[allow(clippy::large_enum_variant)]
pub(crate) enum NativeEntry<'gc> {
    Intrinsic(fn(VmEffects) -> NativeFuture),
    Operation {
        count: usize,
        output: NativeOutput,
        body: Box<dyn FnOnce(OperationEffects) -> NativeFuture>,
    },
    /// Acquire and publish ownership for the current synchronized managed frame.
    SynchronizedEntry {
        count: usize,
        body: Box<dyn FnOnce(OperationEffects) -> NativeFuture>,
    },
    /// Initialize a type before resuming the retained invocation or native parent.
    Initializer(
        TypeDescription,
        GenericLookup,
        Option<PendingInvocation<'gc>>,
        Option<dotnet_vm_data::NativeReturnDestination>,
    ),
}

fn reflection_prepare_error<'gc>(
    context: &VesContext<'_, 'gc>,
    step: StepResult,
) -> NativePrepareError<'gc> {
    match step {
        StepResult::Error(error) => NativePrepareError::Host(error),
        StepResult::Exception => match context.exception_mode() {
            dotnet_vm_data::ExceptionState::Throwing(exception, _) => {
                NativePrepareError::Managed(*exception)
            }
            _ => NativePrepareError::Host(
                dotnet_types::error::ExecutionError::InternalError(
                    "reflection validation threw without an exception".into(),
                )
                .into(),
            ),
        },
        _ => NativePrepareError::Host(
            dotnet_types::error::ExecutionError::InternalError(
                "unexpected reflection validation result".into(),
            )
            .into(),
        ),
    }
}

pub(crate) struct PendingCall {
    pub(super) generation: u64,
    pub(super) capture: bool,
    pub(super) destination: dotnet_vm_data::NativeReturnDestination,
    request: Option<NativeCall>,
    continuation: Option<CommittedNativeCall>,
    initialization_complete: bool,
}

/// The resolved redirect and rooted operands after ownership has left the request packet.
pub(crate) struct CommittedNativeCall {
    method: MethodDescription,
    generics: GenericLookup,
    argument_count: usize,
    arguments: Vec<RootedValue>,
}

impl PendingCall {
    fn target(&self) -> Option<(&MethodDescription, &GenericLookup)> {
        self.continuation
            .as_ref()
            .map(|continuation| (&continuation.method, &continuation.generics))
            .or_else(|| {
                self.request
                    .as_ref()
                    .map(|request| (&request.method, &request.generics))
            })
    }

    fn argument_count(&self) -> Option<usize> {
        self.continuation
            .as_ref()
            .map(|continuation| continuation.argument_count)
            .or_else(|| self.request.as_ref().map(|request| request.arguments.len()))
    }
}

#[cfg(test)]
#[derive(Clone, Copy)]
pub(crate) enum WaitTestPoint {
    Probed,
    Registered,
    #[cfg(feature = "multithreading")]
    FinalizersRegistered,
}

#[cfg(test)]
type WaitTestHook = Box<dyn FnMut(WaitTestPoint)>;

#[cfg(test)]
thread_local! {
    pub(crate) static WAIT_TEST_HOOK: std::cell::RefCell<Option<WaitTestHook>> = std::cell::RefCell::new(None);
    pub(crate) static MONITOR_FLAG_WRITES: std::cell::RefCell<Option<Vec<bool>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(crate) fn wait_test_hook(point: WaitTestPoint) {
    WAIT_TEST_HOOK.with(|hook| {
        if let Some(callback) = hook.borrow_mut().as_mut() {
            callback(point);
        }
    });
}

#[cfg(test)]
pub(crate) fn test_sync_target_safe_point() -> bool {
    SYNC_TARGET_SAFEPOINT_CHECKS.with(|checks| checks.set(checks.get() + 1));
    SYNC_TARGET_STOP_AT_SAFEPOINT.with(|stop| stop.replace(false))
}

pub(crate) enum PendingWait {
    Monitor(PendingMonitor),
    MonitorWait(PendingMonitorWait),
    Event(PendingEvent),
    Finalizers(u64, u64),
    Sleep(u64, Option<std::time::Instant>),
    Initializer(u64, Box<dyn dotnet_vm_ops::effects::NativeInitWait>),
}

impl PendingWait {
    fn identity(&self) -> ParkWaitIdentity {
        match self {
            Self::Monitor(wait) => ParkWaitIdentity::Monitor(wait.generation),
            Self::MonitorWait(wait) => ParkWaitIdentity::MonitorWait(wait.generation),
            Self::Event(wait) => ParkWaitIdentity::Event(wait.generation),
            Self::Finalizers(generation, _) => ParkWaitIdentity::Finalizers(*generation),
            Self::Sleep(generation, _) => ParkWaitIdentity::Sleep(*generation),
            Self::Initializer(generation, _) => ParkWaitIdentity::Initializer(*generation),
        }
    }

    fn park_action(&self, finalizers_active: impl FnOnce() -> bool) -> Option<ParkAction> {
        match self {
            Self::Monitor(wait) => wait
                .epoch
                .map(|epoch| ParkAction::Monitor(wait.block.clone(), epoch, wait.deadline)),
            Self::MonitorWait(wait) => Some(ParkAction::Monitor(
                wait.wait.block.clone(),
                wait.epoch,
                wait.wait.sleep_deadline(),
            )),
            Self::Event(wait) => Some(ParkAction::Event(
                wait.wait.event.clone(),
                wait.epoch,
                wait.wait.deadline,
            )),
            Self::Finalizers(..) => finalizers_active().then_some(ParkAction::Finalizers),
            Self::Sleep(_, deadline) => Some(ParkAction::Sleep(*deadline)),
            Self::Initializer(_, wait) => {
                (!wait.ready()).then(|| ParkAction::Initializer(wait.sleeper()))
            }
        }
    }
}

enum ParkAction {
    Monitor(
        crate::sync::Arc<crate::sync::SyncBlock>,
        u64,
        Option<std::time::Instant>,
    ),
    Event(
        crate::threading::events::EventRef<crate::threading::events::Event>,
        u64,
        Option<std::time::Instant>,
    ),
    Finalizers,
    Sleep(Option<std::time::Instant>),
    Initializer(Box<dyn dotnet_vm_ops::effects::NativeInitSleeper>),
}

impl ParkAction {
    fn wait(self, interval: std::time::Duration) {
        match self {
            Self::Monitor(block, epoch, deadline) => {
                let duration = clipped_wait_duration(interval, deadline);
                if !duration.is_zero() {
                    block.wait_for_release(epoch, duration);
                }
            }
            Self::Event(event, epoch, deadline) => {
                let duration = clipped_wait_duration(interval, deadline);
                if !duration.is_zero() {
                    event.wait_for_change(epoch, duration);
                }
            }
            Self::Finalizers => std::thread::sleep(interval),
            Self::Sleep(deadline) => {
                let duration = clipped_wait_duration(interval, deadline);
                if !duration.is_zero() {
                    std::thread::sleep(duration);
                }
            }
            Self::Initializer(sleeper) => sleeper.wait(interval),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ParkWaitIdentity {
    Monitor(u64),
    MonitorWait(u64),
    Event(u64),
    Finalizers(u64),
    Sleep(u64),
    Initializer(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ParkIdentity {
    caller: dotnet_vm_data::FrameAddress,
    caller_depth: usize,
    caller_ip: usize,
    stack_height: crate::StackSlotIndex,
    activation: dotnet_vm_data::NativeId,
    wait: ParkWaitIdentity,
}

pub struct ParkTicket {
    identity: ParkIdentity,
    action: Option<ParkAction>,
}

impl ParkTicket {
    fn new(work: &NativeActivation<'_>, wait: &PendingWait, action: ParkAction) -> Self {
        Self {
            identity: ParkIdentity {
                caller: work.caller_frame,
                caller_depth: work.caller_depth,
                caller_ip: work.caller_ip,
                stack_height: work.stack_height,
                activation: work.id,
                wait: wait.identity(),
            },
            action: Some(action),
        }
    }

    pub(crate) fn wait(&mut self, interval: std::time::Duration) {
        if let Some(action) = self.action.take() {
            action.wait(interval);
        }
    }

    pub(crate) fn finalizer_sleep_is_active(&self, active: bool) -> bool {
        !matches!(&self.action, Some(ParkAction::Finalizers)) || active
    }

    pub(crate) fn matches_activation(&self, work: &NativeActivation<'_>) -> bool {
        self.identity.caller == work.caller_frame
            && self.identity.caller_depth == work.caller_depth
            && self.identity.caller_ip == work.caller_ip
            && self.identity.stack_height == work.stack_height
            && self.identity.activation == work.id
            && work
                .wait
                .as_ref()
                .is_some_and(|wait| wait.identity() == self.identity.wait)
    }
}

impl std::fmt::Debug for ParkTicket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ParkTicket")
            .field("identity", &self.identity)
            .field(
                "action",
                &match &self.action {
                    Some(ParkAction::Monitor(..)) => "monitor",
                    Some(ParkAction::Event(..)) => "event",
                    Some(ParkAction::Finalizers) => "finalizers",
                    Some(ParkAction::Sleep(..)) => "sleep",
                    Some(ParkAction::Initializer(..)) => "initializer",
                    None => "consumed",
                },
            )
            .finish()
    }
}

impl PartialEq for ParkTicket {
    fn eq(&self, other: &Self) -> bool {
        self.identity == other.identity
    }
}

impl Eq for ParkTicket {}

fn clipped_wait_duration(
    interval: std::time::Duration,
    deadline: Option<std::time::Instant>,
) -> std::time::Duration {
    deadline.map_or(interval, |deadline| {
        deadline
            .saturating_duration_since(std::time::Instant::now())
            .min(interval)
    })
}

pub(crate) struct PendingEvent {
    pub(crate) wait: crate::threading::events::EventWait,
    pub(crate) epoch: u64,
    generation: u64,
}

pub(crate) struct PendingMonitor {
    pub(crate) block: crate::sync::Arc<crate::sync::SyncBlock>,
    pub(crate) epoch: Option<u64>,
    pub(crate) deadline: Option<std::time::Instant>,
    generation: u64,
    // INVARIANT: F1.GcHandleRooted — the activation's traced root set retains this object while its monitor is pending.
    _object: dotnet_vm_ops::effects::RootedValue,
}

pub(crate) struct PendingMonitorWait {
    pub(crate) wait: crate::sync::MonitorWait,
    pub(crate) epoch: u64,
    generation: u64,
    _object: dotnet_vm_ops::effects::RootedValue,
}

struct NativeInitializerClaim {
    manager: crate::sync::Arc<crate::statics::StaticStorageManager>,
    description: TypeDescription,
    generics: GenericLookup,
    claim: crate::statics::InitializerClaim,
}

/// `Thread.Start` marks a thread started before it spawns the worker and publishes its
/// completion, so a concurrent `Join` can arrive between the two. Resolve the completion
/// again until it is published rather than capturing the absent value once. The key is an
/// inert registry key, as in the worker registry itself; it is never dereferenced.
struct ThreadCompletion {
    shared: std::sync::Arc<crate::state::SharedGlobalState>,
    thread: dotnet_value::object::ObjectPtr,
    completion: std::cell::OnceCell<crate::threading::workers::WorkerCompletion>,
}

impl ThreadCompletion {
    fn completion(&self) -> Option<&crate::threading::workers::WorkerCompletion> {
        if let Some(completion) = self.completion.get() {
            return Some(completion);
        }
        let completion = self.shared.workers.managed_completion(self.thread)?;
        Some(self.completion.get_or_init(|| completion))
    }
}

impl dotnet_vm_ops::effects::NativeThreadCompletion for ThreadCompletion {
    fn finished(&self) -> bool {
        self.completion()
            .is_some_and(|completion| completion.is_finished())
    }
    fn outcome(&self) -> Result<(), String> {
        match self
            .completion()
            .and_then(|completion| completion.take_outcome())
        {
            None | Some(Ok(crate::ExecutorResult::Exited(_))) => Ok(()),
            Some(Ok(crate::ExecutorResult::Threw(_))) => {
                unreachable!("worker exceptions are process fatal")
            }
            Some(Ok(crate::ExecutorResult::Error(error))) => Err(format!(
                "Managed ThreadStart failed: Internal VM Error: {error}"
            )),
            Some(Err(_)) => Err("Managed ThreadStart panicked.".into()),
        }
    }
    fn sleeper(&self) -> Box<dyn dotnet_vm_ops::effects::NativeInitSleeper> {
        Box::new(ThreadCompletionSleeper(self.completion().cloned()))
    }
}
struct ThreadCompletionSleeper(Option<crate::threading::workers::WorkerCompletion>);
impl dotnet_vm_ops::effects::NativeInitSleeper for ThreadCompletionSleeper {
    fn wait(&self, duration: std::time::Duration) {
        if let Some(completion) = &self.0 {
            completion.wait(duration);
        } else {
            // Not yet published: poll briefly so the next readiness check resolves it.
            std::thread::sleep(duration.min(std::time::Duration::from_millis(1)));
        }
    }
}

impl NativeInitClaim for NativeInitializerClaim {
    fn succeed(&mut self) {
        dotnet_vm_data::stack::InitializerClaim::succeed(&mut self.claim);
    }

    fn fail(&mut self, exception: ObjectRef<'_>) {
        self.manager.mark_failed_with_exception(
            self.description.clone(),
            &self.generics,
            exception,
        );
        dotnet_vm_data::stack::InitializerClaim::fail(&mut self.claim);
    }
}

#[cfg(feature = "multithreading")]
struct InitializerWait {
    _edge: crate::statics::StaticWaitRegistration,
    storage: crate::sync::Arc<crate::statics::StaticStorage>,
}

#[cfg(feature = "multithreading")]
impl dotnet_vm_ops::effects::NativeInitWait for InitializerWait {
    fn ready(&self) -> bool {
        !self.storage.init_state().is_initializing()
    }
    fn sleeper(&self) -> Box<dyn dotnet_vm_ops::effects::NativeInitSleeper> {
        Box::new(InitializerSleeper(self.storage.clone()))
    }
}

#[cfg(feature = "multithreading")]
struct InitializerSleeper(crate::sync::Arc<crate::statics::StaticStorage>);

#[cfg(feature = "multithreading")]
impl dotnet_vm_ops::effects::NativeInitSleeper for InitializerSleeper {
    fn wait(&self, duration: std::time::Duration) {
        let mut lock = self.0.init_mutex.lock();
        if self.0.init_state().is_initializing() {
            let _ = self.0.init_cond.wait_for(lock.raw_mut(), duration);
        }
    }
}

struct Adapter<'a, 'b, 'gc> {
    context: &'a mut VesContext<'b, 'gc>,
    operands: &'a mut Vec<StackValue<'gc>>,
    outputs: &'a mut Vec<StackValue<'gc>>,
    entry_generics: &'a GenericLookup,
    entry_method: &'a MethodDescription,
}

struct AdapterFamily;

// SAFETY: F6.NativeBackendFamily — each instantiation is exactly Adapter with
// different lifetimes. 'a is the borrow of the context, operand/output buffers
// and entry metadata; 'b is the lifetime of the context's own borrows; 'gc is
// the invariant arena brand shared with the mutation and activation roots.
// A callback needs only 'gc: 'b and 'b: 'a, not equality of these lifetimes.
unsafe impl dotnet_vm_ops::effects::NativeBackendFamily for AdapterFamily {
    type Backend<'a, 'b, 'gc>
        = Adapter<'a, 'b, 'gc>
    where
        'gc: 'b,
        'b: 'a;
}

pub(crate) fn initializer_key<'a>(
    description: &TypeDescription,
    lookup: &'a GenericLookup,
) -> std::borrow::Cow<'a, GenericLookup> {
    let arity = description.definition().generic_parameters.len();
    if lookup.type_generics.len() <= arity && lookup.method_generics.is_empty() {
        std::borrow::Cow::Borrowed(lookup)
    } else {
        std::borrow::Cow::Owned(GenericLookup::new(
            lookup.type_generics.iter().take(arity).cloned().collect(),
        ))
    }
}

pub(crate) struct OperationEffects(pub(crate) VmEffects);

#[cfg(test)]
thread_local! {
    static REAL_TYPED_CALLBACK_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn reset_real_typed_callback_count() {
    REAL_TYPED_CALLBACK_COUNT.with(|count| count.set(0));
}

#[cfg(test)]
pub(crate) fn real_typed_callback_count() -> usize {
    REAL_TYPED_CALLBACK_COUNT.with(std::cell::Cell::get)
}

#[cfg(test)]
struct RealTypedCallback {
    leak_scope: bool,
}

#[cfg(test)]
impl NativeFamilyOperation<AdapterFamily> for RealTypedCallback {
    type Output = ();

    fn run<'x, 'b, 'gc>(self, adapter: &mut Adapter<'x, 'b, 'gc>, _: NativeOperationRoots<'_, 'gc>)
    where
        'gc: 'b,
        'b: 'x,
    {
        let _owner = adapter.context.thread_id();
        REAL_TYPED_CALLBACK_COUNT.with(|count| count.set(count.get() + 1));
        if self.leak_scope {
            adapter
                .context
                .local
                .active_borrows
                .set(adapter.context.local.active_borrows.get() + 1);
        }
    }
}

/// Exercise production AdapterFamily callbacks from native activation tests.
#[cfg(test)]
pub(crate) fn test_typed_callback_quantum(
    mut fx: VmEffects,
) -> dotnet_vm_ops::effects::NativeFuture {
    Box::pin(async move {
        let parameter_count = fx.invocation().parameter_count;
        let source = {
            let mut vm = fx.vm().await?;
            vm.discard_scalars(parameter_count)?;
            vm.pop_string()?
        };
        let mut effects = OperationEffects(fx);
        for _ in 0..=dotnet_vm_ops::effects::VM_ACCESS_QUANTUM {
            effects
                .access(RealTypedCallback { leak_scope: false })
                .await?;
        }
        let mut vm = effects.0.vm().await?;
        let mut chars = Vec::new();
        vm.string(&source).copy_chunk(0, 3, &mut chars)?;
        vm.push_new_string(chars)?;
        Ok(())
    })
}

/// Return with a real backend scope deliberately left active for poll validation.
#[cfg(test)]
pub(crate) fn test_typed_callback_leaked_scope(
    mut fx: VmEffects,
) -> dotnet_vm_ops::effects::NativeFuture {
    Box::pin(async move {
        let parameter_count = fx.invocation().parameter_count;
        {
            let mut vm = fx.vm().await?;
            vm.discard_scalars(parameter_count)?;
            vm.pop_string()?;
        }
        OperationEffects(fx)
            .access(RealTypedCallback { leak_scope: true })
            .await?;
        Ok(())
    })
}

/// Reach a real typed callback and then suspend so activation cleanup drops its future.
#[cfg(test)]
pub(crate) fn test_typed_callback_then_yield(
    mut fx: VmEffects,
) -> dotnet_vm_ops::effects::NativeFuture {
    Box::pin(async move {
        let parameter_count = fx.invocation().parameter_count;
        {
            let mut vm = fx.vm().await?;
            vm.discard_scalars(parameter_count)?;
            vm.pop_string()?;
        }
        let mut effects = OperationEffects(fx);
        effects
            .access(RealTypedCallback { leak_scope: false })
            .await?;
        effects.0.yield_now().await?;
        Ok(())
    })
}

struct RootStoreOperand;
impl NativeFamilyOperation<AdapterFamily> for RootStoreOperand {
    type Output = Result<RootedValue, VmError>;
    fn run<'x, 'b, 'gc>(
        self,
        adapter: &mut Adapter<'x, 'b, 'gc>,
        roots: NativeOperationRoots<'_, 'gc>,
    ) -> Self::Output
    where
        'gc: 'b,
        'b: 'x,
    {
        let value = adapter.operands.pop().expect("committed store operand");
        roots.root(value)
    }
}

// A root descriptor deliberately does not retain a static storage address. The
// synchronous store leaf may need to observe it for unmanaged pointer conversion;
// recover it from the live, mutation-retained block, never from a stale cached pointer.
fn restore_static_store_address<'gc>(
    context: &VesContext<'_, 'gc>,
    value: StackValue<'gc>,
) -> StackValue<'gc> {
    use dotnet_value::pointer::{ManagedPtr, ManagedPtrInfo, PointerOffset, PointerOrigin};
    let StackValue::ManagedPtr(pointer) = &value else {
        return value;
    };
    let PointerOrigin::Static(metadata) = pointer.origin() else {
        return value;
    };
    let PointerOffset::Managed(displacement) = pointer.pointer_offset() else {
        return value;
    };
    let Ok(storage) = context.static_storage_for_metadata(metadata) else {
        return value;
    };
    let base = storage.storage.observe_data_base_for_pointer();
    // Observation for unmanaged pointer conversion is wrapping, just like the
    // synchronous path. It never authorizes a dereference.
    StackValue::ManagedPtr(
        ManagedPtr::from_info_full(
            ManagedPtrInfo {
                address: std::ptr::NonNull::new(base.wrapping_offset(displacement as isize)),
                origin: pointer.origin().clone(),
                offset: pointer.pointer_offset(),
            },
            pointer.inner_type(),
            pointer.is_pinned(),
        )
        .into(),
    )
}

enum ConstructionResult {
    Reference(RootedValue),
    Value(dotnet_vm_data::frame_homes::ConstructorResult),
}

struct RootConstructionOperands;

impl NativeFamilyOperation<AdapterFamily> for RootConstructionOperands {
    type Output = Result<Vec<RootedValue>, VmError>;

    fn run<'x, 'b, 'gc>(
        self,
        adapter: &mut Adapter<'x, 'b, 'gc>,
        roots: NativeOperationRoots<'_, 'gc>,
    ) -> Self::Output
    where
        'gc: 'b,
        'b: 'x,
    {
        adapter
            .operands
            .drain(..)
            .map(|operand| roots.root(operand))
            .collect()
    }
}

#[cfg(feature = "multithreading")]
struct CompleteToken {
    kind: WellKnown,
    object: RootedValue,
}

#[cfg(feature = "multithreading")]
impl NativeFamilyOperation<AdapterFamily> for CompleteToken {
    type Output = Result<RootedValue, VmError>;

    fn run<'x, 'b, 'gc>(
        self,
        adapter: &mut Adapter<'x, 'b, 'gc>,
        roots: NativeOperationRoots<'_, 'gc>,
    ) -> Self::Output
    where
        'gc: 'b,
        'b: 'x,
    {
        use crate::instructions::reflection::*;
        let StackValue::ObjectRef(object) = roots.fetch(&self.object, adapter)? else {
            unreachable!("canonical result is an object")
        };
        let ctx = &mut *adapter.context;
        let value = match self.kind {
            WellKnown::RuntimeTypeHandle => complete_type_token(ctx, object),
            WellKnown::RuntimeMethodHandle => complete_method_token(ctx, object),
            WellKnown::RuntimeFieldHandle => complete_field_token(ctx, object),
            _ => unreachable!("invalid token kind"),
        }?;
        roots.root(value)
    }
}

#[cfg(feature = "multithreading")]
struct CompleteCanonicalArray {
    values: Vec<RootedValue>,
    element: WellKnown,
}

#[cfg(feature = "multithreading")]
impl NativeFamilyOperation<AdapterFamily> for CompleteCanonicalArray {
    type Output = Result<RootedValue, VmError>;

    fn run<'x, 'b, 'gc>(
        self,
        adapter: &mut Adapter<'x, 'b, 'gc>,
        roots: NativeOperationRoots<'_, 'gc>,
    ) -> Self::Output
    where
        'gc: 'b,
        'b: 'x,
    {
        let values = self
            .values
            .iter()
            .map(|value| match roots.fetch(value, adapter)? {
                StackValue::ObjectRef(object) => Ok(object),
                _ => unreachable!("canonical result is an object"),
            })
            .collect::<Result<Vec<_>, VmError>>()?;
        let ctx = &mut *adapter.context;
        let element = ctx.loader().corlib_wkt(self.element)?;
        let mut vector = ctx.new_vector(element.into(), values.len())?;
        vector.write_object_ref_elements_mut(&values);
        let object = ctx.alloc_vec_ref(ctx.gc, vector);
        roots.root(StackValue::ObjectRef(object))
    }
}

#[cfg(feature = "multithreading")]
struct ConsumeCanonicalOperands;

#[cfg(feature = "multithreading")]
impl NativeFamilyOperation<AdapterFamily> for ConsumeCanonicalOperands {
    type Output = ();
    fn run<'x, 'b, 'gc>(self, adapter: &mut Adapter<'x, 'b, 'gc>, _: NativeOperationRoots<'_, 'gc>)
    where
        'gc: 'b,
        'b: 'x,
    {
        adapter.operands.clear();
    }
}

#[cfg(feature = "multithreading")]
struct CompleteCanonicalPointer {
    ty: RootedValue,
    bytes: Vec<u8>,
}

#[cfg(feature = "multithreading")]
impl NativeFamilyOperation<AdapterFamily> for CompleteCanonicalPointer {
    type Output = Result<RootedValue, VmError>;
    fn run<'x, 'b, 'gc>(
        self,
        adapter: &mut Adapter<'x, 'b, 'gc>,
        roots: NativeOperationRoots<'_, 'gc>,
    ) -> Self::Output
    where
        'gc: 'b,
        'b: 'x,
    {
        let StackValue::ObjectRef(ty) = roots.fetch(&self.ty, adapter)? else {
            unreachable!("canonical result is an object")
        };
        let object = dotnet_intrinsics_reflection::fields::box_pointer_with_type(
            adapter.context,
            ty,
            &self.bytes,
        )?;
        roots.root(StackValue::ObjectRef(object))
    }
}

struct PrepareConstruction {
    operands: Vec<RootedValue>,
    is_value: bool,
    object_type: TypeDescription,
    method: MethodDescription,
    lookup: GenericLookup,
}

impl NativeFamilyOperation<AdapterFamily> for PrepareConstruction {
    type Output = Result<(NativeCall, ConstructionResult), VmError>;

    fn run<'x, 'b, 'gc>(
        self,
        adapter: &mut Adapter<'x, 'b, 'gc>,
        roots: NativeOperationRoots<'_, 'gc>,
    ) -> Self::Output
    where
        'gc: 'b,
        'b: 'x,
    {
        let ctx = &mut *adapter.context;
        let instance = ctx
            .current_context()
            .for_type_with_generics(self.object_type.clone(), &self.lookup)
            .new_object(self.object_type)?;
        let (receiver, result) = if self.is_value {
            let (home, receiver) = ctx.allocate_constructor_home(instance)?;
            (receiver, ConstructionResult::Value(home))
        } else {
            let receiver = StackValue::ObjectRef(ctx.alloc_obj_ref(ctx.gc, instance));
            let result = roots.root(receiver.clone())?;
            (receiver, ConstructionResult::Reference(result))
        };
        let mut arguments = Vec::with_capacity(self.operands.len() + 1);
        arguments.push(roots.root(receiver)?);
        arguments.extend(self.operands);
        Ok((
            NativeCall {
                method: self.method,
                generics: self.lookup,
                arguments,
            },
            result,
        ))
    }
}

struct PublishConstruction(ConstructionResult);

impl NativeFamilyOperation<AdapterFamily> for PublishConstruction {
    type Output = NativeResult;

    fn run<'x, 'b, 'gc>(
        mut self,
        adapter: &mut Adapter<'x, 'b, 'gc>,
        roots: NativeOperationRoots<'_, 'gc>,
    ) -> Self::Output
    where
        'gc: 'b,
        'b: 'x,
    {
        let value = match self.0 {
            ConstructionResult::Reference(ref mut root) => roots.fetch(root, adapter)?,
            ConstructionResult::Value(home) => adapter
                .context
                .extract_constructor_home(home)
                .map_err(VmError::from)?,
        };
        Ok(adapter.push_output(value)?)
    }
}

struct ExecuteStaticField {
    action: StaticFieldAction,
    operand: Option<Result<RootedValue, VmError>>,
}
impl NativeFamilyOperation<AdapterFamily> for ExecuteStaticField {
    type Output = NativeResult;
    fn run<'x, 'b, 'gc>(
        self,
        adapter: &mut Adapter<'x, 'b, 'gc>,
        roots: NativeOperationRoots<'_, 'gc>,
    ) -> Self::Output
    where
        'gc: 'b,
        'b: 'x,
    {
        use crate::instructions::objects::fields::{
            StaticFieldLeafError as Error, StaticFieldLeafInput as Input,
            StaticFieldLeafResult as Output, static_field_leaf,
        };
        let action = self.action;
        let mut operand = self.operand;
        let input = match action.kind {
            StaticFieldKind::Load { volatile } => Input::Load {
                field: action.field,
                generics: action.generics,
                volatile,
            },
            StaticFieldKind::Store { volatile } => Input::Store {
                field: action.field,
                generics: action.generics,
                volatile,
                value: {
                    match operand.as_mut().expect("committed store operand") {
                        Ok(root) => roots.fetch(root, adapter).map(|value| {
                            Some(restore_static_store_address(adapter.context, value))
                        }),
                        // Move only the error out; keep a successful root through the leaf.
                        Err(_) => Err(operand.take().unwrap().unwrap_err()),
                    }
                },
            },
            StaticFieldKind::Address => Input::Address {
                field: action.field,
                generics: action.generics,
            },
        };
        match static_field_leaf(adapter.context, input) {
            Ok(Output::Load(value) | Output::Address(value)) => Ok(adapter.push_output(value)?),
            Ok(Output::Store) => Ok(()),
            Err(Error::Host(error)) => Err(NativeFailure::Host(error)),
            Err(Error::Managed(request)) => {
                let exception = adapter.exception(request.type_name, request.message, None)?;
                Err(NativeFailure::Managed(
                    roots.root(StackValue::ObjectRef(exception))?,
                ))
            }
        }
    }
}

impl OperationEffects {
    async fn access<O: NativeFamilyOperation<AdapterFamily>>(
        &mut self,
        operation: O,
    ) -> Result<O::Output, NativeFailure> {
        Ok(self
            .0
            .vm()
            .await?
            .with_family::<AdapterFamily, _>(operation)?)
    }

    async fn static_field(mut self, action: StaticFieldAction) -> NativeResult {
        let operand = if matches!(action.kind, StaticFieldKind::Store { .. }) {
            // If an invalid operand cannot become a root, defer its error until
            // the leaf, so initialization still precedes operand classification.
            Some(self.access(RootStoreOperand).await?)
        } else {
            None
        };
        self.0
            .ensure_initialized(action.field.parent.clone(), action.generics.clone())
            .await?;
        self.access(ExecuteStaticField { action, operand }).await?
    }
}

fn event_method(
    loader: &dotnet_assemblies::AssemblyLoader,
    type_name: &str,
    method_name: &str,
    parameters: usize,
) -> Result<MethodDescription, VmError> {
    use dotnetdll::prelude::MethodMemberIndex;
    let ty = loader.corlib_type(type_name)?;
    let methods = &ty.definition().methods;
    let method = methods
        .iter()
        .enumerate()
        .find_map(|(index, method)| {
            if method.name != method_name {
                return None;
            }
            let description = MethodDescription::new(
                ty.clone(),
                GenericLookup::default(),
                ty.resolution.clone(),
                MethodMemberIndex::Method(index),
            );
            (description.signature().parameters.len() == parameters).then_some(description)
        })
        .or_else(|| {
            ty.definition()
                .properties
                .iter()
                .enumerate()
                .find_map(|(index, property)| {
                    let getter = property
                        .getter
                        .as_ref()
                        .filter(|method| method.name == method_name)
                        .map(|_| MethodMemberIndex::PropertyGetter(index));
                    let setter = property
                        .setter
                        .as_ref()
                        .filter(|method| method.name == method_name)
                        .map(|_| MethodMemberIndex::PropertySetter(index));
                    let description = MethodDescription::new(
                        ty.clone(),
                        GenericLookup::default(),
                        ty.resolution.clone(),
                        getter.or(setter)?,
                    );
                    (description.signature().parameters.len() == parameters).then_some(description)
                })
        });
    method.ok_or_else(|| {
        dotnet_types::error::ExecutionError::InternalError("CoreLib event method not found".into())
            .into()
    })
}

impl<'gc> NativeBackend<'gc> for Adapter<'_, '_, 'gc> {
    fn reflection_static_target(
        &mut self,
    ) -> Result<(dotnet_types::members::FieldDescription, GenericLookup), VmError> {
        let Some(StackValue::ObjectRef(this)) = self.operands.first() else {
            return Err(dotnet_types::error::ExecutionError::InternalError(
                "missing field receiver".into(),
            )
            .into());
        };
        let (field, lookup) =
            dotnet_intrinsics_reflection::common::resolve_runtime_field(self.context, *this)?;
        let lookup = crate::instructions::objects::fields::canonical_static_lookup(&field, &lookup);
        Ok((field, lookup))
    }
    fn reflection_static_pointer_type_target(
        &mut self,
        field: &dotnet_types::members::FieldDescription,
        lookup: &GenericLookup,
    ) -> Result<Option<dotnet_types::runtime::RuntimeType>, VmError> {
        let field_type: dotnetdll::prelude::MethodType = field.field().return_type.clone().into();
        let concrete = lookup.make_concrete(
            field.resolution(),
            field_type,
            self.context.loader().as_ref(),
        )?;
        if !matches!(
            concrete.get(),
            dotnetdll::prelude::BaseType::ValuePointer(..)
        ) {
            return Ok(None);
        }
        dotnet_types::runtime::runtime_type_from_concrete(self.context.loader().as_ref(), &concrete)
            .map(Some)
            .ok_or_else(|| {
                dotnet_types::error::ExecutionError::InternalError(
                    "unresolvable static pointer field type".into(),
                )
                .into()
            })
    }
    fn reflection_compile_recorded_target(
        &mut self,
    ) -> Result<(MethodDescription, GenericLookup), NativePrepareError<'gc>> {
        let result = dotnet_intrinsics_reflection::dynamic_method::compile_recorded_from_operands(
            self.context,
            self.operands,
        );
        self.operands.clear();
        match result {
            Ok(method) => Ok((method, GenericLookup::default())),
            Err(message) => {
                let step = self.context.throw_by_name_with_message(
                    "System.NotSupportedException",
                    &format!("DynamicMethod: {message}"),
                );
                Err(reflection_prepare_error(self.context, step))
            }
        }
    }
    fn reflection_static_complete(
        &mut self,
        field: &dotnet_types::members::FieldDescription,
        lookup: &GenericLookup,
        value: Option<StackValue<'gc>>,
        pointer_wrapper: Option<ObjectRef<'gc>>,
    ) -> Result<Option<StackValue<'gc>>, NativePrepareError<'gc>> {
        let is_set = value.is_some();
        match dotnet_intrinsics_reflection::fields::complete_static_field(
            self.context,
            field,
            lookup,
            value,
            pointer_wrapper,
        ) {
            StepResult::Continue => Ok(if is_set {
                None
            } else {
                Some(self.context.pop())
            }),
            step => Err(reflection_prepare_error(self.context, step)),
        }
    }

    fn event_methods(&mut self) -> Result<dotnet_vm_ops::effects::NativeEventMethods, VmError> {
        let loader = &self.context.shared.loader;
        Ok(dotnet_vm_ops::effects::NativeEventMethods {
            constructor: event_method(
                loader,
                "Microsoft.Win32.SafeHandles.SafeWaitHandle",
                ".ctor",
                2,
            )?,
            setter: event_method(
                loader,
                "System.Threading.WaitHandle",
                "set_SafeWaitHandle",
                1,
            )?,
            getter: event_method(
                loader,
                "System.Threading.WaitHandle",
                "get_SafeWaitHandle",
                0,
            )?,
            is_closed: event_method(
                loader,
                "System.Runtime.InteropServices.SafeHandle",
                "get_IsClosed",
                0,
            )?,
            get_handle: event_method(
                loader,
                "System.Runtime.InteropServices.SafeHandle",
                "DangerousGetHandle",
                0,
            )?,
        })
    }
    fn event_create(
        &mut self,
        manual: bool,
        signaled: bool,
    ) -> Result<(ObjectRef<'gc>, isize), VmError> {
        let ty = self
            .context
            .shared
            .loader
            .corlib_type("Microsoft.Win32.SafeHandles.SafeWaitHandle")?;
        let object = self.context.new_object(ty)?;
        let object = self.context.alloc_obj_ref(self.context.gc, object);
        let id = self
            .context
            .shared
            .events
            .create(manual, signaled)
            .ok_or_else(|| {
                dotnet_types::error::ExecutionError::InternalError("event IDs exhausted".into())
            })?;
        Ok((object, id))
    }
    fn event_update(&mut self, id: isize, set: bool) -> Result<(), VmError> {
        let event = self.context.shared.events.get(id).ok_or_else(|| {
            dotnet_types::error::ExecutionError::InternalError("unsupported event handle".into())
        })?;
        if set {
            event.set();
        } else {
            event.reset();
        }
        Ok(())
    }

    fn stop_requested(&self) -> bool {
        self.context.native_collection_pressure()
    }
    fn request_full_collection(&mut self) -> Result<(), VmError> {
        self.context.local.heap.needs_full_collect.set(true);
        Ok(())
    }
    fn thread_join(
        &mut self,
        thread: ObjectRef<'gc>,
    ) -> Result<dotnet_vm_ops::effects::NativeThreadJoin, VmError> {
        let Some(ptr) = thread.as_ptr() else {
            return Err(dotnet_types::error::ExecutionError::InternalError(
                "null thread receiver".into(),
            )
            .into());
        };
        let completion = self.context.shared.workers.managed_completion(ptr);
        let current = self.context.local.managed_threads.current() == Some(thread);
        #[cfg(feature = "multithreading")]
        let started = current
            || self
                .context
                .shared
                .workers
                .managed_thread(ptr)
                .is_some_and(|record| record.started);
        #[cfg(not(feature = "multithreading"))]
        let started = current;
        if completion.is_none() && !started {
            return Ok(dotnet_vm_ops::effects::NativeThreadJoin::Unstarted);
        }
        let resolved = std::cell::OnceCell::new();
        if let Some(completion) = completion {
            let _ = resolved.set(completion);
        }
        Ok(dotnet_vm_ops::effects::NativeThreadJoin::Waiting(Box::new(
            ThreadCompletion {
                shared: std::sync::Arc::clone(self.context.shared),
                thread: ptr,
                completion: resolved,
            },
        )))
    }
    fn active_scope_depth(&self) -> usize {
        self.context.local.active_borrows.get()
    }
    fn class_constructor_target(&mut self) -> Result<(TypeDescription, GenericLookup), VmError> {
        let arg = self.operands.last().ok_or_else(|| {
            dotnet_types::error::ExecutionError::InternalError(
                "class constructor operand missing".into(),
            )
        })?;
        let StackValue::ValueType(handle) = arg else {
            return Err(dotnet_types::error::ExecutionError::TypeMismatch {
                expected: "RuntimeTypeHandle",
                actual: format!("{arg:?}").into(),
            }
            .into());
        };
        let target = self
            .context
            .loader()
            .rth_value_field(&handle.instance_storage, handle.description.clone())
            .expect("validated RuntimeTypeHandle support slot")
            .read();
        let ty = dotnet_intrinsics_reflection::common::resolve_runtime_type(self.context, target)?;
        let loader = self.context.loader();
        let description = loader.find_concrete_type(ty.to_concrete(loader.as_ref()))?;
        let generics = match ty {
            dotnet_types::runtime::RuntimeType::Generic(_, args) => GenericLookup::new(
                args.iter()
                    .map(|arg| arg.to_concrete(loader.as_ref()))
                    .collect(),
            ),
            _ => GenericLookup::default(),
        };
        self.operands.pop();
        Ok((description, generics))
    }
    fn canonical_probe(
        &mut self,
        key: &dotnet_vm_ops::effects::CanonicalKey,
    ) -> Result<dotnet_vm_ops::effects::NativeCanonicalProbe<'gc>, VmError> {
        self.context.canonical_probe(key)
    }
    #[cfg(feature = "multithreading")]
    fn reflection_field_type_target(
        &mut self,
        object: ObjectRef<'gc>,
        declaring: bool,
    ) -> Result<dotnet_types::runtime::RuntimeType, VmError> {
        dotnet_intrinsics_reflection::fields::runtime_field_type(self.context, object, declaring)
    }
    fn reflection_assembly_target(
        &mut self,
        object: ObjectRef<'gc>,
    ) -> Result<dotnet_types::resolution::ResolutionS, VmError> {
        let target =
            dotnet_intrinsics_reflection::common::resolve_runtime_type(self.context, object)?;
        Ok(target.resolution(self.context.loader().as_ref()))
    }
    fn probe_initializer(
        &mut self,
        description: TypeDescription,
        generics: &GenericLookup,
    ) -> Result<NativeInitProbe<'gc>, VmError> {
        let generics = initializer_key(&description, generics).into_owned();
        let manager = self.context.shared.statics.clone();
        let thread_id = self.context.thread_id();
        let result = manager.init(
            description.clone(),
            &self.context.with_generics(&generics),
            thread_id,
        )?;
        Ok(match result {
            crate::statics::StaticInitResult::Initialized
            | crate::statics::StaticInitResult::Recursive => NativeInitProbe::Complete,
            crate::statics::StaticInitResult::Failed => NativeInitProbe::Failed(
                manager.failed_exception(description, &generics, self.context.gc),
            ),
            crate::statics::StaticInitResult::Execute(method, claim) => {
                let claim = NativeInitializerClaim {
                    manager,
                    description,
                    generics: generics.clone(),
                    claim,
                };
                NativeInitProbe::Execute(
                    NativeCall {
                        method,
                        generics,
                        arguments: Vec::new(),
                    },
                    Box::new(claim),
                )
            }
            #[cfg(not(feature = "multithreading"))]
            crate::statics::StaticInitResult::WouldDeadlock => {
                return Err(dotnet_types::error::ExecutionError::InternalError(
                    "static initialization would deadlock in single-threaded mode".into(),
                )
                .into());
            }
            crate::statics::StaticInitResult::Waiting(registration) => {
                #[cfg(feature = "multithreading")]
                {
                    let storage = manager.get(description, &generics);
                    let edge = registration;
                    NativeInitProbe::Waiting(Box::new(InitializerWait {
                        _edge: edge,
                        storage,
                    }))
                }
                #[cfg(not(feature = "multithreading"))]
                {
                    drop(registration);
                    unreachable!(
                        "single-threaded static initialization cannot wait for another thread"
                    )
                }
            }
        })
    }
    fn wrap_initializer_failure(
        &mut self,
        description: &TypeDescription,
        inner: Option<ObjectRef<'gc>>,
    ) -> Result<ObjectRef<'gc>, VmError> {
        let previous = *self.context.exception_mode;
        let result = self
            .context
            .throw_type_initialization_exception(description, inner);
        let current = *self.context.exception_mode;
        *self.context.exception_mode = previous;
        match (result, current) {
            (StepResult::Exception, dotnet_vm_data::ExceptionState::Throwing(exception, _)) => {
                Ok(exception)
            }
            (StepResult::Error(error), _) => Err(error),
            _ => Err(dotnet_types::error::ExecutionError::InternalError(
                "failed to create initializer exception".into(),
            )
            .into()),
        }
    }
    fn wrap_reflection_failure(
        &mut self,
        inner: ObjectRef<'gc>,
    ) -> Result<ObjectRef<'gc>, VmError> {
        let previous = *self.context.exception_mode;
        let result = self.context.throw_by_name_with_inner(
            "System.Reflection.TargetInvocationException",
            "Exception has been thrown by the target of an invocation.",
            inner,
        );
        let current = *self.context.exception_mode;
        *self.context.exception_mode = previous;
        match (result, current) {
            (StepResult::Exception, dotnet_vm_data::ExceptionState::Throwing(exception, _)) => {
                Ok(exception)
            }
            (StepResult::Error(error), _) => Err(error),
            _ => Err(dotnet_types::error::ExecutionError::InternalError(
                "failed to create reflection exception".into(),
            )
            .into()),
        }
    }
    fn exception(
        &mut self,
        name: &str,
        message: &str,
        parameter: Option<&str>,
    ) -> Result<ObjectRef<'gc>, VmError> {
        let gc = self.context.gc;
        let exception_type = self.context.shared.loader.corlib_type(name)?;
        let instance = self.context.new_object(exception_type)?;
        let object = self.context.alloc_obj_ref(gc, instance);
        let base = self
            .context
            .shared
            .loader
            .corlib_wkt(WellKnown::Exception)?;
        self.context.initialize_exception_string(
            object,
            base,
            ExceptionStringField::Message,
            message,
        );
        if let Some(parameter) = parameter {
            let argument_type = self
                .context
                .shared
                .loader
                .corlib_type("System.ArgumentException")?;
            self.context.initialize_exception_string(
                object,
                argument_type,
                ExceptionStringField::ParameterName,
                parameter,
            );
        }
        Ok(object)
    }
    fn monitor_owned(&self, object: ObjectRef<'gc>) -> Result<bool, VmError> {
        Ok(self
            .context
            .monitor_get_sync_block_for_object(object)
            .is_some_and(|block| {
                self.context
                    .monitor_is_owned(&block, self.context.thread_id())
            }))
    }
    fn processing_finalizer(&self) -> Result<bool, VmError> {
        Ok(self.context.local.heap.processing_finalizer.get())
    }
    unsafe fn read_monitor_flag(&mut self, pointer: StackValue<'gc>) -> Result<bool, VmError> {
        use dotnet_vm_ops::ops::RawMemoryOps;
        let StackValue::ManagedPtr(pointer) = pointer else {
            return Err(dotnet_types::error::ExecutionError::InternalError(
                "invalid monitor flag pointer".into(),
            )
            .into());
        };
        let mut value = [0u8; 1];
        // SAFETY: F10.RawMemoryAccessValid — the caller supplies synchronized bool storage;
        // read_bytes resolves static storage afresh and checks the complete range for each admitted origin.
        unsafe {
            self.context
                .read_bytes(pointer.origin().clone(), pointer.byte_offset()?, &mut value)?
        };
        Ok(value[0] != 0)
    }
    fn operands(&mut self) -> &mut Vec<StackValue<'gc>> {
        self.operands
    }
    fn push_new_string(&mut self, chars: Vec<u16>) -> Result<(), VmError> {
        let value = ObjectRef::new(self.context.gc, HeapStorage::Str(CLRString::new(chars)));
        self.context.register_new_object(&value);
        self.outputs.push(StackValue::ObjectRef(value));
        Ok(())
    }
    unsafe fn write_monitor_flag(
        &mut self,
        pointer: StackValue<'gc>,
        value: bool,
    ) -> Result<(), VmError> {
        use dotnet_vm_ops::ops::RawMemoryOps;
        let StackValue::ManagedPtr(pointer) = pointer else {
            return Err(dotnet_types::error::ExecutionError::InternalError(
                "invalid monitor flag pointer".into(),
            )
            .into());
        };
        // SAFETY: F10.RawMemoryAccessValid — the caller supplies synchronized bool storage;
        // write_bytes resolves static storage afresh and checks the complete range for each admitted origin.
        unsafe {
            self.context.write_bytes(
                pointer.origin().clone(),
                pointer.byte_offset()?,
                &[u8::from(value)],
            )?
        };
        #[cfg(test)]
        MONITOR_FLAG_WRITES.with(|writes| {
            if let Some(writes) = writes.borrow_mut().as_mut() {
                writes.push(value);
            }
        });
        Ok(())
    }
    unsafe fn bulk_copy_chunk(
        &mut self,
        source: StackValue<'gc>,
        destination: StackValue<'gc>,
        total: usize,
        done: usize,
    ) -> Result<usize, VmError> {
        use dotnet_value::pointer::RetainedPtr;
        use dotnet_vm_ops::effects::BULK_CHUNK_SIZE;
        use dotnet_vm_ops::ops::RawMemoryOps;
        let source = RetainedPtr::try_from_stack_value(source)?;
        let destination = RetainedPtr::try_from_stack_value(destination)?;
        let src = self.context.retained_range(&source, total)?;
        let dst = self.context.retained_range(&destination, total)?;
        let chunk = BULK_CHUNK_SIZE.min(total.saturating_sub(done));
        if chunk == 0 || src == dst {
            return Ok(chunk);
        }
        let overlap = src.addr() < dst.addr().saturating_add(total)
            && dst.addr() < src.addr().saturating_add(total);
        // A forward-overlapping move must run from the end, so `done` counts from the tail.
        let backward = overlap && dst.addr() > src.addr();
        let start = if backward { total - done - chunk } else { done };
        #[expect(
            clippy::multiple_unsafe_ops_per_block,
            reason = "offsetting and moving the same chunk share one range proof"
        )]
        // SAFETY: F10.RawMemoryAccessValid — both full ranges were just resolved and checked;
        // `start + chunk <= total`. Overlap is handled by `ptr::copy`, and chunk order
        // preserves memmove semantics across suspensions because the direction is a pure
        // function of the unchanged addresses.
        unsafe {
            if overlap {
                std::ptr::copy(src.add(start), dst.add(start), chunk);
            } else {
                dotnet_simd::copy_nonoverlapping_raw(dst.add(start), src.add(start), chunk);
            }
        }
        Ok(chunk)
    }
    unsafe fn bulk_fill_chunk(
        &mut self,
        destination: StackValue<'gc>,
        total: usize,
        done: usize,
        value: u8,
    ) -> Result<usize, VmError> {
        use dotnet_value::pointer::RetainedPtr;
        use dotnet_vm_ops::effects::BULK_CHUNK_SIZE;
        use dotnet_vm_ops::ops::RawMemoryOps;
        let destination = RetainedPtr::try_from_stack_value(destination)?;
        let dst = self.context.retained_range(&destination, total)?;
        let chunk = BULK_CHUNK_SIZE.min(total.saturating_sub(done));
        #[expect(
            clippy::multiple_unsafe_ops_per_block,
            reason = "offsetting and filling the same chunk share one range proof"
        )]
        // SAFETY: F10.RawMemoryAccessValid — the full range was just resolved and checked;
        // `done + chunk <= total`.
        unsafe {
            dotnet_simd::fill_raw(dst.add(done), chunk, value)
        };
        Ok(chunk)
    }
    fn frame_home_block(
        &self,
        serial: dotnet_value::pointer::FrameHomeSerial,
    ) -> Option<(std::ptr::NonNull<u8>, usize)> {
        self.context.frame_stack.home_block(serial).or_else(|| {
            self.context
                .parked_finalizer_caller
                .as_ref()?
                .frame_stack
                .home_block(serial)
        })
    }
    fn multicast_target(
        &mut self,
        receiver: StackValue<'gc>,
        index: usize,
    ) -> Result<Option<dotnet_vm_ops::effects::NativeTarget<'gc>>, VmError> {
        let StackValue::ObjectRef(delegate @ ObjectRef(Some(_))) = receiver else {
            return Err(dotnet_types::error::ExecutionError::InternalError(
                "invalid multicast receiver".into(),
            )
            .into());
        };
        let targets =
            dotnet_intrinsics_delegates::helpers::get_multicast_targets_ref(self.context, delegate)
                .ok_or_else(|| {
                    dotnet_types::error::ExecutionError::InternalError(
                        "missing multicast list".into(),
                    )
                })?;
        let target = targets.as_vector(|vector| {
            vector
                .object_ref_elements(self.context.gc.mutation())
                .nth(index)
        });
        let Some(target) = target else {
            return Ok(None);
        };
        let (receiver, index) =
            dotnet_intrinsics_delegates::helpers::get_delegate_info(self.context, target);
        let (method, generics) =
            dotnet_intrinsics_delegates::DelegateInvokeHost::delegate_lookup_method_by_index(
                self.context,
                index,
            );
        let receiver = (method.signature().instance || receiver.0.is_some())
            .then_some(StackValue::ObjectRef(receiver));
        Ok(Some(dotnet_vm_ops::effects::NativeTarget {
            method,
            generics,
            receiver,
        }))
    }
    fn reflection_call(
        &mut self,
    ) -> Result<dotnet_vm_ops::effects::NativeReflectionPlan<'gc>, NativePrepareError<'gc>> {
        let do_not_wrap = match self.operands.as_slice() {
            [_, _, StackValue::Int32(flags), _, _, _] | [_, StackValue::Int32(flags), _, _, _] => {
                flags & 0x02000000 != 0
            }
            _ => false,
        };
        let (mut method, mut generics, receiver, parameters) = match self.operands.as_slice() {
            [] => {
                let target = self
                    .entry_method
                    .cloned_own_method_arg(self.entry_generics, 0)?;
                let td = self
                    .context
                    .shared
                    .loader
                    .find_concrete_type(target.clone())?;
                let mut lookup = GenericLookup::default();
                if let BaseType::Type {
                    source: dotnetdll::prelude::TypeSource::Generic { parameters, .. },
                    ..
                } = target.get()
                {
                    lookup.set_type_generics(parameters.clone().into());
                }
                if td.is_value_type(&self.context.current_context())? {
                    let value = match multicast_output(self.context, self.entry_method, self.entry_generics) {
                        NativeOutput::Int32 => StackValue::Int32(0),
                        NativeOutput::Int64 => StackValue::Int64(0),
                        NativeOutput::NativeInt => StackValue::NativeInt(0),
                        NativeOutput::NativeFloat => StackValue::NativeFloat(0.0),
                        _ => StackValue::ValueType(dotnet_intrinsics_reflection::ResolutionContextHost::reflection_new_object_with_lookup(self.context, td, &lookup)?),
                    };
                    return Ok(dotnet_vm_ops::effects::NativeReflectionPlan::Value(value));
                }
                let method =
                    dotnet_intrinsics_reflection::common::find_parameterless_ctor(&td, &lookup)
                        .ok_or_else(|| {
                            dotnet_types::error::ExecutionError::InternalError(
                                format!("could not find a parameterless constructor in {:?}", td)
                                    .into(),
                            )
                        })?;
                (method, lookup, None, ObjectRef(None))
            }
            [StackValue::ObjectRef(target), StackValue::Int32(_)]
            | [
                StackValue::ObjectRef(target),
                StackValue::Int32(_),
                StackValue::Int32(_),
            ] => {
                match dotnet_intrinsics_reflection::types::activator_target(
                    self.context,
                    *target,
                    ObjectRef(None),
                )
                .map_err(|step| reflection_prepare_error(self.context, step))?
                {
                    dotnet_intrinsics_reflection::types::ActivatorTarget::Constructor(
                        method,
                        generics,
                    ) => (method, generics, None, ObjectRef(None)),
                    dotnet_intrinsics_reflection::types::ActivatorTarget::Default(value) => {
                        return Ok(dotnet_vm_ops::effects::NativeReflectionPlan::Value(
                            StackValue::ObjectRef(value),
                        ));
                    }
                }
            }

            [
                StackValue::ObjectRef(target),
                StackValue::ObjectRef(parameters),
            ] => {
                let (target, parameters) = (*target, *parameters);
                match dotnet_intrinsics_reflection::types::activator_target(
                    self.context,
                    target,
                    parameters,
                )
                .map_err(|step| reflection_prepare_error(self.context, step))?
                {
                    dotnet_intrinsics_reflection::types::ActivatorTarget::Constructor(
                        method,
                        generics,
                    ) => (method, generics, None, parameters),
                    dotnet_intrinsics_reflection::types::ActivatorTarget::Default(value) => {
                        return Ok(dotnet_vm_ops::effects::NativeReflectionPlan::Value(
                            StackValue::ObjectRef(value),
                        ));
                    }
                }
            }
            [
                StackValue::ObjectRef(obj),
                receiver,
                _,
                _,
                StackValue::ObjectRef(parameters),
                _,
            ] => {
                let (method, generics) =
                    dotnet_intrinsics_reflection::common::resolve_runtime_method(
                        self.context,
                        *obj,
                    )?;
                (method, generics, Some(receiver.clone()), *parameters)
            }
            [
                StackValue::ObjectRef(obj),
                _,
                _,
                StackValue::ObjectRef(parameters),
                _,
            ] => {
                let (method, generics) =
                    dotnet_intrinsics_reflection::common::resolve_runtime_method(
                        self.context,
                        *obj,
                    )?;
                (method, generics, None, *parameters)
            }
            _ => {
                return Err(dotnet_types::error::ExecutionError::InternalError(
                    "invalid reflection operands".into(),
                )
                .into());
            }
        };
        let is_constructor = method.method().name == ".ctor";
        let string_constructor =
            is_constructor && receiver.is_none() && method.parent.type_name() == "System.String";
        if let Some(receiver) = &receiver {
            dotnet_intrinsics_reflection::methods::validate_invoke_target(
                self.context,
                &method,
                &generics,
                receiver,
            )
            .map_err(|step| reflection_prepare_error(self.context, step))?;
        }
        dotnet_intrinsics_reflection::methods::validate_invoke_return(
            self.context,
            &method,
            &generics,
        )
        .map_err(|step| reflection_prepare_error(self.context, step))?;
        let mut constructor_result = None;
        let receiver = if string_constructor {
            None
        } else if is_constructor && receiver.is_none() {
            let instance = dotnet_intrinsics_reflection::ResolutionContextHost::reflection_new_object_with_lookup(self.context, method.parent.clone(), &generics)?;
            let is_value_type = method
                .parent
                .is_value_type(&self.context.current_context())?;
            let storage = if is_value_type {
                HeapStorage::Boxed(Box::new(instance))
            } else {
                HeapStorage::Obj(Box::new(instance))
            };
            let owner = ObjectRef::new(self.context.gc, storage);
            self.context.register_new_object(&owner);
            constructor_result = Some(StackValue::ObjectRef(owner));
            if is_value_type {
                // INVARIANT: F6.NativePointerDescriptor — this address is used only to form
                // an owner-backed descriptor; dispatch reconstructs it from the rooted box.
                let data = owner.as_heap_storage(|storage| match storage {
                    HeapStorage::Boxed(value) => value
                        .instance_storage
                        .with_data(|data| data.as_ptr() as *mut u8),
                    _ => unreachable!("new value constructor owner is boxed"),
                });
                Some(StackValue::managed_ptr_with_owner(
                    data,
                    method.parent.clone(),
                    Some(owner),
                    false,
                    None,
                ))
            } else {
                Some(StackValue::ObjectRef(owner))
            }
        } else {
            if is_constructor {
                constructor_result = receiver.clone();
            }
            receiver
        };
        if method.signature().instance
            && method.method().virtual_member
            && let Some(StackValue::ObjectRef(this_obj)) = &receiver
            && this_obj.0.is_some()
        {
            let this_type = self.context.get_heap_description(*this_obj)?;
            // Virtual resolution compares the declaration with the receiver's closed type,
            // not the reflection object's declaring-type arguments. Keep method arguments.
            let receiver_generics = super::receiver_object_generics(*this_obj);
            if !receiver_generics.type_generics.is_empty() {
                generics.set_type_generics(receiver_generics.type_generics);
            }
            method = self.context.resolver().resolve_virtual_method(
                method,
                this_type,
                &generics,
                &self.context.current_context(),
            )?;
            let arity = method.parent.definition().generic_parameters.len();
            if arity == 0 {
                generics.set_type_generics(Vec::new().into());
            } else if method.parent_generics.type_generics.len() == arity {
                generics.set_type_generics(method.parent_generics.type_generics.clone());
            } else {
                generics.set_type_generics(
                    generics
                        .type_generics
                        .iter()
                        .take(arity)
                        .cloned()
                        .collect::<Vec<_>>()
                        .into(),
                );
            }
        }
        let gc = self.context.gc;
        let indices: Vec<usize> = method
            .signature()
            .parameters
            .iter()
            .enumerate()
            .filter_map(|(i, p)| matches!(p.1, ParameterType::Ref(_)).then_some(i))
            .collect();
        let (parameters_for_call, copyback) = if !indices.is_empty() && parameters.0.is_some() {
            let (element, values) = parameters
                .as_heap_storage(|storage| match storage {
                    HeapStorage::Vec(vector) => Some((
                        vector.element.clone(),
                        vector.object_ref_elements(&gc).collect::<Vec<_>>(),
                    )),
                    _ => None,
                })
                .ok_or_else(|| {
                    dotnet_types::error::ExecutionError::InternalError(
                        "invalid reflection argument array".into(),
                    )
                })?;
            let mut vector = self.context.new_vector(element, values.len())?;
            vector.write_object_ref_elements_mut(&values);
            let scratch = ObjectRef::new(gc, HeapStorage::Vec(Box::new(vector)));
            self.context.register_new_object(&scratch);
            (scratch, Some((parameters, scratch, indices)))
        } else {
            (parameters, None)
        };
        let mut arguments = dotnet_intrinsics_reflection::methods::unmarshal_invoke_params(
            self.context,
            &gc,
            &method,
            &generics,
            parameters_for_call,
        )
        .map_err(|step| reflection_prepare_error(self.context, step))?;
        if method.signature().instance && !string_constructor {
            arguments.insert(
                0,
                receiver.ok_or_else(|| {
                    dotnet_types::error::ExecutionError::InternalError(
                        "missing reflection receiver".into(),
                    )
                })?,
            );
        }
        Ok(dotnet_vm_ops::effects::NativeReflectionPlan::Call(
            Box::new(dotnet_vm_ops::effects::NativeReflectionArguments {
                method,
                generics,
                arguments,
                constructor_result,
                do_not_wrap,
                copyback,
            }),
        ))
    }
    fn reflection_copyback(
        &mut self,
        original: ObjectRef<'gc>,
        scratch: ObjectRef<'gc>,
        indices: &[usize],
    ) -> Result<(), VmError> {
        let gc = self.context.gc;
        let values =
            scratch.as_vector(|vector| vector.object_ref_elements(&gc).collect::<Vec<_>>());
        let (layout, base) = original.as_vector(|vector| {
            (
                vector.layout.element_layout.clone(),
                vector.get().as_ptr() as *mut u8,
            )
        });
        let pointer = StackValue::managed_ptr_with_owner(
            base,
            TypeDescription::NULL,
            Some(original),
            false,
            Some(dotnet_utils::ByteOffset::new(0)),
        );
        let StackValue::ManagedPtr(pointer) = pointer else {
            unreachable!()
        };
        for &index in indices {
            // SAFETY: F10.RawMemoryAccessValid — `original` roots the caller's argument array,
            // each validated index identifies one of its reference slots, and `write_unaligned`
            // checks bounds and applies the owner and cross-arena store barriers.
            unsafe {
                self.context.write_unaligned(
                    pointer.origin().clone(),
                    layout.size() * index,
                    StackValue::ObjectRef(values[index]),
                    &layout,
                )
            }
            .map_err(|error| {
                dotnet_types::error::ExecutionError::InternalError(
                    format!("reflection copyback: {error:?}").into(),
                )
            })?;
        }
        Ok(())
    }
    fn reflection_result(
        &mut self,
        method: &MethodDescription,
        generics: &GenericLookup,
        value: Option<StackValue<'gc>>,
    ) -> Result<StackValue<'gc>, NativePrepareError<'gc>> {
        if method.method().name == ".ctor" && method.parent.type_name() == "System.String" {
            return value.ok_or_else(|| {
                dotnet_types::error::ExecutionError::InternalError(
                    "missing string constructor result".into(),
                )
                .into()
            });
        }
        let (ty, byref) = match &method.signature().return_type.1 {
            Some(ParameterType::Value(ty)) => (ty, false),
            Some(ParameterType::Ref(ty)) => (ty, true),
            _ => return Ok(StackValue::null()),
        };
        let concrete = generics.make_concrete(
            method.resolution(),
            ty.clone(),
            self.context.loader().as_ref(),
        )?;
        let description = self.context.loader().find_concrete_type(concrete.clone())?;
        let value = value.ok_or_else(|| {
            dotnet_types::error::ExecutionError::InternalError(
                "missing reflected return value".into(),
            )
        })?;
        let value = if byref {
            let StackValue::ManagedPtr(pointer) = value else {
                return Err(dotnet_types::error::ExecutionError::InternalError(
                    "invalid reflected byref return".into(),
                )
                .into());
            };
            if pointer.is_null() {
                let step = self.context.throw_by_name_with_message(
                    "System.NullReferenceException",
                    "Object reference not set to an instance of an object.",
                );
                return Err(reflection_prepare_error(self.context, step));
            }
            let layout = self
                .context
                .current_context()
                .resolver()
                .type_layout_cached_with_lookup(concrete.clone(), method.resolution(), generics)?;
            // SAFETY: F10.RawMemoryAccessValid — the non-null returned managed pointer is rooted by
            // the activation, `read_unaligned` resolves and bounds-checks its origin and offset, and
            // `layout` is the declared return pointee's instantiated layout.
            unsafe {
                self.context.read_unaligned(
                    pointer.origin().clone(),
                    pointer
                        .byte_offset()
                        .map_err(dotnet_types::error::VmError::from)?,
                    &layout,
                    Some(description.clone()),
                )
            }
            .map_err(|error| {
                dotnet_types::error::ExecutionError::InternalError(
                    format!("invalid reflected byref return: {error:?}").into(),
                )
            })?
        } else {
            value
        };
        if description.is_value_type(&self.context.current_context())? {
            let boxed = self.context.box_value(&concrete, value)?;
            Ok(StackValue::ObjectRef(boxed))
        } else {
            Ok(value)
        }
    }
    fn reflection_constructor_result(
        &mut self,
        method: &MethodDescription,
        generics: &GenericLookup,
        value: StackValue<'gc>,
    ) -> Result<StackValue<'gc>, VmError> {
        if method.parent.type_name() != "System.Nullable`1" {
            return Ok(value);
        }
        let runtime_args = (0..method.parent.definition().generic_parameters.len())
            .map(|index| {
                let arg = method.own_type_arg(generics, index)?;
                dotnet_types::runtime::runtime_type_from_concrete(
                    self.context.loader().as_ref(),
                    arg,
                )
                .ok_or(dotnet_types::error::TypeResolutionError::InvalidHandle)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let concrete =
            dotnet_types::runtime::RuntimeType::Generic(method.parent.clone(), runtime_args)
                .to_concrete(self.context.loader().as_ref());
        let StackValue::ObjectRef(owner @ ObjectRef(Some(_))) = value else {
            return Err(dotnet_types::error::ExecutionError::InternalError(
                "invalid constructed value".into(),
            )
            .into());
        };
        let instance = owner
            .as_heap_storage(|storage| match storage {
                HeapStorage::Boxed(instance) => Some((**instance).clone()),
                _ => None,
            })
            .ok_or_else(|| {
                dotnet_types::error::ExecutionError::InternalError("invalid constructed box".into())
            })?;
        let boxed = self
            .context
            .box_value(&concrete, StackValue::ValueType(instance))?;
        Ok(StackValue::ObjectRef(boxed))
    }
    fn push_output(&mut self, value: StackValue<'gc>) -> Result<(), VmError> {
        self.outputs.push(value);
        Ok(())
    }
}

// INVARIANT: F5.TracesEveryGcRef — value layouts trace nested pointer origins. Valid field bytes
// round-trip heap, frame-home, static, unmanaged and cross-arena origins; transient
// tags can be written but cannot be decoded as stored fields. Unmanaged addresses
// retain the guest's F10.RawMemoryAccessValid obligation on dereference.
fn multicast_value_shape(
    ctx: &VesContext<'_, '_>,
    method: &MethodDescription,
    generics: &GenericLookup,
    ty: &MethodType,
) -> NativeOutput {
    let Ok(concrete) =
        generics.make_concrete(method.resolution(), ty.clone(), ctx.loader().as_ref())
    else {
        return NativeOutput::Unsupported;
    };
    if matches!(concrete.get(), BaseType::Type { .. })
        && let Ok(description) = ctx.loader().find_concrete_type(concrete.clone())
        && let Some(underlying) = description.is_enum()
    {
        let underlying: MethodType = underlying.clone().into();
        return multicast_value_shape(ctx, method, generics, &underlying);
    }
    let Ok(concrete) = ctx.current_context().normalize_type(concrete) else {
        return NativeOutput::Unsupported;
    };
    match concrete.get() {
        BaseType::Boolean
        | BaseType::Char
        | BaseType::Int8
        | BaseType::UInt8
        | BaseType::Int16
        | BaseType::UInt16
        | BaseType::Int32
        | BaseType::UInt32 => NativeOutput::Int32,
        BaseType::Int64 | BaseType::UInt64 => NativeOutput::Int64,
        BaseType::IntPtr
        | BaseType::UIntPtr
        | BaseType::ValuePointer(..)
        | BaseType::FunctionPointer(_) => NativeOutput::NativeInt,
        BaseType::Float32 | BaseType::Float64 => NativeOutput::NativeFloat,
        _ if concrete.is_class(ctx.loader().as_ref()) => NativeOutput::Object,
        BaseType::Type { .. }
            if ctx
                .current_context()
                .resolver()
                .type_layout_cached_with_lookup(concrete.clone(), method.resolution(), generics)
                .is_ok() =>
        {
            NativeOutput::ValueType
        }
        _ => NativeOutput::Unsupported,
    }
}

fn multicast_output(
    ctx: &VesContext<'_, '_>,
    method: &MethodDescription,
    generics: &GenericLookup,
) -> NativeOutput {
    match &method.signature().return_type.1 {
        None => NativeOutput::Void,
        Some(ParameterType::Value(ty)) => multicast_value_shape(ctx, method, generics, ty),
        Some(ParameterType::Ref(_)) => NativeOutput::ByRef,
        _ => NativeOutput::Unsupported,
    }
}

// INVARIANT: F6.NativePointerDescriptor — only origins supported by the root descriptor
// may cross a native activation, including its returned pointer.
fn native_pointer_origin_supported(origin: &dotnet_value::pointer::PointerOrigin<'_>) -> bool {
    match origin {
        dotnet_value::pointer::PointerOrigin::Heap(ObjectRef(Some(_)))
        | dotnet_value::pointer::PointerOrigin::FrameHome(_)
        | dotnet_value::pointer::PointerOrigin::Static(_)
        | dotnet_value::pointer::PointerOrigin::Unmanaged => true,
        #[cfg(feature = "multithreading")]
        dotnet_value::pointer::PointerOrigin::CrossArenaObjectRef(_) => true,
        _ => false,
    }
}

fn multicast_argument_supported(shape: NativeOutput, value: &StackValue<'_>) -> bool {
    matches!(
        (shape, value),
        (NativeOutput::Int32, StackValue::Int32(_))
            | (NativeOutput::Int64, StackValue::Int64(_))
            | (
                NativeOutput::NativeInt,
                StackValue::NativeInt(_) | StackValue::UnmanagedPtr(_)
            )
            | (NativeOutput::NativeFloat, StackValue::NativeFloat(_))
            | (NativeOutput::Object, StackValue::ObjectRef(_))
            | (NativeOutput::ValueType, StackValue::ValueType(_))
    )
}

async fn multicast_body(mut fx: VmEffects) -> dotnet_vm_ops::effects::NativeResult {
    let (receiver, arguments) = {
        let mut vm = fx.vm().await?;
        vm.prepare_multicast()?
    };
    let mut last = NativeValue::Void;
    let mut index = 0;
    loop {
        let call = {
            let mut vm = fx.vm().await?;
            vm.multicast_call(&receiver, &arguments, index)?
        };
        let Some(call) = call else {
            break;
        };
        last = fx.call(call).await?;
        index += 1;
    }
    let mut vm = fx.vm().await?;
    vm.push_value(last)
}

fn multicast_entry(fx: VmEffects) -> NativeFuture {
    Box::pin(multicast_body(fx))
}

impl NativeActivation<'_> {
    pub(crate) fn cleanup(mut self) {
        drop(self.wait.take());
        drop(self);
    }
}

impl<'gc> NativeIntrinsicHost<'gc> for VesContext<'_, 'gc> {
    fn start_native(
        &mut self,
        method: MethodDescription,
        mode: NativeDispatchMode,
        generics: &GenericLookup,
        selector: Option<NativeSelector<'gc, Self>>,
        fallback: Option<NativeSyncHandler<Self>>,
        entry: fn(VmEffects) -> NativeFuture,
    ) -> StepResult {
        self.start_native_inner(
            method,
            generics,
            selector,
            fallback,
            NativeEntry::Intrinsic(entry),
            mode,
        )
    }
}

impl<'gc> VesContext<'_, 'gc> {
    pub(crate) fn park_ticket_is_current(&self, ticket: &ParkTicket) -> bool {
        let Some(work) = self.call_state.native.last() else {
            return false;
        };
        self.frame_stack.len() == work.caller_depth
            && !self.frame_stack.is_empty()
            && self.frame_stack.segment_id() == work.caller_frame.segment
            && self.frame_stack.current_frame().identity == work.caller_frame.frame
            && self.state().ip == work.caller_ip
            && self.top_of_stack() == work.stack_height
            && ticket.matches_activation(work)
            && ticket.finalizer_sleep_is_active(
                self.local.heap.has_pending_finalizers()
                    || self.local.heap.processing_finalizer.get()
                    || self.shared.has_pending_finalizers(),
            )
    }

    fn publish_native_park(&mut self) {
        let finalizers_active = self.local.heap.has_pending_finalizers()
            || self.local.heap.processing_finalizer.get()
            || self.shared.has_pending_finalizers();
        let ticket = self.call_state.native.last().and_then(|work| {
            let wait = work.wait.as_ref()?;
            let action = wait.park_action(|| finalizers_active)?;
            Some(ParkTicket::new(work, wait, action))
        });
        debug_assert!(self.call_state.park_ticket.is_none());
        self.call_state.park_ticket = ticket;
    }

    fn native_collection_pressure(&self) -> bool {
        self.shared.thread_manager.is_gc_stop_requested()
            || self.local.heap.needs_full_collect.get()
            || self.gc.needs_collection()
    }

    pub(crate) fn start_managed_construction(
        &mut self,
        object_type: TypeDescription,
        method: MethodDescription,
        lookup: GenericLookup,
    ) -> StepResult {
        let key = initializer_key(&object_type, &lookup);
        let state = self
            .shared
            .statics
            .get_init_state(object_type.clone(), &key);
        let ready = state == crate::statics::InitState::Initialized
            || state == crate::statics::InitState::Initializing(self.thread_id().as_u64());
        let is_value = dotnet_vm_ops::vm_try!(object_type.is_value_type(&self.current_context()));
        if ready {
            let instance = dotnet_vm_ops::vm_try!(
                self.current_context()
                    .for_type_with_generics(object_type.clone(), &lookup)
                    .new_object(object_type)
            );
            let info = dotnet_vm_ops::vm_try!(self.shared.caches.get_method_info(
                method,
                &lookup,
                self.shared.clone()
            ));
            dotnet_vm_ops::vm_try!(self.constructor_frame(instance, info, lookup));
            return StepResult::FramePushed;
        }
        let key = key.into_owned();
        let count = method.signature().parameters.len();
        self.start_native_inner(
            method.clone(),
            &lookup.clone(),
            None,
            None,
            NativeEntry::Operation {
                count,
                output: if is_value {
                    NativeOutput::ValueType
                } else {
                    NativeOutput::Object
                },
                body: Box::new(move |mut fx| {
                    Box::pin(async move {
                        let operands = fx.access(RootConstructionOperands).await??;
                        fx.0.ensure_initialized(object_type.clone(), key).await?;
                        let (call, result) = fx
                            .access(PrepareConstruction {
                                operands,
                                is_value,
                                object_type,
                                method,
                                lookup,
                            })
                            .await??;
                        if !matches!(fx.0.call(call).await?, NativeValue::Void) {
                            return Err(NativeFailure::Host(
                                dotnet_types::error::ExecutionError::InternalError(
                                    "managed constructor returned a value".into(),
                                )
                                .into(),
                            ));
                        }
                        fx.access(PublishConstruction(result)).await?
                    })
                }),
            },
            NativeDispatchMode::Call,
        )
    }

    pub(crate) fn start_static_field_effect(&mut self, action: StaticFieldAction) -> StepResult {
        let state = self
            .shared
            .statics
            .get_init_state(action.field.parent.clone(), &action.generics);
        // The acquire read observes published bytes; only the initializing owner may
        // access incomplete storage without going through the wait/cycle protocol.
        if state == crate::statics::InitState::Initialized
            || state == crate::statics::InitState::Initializing(self.thread_id().as_u64())
        {
            return crate::instructions::objects::fields::complete_static_field(self, action);
        }
        let method = self.state().info_handle.source.clone();
        let generics = action.generics.clone();
        self.start_native_inner(
            method,
            &generics,
            None,
            None,
            NativeEntry::Operation {
                count: usize::from(matches!(action.kind, StaticFieldKind::Store { .. })),
                output: match action.kind {
                    StaticFieldKind::Load { .. } => NativeOutput::StaticLoad,
                    StaticFieldKind::Store { .. } => NativeOutput::Void,
                    StaticFieldKind::Address => NativeOutput::StaticAddress,
                },
                body: Box::new(move |fx| Box::pin(fx.static_field(action))),
            },
            NativeDispatchMode::Call,
        )
    }

    /// Ensure `description` is initialized before a retained invocation proceeds.
    ///
    /// If already initialized (or recursive on this thread), queue the retained invocation when
    /// present. Otherwise the initializer activation owns that invocation until success; failure
    /// drops it before the capturing boundary exposes `TypeInitializationException` to outer
    /// filters. Native child calls use the parent destination so success resumes their existing
    /// committed-call activation without redispatching the caller.
    pub(crate) fn initialize_type_then(
        &mut self,
        description: TypeDescription,
        generics: &GenericLookup,
        resume_invocation: Option<PendingInvocation<'gc>>,
        resume_native_parent: Option<dotnet_vm_data::NativeReturnDestination>,
    ) -> StepResult {
        // Static storage is keyed per type instantiation: trim call-site generics to the
        // declaring type's arity so keys stay stable.
        let generics = initializer_key(&description, generics).into_owned();
        let state = self
            .shared
            .statics
            .get_init_state(description.clone(), &generics);
        if state == crate::statics::InitState::Initialized
            || state == crate::statics::InitState::Initializing(self.thread_id().as_u64())
        {
            return match resume_invocation {
                Some(invocation) => self.enqueue_invocation(invocation),
                None => StepResult::Continue,
            };
        }
        let method = self.state().info_handle.source.clone();
        self.start_native_inner(
            method,
            &generics.clone(),
            None,
            None,
            NativeEntry::Initializer(
                description,
                generics,
                resume_invocation,
                resume_native_parent,
            ),
            NativeDispatchMode::Call,
        )
    }

    #[cfg(feature = "multithreading")]
    pub(crate) fn push_token_key(
        &mut self,
        key: dotnet_vm_ops::effects::CanonicalKey,
    ) -> StepResult {
        #[cfg(test)]
        if CLOSE_CANONICAL_BEFORE_TOKEN_PROBE.with(|close| close.replace(false)) {
            self.shared.canonical.close();
        }
        use dotnet_vm_ops::effects::CanonicalKey;
        #[cfg(test)]
        if CANONICAL_TOKEN_ARRAY.with(|array| array.replace(false)) {
            return self.push_canonical_array(
                vec![
                    key,
                    CanonicalKey::Type(dotnet_types::runtime::RuntimeType::Void),
                ],
                0,
                WellKnown::Type,
            );
        }
        let kind = match &key {
            CanonicalKey::Type(_) => WellKnown::RuntimeTypeHandle,
            CanonicalKey::Method(..) => WellKnown::RuntimeMethodHandle,
            CanonicalKey::Field(..) => WellKnown::RuntimeFieldHandle,
            _ => unreachable!("invalid token key"),
        };
        self.start_native_inner(
            self.state().info_handle.source.clone(),
            &GenericLookup::default(),
            None,
            None,
            NativeEntry::Operation {
                count: 0,
                output: NativeOutput::ValueType,
                body: Box::new(move |mut fx| {
                    Box::pin(async move {
                        let object = fx.0.await_canonical(key).await?;
                        let value = fx.access(CompleteToken { kind, object }).await??;
                        fx.0.vm().await?.push_value(NativeValue::Value(value))
                    })
                }),
            },
            NativeDispatchMode::Call,
        )
    }

    #[cfg(feature = "multithreading")]
    pub(crate) fn push_canonical_pointer(
        &mut self,
        key: dotnet_vm_ops::effects::CanonicalKey,
        bytes: Vec<u8>,
    ) -> StepResult {
        self.start_native_inner(
            self.state().info_handle.source.clone(),
            &GenericLookup::default(),
            None,
            None,
            NativeEntry::Operation {
                count: 0,
                output: NativeOutput::Object,
                body: Box::new(move |mut fx| {
                    Box::pin(async move {
                        let ty = fx.0.await_canonical(key).await?;
                        let value = fx.access(CompleteCanonicalPointer { ty, bytes }).await??;
                        fx.0.vm().await?.push_value(NativeValue::Value(value))
                    })
                }),
            },
            NativeDispatchMode::Call,
        )
    }

    #[cfg(feature = "multithreading")]
    pub(crate) fn push_canonical_array(
        &mut self,
        keys: Vec<dotnet_vm_ops::effects::CanonicalKey>,
        count: usize,
        element: WellKnown,
    ) -> StepResult {
        #[cfg(test)]
        let collect_between_lookups = self.shared.collect_between_canonical_lookups.clone();
        self.start_native_inner(
            self.state().info_handle.source.clone(),
            &GenericLookup::default(),
            None,
            None,
            NativeEntry::Operation {
                count,
                output: NativeOutput::Object,
                body: Box::new(move |mut fx| {
                    Box::pin(async move {
                        fx.access(ConsumeCanonicalOperands).await?;
                        let mut values = Vec::with_capacity(keys.len());
                        for key in keys {
                            values.push(fx.0.await_canonical(key).await?);
                            #[cfg(test)]
                            if values.len() == 1
                                && values.capacity() > 1
                                && collect_between_lookups
                                    .swap(false, std::sync::atomic::Ordering::Relaxed)
                            {
                                fx.0.collect(0).await?;
                            }
                        }
                        let value = fx
                            .access(CompleteCanonicalArray { values, element })
                            .await??;
                        fx.0.vm().await?.push_value(NativeValue::Value(value))
                    })
                }),
            },
            NativeDispatchMode::Call,
        )
    }

    #[cfg(feature = "multithreading")]
    pub(crate) fn push_canonical_key(
        &mut self,
        key: dotnet_vm_ops::effects::CanonicalKey,
        count: usize,
    ) -> StepResult {
        self.start_native_inner(
            self.state().info_handle.source.clone(),
            &GenericLookup::default(),
            None,
            None,
            NativeEntry::Operation {
                count,
                output: NativeOutput::Object,
                body: Box::new(move |mut fx| {
                    Box::pin(async move {
                        fx.access(ConsumeCanonicalOperands).await?;
                        let value = fx.0.await_canonical(key).await?;
                        fx.0.vm().await?.push_value(NativeValue::Value(value))
                    })
                }),
            },
            NativeDispatchMode::Call,
        )
    }

    pub(crate) fn selected_sync_backend(
        &self,
        method: MethodDescription,
        generics: &GenericLookup,
        intrinsic: crate::intrinsics::MethodIntrinsicId,
        argument_count: usize,
        has_return: bool,
        stack_base: crate::StackSlotIndex,
    ) -> SelectedSyncBackend {
        let frame = self.frame_stack.current_frame();
        let destination = self
            .call_state
            .dispatch_destination
            .or(self.call_state.replacement_destination)
            .or_else(|| {
                self.call_state
                    .installing_native_destination
                    .or(self.call_state.installing_native_child_destination)
                    .map(dotnet_vm_data::FrameReturnDestination::Native)
            });
        SelectedSyncBackend {
            intrinsic,
            method: crate::CollectableMethodDescription(method),
            generics: generics.clone(),
            destination,
            argument_count,
            has_return,
            caller: dotnet_vm_data::FrameAddress {
                segment: frame.segment,
                frame: frame.identity,
            },
            caller_depth: self.frame_stack.len(),
            instruction: frame.state.ip,
            stack_base,
        }
    }

    pub(crate) fn park_selected_sync_invocation(
        &mut self,
        backend: SelectedSyncBackend,
        arguments: Vec<StackValue<'gc>>,
    ) -> StepResult {
        if self.call_state.pending_sync_invocation.is_some()
            || arguments.len() != backend.argument_count
            || self.frame_stack.len() != backend.caller_depth
            || self.frame_stack.segment_id() != backend.caller.segment
            || self.frame_stack.is_empty()
            || self.frame_stack.current_frame().identity != backend.caller.frame
            || self.state().ip != backend.instruction
            || self.top_of_stack() < backend.stack_base
        {
            return StepResult::internal_error("selected synchronous invocation contract changed");
        }
        self.call_state.pending_sync_invocation =
            Some(PendingSyncInvocation { backend, arguments });
        self.evaluation_stack.truncate(
            self.call_state
                .pending_sync_invocation
                .as_ref()
                .expect("selected synchronous invocation installed")
                .backend
                .stack_base,
        );
        let frame = self.frame_stack.current_frame_mut();
        let Some(height) = self
            .call_state
            .pending_sync_invocation
            .as_ref()
            .expect("selected synchronous invocation installed")
            .backend
            .stack_base
            .checked_sub(frame.base.stack.as_usize())
        else {
            self.call_state.pending_sync_invocation = None;
            return StepResult::internal_error("selected synchronous stack base escaped caller");
        };
        frame.stack_height = height;
        StepResult::Yield
    }

    pub(crate) fn take_selected_sync_candidate(&mut self) -> Option<SelectedSyncBackend> {
        self.call_state.selected_sync_candidate.take()
    }

    /// Called at the instruction boundary by both driver hosts. A selected synchronous
    /// backend owns its operand window before returning control to the scheduler.
    pub(crate) fn park_yielded_sync_invocation(&mut self) -> StepResult {
        let Some(backend) = self.take_selected_sync_candidate() else {
            return StepResult::Yield;
        };
        if self.top_of_stack().as_usize() != backend.stack_base.as_usize() + backend.argument_count
        {
            return StepResult::internal_error(
                "yielded synchronous dispatch lost its operand window",
            );
        }
        let arguments = self.pop_multiple(backend.argument_count);
        self.park_selected_sync_invocation(backend, arguments)
    }

    pub(crate) fn resume_pending_sync_invocation(&mut self) -> StepResult {
        let Some(invocation) = self.call_state.pending_sync_invocation.take() else {
            return StepResult::internal_error("missing selected synchronous invocation");
        };
        let backend = invocation.backend.clone();
        if self.frame_stack.len() != backend.caller_depth
            || self.frame_stack.segment_id() != backend.caller.segment
            || self.frame_stack.is_empty()
            || self.frame_stack.current_frame().identity != backend.caller.frame
            || self.state().ip != backend.instruction
            || self.top_of_stack() != backend.stack_base
            || self.frame_stack.current_frame().base.stack
                + self.frame_stack.current_frame().stack_height
                != backend.stack_base
        {
            return StepResult::internal_error("selected synchronous caller changed");
        }
        for value in invocation.arguments.iter().cloned() {
            self.push(value);
        }
        let method = backend.method.0.clone();
        self.set_current_intrinsic(Some(method.clone()));
        let result = crate::intrinsics::dispatch_selected_sync_intrinsic(
            backend.intrinsic,
            self,
            method,
            &backend.generics,
        );
        self.set_current_intrinsic(None);
        match result {
            StepResult::Continue => {
                let expected = backend.stack_base.as_usize() + usize::from(backend.has_return);
                if self.top_of_stack().as_usize() != expected {
                    return StepResult::internal_error(
                        "synchronous invocation result shape mismatch",
                    );
                }
                match backend.destination {
                    Some(dotnet_vm_data::FrameReturnDestination::Caller {
                        address,
                        instruction,
                        stack_height,
                        stack_base,
                    }) => {
                        let caller = self.frame_stack.current_frame();
                        if address != backend.caller
                            || instruction != backend.instruction
                            || caller.stack_height.as_usize()
                                != stack_height.as_usize() + usize::from(backend.has_return)
                            || stack_base != backend.stack_base
                            || caller.base.stack + stack_height != backend.stack_base
                        {
                            return StepResult::internal_error(
                                "synchronous invocation return destination changed",
                            );
                        }
                        StepResult::Jump(instruction + 1)
                    }
                    Some(dotnet_vm_data::FrameReturnDestination::Native(destination)) => {
                        let Some((has_return, base)) = self.native_return_contract(destination)
                        else {
                            return StepResult::internal_error(
                                "synchronous invocation native destination changed",
                            );
                        };
                        if has_return != backend.has_return || base != backend.stack_base {
                            return StepResult::internal_error(
                                "synchronous invocation native result contract changed",
                            );
                        }
                        let value = backend.has_return.then(|| self.pop());
                        match self.deliver_native_return(destination, value) {
                            Ok(()) => StepResult::NativeSuspended(destination.id),
                            Err(error) => StepResult::Error(error),
                        }
                    }
                    Some(dotnet_vm_data::FrameReturnDestination::SegmentRoot(segment)) => {
                        if segment != self.frame_stack.segment_id() {
                            return StepResult::internal_error(
                                "synchronous invocation segment destination changed",
                            );
                        }
                        StepResult::Return
                    }
                    None => StepResult::Continue,
                }
            }
            StepResult::Yield => {
                if self.top_of_stack().as_usize()
                    != backend.stack_base.as_usize() + backend.argument_count
                {
                    return StepResult::internal_error(
                        "yielded synchronous invocation changed its operand window",
                    );
                }
                self.evaluation_stack.truncate(backend.stack_base);
                let frame = self.frame_stack.current_frame_mut();
                let Some(height) = backend.stack_base.checked_sub(frame.base.stack.as_usize())
                else {
                    return StepResult::internal_error(
                        "yielded synchronous invocation escaped its caller frame",
                    );
                };
                frame.stack_height = height;
                self.call_state.pending_sync_invocation = Some(invocation);
                StepResult::Yield
            }
            other => other,
        }
    }

    pub(crate) fn start_native_inner(
        &mut self,
        method: MethodDescription,
        generics: &GenericLookup,
        selector: Option<NativeSelector<'gc, Self>>,
        fallback: Option<NativeSyncHandler<Self>>,
        entry: NativeEntry<'gc>,
        mode: NativeDispatchMode,
    ) -> StepResult {
        let signature = method.signature();
        let synchronized_entry = matches!(&entry, NativeEntry::SynchronizedEntry { .. });
        let count = match &entry {
            NativeEntry::Operation { count, .. } | NativeEntry::SynchronizedEntry { count, .. } => {
                *count
            }
            NativeEntry::Initializer(..) => 0,
            NativeEntry::Intrinsic(_) => {
                signature.parameters.len()
                    + usize::from(
                        signature.instance
                            && !matches!(
                                mode,
                                NativeDispatchMode::Constructor(
                                    dotnet_vm_ops::effects::NativeConstructorKind::String
                                        | dotnet_vm_ops::effects::NativeConstructorKind::Object
                                )
                            ),
                    )
            }
        };
        if self.frame_stack.is_empty()
            || self.frame_stack.current_frame().stack_height.as_usize() < count
        {
            return StepResult::internal_error("native call operand underflow");
        }
        let invocation = match selector {
            Some(selector) => match selector(
                self,
                NativeOperandView::checked_window(self, count),
                &method,
                generics,
            ) {
                NativeSelection::Async(invocation) => invocation,
                NativeSelection::Fallback => {
                    let Some(handler) = fallback else {
                        return StepResult::internal_error(
                            "native selector requested a fallback but none is registered",
                        );
                    };
                    let Some(result_base) = self.top_of_stack().as_usize().checked_sub(count)
                    else {
                        return StepResult::internal_error("synchronous native operand underflow");
                    };
                    let result = handler(self, method.clone(), generics);
                    let has_result = matches!(
                        mode,
                        NativeDispatchMode::Constructor(
                            dotnet_vm_ops::effects::NativeConstructorKind::String
                                | dotnet_vm_ops::effects::NativeConstructorKind::Object
                        )
                    ) || signature.return_type.1.is_some();
                    if matches!(result, StepResult::Continue)
                        && self.top_of_stack().as_usize() != result_base + usize::from(has_result)
                    {
                        return StepResult::internal_error(
                            "synchronous native result shape mismatch",
                        );
                    }
                    if matches!(result, StepResult::Yield) {
                        if self.top_of_stack().as_usize() != result_base + count {
                            return StepResult::internal_error(
                                "yielded synchronous native changed its operand window",
                            );
                        }
                        let intrinsic = crate::intrinsics::classify_intrinsic(
                            &method,
                            self.loader(),
                            Some(&self.shared.caches.intrinsic_registry),
                        )
                        .map(|metadata| metadata.handler);
                        if let Some(intrinsic) = intrinsic {
                            let backend = self.selected_sync_backend(
                                method,
                                generics,
                                intrinsic,
                                count,
                                has_result,
                                crate::StackSlotIndex::new(result_base),
                            );
                            if self.call_state.selected_sync_candidate.is_some() {
                                return StepResult::internal_error(
                                    "another synchronous selection is already pending",
                                );
                            }
                            self.call_state.selected_sync_candidate = Some(backend);
                        }
                    }
                    return result;
                }
                NativeSelection::Reject(error) => return StepResult::Error(error),
                NativeSelection::InvalidProgram => {
                    return self.throw_by_name_with_message(
                        "System.InvalidProgramException",
                        "Common Language Runtime detected an invalid program.",
                    );
                }
            },
            None => NativeInvocation {
                start: 0,
                length: 0,
                parameter_count: signature.parameters.len(),
            },
        };
        let output = if mode
            == NativeDispatchMode::Constructor(
                dotnet_vm_ops::effects::NativeConstructorKind::String,
            ) {
            NativeOutput::String
        } else if mode
            == NativeDispatchMode::Constructor(
                dotnet_vm_ops::effects::NativeConstructorKind::Object,
            )
        {
            NativeOutput::Object
        } else if let NativeEntry::Operation { output, .. } = &entry {
            *output
        } else if matches!(
            &entry,
            NativeEntry::SynchronizedEntry { .. } | NativeEntry::Initializer(..)
        ) {
            NativeOutput::Void
        } else {
            let shape = multicast_output(self, &method, generics);
            // Delegate transport accepts null; ordinary string intrinsics retain their stricter check.
            if matches!(shape, NativeOutput::Object)
                && matches!(
                    &signature.return_type.1,
                    Some(ParameterType::Value(MethodType::Base(base))) if matches!(base.as_ref(), BaseType::String)
                )
                && !dotnet_intrinsics_delegates::helpers::is_delegate_type(
                    self,
                    method.parent.clone(),
                )
            {
                NativeOutput::String
            } else {
                shape
            }
        };
        if matches!(output, NativeOutput::Unsupported) {
            return StepResult::internal_error("unsupported native return shape");
        }
        // Raw addresses can occur as byref operands in unsafe IL. Resolve their declared
        // target types before committing operands, then canonicalize them for native calls.
        // `count` includes an instance receiver below the parameters; parameter `index` is at
        // depth `parameters - index - 1` and at operand `index + receiver`.
        let mut raw_byrefs = Vec::new();
        for (index, parameter) in signature.parameters.iter().enumerate() {
            if matches!(entry, NativeEntry::Intrinsic(_))
                && let ParameterType::Ref(ty) = &parameter.1
                && matches!(
                    self.peek_stack_at(signature.parameters.len() - index - 1),
                    StackValue::NativeInt(_) | StackValue::UnmanagedPtr(_)
                )
            {
                let concrete = dotnet_vm_ops::vm_try!(generics.make_concrete(
                    method.resolution(),
                    ty.clone(),
                    self.loader().as_ref()
                ));
                let ty = dotnet_vm_ops::vm_try!(self.loader().find_concrete_type(concrete));
                raw_byrefs.push((index + count - signature.parameters.len(), ty));
            }
        }
        // Selection and all metadata checks are precommit. Only a body that is actually
        // installed consumes the destination offer; a synchronous fallback still owns it.
        let parent_destination = if matches!(&entry, NativeEntry::Initializer(..)) {
            None
        } else {
            self.call_state.installing_native_child_destination.take()
        };
        if parent_destination
            .is_some_and(|destination| destination.segment != self.frame_stack.segment_id())
        {
            return StepResult::internal_error(
                "native child destination belongs to another segment",
            );
        }
        let control = NativeControl::new();
        let fx = match control.effects(invocation) {
            Ok(fx) => fx,
            Err(error) => return StepResult::Error(error),
        };
        let Some(next_id) = self.call_state.last_native_id.checked_add(1) else {
            return StepResult::internal_error("native activation identity exhausted");
        };
        let roots = DynamicRootSet::new(self.gc.mutation());
        #[cfg(test)]
        INVOCATION_ALLOCATIONS.with(|counts| {
            let (futures, root_sets) = counts.get();
            counts.set((futures, root_sets + 1));
        });
        let mut operands = self.pop_multiple(count);
        for (index, ty) in raw_byrefs {
            let address = match operands[index] {
                StackValue::NativeInt(value) => {
                    std::ptr::NonNull::new(std::ptr::with_exposed_provenance_mut(value as usize))
                }
                StackValue::UnmanagedPtr(pointer) => Some(pointer.0),
                _ => unreachable!(),
            };
            operands[index] = StackValue::ManagedPtr(
                dotnet_value::pointer::ManagedPtr::new(address, ty, None, false, None).into(),
            );
        }
        if matches!(
            &entry,
            NativeEntry::Intrinsic(_)
                | NativeEntry::Operation { .. }
                | NativeEntry::SynchronizedEntry { .. }
        ) {
            for value in &mut operands {
                if let StackValue::ManagedPtr(pointer) = value
                    && matches!(
                        pointer.origin(),
                        dotnet_value::pointer::PointerOrigin::Static(_)
                    )
                {
                    // INVARIANT: F6.NativePointerDescriptor — an access grant can wait for a
                    // GC stop before the body roots its operands. Keep static metadata and
                    // offset, not the observed address, in the activation during that wait.
                    *pointer = dotnet_value::pointer::ManagedPtr::from_info_full(
                        dotnet_value::pointer::ManagedPtrInfo {
                            address: None,
                            origin: pointer.origin().clone(),
                            offset: pointer.pointer_offset(),
                        },
                        pointer.inner_type(),
                        pointer.is_pinned(),
                    )
                    .into();
                }
            }
        }
        let (future, resume_invocation, resume_native_parent) = match entry {
            NativeEntry::Initializer(description, generics, invocation, native_parent) => {
                let future: NativeFuture = Box::pin(async move {
                    let mut fx = fx;
                    fx.ensure_initialized(description, generics).await
                });
                (future, invocation, native_parent)
            }
            NativeEntry::Operation { body, .. } => (body(OperationEffects(fx)), None, None),
            NativeEntry::SynchronizedEntry { body, .. } => (body(OperationEffects(fx)), None, None),
            NativeEntry::Intrinsic(entry) => (entry(fx), None, None),
        };
        #[cfg(test)]
        INVOCATION_ALLOCATIONS.with(|counts| {
            let (futures, root_sets) = counts.get();
            counts.set((futures + 1, root_sets));
        });
        self.call_state.last_native_id = next_id;
        let caller_frame = dotnet_vm_data::FrameAddress {
            segment: self.frame_stack.segment_id(),
            frame: self.frame_stack.current_frame().identity,
        };
        self.call_state.native.push(NativeActivation {
            ambient_exception: None,
            owner: NativeFutureOwner {
                control,
                future: Some(future),
            },
            pending: None,
            wait: None,
            roots,
            resume_invocation,
            resume_native_parent,
            id: dotnet_vm_data::NativeId(
                std::num::NonZeroU64::new(next_id).expect("native identity is nonzero"),
            ),
            last_polled_turn: None,
            parent_destination,
            caller_frame,
            method: crate::CollectableMethodDescription(method.clone()),
            generics: generics.clone(),
            operands,
            outputs: Vec::new(),
            caller_depth: self.frame_stack.len(),
            caller_ip: self.state().ip,
            stack_height: self.top_of_stack(),
            output,
            constructor_result: self.call_state.installing_constructor.take(),
            synchronized_entry,
        });
        let child_id = dotnet_vm_data::NativeId(
            std::num::NonZeroU64::new(next_id).expect("native identity is nonzero"),
        );
        if matches!(mode, NativeDispatchMode::Constructor(_)) {
            return StepResult::Yield;
        }
        if self.call_state.driver_budget.is_some() || self.call_state.native_driver_active {
            return StepResult::NativeSuspended(child_id);
        }
        #[cfg(test)]
        {
            // Direct effect tests retain their single-step adapter; Executor always enters
            // through the shared driver with an active transition budget.
            match self.advance_native_effect() {
                StepResult::Continue
                    if self
                        .call_state
                        .native
                        .last()
                        .is_some_and(|work| work.id == child_id) =>
                {
                    StepResult::NativeSuspended(child_id)
                }
                other => other,
            }
        }
        #[cfg(not(test))]
        StepResult::NativeSuspended(child_id)
    }
}

impl<'gc> VesContext<'_, 'gc> {
    fn cleanup_native_activation(&mut self, work: NativeActivation<'gc>) {
        if work.synchronized_entry {
            self.cancel_synchronized_entry(work.caller_frame);
        }
        work.cleanup();
    }

    fn fail_native_synchronized_entry(&mut self, work: &NativeActivation<'gc>) {
        if work.synchronized_entry {
            self.fail_synchronized_entry(work.caller_frame);
        }
    }

    pub(crate) fn take_native_frame_destination(
        &mut self,
    ) -> Option<dotnet_vm_data::NativeReturnDestination> {
        let destination = self.call_state.installing_native_destination?;
        if destination.segment != self.frame_stack.segment_id() {
            return None;
        }
        self.call_state.installing_native_destination = None;
        Some(destination)
    }

    fn native_caller_is_current(&self, work: &NativeActivation<'gc>) -> bool {
        self.frame_stack.len() == work.caller_depth
            && self.frame_stack.frames.last().is_some_and(|caller| {
                caller.segment == work.caller_frame.segment
                    && caller.identity == work.caller_frame.frame
                    && caller.state.ip == work.caller_ip
            })
    }

    pub(crate) fn native_return_contract(
        &self,
        destination: dotnet_vm_data::NativeReturnDestination,
    ) -> Option<(bool, crate::StackSlotIndex)> {
        let work = self.call_state.native.last()?;
        let pending = work.pending.as_ref()?;
        let (method, _) = pending.target()?;
        let argument_count = pending.argument_count()?;
        if destination != pending.destination
            || destination.segment != self.frame_stack.segment_id()
            || work.id != destination.id
            || pending.generation != destination.generation
        {
            return None;
        }
        let string_constructor = method.method().name == ".ctor"
            && method.parent.type_name() == "System.String"
            && argument_count == method.signature().parameters.len();
        Some((
            string_constructor || method.signature().return_type.1.is_some(),
            work.stack_height,
        ))
    }

    pub(crate) fn try_start_multicast(
        &mut self,
        method: MethodDescription,
        generics: &GenericLookup,
    ) -> Option<StepResult> {
        let signature = method.signature();
        let count = signature.parameters.len();
        if method.method().name != "Invoke"
            || !signature.instance
            || self.frame_stack.is_empty()
            || self.frame_stack.current_frame().stack_height.as_usize() < count + 1
            || dotnet_intrinsics_delegates::helpers::cached_delegate_dispatch_kind(self, &method)
                != dotnet_intrinsics_delegates::DelegateDispatchKind::Invoke
        {
            return None;
        }
        let StackValue::ObjectRef(receiver @ ObjectRef(Some(_))) = self.peek_stack_at(count) else {
            return None;
        };
        let targets =
            dotnet_intrinsics_delegates::helpers::get_multicast_targets_ref(self, receiver)?;
        let multicast = targets.as_vector(|vector| {
            vector.layout.length > 1
                || (vector.layout.length == 1
                    && vector.object_ref_elements(self.gc.mutation()).next() != Some(receiver))
        });
        if !multicast {
            return None;
        }
        for (index, parameter) in signature.parameters.iter().enumerate() {
            if matches!(parameter.1, ParameterType::Ref(_))
                && matches!(self.peek_stack_at(count - index - 1), StackValue::ManagedPtr(pointer)
                    if matches!(pointer.origin(), dotnet_value::pointer::PointerOrigin::Transient(_)))
            {
                return Some(self.throw_by_name_with_message(
                    "System.InvalidProgramException",
                    "Common Language Runtime detected an invalid program.",
                ));
            }
        }
        if matches!(
            multicast_output(self, &method, generics),
            NativeOutput::Unsupported
        ) {
            return Some(self.throw_by_name_with_message(
                "System.InvalidProgramException",
                "Common Language Runtime detected an invalid program.",
            ));
        }
        for (index, parameter) in signature.parameters.iter().enumerate() {
            let value = self.peek_stack_at(count - index - 1);
            let supported = match &parameter.1 {
                ParameterType::Value(ty) => multicast_argument_supported(
                    multicast_value_shape(self, &method, generics, ty),
                    &value,
                ),
                ParameterType::Ref(ty) => match value {
                    value @ (StackValue::ManagedPtr(_)
                    | StackValue::NativeInt(_)
                    | StackValue::UnmanagedPtr(_))
                        if generics
                            .make_concrete(method.resolution(), ty.clone(), self.loader().as_ref())
                            .ok()
                            .and_then(|concrete| {
                                self.current_context()
                                    .resolver()
                                    .type_layout_cached_with_lookup(
                                        concrete,
                                        method.resolution(),
                                        generics,
                                    )
                                    .ok()
                            })
                            .is_some() =>
                    {
                        match value {
                            StackValue::NativeInt(_) | StackValue::UnmanagedPtr(_) => true,
                            StackValue::ManagedPtr(pointer) => {
                                native_pointer_origin_supported(pointer.origin())
                            }
                            _ => unreachable!(),
                        }
                    }
                    _ => false,
                },
                ParameterType::TypedReference => {
                    matches!(value, StackValue::TypedRef(slot) if native_pointer_origin_supported(slot.value().origin()))
                }
            };
            if !supported {
                return Some(self.throw_by_name_with_message(
                    "System.InvalidProgramException",
                    "Common Language Runtime detected an invalid program.",
                ));
            }
        }
        tracing::debug!(multicast_path = "async", "multicast selection");
        Some(self.start_native(
            method,
            NativeDispatchMode::Call,
            generics,
            None,
            None,
            multicast_entry,
        ))
    }

    fn cleanup_native_execution(&mut self) {
        let owner = self.thread_id();
        self.call_state
            .cleanup_native(self.frame_stack, self.evaluation_stack, self.shared, owner);
    }

    pub(crate) fn advance_native_effect(&mut self) -> StepResult {
        if self.call_state.driver_budget.is_some() {
            return self.advance_native_effect_once();
        }
        if !self.call_state.begin_driver_turn() {
            return StepResult::internal_error("engine turn identity exhausted");
        }
        // Direct effect tests keep the standalone access-grant facade; production execution
        // has an active budget and takes only one transition per shared driver iteration.
        #[cfg(test)]
        for _ in 0..dotnet_vm_ops::effects::VM_ACCESS_QUANTUM {
            let result = self.advance_native_effect_once();
            if result != StepResult::Continue {
                if matches!(result, StepResult::Error(_)) {
                    self.cleanup_native_execution();
                }
                return result;
            }
        }
        #[cfg(test)]
        return StepResult::Yield;

        #[cfg(not(test))]
        {
            let result = self.advance_native_effect_once();
            if matches!(result, StepResult::Error(_)) {
                self.cleanup_native_execution();
            }
            result
        }
    }

    pub(crate) fn dispatch_pending_invocation(&mut self) -> StepResult {
        let Some(mut invocation) = self.call_state.pending_invocation.take() else {
            return StepResult::internal_error("missing queued invocation");
        };
        let caller_matches = self.frame_stack.segment_id() == invocation.caller.segment
            && self.frame_stack.len() == invocation.caller_depth
            && !self.frame_stack.is_empty()
            && self.frame_stack.current_frame().segment == invocation.caller.segment
            && self.frame_stack.current_frame().identity == invocation.caller.frame
            && self.frame_stack.current_frame().state.ip == invocation.instruction
            && self.top_of_stack() == invocation.stack_height
            && self.frame_stack.current_frame().base.stack
                + self.frame_stack.current_frame().stack_height
                == invocation.stack_height;
        if !caller_matches {
            return StepResult::internal_error("queued invocation caller changed");
        }
        let destination_matches = match invocation.destination {
            dotnet_vm_data::FrameReturnDestination::Caller {
                address,
                instruction,
                stack_height,
                stack_base,
            } => {
                address == invocation.caller
                    && instruction == invocation.instruction
                    && self.frame_stack.current_frame().stack_height == stack_height
                    && stack_base == invocation.stack_height
            }
            dotnet_vm_data::FrameReturnDestination::Native(destination) => {
                destination.segment == invocation.caller.segment
                    && self.call_state.native.last().is_some_and(|parent| {
                        parent.id == destination.id
                            && parent
                                .pending
                                .as_ref()
                                .is_some_and(|pending| pending.destination == destination)
                    })
            }
            dotnet_vm_data::FrameReturnDestination::SegmentRoot(segment) => {
                segment == invocation.caller.segment
            }
        };
        if !destination_matches {
            return StepResult::internal_error("queued invocation return destination changed");
        }
        let method = invocation.method.0.clone();
        let string_constructor =
            method.method().name == ".ctor" && method.parent.type_name() == "System.String";
        let argument_count = method.signature().parameters.len()
            + usize::from(method.signature().instance && !string_constructor);
        if invocation.arguments.len() != argument_count {
            return StepResult::internal_error("queued invocation operand count changed");
        }
        let initialization = match self.method_initialization_target(&method, &invocation.generics)
        {
            Ok(target) => target,
            Err(error) => return StepResult::Error(error),
        };
        if let Some(description) = initialization {
            let generics = invocation.generics.clone();
            return self.initialize_type_then(description, &generics, Some(invocation), None);
        }

        if self.native_collection_pressure() {
            self.call_state.pending_invocation = Some(invocation);
            return StepResult::Yield;
        }
        for value in invocation.arguments.iter().cloned() {
            self.push(value);
        }
        let previous_dispatch = self
            .call_state
            .dispatch_destination
            .replace(invocation.destination);
        let previous_replacement = self.call_state.replacement_destination;
        let previous_native = self.call_state.installing_native_destination;
        let previous_child = self.call_state.installing_native_child_destination;
        let native_destination = match invocation.destination {
            dotnet_vm_data::FrameReturnDestination::Native(destination) => Some(destination),
            _ => None,
        };
        if native_destination.is_some() {
            self.call_state.installing_native_destination = native_destination;
            self.call_state.installing_native_child_destination = native_destination;
            self.call_state.replacement_destination = None;
        } else {
            self.call_state.installing_native_destination = None;
            self.call_state.installing_native_child_destination = None;
            self.call_state.replacement_destination = Some(invocation.destination);
        }
        let native_depth = self.call_state.native.len();
        let result = self.dispatch_resolved_method(method.clone(), invocation.generics.clone());
        self.call_state.dispatch_destination = previous_dispatch;
        self.call_state.replacement_destination = previous_replacement;
        self.call_state.installing_native_destination = previous_native;
        self.call_state.installing_native_child_destination = previous_child;

        match result {
            StepResult::InvocationQueued => StepResult::InvocationQueued,
            StepResult::FramePushed if self.frame_stack.len() == invocation.caller_depth + 1 => {
                StepResult::FramePushed
            }
            StepResult::FramePushed => {
                StepResult::internal_error("redirected target did not install one child frame")
            }
            StepResult::NativeSuspended(id)
                if self
                    .call_state
                    .native
                    .iter()
                    .any(|work| work.id == id && work.caller_frame == invocation.caller) =>
            {
                StepResult::NativeSuspended(id)
            }
            StepResult::NativeSuspended(_) => {
                StepResult::internal_error("redirected native activation lost its caller")
            }
            StepResult::Continue => {
                let is_string_constructor = method.method().name == ".ctor"
                    && method.parent.type_name() == "System.String"
                    && argument_count == method.signature().parameters.len();
                let has_return =
                    is_string_constructor || method.signature().return_type.1.is_some();
                if self.top_of_stack() != invocation.stack_height + usize::from(has_return) {
                    return StepResult::internal_error("redirected call result shape mismatch");
                }
                match invocation.destination {
                    dotnet_vm_data::FrameReturnDestination::Native(destination) => {
                        let value = has_return.then(|| self.pop());
                        match self.deliver_native_return(destination, value) {
                            Ok(()) => StepResult::NativeSuspended(destination.id),
                            Err(error) => StepResult::Error(error),
                        }
                    }
                    dotnet_vm_data::FrameReturnDestination::Caller { instruction, .. } => {
                        StepResult::Jump(instruction + 1)
                    }
                    dotnet_vm_data::FrameReturnDestination::SegmentRoot(_) => StepResult::Return,
                }
            }
            StepResult::Yield
                if self.frame_stack.len() == invocation.caller_depth
                    && self.call_state.native.len() == native_depth =>
            {
                if let Some(backend) = self.take_selected_sync_candidate() {
                    if backend.destination != Some(invocation.destination)
                        || backend.caller != invocation.caller
                        || backend.instruction != invocation.instruction
                        || backend.stack_base != invocation.stack_height
                        || backend.argument_count != invocation.arguments.len()
                    {
                        return StepResult::internal_error(
                            "selected redirect continuation changed destination",
                        );
                    }
                    return self.park_selected_sync_invocation(
                        backend,
                        std::mem::take(&mut invocation.arguments),
                    );
                }
                if self.top_of_stack() < invocation.stack_height {
                    return StepResult::internal_error("yielded redirect escaped its caller stack");
                }
                self.evaluation_stack.truncate(invocation.stack_height);
                let frame = self.frame_stack.current_frame_mut();
                let Some(height) = invocation
                    .stack_height
                    .checked_sub(frame.base.stack.as_usize())
                else {
                    return StepResult::internal_error(
                        "yielded redirect stack contract escaped its caller frame",
                    );
                };
                frame.stack_height = height;
                self.call_state.pending_invocation = Some(invocation);
                StepResult::Yield
            }
            other => other,
        }
    }

    fn advance_monitor(
        &mut self,
        mut work: NativeActivation<'gc>,
        mut wait: PendingMonitor,
    ) -> StepResult {
        if self.native_collection_pressure() {
            work.wait = Some(PendingWait::Monitor(wait));
            self.call_state.native.push(work);
            return StepResult::Yield;
        }
        let thread_id = self.thread_id();
        let mut result = wait.block.try_enter(thread_id).then_some(true);
        if result.is_none()
            && wait
                .deadline
                .is_some_and(|d| std::time::Instant::now() >= d)
        {
            result = Some(false);
        }
        if result.is_none() {
            #[cfg(test)]
            wait_test_hook(WaitTestPoint::Probed);
            // Capture the release epoch before rechecking; a concurrent release either
            // makes the probe succeed or changes the epoch observed by the sleeper.
            wait.epoch = Some(wait.block.release_epoch());
            #[cfg(test)]
            wait_test_hook(WaitTestPoint::Registered);
            result = wait.block.try_enter(thread_id).then_some(true);
            if result.is_none()
                && wait
                    .deadline
                    .is_some_and(|d| std::time::Instant::now() >= d)
            {
                result = Some(false);
            }
        }
        if let Some(acquired) = result {
            if acquired
                && work.synchronized_entry
                && let Err(error) = self.publish_synchronized_entry(work.caller_frame)
            {
                let released = wait.block.exit(thread_id);
                debug_assert!(released, "unpublished synchronized entry lost its monitor");
                self.cleanup_native_activation(work);
                return StepResult::Error(error);
            }
            if let Err(error) = work.owner.control.reply_monitor(wait.generation, acquired) {
                self.cleanup_native_activation(work);
                return StepResult::Error(error);
            }
            self.call_state.native.push(work);
            StepResult::Continue
        } else {
            #[cfg(not(feature = "multithreading"))]
            if wait.deadline.is_none() {
                self.cleanup_native_activation(work);
                return StepResult::internal_error(
                    "monitor entry would deadlock in single-threaded mode",
                );
            }
            work.wait = Some(PendingWait::Monitor(wait));
            self.call_state.native.push(work);
            if !self.native_collection_pressure() {
                self.publish_native_park();
            }
            StepResult::Yield
        }
    }

    fn advance_monitor_wait(
        &mut self,
        mut work: NativeActivation<'gc>,
        mut pending: PendingMonitorWait,
    ) -> StepResult {
        let stopped = self.native_collection_pressure();
        if !stopped {
            if let Some(pulsed) = pending.wait.poll(self.thread_id()) {
                if let Err(error) = work.owner.control.reply_monitor(pending.generation, pulsed) {
                    return StepResult::Error(error);
                }
                self.call_state.native.push(work);
                return StepResult::Continue;
            }
            #[cfg(test)]
            wait_test_hook(WaitTestPoint::Probed);
            pending.epoch = pending.wait.block.release_epoch();
            #[cfg(test)]
            wait_test_hook(WaitTestPoint::Registered);
            if let Some(pulsed) = pending.wait.poll(self.thread_id()) {
                if let Err(error) = work.owner.control.reply_monitor(pending.generation, pulsed) {
                    return StepResult::Error(error);
                }
                self.call_state.native.push(work);
                return StepResult::Continue;
            }
        }
        work.wait = Some(PendingWait::MonitorWait(pending));
        self.call_state.native.push(work);
        if !stopped && !self.native_collection_pressure() {
            self.publish_native_park();
        }
        StepResult::Yield
    }

    // INVARIANT: F6.EventWaitRegistration — notifications only trigger another locked probe; the owned registration is retired on completion or cancellation.
    fn advance_event_wait(
        &mut self,
        mut work: NativeActivation<'gc>,
        mut pending: PendingEvent,
    ) -> StepResult {
        let stopped = self.native_collection_pressure();
        if !stopped {
            let mut result = pending.wait.poll();
            if result.is_none() {
                #[cfg(test)]
                wait_test_hook(WaitTestPoint::Probed);
                pending.epoch = pending.wait.event.epoch();
                #[cfg(test)]
                wait_test_hook(WaitTestPoint::Registered);
                result = pending.wait.poll();
            }
            if let Some(signaled) = result {
                if let Err(error) = work.owner.control.reply_event(pending.generation, signaled) {
                    return StepResult::Error(error);
                }
                self.call_state.native.push(work);
                return StepResult::Continue;
            }
            #[cfg(not(feature = "multithreading"))]
            if pending.wait.deadline.is_none() {
                return StepResult::internal_error(
                    "event wait would deadlock in single-threaded mode",
                );
            }
        }
        work.wait = Some(PendingWait::Event(pending));
        self.call_state.native.push(work);
        if !stopped && !self.native_collection_pressure() {
            self.publish_native_park();
        }
        StepResult::Yield
    }

    fn advance_finalizers(
        &mut self,
        mut work: NativeActivation<'gc>,
        generation: u64,
        target: u64,
    ) -> StepResult {
        let ready = || {
            #[cfg(feature = "multithreading")]
            if self
                .shared
                .finalizer_started
                .load(std::sync::atomic::Ordering::Acquire)
            {
                return self.shared.finalizers.completed(target);
            }
            !self.native_collection_pressure()
                && !self.shared.has_pending_finalizers()
                && !self.local.heap.processing_finalizer.get()
                && self.local.heap.pending_finalization.borrow().is_empty()
        };
        if !ready() {
            work.wait = Some(PendingWait::Finalizers(generation, target));
            #[cfg(all(test, feature = "multithreading"))]
            wait_test_hook(WaitTestPoint::FinalizersRegistered);
            // Recheck after registration without moving a branded queue outside the mutation.
            if !ready() {
                self.call_state.native.push(work);
                if !self.native_collection_pressure() {
                    self.publish_native_park();
                }
                return StepResult::Yield;
            }
            drop(work.wait.take());
        }
        if let Err(error) = work.owner.control.reply_finalizers(generation) {
            return StepResult::Error(error);
        }
        self.call_state.native.push(work);
        StepResult::Continue
    }

    fn advance_sleep(
        &mut self,
        mut work: NativeActivation<'gc>,
        generation: u64,
        deadline: Option<std::time::Instant>,
    ) -> StepResult {
        let stopped = self.native_collection_pressure();
        if !stopped && deadline.is_some_and(|d| std::time::Instant::now() >= d) {
            if let Err(error) = work.owner.control.reply_sleep(generation) {
                return StepResult::Error(error);
            }
            self.call_state.native.push(work);
            StepResult::Continue
        } else {
            work.wait = Some(PendingWait::Sleep(generation, deadline));
            self.call_state.native.push(work);
            if !stopped && !self.native_collection_pressure() {
                self.publish_native_park();
            }
            StepResult::Yield
        }
    }

    fn advance_initializer(
        &mut self,
        mut work: NativeActivation<'gc>,
        generation: u64,
        wait: Box<dyn dotnet_vm_ops::effects::NativeInitWait>,
    ) -> StepResult {
        let stopped = self.native_collection_pressure();
        if !stopped && !wait.ready() {
            work.wait = Some(PendingWait::Initializer(generation, wait));
            self.call_state.native.push(work);
            if !self.native_collection_pressure() {
                self.publish_native_park();
            }
            return StepResult::Yield;
        }
        // Removing the edge before resuming forces the next probe to repeat the cycle check.
        drop(wait);
        if let Err(error) = work.owner.control.reply_initializer(generation) {
            return StepResult::Error(error);
        }
        self.call_state.native.push(work);
        if stopped {
            StepResult::Yield
        } else {
            StepResult::Continue
        }
    }

    fn advance_native_effect_once(&mut self) -> StepResult {
        #[cfg(test)]
        let _depth = NativeDriverDepthGuard::enter();
        if self.call_state.native_driver_active {
            return StepResult::internal_error("native driver re-entered while dispatching work");
        }
        self.call_state.native_driver_active = true;
        let result = self.advance_native_effect_step();
        self.call_state.native_driver_active = false;
        result
    }

    fn advance_native_effect_step(&mut self) -> StepResult {
        let Some(mut work) = self.call_state.native.pop() else {
            return StepResult::internal_error("missing native activation");
        };
        if self.frame_stack.len() != work.caller_depth
            || self.frame_stack.is_empty()
            || self.frame_stack.segment_id() != work.caller_frame.segment
            || self.frame_stack.current_frame().identity != work.caller_frame.frame
            || self.state().ip != work.caller_ip
            || (work.pending.is_none() && self.top_of_stack() != work.stack_height)
        {
            // The caller mismatch can leave a child frame live. Keep its activation
            // on the stack so terminal cleanup retires that frame before the future.
            self.call_state.native.push(work);
            return StepResult::internal_error("native caller changed");
        }
        if let Some(wait) = work.wait.take() {
            return match wait {
                PendingWait::Monitor(wait) => self.advance_monitor(work, wait),
                PendingWait::MonitorWait(wait) => self.advance_monitor_wait(work, wait),
                PendingWait::Event(wait) => self.advance_event_wait(work, wait),
                PendingWait::Finalizers(generation, target) => {
                    self.advance_finalizers(work, generation, target)
                }
                PendingWait::Sleep(generation, deadline) => {
                    self.advance_sleep(work, generation, deadline)
                }
                PendingWait::Initializer(generation, wait) => {
                    self.advance_initializer(work, generation, wait)
                }
            };
        }
        if work.pending.is_some() {
            if self.native_collection_pressure() {
                self.call_state.native.push(work);
                return StepResult::Yield;
            }
            return self.dispatch_pending_native_call(work);
        }
        let mut future = work
            .owner
            .future
            .take()
            .expect("native activation must own its future");
        let gc = self.gc;
        let driver_turn = self.call_state.driver_turn;
        let new_turn = work.last_polled_turn != Some(driver_turn);
        work.last_polled_turn = Some(driver_turn);
        let poll = {
            let mut adapter = Adapter {
                context: self,
                operands: &mut work.operands,
                outputs: &mut work.outputs,
                entry_generics: &work.generics,
                entry_method: &work.method.0,
            };
            let mut region =
                NativeRegion::new_family::<AdapterFamily>(gc.mutation(), work.roots, &mut adapter);
            if new_turn {
                poll_native(&work.owner.control, future.as_mut(), &mut region)
            } else {
                poll_native_continuation(&work.owner.control, future.as_mut(), &mut region)
            }
        };
        work.owner.future = Some(future);
        match poll {
            Ok(Poll::Pending) => match work.owner.control.take_effect() {
                Some(NativeEffect::Yield) => {
                    self.call_state.native.push(work);
                    StepResult::Yield
                }
                Some(NativeEffect::Finalizers(generation)) if work.operands.is_empty() => {
                    if let Err(error) = work.owner.control.take_finalizers(generation) {
                        return StepResult::Error(error);
                    }
                    #[cfg(feature = "multithreading")]
                    let target = self.shared.finalizers.snapshot();
                    #[cfg(not(feature = "multithreading"))]
                    let target = 0;
                    self.advance_finalizers(work, generation, target)
                }
                Some(NativeEffect::Sleep(generation)) if work.operands.is_empty() => {
                    let deadline = match work.owner.control.take_sleep(generation) {
                        Ok(deadline) => deadline,
                        Err(error) => return StepResult::Error(error),
                    };
                    self.advance_sleep(work, generation, deadline)
                }
                Some(NativeEffect::Initializer(generation)) if work.operands.is_empty() => {
                    let wait = match work.owner.control.take_initializer(generation) {
                        Ok(wait) => wait,
                        Err(error) => return StepResult::Error(error),
                    };
                    self.advance_initializer(work, generation, wait)
                }
                Some(NativeEffect::Event(generation)) if work.operands.is_empty() => {
                    let (id, deadline) = match work.owner.control.take_event(generation) {
                        Ok(request) => request,
                        Err(error) => return StepResult::Error(error),
                    };
                    let Some(event) = self.shared.events.get(id) else {
                        return StepResult::internal_error("unsupported wait handle");
                    };
                    let wait = event.begin(deadline);
                    let epoch = event.epoch();
                    self.advance_event_wait(
                        work,
                        PendingEvent {
                            wait,
                            epoch,
                            generation,
                        },
                    )
                }
                Some(NativeEffect::Monitor(generation)) if work.operands.is_empty() => {
                    let (object, deadline, is_wait) =
                        match work.owner.control.take_monitor(generation) {
                            Ok(request) => request,
                            Err(error) => return StepResult::Error(error),
                        };
                    let value = {
                        let mut adapter = Adapter {
                            context: self,
                            operands: &mut work.operands,
                            outputs: &mut work.outputs,
                            entry_generics: &work.generics,
                            entry_method: &work.method.0,
                        };
                        let region = NativeRegion::new(gc.mutation(), work.roots, &mut adapter);
                        match region.fetch(&object) {
                            Ok(value) => value,
                            Err(error) => return StepResult::Error(error),
                        }
                    };
                    let StackValue::ObjectRef(object_ref @ ObjectRef(Some(_))) = value else {
                        return StepResult::internal_error("invalid monitor object");
                    };
                    let block = self.monitor_get_or_create_sync_block_for_object(object_ref, gc);
                    if work.synchronized_entry
                        && let Err(error) =
                            self.mark_synchronized_entry_pending(work.caller_frame, object_ref)
                    {
                        return StepResult::Error(error);
                    }
                    if is_wait {
                        #[cfg(not(feature = "multithreading"))]
                        if deadline.is_none() {
                            return StepResult::internal_error(
                                "Monitor.Wait would deadlock in single-threaded mode",
                            );
                        }
                        let Some(wait) =
                            crate::sync::MonitorWait::begin(block, self.thread_id(), deadline)
                        else {
                            return StepResult::internal_error(
                                "monitor ownership changed before wait",
                            );
                        };
                        let epoch = wait.block.release_epoch();
                        return self.advance_monitor_wait(
                            work,
                            PendingMonitorWait {
                                wait,
                                epoch,
                                generation,
                                _object: object,
                            },
                        );
                    }
                    self.advance_monitor(
                        work,
                        PendingMonitor {
                            block,
                            epoch: None,
                            deadline,
                            generation,
                            _object: object,
                        },
                    )
                }
                Some(NativeEffect::Call(generation)) if work.operands.is_empty() => {
                    let (call, capture) = match work.owner.control.take_call(generation) {
                        Ok(call) => call,
                        Err(error) => return StepResult::Error(error),
                    };
                    // A captured exception must resume the interrupted filter or handler.
                    work.ambient_exception = capture.then_some(*self.exception_mode);
                    let destination = dotnet_vm_data::NativeReturnDestination {
                        segment: self.frame_stack.segment_id(),
                        id: work.id,
                        generation,
                    };
                    work.pending = Some(PendingCall {
                        generation,
                        capture,
                        destination,
                        request: Some(call),
                        continuation: None,
                        initialization_complete: false,
                    });
                    if self.native_collection_pressure() {
                        self.call_state.native.push(work);
                        StepResult::Yield
                    } else {
                        self.call_state.native.push(work);
                        StepResult::Continue
                    }
                }
                _ => StepResult::internal_error("invalid native effect or unconsumed operands"),
            },
            Ok(Poll::Ready(Ok(()))) => {
                let valid = work.operands.is_empty()
                    && match work.output {
                        NativeOutput::Void => work.outputs.is_empty(),
                        NativeOutput::String => {
                            matches!(work.outputs.as_slice(), [StackValue::ObjectRef(ObjectRef(Some(obj)))] if matches!(obj.borrow().storage, HeapStorage::Str(_)))
                        }
                        NativeOutput::Int32 => {
                            matches!(work.outputs.as_slice(), [StackValue::Int32(_)])
                        }
                        NativeOutput::Int64 => {
                            matches!(work.outputs.as_slice(), [StackValue::Int64(_)])
                        }
                        NativeOutput::NativeInt => {
                            matches!(
                                work.outputs.as_slice(),
                                [StackValue::NativeInt(_) | StackValue::UnmanagedPtr(_)]
                            )
                        }
                        NativeOutput::NativeFloat => {
                            matches!(work.outputs.as_slice(), [StackValue::NativeFloat(_)])
                        }
                        NativeOutput::Object => {
                            matches!(work.outputs.as_slice(), [StackValue::ObjectRef(_)])
                        }
                        NativeOutput::ValueType => {
                            matches!(work.outputs.as_slice(), [StackValue::ValueType(_)])
                        }
                        NativeOutput::ByRef => matches!(work.outputs.as_slice(),
                            [StackValue::ManagedPtr(pointer)] if native_pointer_origin_supported(pointer.origin())),
                        NativeOutput::StaticLoad => work.outputs.len() == 1,
                        NativeOutput::StaticAddress => matches!(work.outputs.as_slice(),
                            [StackValue::ManagedPtr(pointer)] if matches!(pointer.origin(), dotnet_value::pointer::PointerOrigin::Static(_))),
                        NativeOutput::Unsupported => false,
                    };
                if !valid {
                    self.cleanup_native_activation(work);
                    return StepResult::internal_error("native result does not match signature");
                }
                if work.synchronized_entry {
                    if !self.synchronized_entry_is_owned(work.caller_frame) {
                        self.cleanup_native_activation(work);
                        return StepResult::internal_error(
                            "synchronized entry completed without published ownership",
                        );
                    }
                    self.cleanup_native_activation(work);
                    return StepResult::Continue;
                }
                if let Some(invocation) = work.resume_invocation.take() {
                    if work.resume_native_parent.is_some() {
                        self.cleanup_native_activation(work);
                        return StepResult::internal_error(
                            "initializer retained two incompatible continuations",
                        );
                    }
                    #[cfg(test)]
                    if PENDING_INVOCATION_STOP_AFTER_INITIALIZER.with(|stop| stop.replace(false)) {
                        self.local.heap.needs_full_collect.set(true);
                    }
                    self.cleanup_native_activation(work);
                    return self.enqueue_invocation(invocation);
                }
                if let Some(destination) = work.resume_native_parent.take() {
                    self.cleanup_native_activation(work);
                    if destination.segment != self.frame_stack.segment_id()
                        || !self.call_state.native.last().is_some_and(|parent| {
                            parent.id == destination.id
                                && parent.pending.as_ref().is_some_and(|pending| {
                                    pending.destination == destination
                                        && pending.request.is_some()
                                        && pending.continuation.is_none()
                                        && pending.initialization_complete
                                })
                        })
                    {
                        return StepResult::internal_error(
                            "initializer continuation lost its committed call",
                        );
                    }
                    return StepResult::NativeSuspended(destination.id);
                }
                if let Some(home) = work.constructor_result.take() {
                    match self.extract_constructor_home(home) {
                        Ok(value) => work.outputs.push(value),
                        Err(error) => {
                            self.cleanup_native_activation(work);
                            return StepResult::Error(error.into());
                        }
                    }
                }
                if let Some(destination) = work.parent_destination {
                    // INVARIANT: F6.NativeRootTransfer — fetch from the child's set, copy
                    // into the parent's set, then release the child's root.
                    let output = work.outputs.pop();
                    let rooted = {
                        let mut adapter = Adapter {
                            context: self,
                            operands: &mut work.operands,
                            outputs: &mut work.outputs,
                            entry_generics: &work.generics,
                            entry_method: &work.method.0,
                        };
                        let region = NativeRegion::new(gc.mutation(), work.roots, &mut adapter);
                        match output.map(|value| region.root(value)).transpose() {
                            Ok(value) => value,
                            Err(error) => return StepResult::Error(error),
                        }
                    };
                    let value = {
                        let mut adapter = Adapter {
                            context: self,
                            operands: &mut work.operands,
                            outputs: &mut work.outputs,
                            entry_generics: &work.generics,
                            entry_method: &work.method.0,
                        };
                        let region = NativeRegion::new(gc.mutation(), work.roots, &mut adapter);
                        match rooted.as_ref().map(|value| region.fetch(value)).transpose() {
                            Ok(value) => value,
                            Err(error) => return StepResult::Error(error),
                        }
                    };
                    let result = self.deliver_native_return(destination, value);
                    drop(rooted);
                    self.cleanup_native_activation(work);
                    return match result {
                        Ok(()) => StepResult::NativeSuspended(destination.id),
                        Err(error) => StepResult::Error(error),
                    };
                }
                for value in work.outputs.drain(..) {
                    self.push(value);
                }
                let next = work.caller_ip + 1;
                self.cleanup_native_activation(work);
                StepResult::Jump(next)
            }
            Ok(Poll::Ready(Err(NativeFailure::Host(error)))) | Err(error) => {
                self.cleanup_native_activation(work);
                StepResult::Error(error)
            }
            Ok(Poll::Ready(Err(NativeFailure::Managed(exception)))) => {
                self.fail_native_synchronized_entry(&work);
                let fetched = {
                    let mut adapter = Adapter {
                        context: self,
                        operands: &mut work.operands,
                        outputs: &mut work.outputs,
                        entry_generics: &work.generics,
                        entry_method: &work.method.0,
                    };
                    NativeRegion::new(gc.mutation(), work.roots, &mut adapter).fetch(&exception)
                };
                let result = match fetched {
                    Ok(StackValue::ObjectRef(exception @ ObjectRef(Some(_)))) => {
                        self.throw(exception)
                    }
                    Ok(_) => StepResult::internal_error("invalid native exception"),
                    Err(error) => StepResult::Error(error),
                };
                drop(exception);
                self.cleanup_native_activation(work);
                result
            }
        }
    }
    fn fetch_requested_call_operands(
        &mut self,
        work: &mut NativeActivation<'gc>,
    ) -> Result<Vec<StackValue<'gc>>, VmError> {
        let request = work
            .pending
            .as_ref()
            .and_then(|pending| pending.request.as_ref())
            .ok_or_else(|| {
                dotnet_types::error::ExecutionError::InternalError(
                    "native call request was transferred more than once".into(),
                )
            })?;
        let gc = self.gc;
        let mut adapter = Adapter {
            context: self,
            operands: &mut work.operands,
            outputs: &mut work.outputs,
            entry_generics: &work.generics,
            entry_method: &work.method.0,
        };
        let region = NativeRegion::new(gc.mutation(), work.roots, &mut adapter);
        request
            .arguments
            .iter()
            .map(|argument| region.fetch(argument))
            .collect()
    }

    fn root_committed_call_operands(
        &mut self,
        work: &mut NativeActivation<'gc>,
        values: &[StackValue<'gc>],
    ) -> Result<Vec<RootedValue>, VmError> {
        let gc = self.gc;
        let mut adapter = Adapter {
            context: self,
            operands: &mut work.operands,
            outputs: &mut work.outputs,
            entry_generics: &work.generics,
            entry_method: &work.method.0,
        };
        let region = NativeRegion::new(gc.mutation(), work.roots, &mut adapter);
        values
            .iter()
            .cloned()
            .map(|value| region.root(value))
            .collect()
    }

    fn fetch_committed_call_operands(
        &mut self,
        work: &mut NativeActivation<'gc>,
    ) -> Result<Vec<StackValue<'gc>>, VmError> {
        let arguments = work
            .pending
            .as_ref()
            .and_then(|pending| pending.continuation.as_ref())
            .ok_or_else(|| {
                dotnet_types::error::ExecutionError::InternalError(
                    "native call continuation was not committed".into(),
                )
            })?
            .arguments
            .clone();
        let gc = self.gc;
        let mut adapter = Adapter {
            context: self,
            operands: &mut work.operands,
            outputs: &mut work.outputs,
            entry_generics: &work.generics,
            entry_method: &work.method.0,
        };
        let region = NativeRegion::new(gc.mutation(), work.roots, &mut adapter);
        arguments
            .iter()
            .map(|argument| region.fetch(argument))
            .collect()
    }

    fn dispatch_pending_native_call(&mut self, mut work: NativeActivation<'gc>) -> StepResult {
        let (method, generics, argument_count, initialization_complete, destination) = {
            let pending = work.pending.as_ref().expect("pending native call");
            let Some((method, generics)) = pending.target() else {
                return StepResult::internal_error("native call lost its request and continuation");
            };
            let Some(argument_count) = pending.argument_count() else {
                return StepResult::internal_error("native call lost its operand contract");
            };
            (
                method.clone(),
                generics.clone(),
                argument_count,
                pending.initialization_complete,
                pending.destination,
            )
        };
        let signature = method.signature();
        let string_constructor = method.method().name == ".ctor"
            && method.parent.type_name() == "System.String"
            && argument_count == signature.parameters.len();
        let expected =
            signature.parameters.len() + usize::from(signature.instance && !string_constructor);
        if argument_count != expected {
            return StepResult::internal_error("native call argument count mismatch");
        }

        if !initialization_complete {
            let initialization = match self.method_initialization_target(&method, &generics) {
                Ok(target) => target,
                Err(error) => return StepResult::Error(error),
            };
            if let Some(description) = initialization {
                work.pending
                    .as_mut()
                    .expect("pending native call")
                    .initialization_complete = true;
                self.call_state.native.push(work);
                let result =
                    self.initialize_type_then(description, &generics, None, Some(destination));
                return if result == StepResult::Continue {
                    // Another thread may have completed initialization after the preflight
                    // probe; the retained request is runnable without another caller dispatch.
                    StepResult::NativeSuspended(destination.id)
                } else {
                    result
                };
            }
            work.pending
                .as_mut()
                .expect("pending native call")
                .initialization_complete = true;
        }

        let already_committed = work
            .pending
            .as_ref()
            .is_some_and(|pending| pending.continuation.is_some());
        let dispatch_values = if already_committed {
            if self.top_of_stack() != work.stack_height {
                return StepResult::internal_error(
                    "committed call changed its caller stack window",
                );
            }
            match self.fetch_committed_call_operands(&mut work) {
                Ok(values) => values,
                Err(error) => return StepResult::Error(error),
            }
        } else {
            // INVARIANT: F6.NativeRootTransfer — source roots stay live until each fetched
            // value is copied into the committed continuation's own roots.
            let values = match self.fetch_requested_call_operands(&mut work) {
                Ok(values) => values,
                Err(error) => return StepResult::Error(error),
            };
            let arguments = match self.root_committed_call_operands(&mut work, &values) {
                Ok(arguments) => arguments,
                Err(error) => return StepResult::Error(error),
            };
            let call = work
                .pending
                .as_mut()
                .expect("pending native call")
                .request
                .take()
                .expect("uncommitted native call request");
            let NativeCall {
                method,
                generics,
                arguments: _,
            } = call;
            #[cfg(test)]
            {
                COMMITTED_CALL_TRANSFERS.with(|transfers| transfers.set(transfers.get() + 1));
                match method.method().name.as_ref() {
                    ".cctor" => COMMITTED_INITIALIZER_TRANSFERS
                        .with(|transfers| transfers.set(transfers.get() + 1)),
                    "Target" => COMMITTED_TARGET_TRANSFERS
                        .with(|transfers| transfers.set(transfers.get() + 1)),
                    "GetGenericArguments" => COMMITTED_REFLECTION_TRANSFERS
                        .with(|transfers| transfers.set(transfers.get() + 1)),
                    _ => {}
                }
            }
            work.pending
                .as_mut()
                .expect("pending native call")
                .continuation = Some(CommittedNativeCall {
                method,
                generics,
                argument_count,
                arguments,
            });
            self.call_state.native.push(work);
            #[cfg(test)]
            if COMMITTED_CALL_STOP_AFTER_TRANSFER.with(|stop| stop.replace(false)) {
                self.local.heap.needs_full_collect.set(true);
            }
            // Commitment is a distinct driver action. The next action checks GC/abort
            // readiness before materializing the final callee operand window.
            return StepResult::Continue;
        };
        let depth = self.frame_stack.len();
        let id = work.id;
        if destination.id != id || destination.segment != self.frame_stack.segment_id() {
            return StepResult::internal_error("stale pending-call destination");
        }
        if dispatch_values.len() != argument_count {
            return StepResult::internal_error("committed call operand count changed");
        }
        for value in dispatch_values {
            self.push(value);
        }
        // Keep the committed operands and resolved target traced during dispatch.
        self.call_state.native.push(work);
        let previous_dispatch = self
            .call_state
            .dispatch_destination
            .replace(dotnet_vm_data::FrameReturnDestination::Native(destination));
        self.call_state.installing_native_destination = Some(destination);
        self.call_state.installing_native_child_destination = Some(destination);
        let result = if string_constructor {
            self.dispatch_intrinsic_constructor(
                method,
                &generics,
                dotnet_vm_ops::effects::NativeConstructorKind::String,
            )
        } else {
            self.dispatch_resolved_method(method, generics)
        };
        self.call_state.dispatch_destination = previous_dispatch;
        self.call_state.installing_native_destination = None;
        self.call_state.installing_native_child_destination = None;
        match result {
            StepResult::FramePushed if self.frame_stack.len() == depth + 1 => {
                StepResult::NativeSuspended(id)
            }
            StepResult::Continue => {
                let Some((has_return, base)) = self.native_return_contract(destination) else {
                    return StepResult::internal_error("stale native call destination");
                };
                if self.top_of_stack() != base + usize::from(has_return) {
                    return StepResult::internal_error("native call result shape mismatch");
                }
                let value = has_return.then(|| self.pop());
                match self.deliver_native_return(destination, value) {
                    Ok(()) => StepResult::NativeSuspended(id),
                    Err(error) => StepResult::Error(error),
                }
            }
            StepResult::NativeSuspended(child) => StepResult::NativeSuspended(child),
            StepResult::Yield
                if self.frame_stack.len() == depth
                    && self.call_state.native.last().is_some_and(|activation| {
                        activation.id == id && activation.pending.is_some()
                    }) =>
            {
                let mut activation = self.call_state.native.pop().expect("validated native call");
                if let Some(backend) = self.take_selected_sync_candidate() {
                    let native_destination = match backend.destination {
                        Some(dotnet_vm_data::FrameReturnDestination::Native(destination)) => {
                            Some(destination)
                        }
                        _ => None,
                    };
                    if native_destination.is_none_or(|destination| {
                        backend.argument_count
                            != activation
                                .pending
                                .as_ref()
                                .and_then(|pending| pending.argument_count())
                                .unwrap_or(usize::MAX)
                            || backend.stack_base != activation.stack_height
                            || destination != activation.pending.as_ref().unwrap().destination
                    }) {
                        self.call_state.native.push(activation);
                        return StepResult::internal_error(
                            "selected native child continuation changed destination",
                        );
                    }
                    if self.top_of_stack().as_usize()
                        != activation.stack_height.as_usize() + backend.argument_count
                    {
                        self.call_state.native.push(activation);
                        return StepResult::internal_error(
                            "selected native child lost its operand window",
                        );
                    }
                    let arguments = self.pop_multiple(backend.argument_count);
                    if let Some(continuation) = activation
                        .pending
                        .as_mut()
                        .and_then(|pending| pending.continuation.as_mut())
                    {
                        continuation.arguments.clear();
                    } else {
                        self.call_state.native.push(activation);
                        return StepResult::internal_error(
                            "selected native child lost its committed operands",
                        );
                    }
                    self.call_state.native.push(activation);
                    return self.park_selected_sync_invocation(backend, arguments);
                }
                if self.top_of_stack() < activation.stack_height {
                    self.call_state.native.push(activation);
                    return StepResult::internal_error(
                        "yielded call escaped its caller stack window",
                    );
                }
                self.evaluation_stack.truncate(activation.stack_height);
                let frame = self.frame_stack.current_frame_mut();
                let Some(height) = activation
                    .stack_height
                    .checked_sub(frame.base.stack.as_usize())
                else {
                    self.call_state.native.push(activation);
                    return StepResult::internal_error(
                        "yielded call stack contract escaped its caller frame",
                    );
                };
                frame.stack_height = height;
                self.call_state.native.push(activation);
                StepResult::Yield
            }
            other => other,
        }
    }

    pub(crate) fn deliver_native_exception(
        &mut self,
        destination: dotnet_vm_data::NativeReturnDestination,
        exception: ObjectRef<'gc>,
    ) -> Result<(), VmError> {
        let matches = self.call_state.native.last().is_some_and(|work| {
            destination.segment == self.frame_stack.segment_id()
                && self.native_caller_is_current(work)
                && work.stack_height >= self.frame_stack.current_frame().base.stack
                && work.stack_height <= self.top_of_stack()
                && work.id == destination.id
                && work.pending.as_ref().is_some_and(|pending| {
                    pending.capture
                        && pending.generation == destination.generation
                        && pending.destination == destination
                })
        });
        if !matches {
            return Err(dotnet_types::error::ExecutionError::InternalError(
                "stale native capture destination".into(),
            )
            .into());
        }
        let mut work = self
            .call_state
            .native
            .pop()
            .expect("validated native capture destination");
        self.evaluation_stack.truncate(work.stack_height);
        let frame = self.frame_stack.current_frame_mut();
        frame.stack_height = work
            .stack_height
            .checked_sub(frame.base.stack.as_usize())
            .expect("validated native capture window");
        let gc = self.gc;
        // INVARIANT: F6.NativeRootTransfer — the exception remains traced by the
        // unwind state until it is copied into the waiting activation's root set.
        let root = {
            let mut adapter = Adapter {
                context: self,
                operands: &mut work.operands,
                outputs: &mut work.outputs,
                entry_generics: &work.generics,
                entry_method: &work.method.0,
            };
            NativeRegion::new(gc.mutation(), work.roots, &mut adapter)
                .root(StackValue::ObjectRef(exception))?
        };
        work.owner
            .control
            .reply_exception(destination.generation, root)?;
        work.pending = None;
        *self.exception_mode = work
            .ambient_exception
            .take()
            .unwrap_or(dotnet_vm_data::ExceptionState::None);
        self.call_state.native.push(work);
        Ok(())
    }

    pub(crate) fn deliver_native_return(
        &mut self,
        destination: dotnet_vm_data::NativeReturnDestination,
        value: Option<StackValue<'gc>>,
    ) -> Result<(), VmError> {
        let matches = self.call_state.native.last().is_some_and(|work| {
            destination.segment == self.frame_stack.segment_id()
                && self.native_caller_is_current(work)
                && self.top_of_stack() == work.stack_height
                && {
                    let caller = self.frame_stack.current_frame();
                    caller.base.stack + caller.stack_height == work.stack_height
                }
                && work.id == destination.id
                && work
                    .pending
                    .as_ref()
                    .is_some_and(|pending| pending.destination == destination)
        });
        if !matches {
            return Err(dotnet_types::error::ExecutionError::InternalError(
                "stale native return destination".into(),
            )
            .into());
        }
        if self
            .native_return_contract(destination)
            .is_none_or(|(has_return, _)| has_return != value.is_some())
        {
            return Err(dotnet_types::error::ExecutionError::InternalError(
                "native return result shape mismatch".into(),
            )
            .into());
        }
        let mut work = self
            .call_state
            .native
            .pop()
            .expect("validated native return destination");
        let gc = self.gc;
        // INVARIANT: F6.NativeRootTransfer — the frame result is copied into the waiting
        // activation's set in the same mutation, before a collection can intervene.
        let value = {
            let mut adapter = Adapter {
                context: self,
                operands: &mut work.operands,
                outputs: &mut work.outputs,
                entry_generics: &work.generics,
                entry_method: &work.method.0,
            };
            let region = NativeRegion::new(gc.mutation(), work.roots, &mut adapter);
            value.map(|value| region.root(value)).transpose()?
        };
        work.owner.control.reply_call(
            destination.generation,
            match value {
                Some(value) => NativeValue::Value(value),
                None => NativeValue::Void,
            },
        )?;
        work.pending = None;
        if matches!(*self.exception_mode, dotnet_vm_data::ExceptionState::None)
            && let Some(ambient) = work.ambient_exception.take()
        {
            *self.exception_mode = ambient;
        }
        work.ambient_exception = None;
        self.call_state.native.push(work);
        Ok(())
    }
}
