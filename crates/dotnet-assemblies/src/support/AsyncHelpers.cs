using System.Diagnostics;
using System.Runtime.CompilerServices;

namespace DotnetRs;

// The twelve public members of CoreLib's AsyncHelpers, written against public API. CoreLib's own
// bodies are the private half of CoreCLR's continuation protocol and are never run.
[Stub(InPlaceOf = "System.Runtime.CompilerServices.AsyncHelpers")]
public static class AsyncHelpers
{
    [StackTraceHidden]
    public static void AwaitAwaiter<TAwaiter>(TAwaiter awaiter) where TAwaiter : INotifyCompletion =>
        RuntimeAsync.Suspend(Awaiting.Notify(awaiter));

    [StackTraceHidden]
    public static void UnsafeAwaitAwaiter<TAwaiter>(TAwaiter awaiter)
        where TAwaiter : ICriticalNotifyCompletion =>
        RuntimeAsync.Suspend(Awaiting.Critical(awaiter));

    [StackTraceHidden]
    public static T Await<T>(Task<T> task)
    {
        var awaiter = task.GetAwaiter();
        if (!awaiter.IsCompleted) RuntimeAsync.Suspend(Awaiting.Critical(awaiter));
        return awaiter.GetResult();
    }

    [StackTraceHidden]
    public static void Await(Task task)
    {
        var awaiter = task.GetAwaiter();
        if (!awaiter.IsCompleted) RuntimeAsync.Suspend(Awaiting.Critical(awaiter));
        awaiter.GetResult();
    }

    [StackTraceHidden]
    public static T Await<T>(ValueTask<T> task)
    {
        var awaiter = task.GetAwaiter();
        if (!awaiter.IsCompleted) RuntimeAsync.Suspend(Awaiting.Critical(awaiter));
        return awaiter.GetResult();
    }

    [StackTraceHidden]
    public static void Await(ValueTask task)
    {
        var awaiter = task.GetAwaiter();
        if (!awaiter.IsCompleted) RuntimeAsync.Suspend(Awaiting.Critical(awaiter));
        awaiter.GetResult();
    }

    [StackTraceHidden]
    public static void Await(ConfiguredTaskAwaitable configuredAwaitable)
    {
        var awaiter = configuredAwaitable.GetAwaiter();
        if (!awaiter.IsCompleted) RuntimeAsync.Suspend(Awaiting.Critical(awaiter));
        awaiter.GetResult();
    }

    [StackTraceHidden]
    public static void Await(ConfiguredValueTaskAwaitable configuredAwaitable)
    {
        var awaiter = configuredAwaitable.GetAwaiter();
        if (!awaiter.IsCompleted) RuntimeAsync.Suspend(Awaiting.Critical(awaiter));
        awaiter.GetResult();
    }

    [StackTraceHidden]
    public static T Await<T>(ConfiguredTaskAwaitable<T> configuredAwaitable)
    {
        var awaiter = configuredAwaitable.GetAwaiter();
        if (!awaiter.IsCompleted) RuntimeAsync.Suspend(Awaiting.Critical(awaiter));
        return awaiter.GetResult();
    }

    [StackTraceHidden]
    public static T Await<T>(ConfiguredValueTaskAwaitable<T> configuredAwaitable)
    {
        var awaiter = configuredAwaitable.GetAwaiter();
        if (!awaiter.IsCompleted) RuntimeAsync.Suspend(Awaiting.Critical(awaiter));
        return awaiter.GetResult();
    }

    [StackTraceHidden]
    public static void HandleAsyncEntryPoint(Task task) => task.GetAwaiter().GetResult();

    [StackTraceHidden]
    public static int HandleAsyncEntryPoint(Task<int> task) => task.GetAwaiter().GetResult();
}
