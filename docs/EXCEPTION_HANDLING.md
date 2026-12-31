# Exception Handling

This document describes the structured exception handling (SEH) system in `dotnet-rs`, which implements the ECMA-335 exception model.

## Overview

Exception handling is split across four crates:

- **`dotnet-vm-data`** (`crates/dotnet-vm-data/src/exceptions.rs`): Exception data types — `ExceptionState`, `ProtectedSection`, `Handler`, `HandlerKind`, `HandlerAddress`, `ManagedException`, `SearchState`, `FilterState`, `UnwindState`, `UnwindTarget`.
- **`dotnet-vm-ops`** (`crates/dotnet-vm-ops/src/ops.rs`): Base operation and context traits used by the exception engine.
- **`dotnet-exceptions`** (`crates/dotnet-exceptions/src/lib.rs`): The `ExceptionHandlingSystem` with the two-pass search/unwind state machine. Depends on `dotnet-vm-ops` for base traits and on `dotnet-vm-data` for exception data.
- **`dotnet-vm`** (`crates/dotnet-vm/src/dispatch/mod.rs`, `crates/dotnet-vm/src/stack/context.rs`, `crates/dotnet-vm/src/stack/context_ops.rs`, `crates/dotnet-vm/src/stack/exception_ops_impl.rs`, `crates/dotnet-vm/src/stack/native_effects.rs`): Runtime integration points that drive `ExceptionState` transitions and invoke `dotnet-exceptions`.

The system handles `try`/`catch`/`finally`/`fault`/`filter` blocks and coordinates with the call stack for two-pass exception processing (search phase, then unwind phase).

The synchronous throw operations and native-effects adapter initialize private exception string
fields through `VesContext::initialize_exception_string`: newly allocated strings are registered
before the write, an empty message leaves `_message` unset, and absent fields are skipped. A
present `_paramName` must be an object-reference slot. Exceptions that the VM allocates without
running a constructor (`allocate_exception`) also get the `HResult` that the constructor would have
stored. Exception-state transitions remain separate
from native effect construction, and metadata failures remain host errors.

## State Machine

The core type is `ExceptionState`, an enum with these transitions:

```
None → Throwing → Searching → Filtering (optional) → Unwinding → ExecutingHandler → None
```

### States

- **`None`**: No active exception.
- **`Throwing(ObjectRef, bool)`**: An exception has been thrown. The `bool` indicates whether to preserve the existing stack trace (for `rethrow`).
- **`Searching(SearchState)`**: First pass — walking handlers in the current and parent frames to find a matching `catch` or `filter`. Tracks a `HandlerAddress` cursor.
- **`Filtering(FilterState)`**: Executing a filter clause to decide if it handles the exception. The filter runs user code and produces an `endfilter` result.
- **`Unwinding(UnwindState)`**: Second pass — executing `finally`/`fault` blocks encountered between the throw site and the target handler. Tracks an `UnwindTarget`.
- **`ExecutingHandler(UnwindState)`**: The unwind is running managed code and goes on when it finishes: a `finally` or `fault` handler, or a call such as the unhandled-exception notifier or `RuntimeAsync.LeaveVoid` (`UnwindStep`). A `catch` handler runs with the state back at `None`, or at the outer unwind that was suspended.

### Two-Pass Flow and State Transitions

```mermaid
flowchart LR
    N[None] -->|throw/rethrow opcode returns StepResult::Exception| T[Throwing]
    T -->|begin_throwing seeds search\nStepResult::Exception| S[Searching]

    S -->|matching catch found\nStepResult::Exception| U[Unwinding]
    S -->|matching filter found\nStepResult::Exception| F[Filtering]
    F -->|endfilter(1)\nStepResult::Exception| U
    F -->|endfilter(0)\nStepResult::Exception| S

    U -->|finally/fault execution\nStepResult::Exception| H[ExecutingHandler]
    H -->|endfinally/leave/ret may continue unwind\nStepResult::Exception| U
    U -->|handler reached or leave target reached\nstate updated, resume dispatch| N

    S -->|no handler: call the unhandled-exception notifier| H
    S -->|no handler and no System.AppContext| U
    U -->|unhandled unwind complete| M[StepResult::MethodThrew]
```

