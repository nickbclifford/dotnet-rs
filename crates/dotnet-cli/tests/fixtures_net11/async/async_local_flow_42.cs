using System.Threading;
using System.Threading.Tasks;

// An AsyncLocal change flows into an awaited method and does not flow back out of it.
static class Program
{
    static readonly AsyncLocal<string> Ctx = new AsyncLocal<string>();

    static async Task<string> Inner(Task gate)
    {
        string seen = Ctx.Value;
        Ctx.Value = "inner";
        await gate;
        return seen + ">" + Ctx.Value;
    }

    static async Task<string> InnerSync()
    {
        string seen = Ctx.Value;
        Ctx.Value = "inner-sync";
        await Task.CompletedTask;
        return seen + ">" + Ctx.Value;
    }

    static async Task<string> Outer(Task gate, Task second)
    {
        Ctx.Value = "outer";
        string sync = await InnerSync();
        string afterSync = Ctx.Value;
        string inner = await Inner(gate);
        string afterInner = Ctx.Value;
        await second;
        return sync + " " + afterSync + " " + inner + " " + afterInner + " " + Ctx.Value;
    }

    static int Main()
    {
        Ctx.Value = "main";
        var gate = new TaskCompletionSource();
        var second = new TaskCompletionSource();
        Task<string> outer = Outer(gate.Task, second.Task);
        Console.WriteLine("after call " + Ctx.Value);

        Ctx.Value = "completer";
        gate.SetResult();
        Console.WriteLine("after first gate " + Ctx.Value);
        second.SetResult();
        Console.WriteLine("after second gate " + Ctx.Value);
        Console.WriteLine(outer.Result);

        string expected = "outer>inner-sync outer outer>inner outer outer";
        return outer.Result == expected && Ctx.Value == "completer" ? 42 : 1;
    }
}
