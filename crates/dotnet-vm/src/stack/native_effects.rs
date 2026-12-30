use super::{
    VesContext,
    context::{
        InitializerResumeTarget, InvocationInitialization, InvocationResultShape, NativeActivation,
        NativeFutureOwner, NativeOutput, PendingInvocation, PendingSyncInvocation,
        SelectedSyncBackend,
    },
    exception_ops_impl::ExceptionStringField,
    ops::*,
};
use crate::sync::SyncBlockOps;
use crate::threading::ThreadManagerOps;
use crate::{StepResult, dispatch::DriverTransition};
use dotnet_intrinsics_threading::MonitorHost;
use dotnet_runtime_resolver::resolution::{TypeResolutionExt, ValueResolution};
use dotnet_types::{
    TypeDescription, WellKnown, error::VmError, generics::GenericLookup, members::MethodDescription,
};
use dotnet_value::{
    CLRString, StackValue,
    layout::HasLayout,
    object::{HeapStorage, ObjectRef},
};
use dotnet_vm_data::FrameReturnDestination;
use dotnet_vm_ops::MemoryOps;
use dotnet_vm_ops::SupportSlotOps;
use dotnet_vm_ops::effects::{
    MonitorOperation, NativeBackend, NativeCall, NativeControl, NativeDispatchMode, NativeFailure,
    NativeFamilyOperation, NativeFuture, NativeInitClaim, NativeInitProbe, NativeIntrinsicHost,
    NativeInvocation, NativeOperandView, NativeOperationRoots, NativePoll, NativePrepareError,
    NativeRegion, NativeRequest, NativeResult, NativeSelection, NativeSelector, NativeSyncHandler,
    NativeValue, RootedValue, VmEffects, poll_native, poll_native_continuation,
};
use dotnetdll::prelude::{BaseType, MethodType, ParameterType};
use gc_arena::DynamicRootSet;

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
    pub(crate) static QUEUED_SYNC_TRANSFERS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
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
        Option<InitializerResumeTarget<'gc>>,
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
    pub(super) capture: bool,
    pub(super) destination: dotnet_vm_data::NativeReturnDestination,
    stage: PendingCallStage,
}

/// A native child call owns only the payload required by its current stage.
enum PendingCallStage {
    Request(NativeCall),
    Initializing(NativeCall),
    // The target will not run; only exception routing still needs the destination.
    InitializerFailed,
    // A cycle break can permit entry while another thread still owns initialization.
    Permitted(NativeCall),
    Ready(CommittedNativeCall),
    AwaitingChild(InvocationResultShape),
}

/// The resolved target and rooted operands after ownership leaves the request packet.
pub(crate) struct CommittedNativeCall {
    method: MethodDescription,
    generics: GenericLookup,
    result: InvocationResultShape,
    arguments: Vec<RootedValue>,
}

impl PendingCall {
    fn result_shape(&self) -> Option<InvocationResultShape> {
        match &self.stage {
            PendingCallStage::Ready(call) => Some(call.result),
            PendingCallStage::AwaitingChild(result) => Some(*result),
            PendingCallStage::Request(_)
            | PendingCallStage::Initializing(_)
            | PendingCallStage::InitializerFailed
            | PendingCallStage::Permitted(_) => None,
        }
    }

    #[allow(clippy::result_large_err)]
    fn begin_initialization(self) -> Result<Self, Self> {
        let Self {
            capture,
            destination,
            stage,
        } = self;
        match stage {
            PendingCallStage::Request(call) => Ok(Self {
                capture,
                destination,
                stage: PendingCallStage::Initializing(call),
            }),
            stage => Err(Self {
                capture,
                destination,
                stage,
            }),
        }
    }

    #[allow(clippy::result_large_err)]
    fn finish_initialization(self) -> Result<Self, Self> {
        let Self {
            capture,
            destination,
            stage,
        } = self;
        match stage {
            PendingCallStage::Initializing(call) => Ok(Self {
                capture,
                destination,
                stage: PendingCallStage::Permitted(call),
            }),
            stage => Err(Self {
                capture,
                destination,
                stage,
            }),
        }
    }

    #[cfg(test)]
    pub(crate) fn initializer_failed(&self) -> bool {
        matches!(self.stage, PendingCallStage::InitializerFailed)
    }

    #[allow(clippy::result_large_err)]
    fn await_child(self) -> Result<Self, Self> {
        let Self {
            capture,
            destination,
            stage,
        } = self;
        match stage {
            PendingCallStage::Ready(call) => Ok(Self {
                capture,
                destination,
                stage: PendingCallStage::AwaitingChild(call.result),
            }),
            stage => Err(Self {
                capture,
                destination,
                stage,
            }),
        }
    }
}

#[cfg(test)]
#[derive(Clone, Copy)]
pub(crate) enum WaitTestPoint {
    Probed,
    Registered,
    Ready,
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
    Finalizers(u64, u64, Vec<crate::wake::WakeSubscription>),
    Sleep(u64, Option<std::time::Instant>),
    Initializer(
        u64,
        Box<dyn dotnet_vm_ops::effects::NativeInitWait>,
        Option<Box<dyn dotnet_vm_ops::effects::NativeInitRegistration>>,
    ),
}

impl PendingWait {
    /// What the wait is for, in a few words, for the profiler.
    fn name(&self) -> &'static str {
        match self {
            Self::Monitor(_) => "monitor enter",
            Self::MonitorWait(_) => "monitor wait",
            Self::Event(_) => "event",
            Self::Finalizers(..) => "finalizers",
            Self::Sleep(..) => "sleep",
            Self::Initializer(_, wait, _) => wait.kind(),
        }
    }

    /// Whether the guest asked for this wait, so that `ThreadState` reports it and
    /// `Thread.Interrupt` ends it.
    fn is_guest_wait(&self) -> bool {
        match self {
            Self::Monitor(wait) => wait.interruptible,
            Self::MonitorWait(_) | Self::Event(_) | Self::Sleep(..) => true,
            Self::Finalizers(..) => false,
            Self::Initializer(_, wait, _) => wait.is_guest_wait(),
        }
    }

    fn identity(&self) -> ParkWaitIdentity {
        match self {
            Self::Monitor(wait) => ParkWaitIdentity::Monitor(wait.generation),
            Self::MonitorWait(wait) => ParkWaitIdentity::MonitorWait(wait.generation),
            Self::Event(wait) => ParkWaitIdentity::Event(wait.generation),
            Self::Finalizers(generation, ..) => ParkWaitIdentity::Finalizers(*generation),
            Self::Sleep(generation, _) => ParkWaitIdentity::Sleep(*generation),
            Self::Initializer(generation, _, _) => ParkWaitIdentity::Initializer(*generation),
        }
    }

    pub(crate) fn detach_wake_subscriptions(&mut self) {
        match self {
            Self::Monitor(wait) => wait.subscription = None,
            Self::MonitorWait(wait) => wait.subscription = None,
            Self::Event(wait) => wait.subscriptions.clear(),
            Self::Finalizers(_, _, subscriptions) => subscriptions.clear(),
            Self::Sleep(..) => {}
            Self::Initializer(..) => {
                unreachable!("initializer waits must also release the wait graph edge")
            }
        }
    }

    fn park_plan(&self, finalizers_active: impl FnOnce() -> bool) -> Option<ParkPlan> {
        let (deadline, requires_finalizers) = match self {
            Self::Monitor(wait) => (wait.subscription.as_ref().map(|_| wait.deadline)?, false),
            Self::MonitorWait(wait) => (wait.wait.sleep_deadline(), false),
            Self::Event(wait) => (wait.wait.deadline, false),
            Self::Finalizers(..) => {
                if !finalizers_active() {
                    return None;
                }
                (None, true)
            }
            Self::Sleep(_, deadline) => (*deadline, false),
            Self::Initializer(_, wait, _) => {
                if wait.ready() {
                    return None;
                }
                (wait.deadline(), false)
            }
        };
        Some(ParkPlan {
            deadline,
            requires_finalizers,
        })
    }
}

struct ParkPlan {
    deadline: Option<std::time::Instant>,
    requires_finalizers: bool,
}

