using System.Runtime.CompilerServices;
using System.Threading.Tasks;

[InlineArray(2)]
public struct Pair
{
    private object first;
}

static class Program
{
    static async Task<int> KeepElements(Task<int> signal)
    {
        Pair values = default;
        values[0] = "a";
        values[1] = "b";
        if (!ReferenceEquals(values[0], "a") || !ReferenceEquals(values[1], "b")) return 1;

        int result = await signal;
        if (!ReferenceEquals(values[0], "a")) return 2;
        return ReferenceEquals(values[1], "b") ? result : 3;
    }

    static int Main()
    {
        var signal = new TaskCompletionSource<int>();
        Task<int> pending = KeepElements(signal.Task);
        if (pending.IsCompleted) return 4;

        signal.SetResult(42);
        return pending.GetAwaiter().GetResult();
    }
}
