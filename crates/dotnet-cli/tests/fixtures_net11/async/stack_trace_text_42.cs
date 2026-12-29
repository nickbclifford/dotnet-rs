using System.Diagnostics;
using System.Runtime.CompilerServices;
using System.Threading.Tasks;

// The text of a stack trace taken from an exception that crossed async methods names those
// methods and nothing the runtime used to run them, whether or not they suspended.
static class Program
{
    [MethodImpl(MethodImplOptions.NoInlining)]
    static void Thrower() => throw new InvalidOperationException("thrown");

    // Without a gate nothing suspends; with one, every method on the chain does.
    static async Task<int> Leaf(Task gate)
    {
        if (gate != null) await gate;
        Thrower();
        return 1;
    }

    static async Task<int> Middle(Task gate) => await Leaf(gate) + 1;

    static async Task Top(Task gate) => await Middle(gate);

    static async ValueTask<int> ValueLeaf(Task gate)
    {
        if (gate != null) await gate;
        Thrower();
        return 1;
    }

    static async ValueTask ValueTop(Task gate) => await ValueLeaf(gate);

    static async Task<T> Generic<T>(Task gate, T value)
    {
        if (gate != null) await gate;
        Thrower();
        return value;
    }

    static async Task<string> Catches(Task gate)
    {
        try
        {
            await Middle(gate);
            return "no exception";
        }
        catch (InvalidOperationException e)
        {
            return new StackTrace(e, false).ToString();
        }
    }

    static async Task<int> SuspendsBeforeCall(Task gate)
    {
        await gate;
        return await Middle(null);
    }

    static void Show(string name, string trace)
    {
        Console.WriteLine(name);
        Console.Write(trace.ReplaceLineEndings("\n"));
    }

    static void ShowFault(string name, Task task)
    {
        Exception e = task.Exception.InnerException;
        Show(name, new StackTrace(e, false).ToString());
    }

    // CoreCLR ends the trace of a task that faulted after a suspension with the method of its own
    // that resumed it. Only the methods of this program are compared.
    static void ShowSuspended(string name, Task task)
    {
        Exception e = task.Exception.InnerException;
        string trace = new StackTrace(e, false).ToString().ReplaceLineEndings("\n");
        Console.WriteLine(name);
        foreach (string line in trace.Split('\n'))
        {
            if (line.Length > 0 && !line.Contains("RuntimeAsyncTask`1.DispatchContinuations"))
                Console.WriteLine(line);
        }
    }

    static void ShowThrown(string name, Task task)
    {
        try
        {
            task.GetAwaiter().GetResult();
        }
        catch (InvalidOperationException e)
        {
            Show(name, new StackTrace(e, false).ToString());
        }
    }

    static int Main()
    {
        ShowFault("leaf", Leaf(null));
        ShowFault("three callees", Top(null));
        ShowFault("value tasks", ValueTop(null).AsTask());
        ShowFault("generic", Generic(null, "text"));
        Show("caught", Catches(null).Result);
        ShowThrown("thrown", Top(null));

        // One gate each: a completed task queues all but one of its continuations to the pool.
        var gates = new TaskCompletionSource[7];
        for (int i = 0; i < gates.Length; i++) gates[i] = new TaskCompletionSource();
        Task leaf = Leaf(gates[0].Task);
        Task top = Top(gates[1].Task);
        Task value = ValueTop(gates[2].Task).AsTask();
        Task generic = Generic(gates[3].Task, "text");
        Task<string> caught = Catches(gates[4].Task);
        Task before = SuspendsBeforeCall(gates[5].Task);
        Task thrown = Top(gates[6].Task);
        foreach (var gate in gates) gate.SetResult();
        ShowSuspended("leaf suspended", leaf);
        ShowSuspended("three callees suspended", top);
        ShowSuspended("value tasks suspended", value);
        ShowSuspended("generic suspended", generic);
        Show("caught suspended", caught.Result);
        ShowSuspended("suspended before the call", before);
        ShowThrown("thrown suspended", thrown);
        return 42;
    }
}
