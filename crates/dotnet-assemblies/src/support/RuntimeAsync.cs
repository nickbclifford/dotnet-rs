using System.Diagnostics;
using System.Runtime.CompilerServices;

namespace DotnetRs;

// The managed half of runtime-async (ECMA-335 augment, MethodImplAttributes.Async). The VM runs
// the IL of an async method as an ordinary callee. A caller that awaits it at once gets what the
// IL returns, and the VM calls Leave if the callee changed the thread's contexts. For any other
// caller the VM ends the call with one of the methods that return a task: Completed*, Faulted* or
// Activate*, by whether the IL returned, threw or suspended.
//
// An await of something that has not completed calls Suspend. The VM detaches the AsyncHelpers
// frame, the method's frame below it and the callers that await that one directly, each method into
// an opaque object of its own. If the outermost method owed its caller a task, Activate* gets the
// innermost object and creates the activation, which registers itself with the awaited operation.
// The task, its scheduling and the exception-to-task mapping belong to the activation's method
// builder. When the operation completes, the builder calls MoveNext, which runs the detached
// frames through Run, from the instruction after the Suspend call. If a method suspends again, the
// Run call that was running it returns the new object. RunCallees runs the methods that others wait
// for, innermost first, and decides after each where its caller goes on.
//
// The CLR has none of these frames, so every type here that can have one is hidden from stack
// traces. StackFrameHelper drops the ones at the end of a trace, which CoreLib would show.
[StackTraceHidden]
internal static class RuntimeAsync
{
    // Runs the invocation held by `frames`. The call returns what the method's IL returns, and
    // an exception the body does not handle propagates out of it. If the method suspends, this
    // call never returns: the VM makes the calling Run or RunVoid return the detached frames. If
    // another suspended method awaits this one, nothing runs and that caller returns `frames`.
    [MethodImpl(MethodImplOptions.InternalCall)]
    private static extern T Resume<T>(object frames);

    [MethodImpl(MethodImplOptions.InternalCall)]
    private static extern void ResumeVoid(object frames);

    // Runs the outermost method of an activation, if `frames` holds it, until it returns or
    // suspends. Returns null when it returned, with its result in `result`. Otherwise the
    // activation goes on with the object returned: `frames` itself if RunCallees has to run it, or
    // the one that now holds the suspended invocation. The VM relies on Resume being called from a
    // method of this shape.
    internal static object? Run<T>(object frames, out T result)
    {
        result = Resume<T>(frames);
        return null;
    }

    internal static object? RunVoid(object frames)
    {
        ResumeVoid(frames);
        return null;
    }

    // The same for an invocation that has a caller waiting for it. When the method returns,
    // `ready` is that caller's invocation, with the result in it.
    private static object? RunCallee(object frames, out object? ready)
    {
        ready = ResumeCallee(frames);
        return null;
    }

    [MethodImpl(MethodImplOptions.InternalCall)]
    private static extern object ResumeCallee(object frames);

    // Runs the methods in `frames` that other methods wait for, innermost first. Returns null
    // when `frames` holds the outermost method and Run can run it here. Otherwise the activation
    // has to go on with `frames` when the operation returned has completed.
    internal static Awaiting? RunCallees(ref object frames)
    {
        while (true)
        {
            var caller = CallerOf(frames);
            if (caller == null) return null;

            object? ready;
            try
            {
                var suspended = RunCallee(frames, out ready);
                if (suspended != null)
                {
                    frames = suspended;
                    return Suspended(suspended, caller);
                }
            }
            catch (Exception e)
            {
                ready = ThrowInto(caller, e);
                if (ready == null) throw;
            }

            frames = ready!;
            var elsewhere = ContinuingElsewhere.For(ready!);
            if (elsewhere != null) return elsewhere;
            RestoreContextOf(ready!);
        }
    }

