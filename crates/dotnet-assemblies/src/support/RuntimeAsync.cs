using System.Diagnostics;
using System.Runtime.CompilerServices;

namespace DotnetRs;

// The managed half of runtime-async (ECMA-335 augment, MethodImplAttributes.Async). The VM turns
// the invocation of an async method into a call to the Start method for its return type, passing
// the invocation as an opaque object. The activation runs the method's IL through Run; the task,
// its scheduling and the exception-to-task mapping belong to the method builders.
//
// An await of something that has not completed calls Suspend. The VM detaches the method's frame
// and the AsyncHelpers frame above it into a new opaque object, and the Run call that was running
// them returns that object. The activation registers itself with the awaited operation and
// returns; when the operation completes, the builder calls MoveNext again, which runs the
// detached frames from the instruction after the Suspend call.
//
// A method that another async method awaits at once has none of this: the VM runs its IL as an
// ordinary callee and calls Leave if it changed the thread's contexts. If such a callee suspends,
// Suspend detaches its callers too, each into an object of its own. The activation then belongs
// to the whole chain: RunCallees runs the methods that others wait for, innermost first, and
// decides after each where its caller goes on.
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

    // The same without a result, for a method that returns nothing or ends with an exception.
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

    internal static Task<T> StartTaskOf<T>(object frames)
    {
        var activation = new AsyncActivation<T>(frames);
        activation.Builder.Start(ref activation);
        return activation.Builder.Task;
    }

    internal static Task StartTask(object frames)
    {
        var activation = new AsyncActivation(frames);
        activation.Builder.Start(ref activation);
        return activation.Builder.Task;
    }

    // The value task holds the result of a method that returned without suspending; the builder
    // creates a task only for a suspension or an exception.
    internal static ValueTask<T> StartValueTaskOf<T>(object frames)
    {
        var activation = new AsyncValueTaskActivation<T>(frames);
        activation.Builder.Start(ref activation);
        return activation.Builder.Task;
    }

    internal static ValueTask StartValueTask(object frames)
    {
        var activation = new AsyncValueTaskActivation(frames);
        activation.Builder.Start(ref activation);
        return activation.Builder.Task;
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

    // The invocation to run next: the one the method was started with, then the one each
    // suspension produced. Written before the awaited operation can call MoveNext again.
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

    // The invocation to run next: the one the method was started with, then the one each
    // suspension produced. Written before the awaited operation can call MoveNext again.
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