impl ParkPlan {
    fn wait(self, wake: &crate::wake::WakeEndpoint, observed: u64) {
        crate::wake::WakeTicket::new(observed, self.deadline).wait(wake);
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
    plan: ParkPlan,
    /// The profiler's name for what the parked guest code waits for; zero-sized, and never
    /// computed, without the profiler.
    wait_detail: dotnet_profiler::Detail,
}

impl ParkTicket {
    fn new(work: &NativeActivation<'_>, wait: &PendingWait, plan: ParkPlan) -> Self {
        Self {
            wait_detail: if dotnet_profiler::ENABLED {
                dotnet_profiler::static_text(wait.name())
            } else {
                dotnet_profiler::Detail::NONE
            },
            identity: ParkIdentity {
                caller: work.caller_frame,
                caller_depth: work.caller_depth,
                caller_ip: work.caller_ip,
                stack_height: work.stack_height,
                activation: work.id,
                wait: wait.identity(),
            },
            plan,
        }
    }

    pub(crate) fn wait(self, wake: &crate::wake::WakeEndpoint, observed: u64) -> ParkRecheck {
        self.plan.wait(wake, observed);
        ParkRecheck {
            identity: self.identity,
        }
    }

    /// The profiler's name for what the parked guest code waits for.
    pub(crate) fn wait_detail(&self) -> dotnet_profiler::Detail {
        self.wait_detail
    }