    // What the innermost method of `suspended` waits for, after Run returned it. `RunCallees`
    // passes the caller that was suspended before.
    internal static Awaiting Suspended(object suspended, object? known = null)
    {
        // The methods that were running until now get back to the scheduler of the current task,
        // if it has one and they did not say ConfigureAwait(false).
        var caller = CallerOf(suspended);
        if (caller != known && TaskScheduler.Current != TaskScheduler.Default)
        {
            for (; caller != known; caller = CallerOf(caller!))
            {
                if (ContinuesOnCapturedContext(caller!))
                    SetSchedulerReturn(caller!, new SchedulerReturn());
            }
        }
        var awaiting = AwaitingOf(suspended);
        return ExecutionContext.IsFlowSuppressed() ? new UnflowedAwaiting(awaiting) : awaiting;
    }

    // Whether the suspended method `caller` awaits its callee without ConfigureAwait(false).
    [MethodImpl(MethodImplOptions.InternalCall)]
    private static extern bool ContinuesOnCapturedContext(object caller);

    // The suspended method that awaits the one in `frames` directly, or null.
    [MethodImpl(MethodImplOptions.InternalCall)]
    private static extern object? CallerOf(object frames);

    // Ends the await of `caller`, or of the first method above it that has a handler around its
    // await, with `exception`. Returns null if there is none; the exception is the activation's.
    [MethodImpl(MethodImplOptions.InternalCall)]
    private static extern object? ThrowInto(object caller, Exception exception);

    // The rest is about a caller in `ready`, whose callee has finished. The contexts are those it
    // had when it was suspended.

    // Its SchedulerReturn or, if it has none, its SynchronizationContext. Null if it awaits with
    // ConfigureAwait(false).
    [MethodImpl(MethodImplOptions.InternalCall)]
    internal static extern object? CapturedContextOf(object ready);

    [MethodImpl(MethodImplOptions.InternalCall)]
    private static extern void SetSchedulerReturn(object caller, SchedulerReturn value);

    [MethodImpl(MethodImplOptions.InternalCall)]
    internal static extern ExecutionContext? ExecutionContextOf(object ready);

    // Makes its execution context current, unless the flow is suppressed: then it goes on with
    // the one its callee left, as on the CLR.
    [MethodImpl(MethodImplOptions.InternalCall)]
    private static extern void RestoreContextOf(object ready);

    // Replaces the thread's execution context without notifying AsyncLocal handlers.
    [MethodImpl(MethodImplOptions.InternalCall)]
    internal static extern ExecutionContext? ExchangeExecutionContext(
        Thread thread, ExecutionContext? context);

    // Detaches the calling AsyncHelpers frame, the runtime-async method below it and the methods
    // that called that one directly. The call returns when the activation resumes the first two,
    // after `awaiting` has completed.
    [MethodImpl(MethodImplOptions.InternalCall)]
    internal static extern void Suspend(Awaiting awaiting);

    // The operation a suspended invocation is waiting for.
    [MethodImpl(MethodImplOptions.InternalCall)]
    private static extern Awaiting AwaitingOf(object suspended);

    // The same, or null if `Suspended` has something to do: another suspended method awaits that
    // one, or the flow of the execution context is suppressed. Most suspensions need no more.
    [MethodImpl(MethodImplOptions.InternalCall)]
    internal static extern Awaiting? SimpleAwaitingOf(object suspended);

    // Ends a directly called method that left the thread with other contexts than its caller had:
    // makes the caller's current again and returns the method's result in its place.
    private static T Leave<T>(
        T result, ExecutionContext? execution, SynchronizationContext? synchronization)
    {
        LeaveVoid(execution, synchronization);
        return result;
    }

    // The same without a result, for a method that returns nothing or ends with an exception. The
    // methods that return a task use it too.
    // The order is that of AsyncMethodBuilderCore.Start.
    internal static void LeaveVoid(
        ExecutionContext? execution, SynchronizationContext? synchronization)
    {
        SynchronizationContext.SetSynchronizationContext(synchronization);
        RestoreExecutionContext(execution);
    }

    // Runs CoreLib's ExecutionContext.RestoreInternal.
    [MethodImpl(MethodImplOptions.InternalCall)]
    private static extern void RestoreExecutionContext(ExecutionContext? execution);

    // The task of a method whose caller does not await it at once. The VM calls one of these in
    // place of the method's frame, with the contexts of the call. Completed* has an overload
    // without them for a method that left the thread with the same ones, which most do.
    //
    // Activate* registers the activation while the innermost method's contexts are current, because
    // the builder captures the execution context for the continuation.

