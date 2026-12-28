using System.Collections.Generic;
using System.Reflection;
using System.Threading.Tasks;

// A runtime-async method called through a delegate, a lambda and MethodInfo.Invoke returns
// its task like any other method.
sealed class Service
{
    readonly int _offset;
    public Service(int offset) => _offset = offset;

    public async Task<int> Shift(Task<int> gate) => _offset + await gate;

    public static async ValueTask<string> Label(string prefix, Task<int> gate) =>
        prefix + await gate;

    public async Task Fails(Task<int> gate)
    {
        await gate;
        throw new InvalidOperationException("from invoke");
    }
}

static class Program
{
    // One gate per awaiting method: a task with several awaiters runs only one of their
    // continuations on the completing thread.
    static readonly List<TaskCompletionSource<int>> Gates = new();

    static Task<int> NewGate()
    {
        var gate = new TaskCompletionSource<int>();
        Gates.Add(gate);
        return gate.Task;
    }

    static int Main()
    {
        var service = new Service(30);

        Func<Task<int>, Task<int>> closed = service.Shift;
        Func<string, Task<int>, ValueTask<string>> open = Service.Label;
        Func<Task<int>, Task<int>> lambda = async g => 100 + await g;

        Task<int> viaDelegate = closed(NewGate());
        Task<string> viaStatic = open("label ", NewGate()).AsTask();
        Task<int> viaLambda = lambda(NewGate());

        MethodInfo shift = typeof(Service).GetMethod("Shift");
        MethodInfo label = typeof(Service).GetMethod("Label");
        MethodInfo fails = typeof(Service).GetMethod("Fails");
        var viaInvoke = (Task<int>)shift.Invoke(service, new object[] { NewGate() });
        var viaStaticInvoke = (ValueTask<string>)label.Invoke(null, new object[] { "invoke ", NewGate() });
        var viaFails = (Task)fails.Invoke(service, new object[] { NewGate() });
        var created = (Func<Task<int>, Task<int>>)shift.CreateDelegate(
            typeof(Func<Task<int>, Task<int>>), new Service(1));
        Task<int> viaCreated = created(NewGate());

        Console.WriteLine("return types " + shift.ReturnType.Name + " " + label.ReturnType.Name);
        Console.WriteLine("pending " + !viaDelegate.IsCompleted + " " + !viaInvoke.IsCompleted
            + " " + !viaStaticInvoke.IsCompleted);

        foreach (var gate in Gates) gate.SetResult(12);

        Console.WriteLine("delegate " + viaDelegate.Result);
        Console.WriteLine("static " + viaStatic.Result);
        Console.WriteLine("lambda " + viaLambda.Result);
        Console.WriteLine("invoke " + viaInvoke.Result + " " + viaStaticInvoke.Result);
        Console.WriteLine("created " + viaCreated.Result);
        Console.WriteLine("fails " + viaFails.Status + " " + viaFails.Exception.InnerException.Message);

        bool ok = viaDelegate.Result == 42 && viaInvoke.Result == 42 && viaLambda.Result == 112
            && viaCreated.Result == 13 && viaFails.IsFaulted;
        return ok ? 42 : 1;
    }
}
