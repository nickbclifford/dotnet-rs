using System.Runtime.CompilerServices;

namespace DotnetRs;

// The managed half of runtime-async (ECMA-335 augment, MethodImplAttributes.Async). The VM turns
// the invocation of an async method into a call to the Start method for its return type, passing
// the invocation as an opaque object. The activation runs the method's IL through Resume; the
// task, its scheduling and the exception-to-task mapping belong to the method builders.
internal static class RuntimeAsync
{
    // Runs the invocation held by `frames` and returns what its IL returns. An exception the
    // body does not handle propagates out of this call.
    [MethodImpl(MethodImplOptions.InternalCall)]
    internal static extern T Resume<T>(object frames);

    [MethodImpl(MethodImplOptions.InternalCall)]
    internal static extern void ResumeVoid(object frames);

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

    internal static ValueTask<T> StartValueTaskOf<T>(object frames) => new(StartTaskOf<T>(frames));

    internal static ValueTask StartValueTask(object frames) => new(StartTask(frames));

    // An await of something that has not completed. Detaching the awaiting frames is not
    // implemented, so the await fails and the method's task is faulted with this exception.
    internal static void Suspend() =>
        throw new PlatformNotSupportedException(
            "A runtime-async method awaited an operation that had not completed.");
}

internal sealed class AsyncActivation<T>(object frames) : IAsyncStateMachine
{
    internal AsyncTaskMethodBuilder<T> Builder = AsyncTaskMethodBuilder<T>.Create();

    public void MoveNext()
    {
        T result;
        try
        {
            result = RuntimeAsync.Resume<T>(frames);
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

internal sealed class AsyncActivation(object frames) : IAsyncStateMachine
{
    internal AsyncTaskMethodBuilder Builder = AsyncTaskMethodBuilder.Create();

    public void MoveNext()
    {
        try
        {
            RuntimeAsync.ResumeVoid(frames);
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