    internal static Task<T> CompletedTaskOf<T>(T result) => Task.FromResult(result);

    internal static Task<T> CompletedTaskOf<T>(
        T result, ExecutionContext? execution, SynchronizationContext? synchronization)
    {
        LeaveVoid(execution, synchronization);
        return Task.FromResult(result);
    }

    internal static Task<T> FaultedTaskOf<T>(
        Exception exception, ExecutionContext? execution, SynchronizationContext? synchronization)
    {
        LeaveVoid(execution, synchronization);
        return FailedTask<T>(exception);
    }

    internal static Task<T> ActivateTaskOf<T>(
        object suspended, ExecutionContext? execution, SynchronizationContext? synchronization)
    {
        var activation = new AsyncActivation<T>(suspended);
        try
        {
            var awaiter = new AwaitingAwaiter(
                SimpleAwaitingOf(suspended) ?? Suspended(suspended));
            activation.Builder.AwaitUnsafeOnCompleted(ref awaiter, ref activation);
        }
        catch (Exception e)
        {
            activation.Builder.SetException(e);
        }

        LeaveVoid(execution, synchronization);
        return activation.Builder.Task;
    }

    internal static Task CompletedTask() => Task.CompletedTask;

    internal static Task CompletedTask(
        ExecutionContext? execution, SynchronizationContext? synchronization)
    {
        LeaveVoid(execution, synchronization);
        return Task.CompletedTask;
    }

    internal static Task FaultedTask(
        Exception exception, ExecutionContext? execution, SynchronizationContext? synchronization)
    {
        LeaveVoid(execution, synchronization);
        return FailedTask(exception);
    }

    internal static Task ActivateTask(
        object suspended, ExecutionContext? execution, SynchronizationContext? synchronization)
    {
        var activation = new AsyncActivation(suspended);
        try
        {
            var awaiter = new AwaitingAwaiter(
                SimpleAwaitingOf(suspended) ?? Suspended(suspended));
            activation.Builder.AwaitUnsafeOnCompleted(ref awaiter, ref activation);
        }
        catch (Exception e)
        {
            activation.Builder.SetException(e);
        }

        LeaveVoid(execution, synchronization);
        return activation.Builder.Task;
    }

    internal static ValueTask<T> CompletedValueTaskOf<T>(T result) => new ValueTask<T>(result);

    internal static ValueTask<T> CompletedValueTaskOf<T>(
        T result, ExecutionContext? execution, SynchronizationContext? synchronization)
    {
        LeaveVoid(execution, synchronization);
        return new ValueTask<T>(result);
    }

    internal static ValueTask<T> FaultedValueTaskOf<T>(
        Exception exception, ExecutionContext? execution, SynchronizationContext? synchronization)
    {
        LeaveVoid(execution, synchronization);
        return new ValueTask<T>(FailedTask<T>(exception));
    }

    internal static ValueTask<T> ActivateValueTaskOf<T>(
        object suspended, ExecutionContext? execution, SynchronizationContext? synchronization)
    {
        var activation = new AsyncValueTaskActivation<T>(suspended);
        try
        {
            var awaiter = new AwaitingAwaiter(
                SimpleAwaitingOf(suspended) ?? Suspended(suspended));
            activation.Builder.AwaitUnsafeOnCompleted(ref awaiter, ref activation);
        }
        catch (Exception e)
        {
            activation.Builder.SetException(e);
        }

        LeaveVoid(execution, synchronization);
        return activation.Builder.Task;
    }

    internal static ValueTask CompletedValueTask() => default;

    internal static ValueTask CompletedValueTask(
        ExecutionContext? execution, SynchronizationContext? synchronization)
    {
        LeaveVoid(execution, synchronization);
        return default;
    }

    internal static ValueTask FaultedValueTask(
        Exception exception, ExecutionContext? execution, SynchronizationContext? synchronization)
    {
        LeaveVoid(execution, synchronization);
        return new ValueTask(FailedTask(exception));
    }

