using System.Threading.Tasks;

// Every await here finds its operand already complete, so no method suspends.
static class Program
{
    static async Task<int> Add(int a, int b)
    {
        await Task.CompletedTask;
        return a + b;
    }

    static async ValueTask<string> Describe(int value)
    {
        int doubled = await Add(value, value);
        return value + "*2=" + doubled;
    }

    static async Task Touch(int[] cell)
    {
        cell[0] += await new ValueTask<int>(5);
    }

    static async Task<int> Chain(int depth)
    {
        if (depth == 0) return 0;
        return 1 + await Chain(depth - 1);
    }

    static int Main()
    {
        Task<int> sum = Add(20, 22);
        Console.WriteLine("add " + sum.IsCompletedSuccessfully + " " + sum.Result);

        ValueTask<string> text = Describe(4);
        Console.WriteLine("describe " + text.IsCompletedSuccessfully + " " + text.Result);

        var cell = new[] { 1 };
        Task touch = Touch(cell);
        Console.WriteLine("touch " + touch.Status + " " + cell[0]);

        Task<int> chain = Chain(200);
        Console.WriteLine("chain " + chain.Status + " " + chain.Result);

        return sum.Result == 42 && cell[0] == 6 && chain.Result == 200 ? 42 : 1;
    }
}