    fn finalizer_service_is_active(&self, active: bool) -> bool {
        !self.plan.requires_finalizers || active
    }
}

pub(crate) struct ParkRecheck {
    identity: ParkIdentity,
}

impl ParkIdentity {
    fn matches_activation(&self, work: &NativeActivation<'_>) -> bool {
        self.caller == work.caller_frame
            && self.caller_depth == work.caller_depth
            && self.caller_ip == work.caller_ip
            && self.stack_height == work.stack_height
            && self.activation == work.id
            && work
                .wait
                .as_ref()
                .is_some_and(|wait| wait.identity() == self.wait)
    }
}

impl std::fmt::Debug for ParkTicket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ParkTicket")
            .field("identity", &self.identity)
            .field(
                "action",
                &if self.plan.requires_finalizers {
                    "finalizers"
                } else {
                    "deadline"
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

pub(crate) struct PendingEvent {
    pub(crate) wait: crate::threading::wait_objects::ObjectWait,
    generation: u64,
    /// One per waited object; empty until the first probe fails.
    subscriptions: Vec<crate::wake::WakeSubscription>,
}

pub(crate) struct PendingMonitor {
    pub(crate) block: crate::sync::Arc<crate::sync::SyncBlock>,
    pub(crate) deadline: Option<std::time::Instant>,
    interruptible: bool,
    generation: u64,
    subscription: Option<crate::wake::WakeSubscription>,
    // INVARIANT: F1.GcHandleRooted — the activation's traced root set retains this object while its monitor is pending.
    _object: dotnet_vm_ops::effects::RootedValue,
}

pub(crate) struct PendingMonitorWait {
    pub(crate) wait: crate::sync::MonitorWait,
    generation: u64,
    subscription: Option<crate::wake::WakeSubscription>,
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
    fn subscribe(
        &self,
        notify: std::sync::Arc<dyn Fn() + Send + Sync>,
    ) -> Box<dyn dotnet_vm_ops::effects::NativeInitRegistration> {
        #[cfg(feature = "multithreading")]
        {
            let registration = self.shared.workers.subscribe_wake(notify);
            // Register before resolving the token to close the started-but-unpublished window.
            let _ = self.completion();
            Box::new(registration)
        }
        #[cfg(not(feature = "multithreading"))]
        {
            let _ = notify;
            Box::new(())
        }
    }
}

impl NativeInitClaim for NativeInitializerClaim {
    fn succeed(&mut self) {
        self.claim.succeed();
    }

    fn fail(&mut self, exception: ObjectRef<'_>) {
        self.manager
            .mark_failed_with_exception(self.description, &self.generics, exception);
        self.claim.fail();
    }
}

#[cfg(feature = "multithreading")]
struct InitializerWait {
    _edge: crate::statics::StaticWaitRegistration,
    storage: crate::sync::Arc<crate::statics::StaticStorage>,
}

#[cfg(feature = "multithreading")]
impl dotnet_vm_ops::effects::NativeInitWait for InitializerWait {
    fn kind(&self) -> &'static str {
        "type initializer"
    }

    fn ready(&self) -> bool {
        !self.storage.init_state().is_initializing()
    }

    fn subscribe(
        &self,
        notify: std::sync::Arc<dyn Fn() + Send + Sync>,
    ) -> Box<dyn dotnet_vm_ops::effects::NativeInitRegistration> {
        Box::new(self.storage.subscribe_wake(notify))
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
            .for_type_with_generics(self.object_type, &self.lookup)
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
            .ensure_initialized(action.field.parent, action.generics.clone())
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
                ty,
                GenericLookup::default(),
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
                    let description =
                        MethodDescription::new(ty, GenericLookup::default(), getter.or(setter)?);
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
        let id = self.wait_object_create(dotnet_vm_ops::effects::WaitObjectSpec::Event {
            manual,
            signaled,
        })?;
        Ok((object, id))
    }
    fn wait_object_create(
        &mut self,
        spec: dotnet_vm_ops::effects::WaitObjectSpec,
    ) -> Result<isize, VmError> {
        let thread = self.context.thread_id();
        self.context
            .shared
            .wait_objects
            .create(spec, thread)
            .ok_or_else(|| {
                dotnet_types::error::ExecutionError::InternalError(
                    "wait object IDs exhausted".into(),
                )
                .into()
            })
    }
    fn wait_object_signal(
        &mut self,
        id: isize,
        signal: dotnet_vm_ops::effects::WaitSignal,
    ) -> Result<Option<Result<i32, dotnet_vm_ops::effects::WaitSignalError>>, VmError> {
        let thread = self.context.thread_id();
        Ok(self
            .context
            .shared
            .wait_objects
            .get(id)
            .map(|object| object.signal(signal, thread)))
    }
    fn pop_native_int_span(&mut self) -> Result<Vec<isize>, VmError> {
        use dotnet_intrinsics_span::helpers::{read_span_length, read_span_reference};
        use dotnet_vm_ops::ops::RawMemoryOps;
        let invalid = || -> VmError {
            dotnet_types::error::ExecutionError::InternalError("native span operand invalid".into())
                .into()
        };
        let Some(StackValue::ValueType(span)) = self.operands.last() else {
            return Err(invalid());
        };
        let loader = self.context.shared.loader.clone();
        let reference =
            read_span_reference(span, &*self.context, loader.as_ref()).map_err(|_| invalid())?;
        let length =
            usize::try_from(read_span_length(span, loader.as_ref()).map_err(|_| invalid())?)
                .map_err(|_| invalid())?;
        self.operands.pop();
        const WIDTH: usize = size_of::<isize>();
        let mut bytes = vec![0u8; length.checked_mul(WIDTH).ok_or_else(invalid)?];
        if length != 0 {
            let element = loader.corlib_type("System.IntPtr")?;
            let pointer =
                dotnet_value::pointer::ManagedPtr::from_info_full(reference, element, false);
            // SAFETY: F10.RawMemoryAccessValid — the span's reference and length describe live
            // native-int storage that the caller keeps alive for the call; read_bytes resolves
            // the origin afresh and checks the complete range.
            unsafe {
                self.context.read_bytes(
                    pointer.origin().clone(),
                    pointer.byte_offset()?,
                    &mut bytes,
                )?
            };
        }
        Ok(bytes
            .chunks_exact(WIDTH)
            .map(|chunk| isize::from_ne_bytes(chunk.try_into().expect("exact chunk")))
            .collect())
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
            .rth_value_field(&handle.instance_storage, handle.description)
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
            description,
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
                if target.as_array().is_some()
                    && let Some(array) = dotnet_types::runtime::runtime_type_from_concrete(
                        self.context.loader().as_ref(),
                        &target,
                    )
                {
                    let step = dotnet_intrinsics_reflection::types::throw_not_creatable(
                        self.context,
                        &array,
                        dotnet_intrinsics_reflection::types::UNSUPPORTED_TYPE,
                    );
                    return Err(reflection_prepare_error(self.context, step));
                }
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
                        _ => StackValue::ValueType(Box::new(dotnet_intrinsics_reflection::ResolutionContextHost::reflection_new_object_with_lookup(self.context, td, &lookup)?)),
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
            // `Activator.CreateInstance(type, nonPublic)`, or
            // `RuntimeType.CreateInstanceDefaultCtor(publicOnly, wrapExceptions)`.
            [
                StackValue::ObjectRef(target),
                StackValue::Int32(flag),
                wrap @ ..,
            ] if matches!(wrap, [] | [StackValue::Int32(_)]) => {
                let non_public = (*flag != 0) == wrap.is_empty();
                match dotnet_intrinsics_reflection::types::activator_target(
                    self.context,
                    *target,
                    non_public,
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
            is_constructor && receiver.is_none() && method.parent.has_type_name("System.String");
        if let Some(receiver) = &receiver {
            dotnet_intrinsics_reflection::methods::validate_invoke_target(
                self.context,
                &method,
                &generics,
                receiver,
            )
            .map_err(|step| reflection_prepare_error(self.context, step))?;
        }
        if is_constructor && receiver.is_none() {
            dotnet_intrinsics_reflection::methods::validate_construct(
                self.context,
                &method,
                &generics,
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
            let instance = dotnet_intrinsics_reflection::ResolutionContextHost::reflection_new_object_with_lookup(self.context, method.parent, &generics)?;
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
                    method.parent,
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
        if method.method().name == ".ctor" && method.parent.has_type_name("System.String") {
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
                    Some(description),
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
        if !method.parent.has_type_name("System.Nullable`1") {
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
        let concrete = dotnet_types::runtime::RuntimeType::Generic(method.parent, runtime_args)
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
            .box_value(&concrete, StackValue::ValueType(Box::new(instance)))?;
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
        self.park_identity_is_current(&ticket.identity)
            && ticket.finalizer_service_is_active(
                self.local.heap.has_pending_finalizers()
                    || self.local.heap.processing_finalizer.get()
                    || self.shared.has_pending_finalizers(),
            )
    }

    pub(crate) fn park_recheck_is_current(&self, recheck: &ParkRecheck) -> bool {
        self.park_identity_is_current(&recheck.identity)
    }

    fn park_identity_is_current(&self, identity: &ParkIdentity) -> bool {
        let Some(work) = self.call_state.native.last() else {
            return false;
        };
        self.frame_stack.len() == work.caller_depth
            && !self.frame_stack.is_empty()
            && self.frame_stack.segment_id() == work.caller_frame.segment
            && self.frame_stack.current_frame().identity == work.caller_frame.frame
            && self.state().ip == work.caller_ip
            && self.top_of_stack() == work.stack_height
            && identity.matches_activation(work)
    }

    fn native_park(&self) -> DriverTransition {
        let finalizers_active = self.local.heap.has_pending_finalizers()
            || self.local.heap.processing_finalizer.get()
            || self.shared.has_pending_finalizers();
        let ticket = self.call_state.native.last().and_then(|work| {
            let wait = work.wait.as_ref()?;
            let plan = wait.park_plan(|| finalizers_active)?;
            if wait.is_guest_wait() {
                self.local.managed_threads.control().set_waiting(true);
            }
            Some(ParkTicket::new(work, wait, plan))
        });
        ticket.map_or(
            DriverTransition::Step(StepResult::Yield),
            DriverTransition::Parked,
        )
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
        let state = self.shared.statics.get_init_state(object_type, &key);
        let ready = state == crate::statics::InitState::Initialized
            || state == crate::statics::InitState::Initializing(self.thread_id().as_u64());
        let is_value = dotnet_vm_ops::vm_try!(object_type.is_value_type(&self.current_context()));
        if ready {
            let instance = dotnet_vm_ops::vm_try!(
                self.current_context()
                    .for_type_with_generics(object_type, &lookup)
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
                        fx.0.ensure_initialized(object_type, key).await?;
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
            .get_init_state(action.field.parent, &action.generics);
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
        resume_target: Option<InitializerResumeTarget<'gc>>,
    ) -> StepResult {
        // Static storage is keyed per type instantiation: trim call-site generics to the
        // declaring type's arity so keys stay stable.
        let generics = initializer_key(&description, generics).into_owned();
        let state = self.shared.statics.get_init_state(description, &generics);
        if state == crate::statics::InitState::Initialized
            || state == crate::statics::InitState::Initializing(self.thread_id().as_u64())
        {
            return match resume_target {
                Some(InitializerResumeTarget::Invocation(mut invocation)) => {
                    invocation.initialization = InvocationInitialization::Permitted;
                    self.enqueue_invocation(invocation)
                }
                Some(InitializerResumeTarget::NativeParent(_)) | None => StepResult::Continue,
            };
        }
        let method = self.state().info_handle.source.clone();
        self.start_native_inner(
            method,
            &generics.clone(),
            None,
            None,
            NativeEntry::Initializer(description, generics, resume_target),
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

    #[expect(
        clippy::too_many_arguments,
        reason = "captures the selected call contract"
    )]
    pub(crate) fn selected_sync_backend(
        &self,
        method: MethodDescription,
        generics: &GenericLookup,
        intrinsic: crate::intrinsics::MethodIntrinsicId,
        argument_count: usize,
        has_return: bool,
        stack_base: crate::StackSlotIndex,
        destination: Option<dotnet_vm_data::FrameReturnDestination>,
        constructor_result: Option<dotnet_vm_data::frame_homes::ConstructorResult>,
    ) -> SelectedSyncBackend {
        let frame = self.frame_stack.current_frame();
        SelectedSyncBackend {
            intrinsic,
            method: crate::CollectableMethodDescription(method),
            generics: generics.clone(),
            destination,
            constructor_result,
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

    /// Move the selected backend and its checked operands into traced retention together.
    pub(crate) fn retain_yielded_sync_invocation(
        &mut self,
        backend: SelectedSyncBackend,
    ) -> StepResult {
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
        self.run_selected_sync_invocation(invocation)
    }

    fn run_selected_sync_invocation(
        &mut self,
        invocation: PendingSyncInvocation<'gc>,
    ) -> StepResult {
        let PendingSyncInvocation { backend, arguments } = invocation;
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
        for value in arguments.iter().cloned() {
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
                let has_result = backend.has_return || backend.constructor_result.is_some();
                match backend.destination {
                    Some(FrameReturnDestination::Caller {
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
                    }
                    Some(FrameReturnDestination::Native(native_destination)) => {
                        let Some((expected_return, base)) =
                            self.native_return_contract(native_destination)
                        else {
                            return StepResult::internal_error(
                                "synchronous invocation native destination changed",
                            );
                        };
                        if expected_return != has_result || base != backend.stack_base {
                            return StepResult::internal_error(
                                "synchronous invocation native result contract changed",
                            );
                        }
                    }
                    Some(FrameReturnDestination::SegmentRoot(segment))
                        if segment != self.frame_stack.segment_id() =>
                    {
                        return StepResult::internal_error(
                            "synchronous invocation segment destination changed",
                        );
                    }
                    Some(FrameReturnDestination::Unwind { .. }) => {
                        return StepResult::internal_error(
                            "synchronous invocation cannot return to an unwind",
                        );
                    }
                    Some(FrameReturnDestination::SegmentRoot(_)) | None => {}
                }
                self.complete_retained_invocation(
                    backend.destination,
                    backend.stack_base,
                    backend.has_return,
                    backend.constructor_result,
                )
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
                self.call_state.pending_sync_invocation =
                    Some(PendingSyncInvocation { backend, arguments });
                StepResult::Yield
            }
            other => other,
        }
    }

    pub(super) fn complete_retained_invocation(
        &mut self,
        destination: Option<FrameReturnDestination>,
        stack_base: crate::StackSlotIndex,
        has_return: bool,
        constructor_result: Option<dotnet_vm_data::frame_homes::ConstructorResult>,
    ) -> StepResult {
        if self.top_of_stack() != stack_base + usize::from(has_return) {
            return StepResult::internal_error("retained invocation result shape mismatch");
        }
        let has_result = has_return || constructor_result.is_some();
        if let Some(home) = constructor_result {
            let value = dotnet_vm_ops::vm_try!(self.extract_constructor_home(home));
            self.push(value);
        }

        match destination {
            Some(FrameReturnDestination::Caller { instruction, .. }) => {
                StepResult::Jump(instruction + 1)
            }
            Some(FrameReturnDestination::Native(destination)) => {
                let value = has_result.then(|| self.pop());
                dotnet_vm_ops::vm_try!(self.deliver_native_return(destination, value));
                StepResult::NativeSuspended(destination.id)
            }
            Some(FrameReturnDestination::SegmentRoot(_)) => StepResult::Return,
            Some(FrameReturnDestination::Unwind { .. }) => {
                StepResult::internal_error("retained invocation cannot return to an unwind")
            }
            None => StepResult::Continue,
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
        let (constructor_kind, invocation_destination, mut constructor_result) = match mode {
            NativeDispatchMode::Call => (None, None, None),
            NativeDispatchMode::CallWithDestination(destination) => (None, Some(destination), None),
            NativeDispatchMode::Constructor(kind) => (Some(kind), None, None),
            NativeDispatchMode::ConstructorWithInvocation {
                kind,
                destination,
                constructor_result,
            } => (Some(kind), Some(destination), constructor_result),
        };
        let signature = method.signature();
        let synchronized_entry = matches!(&entry, NativeEntry::SynchronizedEntry { .. });
        let constructor_excludes_receiver = matches!(
            constructor_kind,
            Some(
                dotnet_vm_ops::effects::NativeConstructorKind::String
                    | dotnet_vm_ops::effects::NativeConstructorKind::Object
            )
        );
        let count = match &entry {
            NativeEntry::Operation { count, .. } | NativeEntry::SynchronizedEntry { count, .. } => {
                *count
            }
            NativeEntry::Initializer(..) => 0,
            NativeEntry::Intrinsic(_) => {
                signature.parameters.len()
                    + usize::from(signature.instance && !constructor_excludes_receiver)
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
                        constructor_kind,
                        Some(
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
                    if matches!(result, StepResult::Continue)
                        && let Some(home) = constructor_result.take()
                    {
                        match self.extract_constructor_home(home) {
                            Ok(value) => self.push(value),
                            Err(error) => return StepResult::Error(error.into()),
                        }
                    }
                    if matches!(result, StepResult::Yield) {
                        if self.top_of_stack().as_usize() != result_base + count {
                            return StepResult::internal_error(
                                "yielded synchronous native changed its operand window",
                            );
                        }
                        let intrinsic = self
                            .shared
                            .caches
                            .classify_intrinsic(&method, self.loader())
                            .map(|metadata| metadata.handler);
                        if let Some(intrinsic) = intrinsic {
                            let backend = self.selected_sync_backend(
                                method,
                                generics,
                                intrinsic,
                                count,
                                has_result,
                                crate::StackSlotIndex::new(result_base),
                                invocation_destination,
                                constructor_result.take(),
                            );
                            return self.retain_yielded_sync_invocation(backend);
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
        let output = if matches!(
            constructor_kind,
            Some(dotnet_vm_ops::effects::NativeConstructorKind::String)
        ) {
            NativeOutput::String
        } else if matches!(
            constructor_kind,
            Some(dotnet_vm_ops::effects::NativeConstructorKind::Object)
        ) {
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
                && !dotnet_intrinsics_delegates::helpers::is_delegate_type(self, method.parent)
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
            match invocation_destination {
                Some(dotnet_vm_data::FrameReturnDestination::Native(destination)) => {
                    Some(destination)
                }
                _ => None,
            }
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
        let profile = dotnet_profiler::ActivationProfile::new(
            match &entry {
                NativeEntry::Intrinsic(_) => dotnet_profiler::ActivationKind::Intrinsic,
                NativeEntry::Operation { .. } => dotnet_profiler::ActivationKind::Operation,
                NativeEntry::SynchronizedEntry { .. } => {
                    dotnet_profiler::ActivationKind::SynchronizedEntry
                }
                NativeEntry::Initializer(..) => dotnet_profiler::ActivationKind::Initializer,
            },
            crate::profiler_method(&method, generics),
        );
        let (future, resume_target) = match entry {
            NativeEntry::Initializer(description, generics, resume_target) => {
                let future: NativeFuture = Box::pin(async move {
                    let mut fx = fx;
                    fx.ensure_initialized(description, generics).await
                });
                (future, resume_target)
            }
            NativeEntry::Operation { body, .. } => (body(OperationEffects(fx)), None),
            NativeEntry::SynchronizedEntry { body, .. } => (body(OperationEffects(fx)), None),
            NativeEntry::Intrinsic(entry) => (entry(fx), None),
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
            resume_target,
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
            constructor_result,
            synchronized_entry,
            profile,
        });
        let child_id = dotnet_vm_data::NativeId(
            std::num::NonZeroU64::new(next_id).expect("native identity is nonzero"),
        );
        if constructor_kind.is_some() {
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
        if destination != pending.destination
            || destination.segment != self.frame_stack.segment_id()
            || work.id != destination.id
        {
            return None;
        }
        Some((pending.result_shape()?.has_result(), work.stack_height))
    }

    pub(crate) fn try_start_multicast(
        &mut self,
        method: MethodDescription,
        generics: &GenericLookup,
        destination: dotnet_vm_data::FrameReturnDestination,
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
            NativeDispatchMode::CallWithDestination(destination),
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

    #[cfg(test)]
    pub(crate) fn advance_native_effect(&mut self) -> StepResult {
        match self.advance_native_effect_transition() {
            DriverTransition::Step(step) => step,
            DriverTransition::Parked(_) => StepResult::Yield,
        }
    }

    pub(crate) fn advance_native_effect_transition(&mut self) -> DriverTransition {
        if self.call_state.driver_budget.is_some() {
            return self.advance_native_effect_once();
        }
        if !self.call_state.begin_driver_turn() {
            return DriverTransition::Step(StepResult::internal_error(
                "engine turn identity exhausted",
            ));
        }
        // Direct effect tests keep the standalone access-grant facade; production execution
        // has an active budget and takes only one transition per shared driver iteration.
        #[cfg(test)]
        for _ in 0..dotnet_vm_ops::effects::VM_ACCESS_QUANTUM {
            let result = self.advance_native_effect_once();
            if !matches!(result, DriverTransition::Step(StepResult::Continue)) {
                if matches!(result, DriverTransition::Step(StepResult::Error(_))) {
                    self.cleanup_native_execution();
                }
                return result;
            }
        }
        #[cfg(test)]
        return DriverTransition::Step(StepResult::Yield);

        #[cfg(not(test))]
        {
            let result = self.advance_native_effect_once();
            if matches!(result, DriverTransition::Step(StepResult::Error(_))) {
                self.cleanup_native_execution();
            }
            result
        }
    }

    // The MT type-query preflight can install a native canonicalization operation. Only
    // enter the owned synchronous path when its generic argument wrappers are published.
    #[cfg(feature = "multithreading")]
    fn queued_type_arguments_are_canonical(&self, invocation: &PendingInvocation<'gc>) -> bool {
        let Some(StackValue::ObjectRef(receiver)) = invocation.arguments.first() else {
            return false;
        };
        match self.resolve_runtime_type(*receiver) {
            Ok(dotnet_types::runtime::RuntimeType::Generic(_, arguments)) => {
                arguments.iter().all(|argument| {
                    self.shared
                        .reflection_registry
                        .runtime_type_objects
                        .contains_key(argument)
                })
            }
            Ok(_) => true,
            Err(_) => false,
        }
    }

    #[cfg(not(feature = "multithreading"))]
    fn queued_type_arguments_are_canonical(&self, _invocation: &PendingInvocation<'gc>) -> bool {
        true
    }

    pub(crate) fn dispatch_pending_invocation(&mut self) -> StepResult {
        let Some(invocation) = self.call_state.pending_invocation.take() else {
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
            dotnet_vm_data::FrameReturnDestination::Unwind { .. } => false,
        };
        if !destination_matches {
            return StepResult::internal_error("queued invocation return destination changed");
        }
        let method = &invocation.method.0;
        let signature = method.signature();
        let string_constructor =
            method.method().name == ".ctor" && method.parent.has_type_name("System.String");
        let has_return = signature.return_type.1.is_some();
        let argument_count =
            signature.parameters.len() + usize::from(signature.instance && !string_constructor);
        if invocation.arguments.len() != argument_count {
            return StepResult::internal_error("queued invocation operand count changed");
        }
        if let Some(contract) = invocation.return_contract {
            let matches_target = has_return || (contract.has_result() && string_constructor);
            if contract.has_result() != matches_target {
                return StepResult::internal_error(
                    "callee return shape differs from invocation contract",
                );
            }
        }
        let initialization = if invocation.initialization == InvocationInitialization::Unchecked {
            match self.method_initialization_target(method, &invocation.generics) {
                Ok(target) => target,
                Err(error) => return StepResult::Error(error),
            }
        } else {
            None
        };
        if let Some(description) = initialization {
            let generics = invocation.generics.clone();
            return self.initialize_type_then(
                description,
                &generics,
                Some(InitializerResumeTarget::Invocation(invocation)),
            );
        }

        if self.native_collection_pressure() {
            self.call_state.pending_invocation = Some(invocation);
            return StepResult::Yield;
        }
        // This handler is known to be synchronous and to keep its operands unchanged at
        // its pre-work safepoint. Other targets still need the legacy installation path.
        if method.method().name == "GetGenericArguments"
            && method.signature().instance
            && method.signature().parameters.is_empty()
            && matches!(
                method.parent.type_name().as_ref(),
                "System.Type" | "System.RuntimeType" | "DotnetRs.RuntimeType"
            )
            && let Some(return_contract) = invocation.return_contract
            && self.queued_type_arguments_are_canonical(&invocation)
            && let Some(metadata) = self.shared.caches.classify_intrinsic(method, self.loader())
            && !metadata.uses_native_entry
            && metadata.handler != crate::intrinsics::MethodIntrinsicId::Missing
        {
            if return_contract.has_result() != has_return {
                return StepResult::internal_error("redirected call result contract changed");
            }
            #[cfg(test)]
            {
                SYNC_INVOCATION_SELECTIONS.with(|count| count.set(count.get() + 1));
                QUEUED_SYNC_TRANSFERS.with(|count| count.set(count.get() + 1));
            }
            let backend = SelectedSyncBackend {
                intrinsic: metadata.handler,
                method: invocation.method,
                generics: invocation.generics,
                destination: Some(invocation.destination),
                constructor_result: None,
                argument_count,
                has_return,
                caller: invocation.caller,
                caller_depth: invocation.caller_depth,
                instruction: invocation.instruction,
                stack_base: invocation.stack_height,
            };
            return self.run_selected_sync_invocation(PendingSyncInvocation {
                backend,
                arguments: invocation.arguments,
            });
        }

        for value in invocation.arguments.iter().cloned() {
            self.push(value);
        }
        let native_depth = self.call_state.native.len();
        let result = self.dispatch_resolved_method(
            method.clone(),
            invocation.generics.clone(),
            super::context::CallInvocation::call(invocation.destination),
        );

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
            StepResult::Continue => self.complete_retained_invocation(
                Some(invocation.destination),
                invocation.stack_height,
                has_return || string_constructor,
                None,
            ),
            StepResult::Yield
                if self.frame_stack.len() == invocation.caller_depth
                    && self.call_state.native.len() == native_depth =>
            {
                if let Some(selected) = self.call_state.pending_sync_invocation.as_ref() {
                    let backend = &selected.backend;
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
                    return StepResult::Yield;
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
    ) -> DriverTransition {
        if self.native_collection_pressure() {
            work.wait = Some(PendingWait::Monitor(wait));
            self.call_state.native.push(work);
            return DriverTransition::Step(StepResult::Yield);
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
            if wait.subscription.is_none() {
                wait.subscription = Some(wait.block.subscribe_wake(&self.local.wake));
            }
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
        if result.is_none()
            && wait.interruptible
            && self.local.managed_threads.control().take_interrupt()
        {
            return self.interrupt_wait(work, wait.generation);
        }
        if let Some(acquired) = result {
            if acquired
                && work.synchronized_entry
                && let Err(error) = self.publish_synchronized_entry(work.caller_frame)
            {
                let released = wait.block.exit(thread_id);
                debug_assert!(released, "unpublished synchronized entry lost its monitor");
                self.cleanup_native_activation(work);
                return DriverTransition::Step(StepResult::Error(error));
            }
            if let Err(error) = work.owner.control.reply_monitor(wait.generation, acquired) {
                self.cleanup_native_activation(work);
                return DriverTransition::Step(StepResult::Error(error));
            }
            self.call_state.native.push(work);
            DriverTransition::Step(StepResult::Continue)
        } else {
            #[cfg(not(feature = "multithreading"))]
            if wait.deadline.is_none() {
                self.cleanup_native_activation(work);
                return DriverTransition::Step(StepResult::internal_error(
                    "monitor entry would deadlock in single-threaded mode",
                ));
            }
            work.wait = Some(PendingWait::Monitor(wait));
            self.call_state.native.push(work);
            if !self.native_collection_pressure() {
                return self.native_park();
            }
            DriverTransition::Step(StepResult::Yield)
        }
    }

    /// Resume the activation with `ThreadInterruptedException` in place of the wait's reply.
    fn interrupt_wait(&mut self, work: NativeActivation<'gc>, generation: u64) -> DriverTransition {
        if let Err(error) = work.owner.control.interrupt(generation) {
            self.cleanup_native_activation(work);
            return DriverTransition::Step(StepResult::Error(error));
        }
        self.call_state.native.push(work);
        DriverTransition::Step(StepResult::Continue)
    }

    fn finish_monitor_wait(
        &mut self,
        work: NativeActivation<'gc>,
        generation: u64,
        end: crate::sync::WaitEnd,
    ) -> DriverTransition {
        use crate::sync::WaitEnd;
        let pulsed = match end {
            WaitEnd::Pulsed => true,
            WaitEnd::TimedOut => false,
            WaitEnd::Interrupted => return self.interrupt_wait(work, generation),
        };
        if let Err(error) = work.owner.control.reply_monitor(generation, pulsed) {
            return DriverTransition::Step(StepResult::Error(error));
        }
        self.call_state.native.push(work);
        DriverTransition::Step(StepResult::Continue)
    }

    fn advance_monitor_wait(
        &mut self,
        mut work: NativeActivation<'gc>,
        mut pending: PendingMonitorWait,
    ) -> DriverTransition {
        let stopped = self.native_collection_pressure();
        if !stopped {
            let control = self.local.managed_threads.control();
            if control.is_interrupt_pending() {
                pending.wait.interrupt_with(|| control.take_interrupt());
            }
            if let Some(end) = pending.wait.poll(self.thread_id()) {
                return self.finish_monitor_wait(work, pending.generation, end);
            }
            #[cfg(test)]
            wait_test_hook(WaitTestPoint::Probed);
            if pending.subscription.is_none() {
                pending.subscription = Some(pending.wait.block.subscribe_wake(&self.local.wake));
            }
            #[cfg(test)]
            wait_test_hook(WaitTestPoint::Registered);
            if let Some(end) = pending.wait.poll(self.thread_id()) {
                return self.finish_monitor_wait(work, pending.generation, end);
            }
        }
        work.wait = Some(PendingWait::MonitorWait(pending));
        self.call_state.native.push(work);
        if !stopped && !self.native_collection_pressure() {
            return self.native_park();
        }
        DriverTransition::Step(StepResult::Yield)
    }

    // INVARIANT: F6.EventWaitRegistration — notifications only trigger another locked probe; the owned registration is retired on completion or cancellation.
    fn advance_event_wait(
        &mut self,
        mut work: NativeActivation<'gc>,
        mut pending: PendingEvent,
    ) -> DriverTransition {
        let stopped = self.native_collection_pressure();
        if !stopped {
            // Even a wait that could end at once receives a pending interrupt. Dropping the
            // registration hands back anything it was granted.
            if self.local.managed_threads.control().take_interrupt() {
                let generation = pending.generation;
                drop(pending);
                return self.interrupt_wait(work, generation);
            }
            let mut result = pending.wait.poll();
            if result.is_none() {
                #[cfg(test)]
                wait_test_hook(WaitTestPoint::Probed);
                if pending.subscriptions.is_empty() {
                    pending.subscriptions = pending.wait.subscribe_wake(&self.local.wake);
                }
                #[cfg(test)]
                wait_test_hook(WaitTestPoint::Registered);
                result = pending.wait.poll();
            }
            if let Some(acquired) = result {
                #[cfg(test)]
                wait_test_hook(WaitTestPoint::Ready);
                if let Err(error) = work.owner.control.reply_event(pending.generation, acquired) {
                    return DriverTransition::Step(StepResult::Error(error));
                }
                self.call_state.native.push(work);
                return DriverTransition::Step(StepResult::Continue);
            }
            #[cfg(not(feature = "multithreading"))]
            if pending.wait.deadline.is_none() {
                return DriverTransition::Step(StepResult::internal_error(
                    "event wait would deadlock in single-threaded mode",
                ));
            }
        }
        work.wait = Some(PendingWait::Event(pending));
        self.call_state.native.push(work);
        if !stopped && !self.native_collection_pressure() {
            return self.native_park();
        }
        DriverTransition::Step(StepResult::Yield)
    }

    fn advance_finalizers(
        &mut self,
        mut work: NativeActivation<'gc>,
        generation: u64,
        target: u64,
        mut subscriptions: Vec<crate::wake::WakeSubscription>,
    ) -> DriverTransition {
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
            if subscriptions.is_empty() {
                subscriptions.push(self.shared.subscribe_finalizer_work_wake(&self.local.wake));
                #[cfg(feature = "multithreading")]
                subscriptions.push(self.shared.finalizers.subscribe_wake(&self.local.wake));
            }
            work.wait = Some(PendingWait::Finalizers(generation, target, subscriptions));
            #[cfg(all(test, feature = "multithreading"))]
            wait_test_hook(WaitTestPoint::FinalizersRegistered);
            // Recheck after registration without moving a branded queue outside the mutation.
            if !ready() {
                self.call_state.native.push(work);
                if !self.native_collection_pressure() {
                    return self.native_park();
                }
                return DriverTransition::Step(StepResult::Yield);
            }
            drop(work.wait.take());
        }
        if let Err(error) = work.owner.control.reply_finalizers(generation) {
            return DriverTransition::Step(StepResult::Error(error));
        }
        self.call_state.native.push(work);
        DriverTransition::Step(StepResult::Continue)
    }

    fn advance_sleep(
        &mut self,
        mut work: NativeActivation<'gc>,
        generation: u64,
        deadline: Option<std::time::Instant>,
    ) -> DriverTransition {
        let stopped = self.native_collection_pressure();
        if !stopped && self.local.managed_threads.control().take_interrupt() {
            return self.interrupt_wait(work, generation);
        }
        if !stopped && deadline.is_some_and(|d| std::time::Instant::now() >= d) {
            if let Err(error) = work.owner.control.reply_sleep(generation) {
                return DriverTransition::Step(StepResult::Error(error));
            }
            self.call_state.native.push(work);
            DriverTransition::Step(StepResult::Continue)
        } else {
            work.wait = Some(PendingWait::Sleep(generation, deadline));
            self.call_state.native.push(work);
            if !stopped && !self.native_collection_pressure() {
                return self.native_park();
            }
            DriverTransition::Step(StepResult::Yield)
        }
    }

    fn advance_initializer(
        &mut self,
        mut work: NativeActivation<'gc>,
        generation: u64,
        wait: Box<dyn dotnet_vm_ops::effects::NativeInitWait>,
        mut subscription: Option<Box<dyn dotnet_vm_ops::effects::NativeInitRegistration>>,
    ) -> DriverTransition {
        let stopped = self.native_collection_pressure();
        if !stopped && wait.is_guest_wait() && self.local.managed_threads.control().take_interrupt()
        {
            drop(subscription);
            return self.interrupt_wait(work, generation);
        }
        if !stopped && !wait.ready() {
            #[cfg(test)]
            wait_test_hook(WaitTestPoint::Probed);
            if subscription.is_none() {
                let endpoint = self.local.wake.clone();
                subscription = Some(wait.subscribe(std::sync::Arc::new(move || {
                    endpoint.notify();
                })));
            }
            #[cfg(test)]
            wait_test_hook(WaitTestPoint::Registered);
            if !wait.ready() {
                work.wait = Some(PendingWait::Initializer(generation, wait, subscription));
                self.call_state.native.push(work);
                if !self.native_collection_pressure() {
                    return self.native_park();
                }
                return DriverTransition::Step(StepResult::Yield);
            }
        }
        // Removing the edge before resuming forces the next probe to repeat the cycle check.
        drop(subscription);
        drop(wait);
        if let Err(error) = work.owner.control.reply_initializer(generation) {
            return DriverTransition::Step(StepResult::Error(error));
        }
        self.call_state.native.push(work);
        if stopped {
            DriverTransition::Step(StepResult::Yield)
        } else {
            DriverTransition::Step(StepResult::Continue)
        }
    }

    fn advance_native_effect_once(&mut self) -> DriverTransition {
        #[cfg(test)]
        let _depth = NativeDriverDepthGuard::enter();
        if self.call_state.native_driver_active {
            return DriverTransition::Step(StepResult::internal_error(
                "native driver re-entered while dispatching work",
            ));
        }
        self.call_state.native_driver_active = true;
        let result = self.advance_native_effect_step();
        self.call_state.native_driver_active = false;
        result
    }

    fn advance_native_effect_step(&mut self) -> DriverTransition {
        let Some(mut work) = self.call_state.native.pop() else {
            return DriverTransition::Step(StepResult::internal_error("missing native activation"));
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
            return DriverTransition::Step(StepResult::internal_error("native caller changed"));
        }
        if let Some(wait) = work.wait.take() {
            let transition = match wait {
                PendingWait::Monitor(wait) => self.advance_monitor(work, wait),
                PendingWait::MonitorWait(wait) => self.advance_monitor_wait(work, wait),
                PendingWait::Event(wait) => self.advance_event_wait(work, wait),
                PendingWait::Finalizers(generation, target, subscriptions) => {
                    self.advance_finalizers(work, generation, target, subscriptions)
                }
                PendingWait::Sleep(generation, deadline) => {
                    self.advance_sleep(work, generation, deadline)
                }
                PendingWait::Initializer(generation, wait, subscription) => {
                    self.advance_initializer(work, generation, wait, subscription)
                }
            };
            let still_waiting = self
                .call_state
                .native
                .last()
                .is_some_and(|work| work.wait.is_some());
            if !still_waiting {
                self.local.managed_threads.control().set_waiting(false);
            }
            return transition;
        }
        if work.pending.is_some() {
            if self.native_collection_pressure() {
                self.call_state.native.push(work);
                return DriverTransition::Step(StepResult::Yield);
            }
            return DriverTransition::Step(self.dispatch_pending_native_call(work));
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
            Ok(NativePoll::Pending(request)) => match request {
                NativeRequest::Yield => {
                    self.call_state.native.push(work);
                    DriverTransition::Step(StepResult::Yield)
                }
                NativeRequest::Finalizers(generation) if work.operands.is_empty() => {
                    #[cfg(feature = "multithreading")]
                    let target = self.shared.finalizers.snapshot();
                    #[cfg(not(feature = "multithreading"))]
                    let target = 0;
                    self.advance_finalizers(work, generation, target, Vec::new())
                }
                NativeRequest::Sleep(generation, deadline) if work.operands.is_empty() => {
                    self.advance_sleep(work, generation, deadline)
                }
                NativeRequest::Initializer(generation, wait) if work.operands.is_empty() => {
                    self.advance_initializer(work, generation, wait, None)
                }
                NativeRequest::Event(generation, target, deadline) if work.operands.is_empty() => {
                    use crate::threading::wait_objects::ObjectWait;
                    use dotnet_vm_ops::effects::NativeWaitTarget;
                    let (ids, all) = match &target {
                        NativeWaitTarget::Any(ids) => (ids, false),
                        NativeWaitTarget::All(ids) => (ids, true),
                    };
                    let Some(objects) = ids
                        .iter()
                        .map(|id| self.shared.wait_objects.get(*id))
                        .collect::<Option<Vec<_>>>()
                    else {
                        return DriverTransition::Step(StepResult::internal_error(
                            "unsupported wait handle",
                        ));
                    };
                    let thread = self.thread_id();
                    let wait = if all {
                        ObjectWait::all(objects, thread, deadline)
                    } else {
                        ObjectWait::any(&objects, thread, deadline)
                    };
                    self.advance_event_wait(
                        work,
                        PendingEvent {
                            wait,
                            generation,
                            subscriptions: Vec::new(),
                        },
                    )
                }
                NativeRequest::Monitor(generation, object, deadline, operation)
                    if work.operands.is_empty() =>
                {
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
                            Err(error) => return DriverTransition::Step(StepResult::Error(error)),
                        }
                    };
                    let StackValue::ObjectRef(object_ref @ ObjectRef(Some(_))) = value else {
                        return DriverTransition::Step(StepResult::internal_error(
                            "invalid monitor object",
                        ));
                    };
                    let block = self.monitor_get_or_create_sync_block_for_object(object_ref, gc);
                    if work.synchronized_entry
                        && let Err(error) =
                            self.mark_synchronized_entry_pending(work.caller_frame, object_ref)
                    {
                        return DriverTransition::Step(StepResult::Error(error));
                    }
                    if operation == MonitorOperation::Wait {
                        #[cfg(not(feature = "multithreading"))]
                        if deadline.is_none() {
                            return DriverTransition::Step(StepResult::internal_error(
                                "Monitor.Wait would deadlock in single-threaded mode",
                            ));
                        }
                        let Some(wait) =
                            crate::sync::MonitorWait::begin(block, self.thread_id(), deadline)
                        else {
                            return DriverTransition::Step(StepResult::internal_error(
                                "monitor ownership changed before wait",
                            ));
                        };
                        return self.advance_monitor_wait(
                            work,
                            PendingMonitorWait {
                                wait,
                                generation,
                                subscription: None,
                                _object: object,
                            },
                        );
                    }
                    self.advance_monitor(
                        work,
                        PendingMonitor {
                            block,
                            deadline,
                            interruptible: operation == MonitorOperation::Enter,
                            generation,
                            subscription: None,
                            _object: object,
                        },
                    )
                }
                NativeRequest::Call(generation, call, capture) if work.operands.is_empty() => {
                    // A captured exception must resume the interrupted filter or handler.
                    work.ambient_exception = capture.then_some(*self.exception_mode);
                    let destination = dotnet_vm_data::NativeReturnDestination {
                        segment: self.frame_stack.segment_id(),
                        id: work.id,
                        generation,
                    };
                    work.pending = Some(PendingCall {
                        capture,
                        destination,
                        stage: PendingCallStage::Request(call),
                    });
                    if self.native_collection_pressure() {
                        self.call_state.native.push(work);
                        DriverTransition::Step(StepResult::Yield)
                    } else {
                        self.call_state.native.push(work);
                        DriverTransition::Step(StepResult::Continue)
                    }
                }
                _ => DriverTransition::Step(StepResult::internal_error(
                    "invalid native effect or unconsumed operands",
                )),
            },
            ready => DriverTransition::Step((|| match ready {
                Ok(NativePoll::Ready(Ok(()))) => {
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
                        return StepResult::internal_error(
                            "native result does not match signature",
                        );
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
                    if let Some(target) = work.resume_target.take() {
                        match target {
                            InitializerResumeTarget::Invocation(mut invocation) => {
                                invocation.initialization = InvocationInitialization::Permitted;
                                #[cfg(test)]
                                if PENDING_INVOCATION_STOP_AFTER_INITIALIZER
                                    .with(|stop| stop.replace(false))
                                {
                                    self.local.heap.needs_full_collect.set(true);
                                }
                                self.cleanup_native_activation(work);
                                return self.enqueue_invocation(invocation);
                            }
                            InitializerResumeTarget::NativeParent(destination) => {
                                let resumed = destination.segment == self.frame_stack.segment_id()
                                    && self.call_state.native.last_mut().is_some_and(|parent| {
                                        if parent.id != destination.id {
                                            return false;
                                        }
                                        let Some(pending) = parent.pending.take() else {
                                            return false;
                                        };
                                        if pending.destination != destination {
                                            parent.pending = Some(pending);
                                            return false;
                                        }
                                        match pending.finish_initialization() {
                                            Ok(pending) => {
                                                parent.pending = Some(pending);
                                                true
                                            }
                                            Err(pending) => {
                                                parent.pending = Some(pending);
                                                false
                                            }
                                        }
                                    });
                                self.cleanup_native_activation(work);
                                if !resumed {
                                    return StepResult::internal_error(
                                        "initializer continuation lost its pending call",
                                    );
                                }
                                return StepResult::NativeSuspended(destination.id);
                            }
                        }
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
                Ok(NativePoll::Ready(Err(NativeFailure::Host(error)))) | Err(error) => {
                    self.cleanup_native_activation(work);
                    StepResult::Error(error)
                }
                Ok(NativePoll::Ready(Err(NativeFailure::Managed(exception)))) => {
                    self.fail_native_synchronized_entry(&work);
                    match work.resume_target.take() {
                        Some(InitializerResumeTarget::Invocation(invocation)) => drop(invocation),
                        Some(InitializerResumeTarget::NativeParent(destination)) => {
                            let abandoned = destination.segment == self.frame_stack.segment_id()
                                && self.call_state.native.last_mut().is_some_and(|parent| {
                                    if parent.id != destination.id {
                                        return false;
                                    }
                                    let Some(pending) = parent.pending.as_mut() else {
                                        return false;
                                    };
                                    if pending.destination != destination
                                        || !matches!(
                                            pending.stage,
                                            PendingCallStage::Initializing(_)
                                        )
                                    {
                                        return false;
                                    }
                                    pending.stage = PendingCallStage::InitializerFailed;
                                    true
                                });
                            if !abandoned {
                                self.cleanup_native_activation(work);
                                return StepResult::internal_error(
                                    "failed initializer lost its pending call",
                                );
                            }
                        }
                        None => {}
                    }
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
                            self.throw_from_native(exception)
                        }
                        Ok(_) => StepResult::internal_error("invalid native exception"),
                        Err(error) => StepResult::Error(error),
                    };
                    drop(exception);
                    self.cleanup_native_activation(work);
                    result
                }
                Ok(NativePoll::Pending(_)) => unreachable!(),
            })()),
        }
    }
    fn fetch_requested_call_operands(
        &mut self,
        work: &mut NativeActivation<'gc>,
    ) -> Result<Vec<StackValue<'gc>>, VmError> {
        let request = work
            .pending
            .as_ref()
            .and_then(|pending| match &pending.stage {
                PendingCallStage::Request(call) | PendingCallStage::Permitted(call) => Some(call),
                _ => None,
            })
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
            .and_then(|pending| match &pending.stage {
                PendingCallStage::Ready(call) => Some(&call.arguments),
                _ => None,
            })
            .ok_or_else(|| {
                dotnet_types::error::ExecutionError::InternalError(
                    "native call continuation was not committed".into(),
                )
            })?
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
        let (method, generics, argument_count, destination, request_stage, needs_initialization) = {
            let Some(pending) = work.pending.as_ref() else {
                return StepResult::internal_error("missing pending native call");
            };
            match &pending.stage {
                PendingCallStage::Request(call) => (
                    call.method.clone(),
                    call.generics.clone(),
                    call.arguments.len(),
                    pending.destination,
                    true,
                    true,
                ),
                PendingCallStage::Permitted(call) => (
                    call.method.clone(),
                    call.generics.clone(),
                    call.arguments.len(),
                    pending.destination,
                    true,
                    false,
                ),
                PendingCallStage::Ready(call) => (
                    call.method.clone(),
                    call.generics.clone(),
                    call.arguments.len(),
                    pending.destination,
                    false,
                    false,
                ),
                PendingCallStage::Initializing(_) => {
                    return StepResult::internal_error(
                        "initializer call resumed before completion",
                    );
                }
                PendingCallStage::InitializerFailed => {
                    return StepResult::internal_error("failed initialization resumed its call");
                }
                PendingCallStage::AwaitingChild(_) => {
                    return StepResult::internal_error(
                        "native call dispatched while awaiting its child",
                    );
                }
            }
        };
        let signature = method.signature();
        let string_constructor = method.method().name == ".ctor"
            && method.parent.has_type_name("System.String")
            && argument_count == signature.parameters.len();
        let expected =
            signature.parameters.len() + usize::from(signature.instance && !string_constructor);
        if argument_count != expected {
            return StepResult::internal_error("native call argument count mismatch");
        }

        if request_stage {
            let initialization = if needs_initialization {
                match self.method_initialization_target(&method, &generics) {
                    Ok(target) => target,
                    Err(error) => return StepResult::Error(error),
                }
            } else {
                None
            };
            if let Some(description) = initialization {
                let Some(pending) = work.pending.take() else {
                    return StepResult::internal_error("missing native call before initialization");
                };
                let pending = match pending.begin_initialization() {
                    Ok(pending) => pending,
                    Err(pending) => {
                        work.pending = Some(pending);
                        return StepResult::internal_error(
                            "native call changed before initialization",
                        );
                    }
                };
                work.pending = Some(pending);
                self.call_state.native.push(work);
                let result = self.initialize_type_then(
                    description,
                    &generics,
                    Some(InitializerResumeTarget::NativeParent(destination)),
                );
                if result == StepResult::Continue {
                    let Some(parent) = self
                        .call_state
                        .native
                        .iter_mut()
                        .rev()
                        .find(|activation| activation.id == destination.id)
                    else {
                        return StepResult::internal_error(
                            "completed initializer lost its native parent",
                        );
                    };
                    let Some(pending) = parent.pending.take() else {
                        return StepResult::internal_error(
                            "completed initializer lost its pending native call",
                        );
                    };
                    let resumed = match pending.finish_initialization() {
                        Ok(pending) => {
                            parent.pending = Some(pending);
                            true
                        }
                        Err(pending) => {
                            parent.pending = Some(pending);
                            false
                        }
                    };
                    if !resumed {
                        return StepResult::internal_error(
                            "completed initializer resumed the wrong call stage",
                        );
                    }
                    // The type became initialized between the preflight probe and claim.
                    return StepResult::NativeSuspended(destination.id);
                }
                return result;
            }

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
            let Some(pending) = work.pending.take() else {
                return StepResult::internal_error("missing native request at commitment");
            };
            let PendingCall {
                capture,
                destination,
                stage,
            } = pending;
            let (PendingCallStage::Request(call) | PendingCallStage::Permitted(call)) = stage
            else {
                work.pending = Some(PendingCall {
                    capture,
                    destination,
                    stage,
                });
                return StepResult::internal_error("native request changed before commitment");
            };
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
            work.pending = Some(PendingCall {
                capture,
                destination,
                stage: PendingCallStage::Ready(CommittedNativeCall {
                    method,
                    generics,
                    result: InvocationResultShape::from_has_result(
                        string_constructor || signature.return_type.1.is_some(),
                    ),
                    arguments,
                }),
            });
            self.call_state.native.push(work);
            #[cfg(test)]
            if COMMITTED_CALL_STOP_AFTER_TRANSFER.with(|stop| stop.replace(false)) {
                self.local.heap.needs_full_collect.set(true);
            }
            // Commitment is a distinct driver action; the next transition checks GC and abort.
            return StepResult::Continue;
        }

        if self.top_of_stack() != work.stack_height {
            return StepResult::internal_error("committed call changed its caller stack window");
        }
        let dispatch_values = match self.fetch_committed_call_operands(&mut work) {
            Ok(values) => values,
            Err(error) => return StepResult::Error(error),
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
        // Keep committed roots traced through callee selection and installation.
        self.call_state.native.push(work);
        let invocation_destination = dotnet_vm_data::FrameReturnDestination::Native(destination);
        let result = if string_constructor {
            self.dispatch_intrinsic_constructor(
                method,
                &generics,
                dotnet_vm_ops::effects::NativeConstructorKind::String,
                None,
            )
        } else {
            self.dispatch_resolved_method(
                method,
                generics,
                super::context::CallInvocation::call(invocation_destination),
            )
        };
        match result {
            StepResult::FramePushed if self.frame_stack.len() == depth + 1 => {
                if let Some(parent) = self
                    .call_state
                    .native
                    .iter_mut()
                    .rev()
                    .find(|activation| activation.id == id)
                    && let Some(pending) = parent.pending.take()
                {
                    parent.pending = match pending.await_child() {
                        Ok(pending) => Some(pending),
                        Err(pending) => {
                            parent.pending = Some(pending);
                            return StepResult::internal_error(
                                "installed child lost its ready native call",
                            );
                        }
                    };
                }
                StepResult::NativeSuspended(id)
            }
            StepResult::Continue => {
                let Some((has_return, base)) = self.native_return_contract(destination) else {
                    return StepResult::internal_error("stale native call destination");
                };
                self.complete_retained_invocation(
                    Some(FrameReturnDestination::Native(destination)),
                    base,
                    has_return,
                    None,
                )
            }
            StepResult::NativeSuspended(_) | StepResult::InvocationQueued => {
                if let Some(parent) = self
                    .call_state
                    .native
                    .iter_mut()
                    .rev()
                    .find(|activation| activation.id == id)
                    && let Some(pending) = parent.pending.take()
                {
                    parent.pending = match pending.await_child() {
                        Ok(pending) => Some(pending),
                        Err(pending) => {
                            parent.pending = Some(pending);
                            return StepResult::internal_error(
                                "native child lost its ready parent call",
                            );
                        }
                    };
                }
                result
            }
            StepResult::Yield
                if self.frame_stack.len() == depth
                    && self.call_state.native.last().is_some_and(|activation| {
                        activation.id == id && activation.pending.is_some()
                    }) =>
            {
                let mut activation = self.call_state.native.pop().expect("validated native call");
                if let Some(selected) = self.call_state.pending_sync_invocation.as_ref() {
                    let backend = &selected.backend;
                    let pending = activation.pending.as_ref().expect("validated pending call");
                    if backend.destination
                        != Some(dotnet_vm_data::FrameReturnDestination::Native(
                            pending.destination,
                        ))
                        || !matches!(&pending.stage, PendingCallStage::Ready(call)
                            if call.arguments.len() == backend.argument_count)
                        || backend.stack_base != activation.stack_height
                        || self.top_of_stack() != activation.stack_height
                    {
                        self.call_state.native.push(activation);
                        return StepResult::internal_error(
                            "selected native child continuation changed destination",
                        );
                    }
                    let Some(pending) = activation.pending.take() else {
                        self.call_state.native.push(activation);
                        return StepResult::internal_error(
                            "selected native child lost its pending call",
                        );
                    };
                    activation.pending = match pending.await_child() {
                        Ok(pending) => Some(pending),
                        Err(pending) => {
                            activation.pending = Some(pending);
                            self.call_state.native.push(activation);
                            return StepResult::internal_error(
                                "selected native child lost its committed operands",
                            );
                        }
                    };
                    self.call_state.native.push(activation);
                    return StepResult::Yield;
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
                && work
                    .pending
                    .as_ref()
                    .is_some_and(|pending| pending.capture && pending.destination == destination)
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