    internal static ValueTask ActivateValueTask(
        object suspended, ExecutionContext? execution, SynchronizationContext? synchronization)
    {
        var activation = new AsyncValueTaskActivation(suspended);
        try
        {
            var awaiter = new AwaitingAwaiter(
                SimpleAwaitingOf(suspended) ?? Suspended(suspended));
            activation.Builder.AwaitUnsafeOnCompleted(ref awaiter, ref activation);
        }
        catch (Exception e)
        {
            activation.Builder.SetException(e);
        }

        LeaveVoid(execution, synchronization);
        return activation.Builder.Task;
    }

    // The builder maps an OperationCanceledException to a canceled task that keeps the exception and
    // its token, which Task.FromCanceled does not. For any other exception it would make a
    // Task<VoidTaskResult> where the CLR has a Task.
    private static Task FailedTask(Exception exception)
    {
        if (exception is not OperationCanceledException) return Task.FromException(exception);
        var builder = AsyncTaskMethodBuilder.Create();
        builder.SetException(exception);
        return builder.Task;
    }

    private static Task<T> FailedTask<T>(Exception exception)
    {
        if (exception is not OperationCanceledException) return Task.FromException<T>(exception);
        var builder = AsyncTaskMethodBuilder<T>.Create();
        builder.SetException(exception);
        return builder.Task;
    }
}

// An awaited operation that has not completed, with the awaiter's own way of scheduling a
// continuation.
internal abstract class Awaiting
{
    internal abstract void OnCompleted(Action continuation);

    internal static Awaiting Notify<TAwaiter>(TAwaiter awaiter)
        where TAwaiter : INotifyCompletion => new NotifyAwaiting<TAwaiter>(awaiter);

    internal static Awaiting Critical<TAwaiter>(TAwaiter awaiter)
        where TAwaiter : ICriticalNotifyCompletion => new CriticalAwaiting<TAwaiter>(awaiter);
}

[StackTraceHidden]
internal sealed class NotifyAwaiting<TAwaiter>(TAwaiter awaiter) : Awaiting
    where TAwaiter : INotifyCompletion
{
    private TAwaiter _awaiter = awaiter;

    internal override void OnCompleted(Action continuation) => _awaiter.OnCompleted(continuation);
}

[StackTraceHidden]
internal sealed class CriticalAwaiting<TAwaiter>(TAwaiter awaiter) : Awaiting
    where TAwaiter : ICriticalNotifyCompletion
{
    private TAwaiter _awaiter = awaiter;

    internal override void OnCompleted(Action continuation) =>
        _awaiter.UnsafeOnCompleted(continuation);
}

// The place where a suspended caller goes on when its callee has finished in another. The rules
// are those of CoreCLR's QueueContinuationFollowUpActionIfNecessary.
[StackTraceHidden]
internal abstract class ContinuingElsewhere : Awaiting
{
    private ExecutionContext? _current;
    private bool _unflowed;

    // Null if the caller in `ready` can go on here.
    internal static ContinuingElsewhere? For(object ready)
    {
        ContinuingElsewhere elsewhere;
        var captured = RuntimeAsync.CapturedContextOf(ready);
        if (captured is SchedulerReturn scheduler)
        {
            elsewhere = scheduler;
        }
        else if (IsSpecific(captured))
        {
            if (captured == SynchronizationContext.Current) return null;
            elsewhere = new ContextReturn((SynchronizationContext)captured!);
        }
        else
        {
            if (!IsSpecific(SynchronizationContext.Current)
                && TaskScheduler.Current == TaskScheduler.Default) return null;
            elsewhere = new PoolReturn();
        }

        // The builder captures the thread's execution context for the continuation, and that has
        // to be the caller's. The callee's is current again before anything else runs.
        elsewhere._current = RuntimeAsync.ExchangeExecutionContext(
            Thread.CurrentThread, RuntimeAsync.ExecutionContextOf(ready));
        elsewhere._unflowed = ExecutionContext.IsFlowSuppressed();
        return elsewhere;
    }

    private static bool IsSpecific(object? context) =>
        context != null && context.GetType() != typeof(SynchronizationContext);

    internal sealed override void OnCompleted(Action continuation)
    {
        RuntimeAsync.ExchangeExecutionContext(Thread.CurrentThread, _current);
        _current = null;
        Continue(_unflowed ? UnflowedAwaiting.Restoring(continuation) : continuation);
    }

