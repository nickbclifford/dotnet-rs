using System.Collections.Generic;
using System.Linq;
using System.Runtime.CompilerServices;
using System.Threading;
using System.Threading.Tasks;

// A chain whose innermost method is resumed on a new thread each time, while the pool runs other
// chains and the garbage collector. What the callers hold was allocated on the threads that ran
// them before.
struct OnNewThread : INotifyCompletion
{
    public OnNewThread GetAwaiter() => this;
    public bool IsCompleted => false;
    public void OnCompleted(Action continuation) => new Thread(() => continuation()).Start();
    public void GetResult() { }
}

static class Program
{
    static readonly AsyncLocal<string> Local = new AsyncLocal<string>();

    static async Task<int[]> Leaf(int hops)
    {
        var seen = new List<int[]>();
        for (int i = 0; i < hops; i++)
        {
            seen.Add(new[] { i });
            int before = Environment.CurrentManagedThreadId;
            await new OnNewThread();
            if (Environment.CurrentManagedThreadId == before) throw new Exception("same thread");
            if (i % 2 == 0) GC.Collect();
        }
        Local.Value = "leaf";
        return seen.Select(item => item[0]).ToArray();
    }

    static async ValueTask<string> Mid(int hops)
    {
        Local.Value = "mid";
        var prefix = new[] { "a", "b" };
        string text = string.Concat(prefix) + (await Leaf(hops)).Sum();
        text += Local.Value;
        await Task.Yield();
        return text + string.Concat(prefix) + (await Leaf(1)).Length + Local.Value;
    }

    static async Task<string> Top(int hops)
    {
        Local.Value = "top";
        var parts = new List<string>();
        for (int i = 0; i < 3; i++)
        {
            parts.Add(await Mid(hops + i));
            parts.Add(Local.Value);
        }
        try { await Fails(hops); }
        catch (InvalidOperationException e) { parts.Add(e.Message + Local.Value); }
        return string.Join(" ", parts);
    }

    static async Task Fails(int hops)
    {
        int[] seen = await Leaf(hops);
        await Task.Delay(1);
        await FailsBelow(seen.Length);
    }

    static async Task FailsBelow(int count)
    {
        await new OnNewThread();
        throw new InvalidOperationException("failed after " + count);
    }

    // Completions race with the suspensions they belong to.
    static async Task<int> Racing(int n)
    {
        int sum = 0;
        for (int i = 0; i < n; i++) sum += await RacingMid(i);
        return sum;
    }
    static async ValueTask<int> RacingMid(int i) => await RacingLeaf(i) + 1;
    static async Task<int> RacingLeaf(int i)
    {
        await Task.Yield();
        return i;
    }

    static int Main()
    {
        string alone = Top(3).Result;
        Console.WriteLine(alone);
        string[] together = Task.WhenAll(Enumerable.Range(0, 4).Select(_ => Top(3))).Result;
        Console.WriteLine("together " + together.All(text => text == alone));
        int[] sums = Task.WhenAll(Enumerable.Range(0, 4).Select(_ => Racing(50))).Result;
        Console.WriteLine("racing " + string.Join(",", sums));
        return together.All(text => text == alone) && sums.All(sum => sum == 1275) ? 42 : 1;
    }
}