### `ExceptionState` and `StepResult` Relationship

`ExceptionHandlingSystem::handle_exception` is intentionally conservative: while driving `Throwing`, `Searching`, and `Unwinding`, it primarily returns `StepResult::Exception` so the dispatch loop re-enters exception handling after each state mutation (instead of batching normal instruction execution). `StepResult::MethodThrew` is emitted when the unwind to `UnwindTarget::Unhandled` has run the thread's `finally` and `fault` blocks. `StepResult::Return` is used in the frame-exit unwind (`UnwindTarget::FrameExit`) to finish frame returns through the normal return machinery. It also returns `StepResult::Yield` after it has delivered an exception to a native caller, and `StepResult::Error` for host failures. For `None`, `Filtering` and `ExecutingHandler` it just returns `StepResult::Exception`; the driver's `DriverAction::select` only routes `Throwing`, `Searching` and `Unwinding` to it. `StepResult::Continue` is not emitted by the core exception state machine; it appears only while normal instruction dispatch is executing code in `Filtering` or `ExecutingHandler` states.

### Key Types

- **`HandlerAddress`**: Cursor into the handler search space — tracks `frame_index`, `section_index` (index into the frame's `exceptions`/`ProtectedSection` list), and `handler_index`.
- **`UnwindTarget`**: Where unwinding should stop — a `Handler(HandlerAddress)`, an `Instruction(usize)` (for `leave` targets), `Native { caller, destination }` for an exception captured by a native caller, `Task(FrameAddress)` for an exception that ends in the task of a runtime-async method, `FrameExit` for a `ret` from inside protected regions, `Filter` for an exception that left the active filter, or `Unhandled` for an exception that no handler takes: the frames of the thread unwind, and it ends.
- **`SavedHandlerUnwind`**: An unwind suspended while its `finally`/`fault` handler, or the call that gives back the contexts of a directly called runtime-async method, runs nested control flow. `UnwindStep` says which. The saved states form the `ThreadContext::handler_unwinds` stack. While a filter runs, the stack has only the unwinds that the filter started.
- **`ProtectedSection`**: A try region with its associated handlers, parsed from metadata.
- **`Handler`**: A single handler block with offset, length, and `HandlerKind`.
- **`HandlerKind`**: `Catch(ConcreteType)`, `Filter { clause_offset }`, `Finally`, `Fault`.
- **`ManagedException`**: Extracted exception info (type name, message, stack trace) for display, built by `dotnet_exceptions::extract_managed_exception`.

## Key Methods on `ExceptionHandlingSystem`

- **`handle_exception`** (`crates/dotnet-exceptions/src/lib.rs`): State dispatcher for `ExceptionState`. Called from `VesContext::handle_exception` in `crates/dotnet-vm/src/stack/context.rs`, which is invoked by `ExecutionEngine::step`/`run` in `crates/dotnet-vm/src/dispatch/mod.rs`.
- **`begin_throwing`** (`crates/dotnet-exceptions/src/lib.rs`): Captures stack trace text (including intrinsic context), preserves existing traces for `rethrow`, records a running filter in `SearchState::nested_filter`, and seeds `Searching(SearchState)` with a `HandlerAddress` cursor.
- **`search_for_handler`** (`crates/dotnet-exceptions/src/lib.rs`): Scans `frame.state.info_handle.exceptions` across frames, transitions to `Unwinding` for matching catches, transitions to `Filtering` for filter clauses (suspending stacks), stops at a runtime-async body whose caller needs a task as at a `catch (Exception)` around the call, and when no handler is found calls `ctx.notify_unhandled()`, which installs a call of `DotnetRs.Process.NotifyUnhandledException` to raise `AppDomain.UnhandledException`. The unwind to `UnwindTarget::Unhandled` starts when that call returns, or at once if the core library has no `System.AppContext`. A thrown object that does not derive from `Exception` never reaches the search: `ExceptionOps::throw` wraps it in a `RuntimeWrappedException` first.
- **`unwind`** (`crates/dotnet-exceptions/src/lib.rs`): Executes `finally`/`fault` handlers while exiting protected sections, pops frames via `ctx.unwind_frame()`, calls `RuntimeAsync.LeaveVoid` after popping a directly called runtime-async method that changed the thread's contexts, and finally jumps to the handler start (`UnwindTarget::Handler`), a `leave` target (`UnwindTarget::Instruction`), gives the caller a faulted task (`UnwindTarget::Task`, through `ctx.fault_task()`), ends the filter that an exception left (`UnwindTarget::Filter`), or reports an unhandled exception (`UnwindTarget::Unhandled`).

## Non-Obvious Connections

### Exceptions in a runtime-async method that owes a task
- The body's frame has the receiver `AsyncReceiver::Task` (`crates/dotnet-vm-data/src/stack.rs`). An exception that its own handlers let through ends there, so no filter or handler of the caller sees it. After the body's `finally` blocks have run, `VesContext::fault_task` (`crates/dotnet-vm/src/stack/runtime_async.rs`) removes the frame and calls `RuntimeAsync.Faulted*`, which restores the thread's contexts and returns the task ([plan 43](plans/43-deferred-activation.md#an-exception)).
- It does not use `unwind_frame`, which also retires the native activation that called the body. That activation (`MethodInfo.Invoke`, for example) receives the task.
- An unwind that was running a `finally` block or an `AsyncLocal` handler in a frame below goes on after the task was delivered.
- A body that the VM rejects, for a `jmp` for example, gets a frame without handlers in which the exception is raised at once. The task is faulted, and the trace names the body.
- An object that is not an `Exception` passes the body and reaches the caller.

### Exceptions in a suspended runtime-async chain
- Methods that awaited each other directly and were suspended have no frames, so an exception that ends one of them after it was resumed cannot unwind into its caller. `RuntimeAsync.ThrowInto` (`throw_into_caller`, `crates/dotnet-vm/src/stack/runtime_async.rs`) finds the first suspended caller whose await is inside a protected region, adds a trace frame for each one it passes, and rebuilds only that caller, with the exception thrown at its await. Callers that are passed are not resumed, on their own context or any other, as on CoreCLR. If there is none, the exception faults the task ([plan 42](plans/42-direct-async-calls.md#suspension)).
- As a result a `catch when` filter runs before the `finally` blocks of a callee that did not suspend and after those of one that did.

### Integration with Dispatch Loop (`dispatch/mod.rs`)
- `ExecutionEngine::step` (`crates/dotnet-vm/src/dispatch/mod.rs`) first resumes a runnable native activation, then checks `ExceptionState` before normal instruction dispatch. If an exception is in `Throwing`, `Searching` or `Unwinding`, it routes to `VesContext::handle_exception()` (see [Dispatch Flow](DELEGATES_AND_DISPATCH.md#executionenginestep)).
- Instruction handlers signal exceptions with `StepResult::Exception` (not `StepResult::Throw`). The throw/rethrow opcodes in `crates/dotnet-vm/src/instructions/exceptions.rs` call `ExceptionOps`, and `VesContext` updates `ExceptionState::Throwing` in `crates/dotnet-vm/src/stack/exception_ops_impl.rs`.

### Integration with Call Stack
- `ProtectedSection` data is parsed by `dotnet_exceptions::parse` during method-info construction in `crates/dotnet-vm/src/lib.rs` (`build_method_info`) and stored on each frame in `MethodInfo::exceptions`.
- `StackFrame`, `FrameStack`, and `BasePointer` are defined in `dotnet-vm-data/src/stack.rs` and imported from `dotnet-vm-data` directly.
- Frame unwinding during exception handling must properly clean up the evaluation stack — `BasePointer` tracks where each frame's stack values begin.
- A handler starts with an empty evaluation stack, plus the exception object for a `catch` or filter; the target of a `leave` starts with an empty one. `jump_with_empty_stack` (`crates/dotnet-exceptions/src/lib.rs`) does this for every handler kind and for `leave`: it sets the frame's instruction pointer, resets `stack_height` and truncates the evaluation stack to the frame's base. The two have to agree, because a call from the handler checks them (`invocation_destination_for_count`). Before a filter starts, `suspend_for_filter` has moved the frame's operands to the `SuspendedFilter`, and `endfilter` puts them back.
- `VesContext::unwind_frame` (`crates/dotnet-vm/src/stack/context.rs`) is called during unwind to pop a frame: it retires the native activations of the popped frame and of its caller (`unwind_native_at`), releases a synchronized method's lock, clears the finalizer flag, clears the evaluation stack from the frame's argument base and drops the frame. For a runtime-async body that changed the thread's contexts it returns the ones to restore.

### Native boundaries
- Transparent search does not poll a parked native future; handlers in the child leave it alive, while an unwind across the boundary drops it after the child cleanup handlers. `unwind` retires the native activations of a frame (`retire_native_calls`) before it runs a handler of that frame: an activation that is still there checks that its call site is current, and the handler moves the instruction pointer. An activation can still be there without a child frame, for example when the initializer that runs before the target of `MethodInfo.Invoke` with `DoNotWrapExceptions` fails. A capturing call stops search at its boundary, unwinds the child and copies the exception into the waiting activation's root set. Its future resumes before outer filters can run; a throw from that future starts a new search. An active filter or handler context is restored when capture completes. Type initialization is effect-based for every trigger (field access, `newobj`, method dispatch and `RuntimeHelpers.RunClassConstructor`): `VmEffects::ensure_initialized` / `initialize_type_then` (retaining any committed invocation) run the `.cctor` as a captured child and wrap its failure as `TypeInitializationException` before resuming outer search (see [Initializer failures](TYPE_RESOLUTION_AND_CACHING.md#initializer-failures)). Reflection invocation (`crates/dotnet-intrinsics-reflection/src/methods.rs`) also captures through `try_call` to wrap target exceptions in `TargetInvocationException`, unless `DoNotWrapExceptions` is set. `DynamicMethod` frames are ordinary frames whose `ProtectedSection`s come from the emitted body.

### Filter Execution
- In `search_for_handler` (`crates/dotnet-exceptions/src/lib.rs`), filter handlers transition to `ExceptionState::Filtering`, call `suspend_for_filter`, which moves the frames above the filter's frame, their operand slots and the `FilterState` into one `SuspendedFilter` record on the `FrameStack`, with all of `handler_unwinds`, and the native activations above it into `CallState::suspended_native`, set the filter IP, and push the exception object as filter input.
- The unwinds of the filter's own frame and of the frames below it are set aside too, although those frames stay. A filter can run while a `finally` or `fault` block is running, and a `leave`, a `catch` or the end of a `finally` in the methods that it calls must not go on with one of those blocks. The unwinds of the suspended frames cannot stay either: `UnwindStep` names a frame by index, and the methods that the filter calls get the same indices. All of them come back with the frames when the filter accepts, declines or throws, and the unwind that follows discards those of the frames it removes.
- Finalizers run in their own `ThreadContext`; the parked caller's exception state and native
  activations remain traced and cannot participate in finalizer exception search.
- The `endfilter` opcode (`crates/dotnet-vm/src/instructions/exceptions.rs`) calls `ExceptionOps::endfilter` (`crates/dotnet-vm/src/stack/exception_ops_impl.rs`), which calls `resume_from_filter` to put that record and its native activations back and continues either unwinding (`result == 1`) or searching (`result == 0`).
- This means the dispatch loop must handle re-entrant exception states.

### Known Edge Cases

- **Stack overflow is not a managed exception**: a call that would push the frame stack past `MAX_CALL_DEPTH` (100,000 frames per execution segment, checked in `install_invocation_frame`) returns the host error `ExecutionError::StackOverflow`. It never enters the exception state machine, so no handler, filter or `finally` runs; see [Compatibility Notes](COMPATIBILITY.md#remaining-boundaries).
- **Nested exceptions while already handling another exception**: `begin_throwing` preempts the current exception mode and starts a new `Searching` phase for the new exception. While a filter is running, whatever the mode was, the filter's state is carried in `SearchState::nested_filter` so that the interrupted search can resume if the new exception is not handled inside the filter.
- **Exceptions thrown inside `finally`/`fault` handlers**: when a `throw` happens while `ExecutingHandler` is running, the VM transitions to `Throwing` for the new exception and starts a new search/unwind sequence; the new exception becomes the active one.
- **Exceptions thrown inside filters**: filter execution runs with suspended upper frames/stacks. If an exception escapes the filter and is unhandled, `search_for_handler` starts an unwind to `UnwindTarget::Filter`, which removes the frames that the filter called and runs their `finally` and `fault` blocks. The frame that owns the filter is not left, so none of its handlers run: the blocks around the filter protect the original exception and run once, when that one unwinds. `complete_nested_filter_unwind` then restores the suspended state and resumes searching for the original exception after the filter handler.

### `leave` Instruction
- The `leave` instruction (used to exit try/catch blocks) triggers the unwind mechanism to run finally blocks, even though no exception is active. It uses `UnwindTarget::Instruction` instead of `UnwindTarget::Handler`.

### Rethrow Semantics
- The `rethrow` instruction (ECMA-335 §III.4.24) is used within a catch handler to re-propagate the caught exception. Unlike the `throw` instruction, which resets the exception's stack trace to the current execution point, `rethrow` MUST preserve the original stack trace of the exception object.
- In `dotnet-rs`, this is handled by the `bool` parameter in `ExceptionState::Throwing(ObjectRef, bool)`, set by `throw()`/`rethrow()` in `crates/dotnet-vm/src/stack/exception_ops_impl.rs`.
- When `throw` is called, it passes `false`, causing `begin_throwing` to generate and write a new stack trace string to the `_stackTraceString` field of the exception object. Each native boundary contributes a synthetic frame with its method, native identity and call-site IP.
- When `rethrow` is called, it passes `true`. `begin_throwing` will then check if the exception object already contains a stack trace. If it does, it skips generating a new one, thereby preserving the original trace from the initial throw site.
- Besides the string, `dotnet_exceptions::trace` keeps the frames an exception has passed in an opaque object in CoreLib's `_stackTrace` field, which `new StackTrace(exception)` and `Exception.TargetSite` read. The search adds each frame it visits. A rethrow extends the same record, and a record restored by `ExceptionDispatchInfo` is continued after the captured frames.

### Interaction with Delegates
- Multicast targets run as separate calls through native effects; see [Delegates ↔ Exception Handling](DELEGATES_AND_DISPATCH.md#delegates--exception-handling).

## Implementation Details

### Metadata Parsing (`parse`)

`dotnet_exceptions::parse` (`crates/dotnet-exceptions/src/lib.rs`) converts `dotnetdll::body::Exception` metadata rows into runtime `ProtectedSection`/`Handler` structures used by each `MethodInfo` frame. For each metadata row, it reads `try_offset`/`try_length` and `handler_offset`/`handler_length` and normalizes them into half-open ranges (`start..start+length`) over instruction offsets. It maps `ExceptionKind::TypedException` to `HandlerKind::Catch` via `ResolutionOps::make_concrete`, maps `ExceptionKind::Filter { offset }` to `HandlerKind::Filter { clause_offset }`, and passes through `Finally`/`Fault` directly. Handlers are grouped by identical try-range into a single `ProtectedSection`, then sorted inner-most-first (`Reverse(try_start)`, then `try_end`) so search prefers the most specific protected region before outer regions.