    private protected abstract void Continue(Action continuation);
}

[StackTraceHidden]
internal sealed class ContextReturn(SynchronizationContext context) : ContinuingElsewhere
{
    private protected override void Continue(Action continuation) =>
        context.Post(static state => ((Action)state!)(), continuation);
}

[StackTraceHidden]
internal sealed class PoolReturn : ContinuingElsewhere
{
    private protected override void Continue(Action continuation) =>
        ThreadPool.UnsafeQueueUserWorkItem(
            static continuation => continuation(), continuation, preferLocal: true);
}

// A task's awaiter captures the current scheduler when it is given a continuation, and goes back
// to it when the task completes. This one is completed when the caller can go on.
[StackTraceHidden]
internal sealed class SchedulerReturn : ContinuingElsewhere
{
    private readonly TaskCompletionSource _reached = new();
    private Action? _continuation;

    internal SchedulerReturn()
    {
        // The awaiter would prefer a synchronization context, which here is the innermost
        // method's and not the caller's.
        var context = SynchronizationContext.Current;
        SynchronizationContext.SetSynchronizationContext(null);
        _reached.Task.GetAwaiter().UnsafeOnCompleted(() => _continuation!());
        SynchronizationContext.SetSynchronizationContext(context);
    }

    private protected override void Continue(Action continuation)
    {
        _continuation = continuation;
        _reached.SetResult();
    }
}

// The operation of a method that suppressed the flow of its execution context. The builder then
// captures none, and resumes the activation without saving the contexts of the thread that
// completed the operation. The CLR gives them back in this case too.
[StackTraceHidden]
internal sealed class UnflowedAwaiting(Awaiting awaiting) : Awaiting
{
    internal override void OnCompleted(Action continuation) =>
        awaiting.OnCompleted(Restoring(continuation));

    internal static Action Restoring(Action continuation) => () =>
    {
        // ExecutionContext.Capture would hide a context whose flow is suppressed.
        var thread = Thread.CurrentThread;
        var execution = RuntimeAsync.ExchangeExecutionContext(thread, null);
        RuntimeAsync.ExchangeExecutionContext(thread, execution);
        var synchronization = SynchronizationContext.Current;
        continuation();
        RuntimeAsync.LeaveVoid(execution, synchronization);
    };
}

// Presents an Awaiting to a method builder, which then schedules the activation exactly as it
// schedules a compiler-generated state machine: the builder captures the execution context and
// the continuation it passes here runs MoveNext under it.
// The attribute is on the methods because on this struct it made each suspension 2% slower.
internal readonly struct AwaitingAwaiter(Awaiting awaiting) : ICriticalNotifyCompletion
{
    [StackTraceHidden]
    public void OnCompleted(Action continuation) => awaiting.OnCompleted(continuation);

    [StackTraceHidden]
    public void UnsafeOnCompleted(Action continuation) => awaiting.OnCompleted(continuation);
}

// The activations differ only in the builder they complete. The builders share no interface, and
// this runs for every activation, so what the four have in common is repeated. Each way to share
// it was measured: a struct field made every activation more expensive to allocate, and a method
// for the two branches after Run made every suspension 1.3% slower.
//
// The first branch is a suspension of what Run was running. In the second, Run ran nothing
// because the invocation has a caller; RunCallees leaves the outermost method for Run.
[StackTraceHidden]
internal sealed class AsyncActivation<T>(object frames) : IAsyncStateMachine
{
    internal AsyncTaskMethodBuilder<T> Builder = AsyncTaskMethodBuilder<T>.Create();

    // The invocation to run next: what the latest suspension produced, or a caller to go on with. Written before the awaited operation can call MoveNext again.
    private object _frames = frames;

