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
// A method that cannot suspend and is awaited at once by another async method has none of this:
// the VM runs its IL as an ordinary callee and calls Leave if it changed the thread's contexts.
//
// The CLR has none of these frames, so every type here that can have one is hidden from stack
// traces. StackFrameHelper drops the ones at the end of a trace, which CoreLib would show.
[StackTraceHidden]
internal static class RuntimeAsync
{
    // Runs the invocation held by `frames`. The call returns what the method's IL returns, and
    // an exception the body does not handle propagates out of it. If the method suspends, this
    // call never returns: the VM makes the calling Run or RunVoid return the detached frames.
    [MethodImpl(MethodImplOptions.InternalCall)]
    private static extern T Resume<T>(object frames);

    [MethodImpl(MethodImplOptions.InternalCall)]
    private static extern void ResumeVoid(object frames);

    // Runs the invocation held by `frames` until it returns or suspends. Returns null when the
    // method returned, with its result in `result`; otherwise the object that now holds the
    // suspended invocation. The VM relies on Resume being called from a method of this shape.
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

    // Detaches the calling AsyncHelpers frame and the runtime-async method below it. The call
    // returns when the activation resumes them, after `awaiting` has completed.
    [MethodImpl(MethodImplOptions.InternalCall)]
    internal static extern void Suspend(Awaiting awaiting);

    // The operation a suspended invocation is waiting for.
    [MethodImpl(MethodImplOptions.InternalCall)]
    internal static extern Awaiting AwaitingOf(object suspended);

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
    private static void LeaveVoid(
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
// this runs for every async call, so what the four have in common is repeated: a struct field
// for it made each activation measurably more expensive to allocate, and an adapter over the
// builders would add a call to every step.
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
            var suspended = RuntimeAsync.Run(_frames, out result);
            if (suspended != null)
            {
                _frames = suspended;
                var awaiter = new AwaitingAwaiter(RuntimeAsync.AwaitingOf(suspended));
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
            var suspended = RuntimeAsync.RunVoid(_frames);
            if (suspended != null)
            {
                _frames = suspended;
                var awaiter = new AwaitingAwaiter(RuntimeAsync.AwaitingOf(suspended));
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
            var suspended = RuntimeAsync.Run(_frames, out result);
            if (suspended != null)
            {
                _frames = suspended;
                var awaiter = new AwaitingAwaiter(RuntimeAsync.AwaitingOf(suspended));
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
            var suspended = RuntimeAsync.RunVoid(_frames);
            if (suspended != null)
            {
                _frames = suspended;
                var awaiter = new AwaitingAwaiter(RuntimeAsync.AwaitingOf(suspended));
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
