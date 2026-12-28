using System.Reflection;
using System.Runtime.CompilerServices;
using System.Threading.Tasks;

namespace System.Runtime.CompilerServices
{
    // CoreLib keeps this attribute internal; the compiler recognises it by name.
    [AttributeUsage(AttributeTargets.Method)]
    sealed class RuntimeAsyncMethodGenerationAttribute : Attribute
    {
        public RuntimeAsyncMethodGenerationAttribute(bool runtimeAsync) => RuntimeAsync = runtimeAsync;
        public bool RuntimeAsync { get; }
    }
}

// Virtual and interface calls where one implementation is a runtime-async method and another
// is a compiler state machine or an ordinary method that returns a task.
interface IWorker
{
    Task<int> Work(Task<int> gate);
}

abstract class Base
{
    public abstract ValueTask<string> Name(Task gate);

    public virtual async Task<int> Twice(Task<int> gate) => 2 * await gate;
}

sealed class RuntimeAsyncWorker : Base, IWorker
{
    public async Task<int> Work(Task<int> gate) => await gate + 1;

    public override async ValueTask<string> Name(Task gate)
    {
        await gate;
        return "runtime-async";
    }
}

sealed class StateMachineWorker : Base, IWorker
{
    [RuntimeAsyncMethodGeneration(false)]
    public async Task<int> Work(Task<int> gate) => await gate + 2;

    [RuntimeAsyncMethodGeneration(false)]
    public override async ValueTask<string> Name(Task gate)
    {
        await gate;
        return "state machine";
    }

    [RuntimeAsyncMethodGeneration(false)]
    public override async Task<int> Twice(Task<int> gate) => 20 * await base.Twice(gate);
}

sealed class PlainWorker : Base, IWorker
{
    public Task<int> Work(Task<int> gate) => gate.ContinueWith(
        t => t.Result + 3, TaskContinuationOptions.ExecuteSynchronously);

    public override ValueTask<string> Name(Task gate) => new ValueTask<string>("plain");
}

static class Program
{
    static bool IsRuntimeAsync(Type type, string method) =>
        ((int)type.GetMethod(method).MethodImplementationFlags & 0x2000) != 0;

    static async Task<string> Drive(IWorker[] workers, Task<int> gate)
    {
        string text = "";
        foreach (IWorker worker in workers)
        {
            var asBase = (Base)worker;
            text += await worker.Work(gate) + "/" + await asBase.Name(gate) + "/"
                + await asBase.Twice(gate) + ";";
        }
        return text;
    }

    [RuntimeAsyncMethodGeneration(false)]
    static async Task<string> DriveFromStateMachine(IWorker[] workers, Task<int> gate)
    {
        int sum = 0;
        foreach (IWorker worker in workers) sum += await worker.Work(gate);
        return "sum " + sum;
    }

    static int Main()
    {
        Console.WriteLine("flags " + IsRuntimeAsync(typeof(RuntimeAsyncWorker), "Work")
            + " " + IsRuntimeAsync(typeof(StateMachineWorker), "Work")
            + " " + IsRuntimeAsync(typeof(PlainWorker), "Work"));

        var workers = new IWorker[]
        {
            new RuntimeAsyncWorker(), new StateMachineWorker(), new PlainWorker(),
        };
        var gate = new TaskCompletionSource<int>();
        var second = new TaskCompletionSource<int>();
        Task<string> drive = Drive(workers, gate.Task);
        Task<string> fromStateMachine = DriveFromStateMachine(workers, second.Task);
        Console.WriteLine("pending " + !drive.IsCompleted + " " + !fromStateMachine.IsCompleted);
        gate.SetResult(10);
        second.SetResult(10);
        Console.WriteLine(drive.Result);
        Console.WriteLine(fromStateMachine.Result);

        string expected = "11/runtime-async/20;12/state machine/400;13/plain/20;";
        return drive.Result == expected && fromStateMachine.Result == "sum 36" ? 42 : 1;
    }
}