    public void MoveNext()
    {
        T result;
        try
        {
            object? next;
            while ((next = RuntimeAsync.Run(_frames, out result)) != null)
            {
                Awaiting? awaiting;
                if (next != _frames)
                {
                    _frames = next;
                    awaiting = RuntimeAsync.SimpleAwaitingOf(next)
                        ?? RuntimeAsync.Suspended(next);
                }
                else
                {
                    awaiting = RuntimeAsync.RunCallees(ref _frames);
                    if (awaiting == null) continue;
                }

                var awaiter = new AwaitingAwaiter(awaiting);
                var self = this;
                Builder.AwaitUnsafeOnCompleted(ref awaiter, ref self);
                return;
            }
        }
        catch (Exception e)
        {
            Builder.SetException(e);
            return;
        }

        Builder.SetResult(result);
    }

    public void SetStateMachine(IAsyncStateMachine stateMachine) { }
}

[StackTraceHidden]
internal sealed class AsyncActivation(object frames) : IAsyncStateMachine
{
    internal AsyncTaskMethodBuilder Builder = AsyncTaskMethodBuilder.Create();

    private object _frames = frames;

    public void MoveNext()
    {
        try
        {
            object? next;
            while ((next = RuntimeAsync.RunVoid(_frames)) != null)
            {
                Awaiting? awaiting;
                if (next != _frames)
                {
                    _frames = next;
                    awaiting = RuntimeAsync.SimpleAwaitingOf(next)
                        ?? RuntimeAsync.Suspended(next);
                }
                else
                {
                    awaiting = RuntimeAsync.RunCallees(ref _frames);
                    if (awaiting == null) continue;
                }

                var awaiter = new AwaitingAwaiter(awaiting);
                var self = this;
                Builder.AwaitUnsafeOnCompleted(ref awaiter, ref self);
                return;
            }
        }
        catch (Exception e)
        {
            Builder.SetException(e);
            return;
        }

        Builder.SetResult();
    }

    public void SetStateMachine(IAsyncStateMachine stateMachine) { }
}

[StackTraceHidden]
internal sealed class AsyncValueTaskActivation<T>(object frames) : IAsyncStateMachine
{
    internal AsyncValueTaskMethodBuilder<T> Builder = AsyncValueTaskMethodBuilder<T>.Create();

    // The invocation to run next: what the latest suspension produced, or a caller to go on with. Written before the awaited operation can call MoveNext again.
    private object _frames = frames;

    public void MoveNext()
    {
        T result;
        try
        {
            object? next;
            while ((next = RuntimeAsync.Run(_frames, out result)) != null)
            {
                Awaiting? awaiting;
                if (next != _frames)
                {
                    _frames = next;
                    awaiting = RuntimeAsync.SimpleAwaitingOf(next)
                        ?? RuntimeAsync.Suspended(next);
                }
                else
                {
                    awaiting = RuntimeAsync.RunCallees(ref _frames);
                    if (awaiting == null) continue;
                }

                var awaiter = new AwaitingAwaiter(awaiting);
                var self = this;
                Builder.AwaitUnsafeOnCompleted(ref awaiter, ref self);
                return;
            }
        }
        catch (Exception e)
        {
            Builder.SetException(e);
            return;
        }

        Builder.SetResult(result);
    }

    public void SetStateMachine(IAsyncStateMachine stateMachine) { }
}

[StackTraceHidden]
internal sealed class AsyncValueTaskActivation(object frames) : IAsyncStateMachine
{
    internal AsyncValueTaskMethodBuilder Builder = AsyncValueTaskMethodBuilder.Create();

    private object _frames = frames;

    public void MoveNext()
    {
        try
        {
            object? next;
            while ((next = RuntimeAsync.RunVoid(_frames)) != null)
            {
                Awaiting? awaiting;
                if (next != _frames)
                {
                    _frames = next;
                    awaiting = RuntimeAsync.SimpleAwaitingOf(next)
                        ?? RuntimeAsync.Suspended(next);
                }
                else
                {
                    awaiting = RuntimeAsync.RunCallees(ref _frames);
                    if (awaiting == null) continue;
                }

                var awaiter = new AwaitingAwaiter(awaiting);
                var self = this;
                Builder.AwaitUnsafeOnCompleted(ref awaiter, ref self);
                return;
            }
        }
        catch (Exception e)
        {
            Builder.SetException(e);
            return;
        }

        Builder.SetResult();
    }

    public void SetStateMachine(IAsyncStateMachine stateMachine) { }
}
