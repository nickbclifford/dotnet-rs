using System.Threading;
using System.Threading.Tasks;

// What the ValueTask of an async method holds right after the call, once it has completed, and
// when its result is taken: for methods that return at once, suspend, throw and are canceled.
static class Program
{
#pragma warning disable CS1998 // no await: the method returns before it could suspend
    static async ValueTask<int> Returns(int value) => value;

    static async ValueTask ReturnsVoid(int[] cell) => cell[0]++;

    static async ValueTask<T> Echo<T>(T value) => value;

    static async ValueTask<int> Throws(string message) => throw new FormatException(message);

    static async ValueTask ThrowsVoid(string message) => throw new FormatException(message);
#pragma warning restore CS1998

    static async ValueTask<int> AfterCompletedAwait(int value)
    {
        await Task.CompletedTask;
        return await Returns(value) + await new ValueTask<int>(1);
    }

    static async ValueTask<int> Suspends(Task<int> gate) => await gate + 1;

    static async ValueTask SuspendsVoid(Task gate, int[] cell)
    {
        await gate;
        cell[0]++;
    }

    static async ValueTask<int> SuspendsTwice(Task<int> first, Task<int> second) =>
        await first * 10 + await second;

    static async ValueTask<int> SuspendsThenThrows(Task gate)
    {
        await gate;
        throw new FormatException("late");
    }

    static async ValueTask SuspendsThenThrowsVoid(Task gate)
    {
        await gate;
        throw new FormatException("late void");
    }

    static async ValueTask<int> Cancels(Task gate, CancellationToken token)
    {
        if (gate != null) await gate;
        token.ThrowIfCancellationRequested();
        return 1;
    }

    static async ValueTask CancelsVoid(Task gate, CancellationToken token)
    {
        if (gate != null) await gate;
        token.ThrowIfCancellationRequested();
    }

    static string State(bool completed, bool successful, bool faulted, bool canceled) =>
        (completed ? "completed" : "pending") + (successful ? " successful" : "")
            + (faulted ? " faulted" : "") + (canceled ? " canceled" : "");

    static string State<T>(ValueTask<T> task) =>
        State(task.IsCompleted, task.IsCompletedSuccessfully, task.IsFaulted, task.IsCanceled);

    static string State(ValueTask task) =>
        State(task.IsCompleted, task.IsCompletedSuccessfully, task.IsFaulted, task.IsCanceled);

    static string Outcome(Action take)
    {
        try
        {
            take();
            return "no exception";
        }
        catch (Exception e)
        {
            string token = e is OperationCanceledException canceled
                ? " " + canceled.CancellationToken.IsCancellationRequested
                : "";
            return e.GetType().Name + " " + e.Message + token;
        }
    }

    static void Synchronous()
    {
        ValueTask<int> returned = Returns(7);
        Console.WriteLine("returned " + State(returned) + " " + returned.Result);
        // A value task that holds a value equals another that holds the same one, and each
        // AsTask call makes a task. One backed by a task has neither property.
        Console.WriteLine("equality " + returned.Equals(new ValueTask<int>(7)) + " "
            + returned.Equals(Returns(7)) + " " + returned.Equals(Returns(8)) + " "
            + (Returns(1234567) == new ValueTask<int>(1234567)));
        ValueTask<int> large = Returns(1234567);
        Console.WriteLine("as task " + ReferenceEquals(large.AsTask(), large.AsTask()) + " "
            + large.AsTask().Status);
        Console.WriteLine("hash " + (large.GetHashCode() == 1234567.GetHashCode()) + " text " + large);

        var cell = new int[1];
        ValueTask done = ReturnsVoid(cell);
        Console.WriteLine("void " + State(done) + " " + cell[0] + " " + (done == default) + " "
            + ReferenceEquals(done.AsTask(), Task.CompletedTask));

        var text = new string('x', 3);
        Console.WriteLine("reference " + ReferenceEquals(Echo(text).Result, text)
            + " " + (Echo<string>(null) == default));
        Console.WriteLine("struct " + Echo((1, "two", 3.5)).Result);
        ValueTask<int> awaited = AfterCompletedAwait(4);
        Console.WriteLine("awaited " + State(awaited) + " " + awaited.Result + " "
            + (awaited == new ValueTask<int>(5)));
    }

