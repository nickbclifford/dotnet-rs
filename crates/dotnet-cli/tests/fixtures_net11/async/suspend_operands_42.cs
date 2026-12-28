using System.Threading.Tasks;

// Awaits suspend with values still on the evaluation stack and in address-taken locals.
struct Pair
{
    public long A;
    public string B;
}

static class Program
{
    static void Bump(ref int n, ref Pair p)
    {
        n += 1;
        p.A += 100;
        p.B += "!";
    }

    static async Task<int> Operands(int a, Task<int> x, Task<int> y, Task<int> z)
    {
        return a + await x + (await y) * (a - await z);
    }

    static async Task<string> Homes(int seed, Task first, Task second)
    {
        int n = seed;
        var p = new Pair { A = seed, B = "p" };
        Bump(ref n, ref p);
        await first;
        Bump(ref n, ref p);
        await second;
        Bump(ref n, ref p);
        return n + ":" + p.A + ":" + p.B;
    }

    static async Task<int> Loop(TaskCompletionSource<int>[] gates)
    {
        int sum = 0;
        for (int i = 0; i < gates.Length; i++)
        {
            sum = sum * 3 + await gates[i].Task;
        }
        return sum;
    }

    static async Task<int> Depth(int n, Task<int> leaf)
    {
        if (n == 0) return await leaf;
        return 1 + await Depth(n - 1, leaf);
    }

    static int Main()
    {
        var x = new TaskCompletionSource<int>();
        var y = new TaskCompletionSource<int>();
        var z = new TaskCompletionSource<int>();
        Task<int> operands = Operands(7, x.Task, y.Task, z.Task);
        Console.WriteLine("operands pending " + !operands.IsCompleted);
        x.SetResult(10);
        y.SetResult(20);
        Console.WriteLine("operands still pending " + !operands.IsCompleted);
        z.SetResult(30);
        Console.WriteLine("operands " + operands.Result);

        var first = new TaskCompletionSource();
        var second = new TaskCompletionSource();
        Task<string> homes = Homes(3, first.Task, second.Task);
        first.SetResult();
        GC.Collect();
        second.SetResult();
        Console.WriteLine("homes " + homes.Result);

        var gates = new TaskCompletionSource<int>[6];
        for (int i = 0; i < gates.Length; i++) gates[i] = new TaskCompletionSource<int>();
        Task<int> loop = Loop(gates);
        for (int i = 0; i < gates.Length; i++) gates[i].SetResult(i + 1);
        Console.WriteLine("loop " + loop.Result);

        var leaf = new TaskCompletionSource<int>();
        Task<int> depth = Depth(60, leaf.Task);
        Console.WriteLine("depth pending " + !depth.IsCompleted);
        leaf.SetResult(5);
        Console.WriteLine("depth " + depth.Result);

        bool ok = operands.Result == 7 + 10 + 20 * (7 - 30)
            && homes.Result == "6:303:p!!!"
            && depth.Result == 65;
        return ok ? 42 : 1;
    }
}
