using System.Diagnostics;
using System.Reflection;
using System.Runtime.CompilerServices;
using System.Threading;
using System.Threading.Tasks;

#pragma warning disable CS1998 // Some callees never suspend.

// One method reached by every route: awaited at once, through a task that is kept, by
// reflection, by a multicast delegate and from a method that is not async.
static class Program
{
    static readonly AsyncLocal<int> Local = new AsyncLocal<int>();

    public static async Task<int> Target(int x)
    {
        int seen = Local.Value;
        Local.Value = x;
        if (x < 0) throw new ArgumentOutOfRangeException("x" + x);
        return seen * 1000 + x;
    }

    static Task<int> NotAsync(int x) => Target(x);

    static async Task<int> Routes(int x)
    {
        Local.Value = 5;
        int sum = await Target(x);
        Console.WriteLine("direct " + sum + " " + Local.Value);
        Task<int> kept = Target(x);
        Console.WriteLine("kept " + kept.Status + " " + Local.Value);
        sum += await kept;
        MethodInfo method = typeof(Program).GetMethod("Target");
        sum += await (Task<int>)method.Invoke(null, new object[] { x });
        Console.WriteLine("reflection " + sum + " " + Local.Value);
        Func<int, Task<int>> twice = Target;
        twice += Target;
        sum += await twice(x);
        Console.WriteLine("multicast " + sum + " " + Local.Value);
        Func<int, Task<int>> once = Target;
        sum += await once(x);
        sum += await NotAsync(x);
        int[] all = await Task.WhenAll(Target(x), Target(x + 1));
        Console.WriteLine("all " + sum + " " + all[0] + " " + all[1] + " " + Local.Value);
        return sum;
    }

    static async Task<string> Failures()
    {
        Local.Value = 6;
        string text = "";
        try { await Target(-1); }
        catch (ArgumentOutOfRangeException e) { text += e.ParamName + Local.Value; }
        Task<int> kept = Target(-2);
        text += " " + kept.Status;
        try { await kept; }
        catch (ArgumentOutOfRangeException e) { text += " " + e.ParamName + Local.Value; }
        Func<int, Task<int>> twice = Target;
        twice += Target;
        try { await twice(-3); }
        catch (ArgumentOutOfRangeException e) { text += " " + e.ParamName + Local.Value; }
        try { await (Task<int>)typeof(Program).GetMethod("Target").Invoke(null, new object[] { -4 }); }
        catch (ArgumentOutOfRangeException e) { text += " " + e.ParamName + Local.Value; }
        return text;
    }

    // Each level awaits the next, so only the last one never awaits.
    static async Task<int> Deep(int n)
    {
        if (n == 0) return await Target(0);
        return await Deep(n - 1) + 1;
    }

    // No level awaits: each is run directly by a method that blocks on the one above it.
    static async Task<int> DeepDirect(int n) => n == 0 ? 0 : Bridge(n - 1).Result + 1;
    static async Task<int> Bridge(int n) => await DeepDirect(n);

    static async Task<int> DeepThrow(int n) => await (n == 0 ? Target(-9) : DeepThrow(n - 1));

    [MethodImpl(MethodImplOptions.NoInlining)]
    static async Task<string> Trace() => new StackTrace(false).GetFrame(0).GetMethod().Name;

    [MethodImpl(MethodImplOptions.NoInlining)]
    static async Task Thrower() => throw new InvalidOperationException("thrown");

    static async Task<string> CaughtTrace()
    {
        try { await Thrower(); return ""; }
        catch (InvalidOperationException e)
        {
            return new StackTrace(e, false).ToString().ReplaceLineEndings("\n");
        }
    }

    static int Main()
    {
        int routes = Routes(7).Result;
        string failures = Failures().Result;
        Console.WriteLine(failures);
        Console.WriteLine("deep " + Deep(1500).Result);
        Console.WriteLine("deep direct " + DeepDirect(500).Result);
        try { DeepThrow(200).GetAwaiter().GetResult(); }
        catch (ArgumentOutOfRangeException e) { Console.WriteLine("deep throw " + e.ParamName); }
        Console.WriteLine("frame " + Trace().Result);
        Console.Write(CaughtTrace().Result);
        Console.WriteLine("main " + Local.Value);
        return routes == 6 * 5007 && Local.Value == 0 ? 42 : 1;
    }
}