    // Each suspended method has a gate of its own: a completed task queues all but one of its
    // continuations to the thread pool.
    static void Suspended()
    {
        var gate = new TaskCompletionSource<int>();
        var first = new TaskCompletionSource<int>();
        var second = new TaskCompletionSource<int>();
        var voidGate = new TaskCompletionSource();
        var cell = new int[1];
        ValueTask<int> one = Suspends(gate.Task);
        ValueTask<int> two = SuspendsTwice(first.Task, second.Task);
        ValueTask none = SuspendsVoid(voidGate.Task, cell);
        Task<int> oneTask = one.AsTask();
        Console.WriteLine("suspended " + State(one) + ", " + State(two) + ", " + State(none));
        gate.SetResult(4);
        first.SetResult(4);
        voidGate.SetResult();
        Console.WriteLine("resumed " + State(one) + ", " + State(two) + ", " + State(none));
        second.SetResult(2);
        Console.WriteLine("results " + one.Result + " " + two.Result + " " + cell[0]);
        Console.WriteLine("backed " + ReferenceEquals(oneTask, one.AsTask()) + " "
            + (one == new ValueTask<int>(5)) + " " + (one == new ValueTask<int>(oneTask)) + " "
            + (none == default));
    }

    static void Faulted()
    {
        ValueTask<int> early = Throws("early");
        ValueTask earlyVoid = ThrowsVoid("early void");
        Console.WriteLine("faulted " + State(early) + ", " + State(earlyVoid));
        Console.WriteLine("take " + Outcome(() => _ = early.Result) + ", "
            + Outcome(() => earlyVoid.GetAwaiter().GetResult()));
        Console.WriteLine("same " + ReferenceEquals(early.AsTask(), early.AsTask()));

        var gate = new TaskCompletionSource();
        var voidGate = new TaskCompletionSource();
        ValueTask<int> late = SuspendsThenThrows(gate.Task);
        ValueTask lateVoid = SuspendsThenThrowsVoid(voidGate.Task);
        Console.WriteLine("late " + State(late) + ", " + State(lateVoid));
        gate.SetResult();
        voidGate.SetResult();
        Console.WriteLine("late " + State(late) + ", " + State(lateVoid));
        Console.WriteLine("take " + Outcome(() => _ = late.Result) + ", "
            + Outcome(() => lateVoid.GetAwaiter().GetResult()));
    }

    static void Canceled()
    {
        var source = new CancellationTokenSource();
        var gate = new TaskCompletionSource();
        var voidGate = new TaskCompletionSource();
        ValueTask<int> late = Cancels(gate.Task, source.Token);
        ValueTask lateVoid = CancelsVoid(voidGate.Task, source.Token);
        source.Cancel();
        ValueTask<int> early = Cancels(null, source.Token);
        ValueTask earlyVoid = CancelsVoid(null, source.Token);
        Console.WriteLine("canceled " + State(early) + ", " + State(earlyVoid));
        Console.WriteLine("take " + Outcome(() => _ = early.Result) + ", "
            + Outcome(() => earlyVoid.GetAwaiter().GetResult()));
        Console.WriteLine("late " + State(late) + ", " + State(lateVoid));
        gate.SetResult();
        voidGate.SetResult();
        Console.WriteLine("late " + State(late) + ", " + State(lateVoid));
        Console.WriteLine("take " + Outcome(() => _ = late.Result) + ", "
            + Outcome(() => lateVoid.GetAwaiter().GetResult()));
        Console.WriteLine("status " + early.AsTask().Status + " " + late.AsTask().Status + " "
            + (early.AsTask().Exception == null));
    }

    static int Main()
    {
        Synchronous();
        Suspended();
        Faulted();
        Canceled();
        return 42;
    }
}
