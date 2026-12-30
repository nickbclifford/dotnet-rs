using System.Threading;
using System.Threading.Tasks;

#pragma warning disable CS1998 // The callee never suspends.

// ConfigureAwaitOptions.ForceYielding needs the callee's task, so the callee does not run directly:
// the caller's filter runs after the callee's `finally` and sees the caller's AsyncLocal value.
static class Program
{
    static readonly AsyncLocal<string> Local = new AsyncLocal<string>();

    static bool Filter()
    {
        Console.WriteLine("filter sees " + Local.Value);
        return true;
    }

    static async Task Fails()
    {
        Local.Value = "callee";
        try { throw new InvalidOperationException("Fails"); }
        finally { Console.WriteLine("finally"); }
    }

    static async Task<int> Caller()
    {
        Local.Value = "caller";
        try { await Fails().ConfigureAwait(ConfigureAwaitOptions.ForceYielding); }
        catch (Exception e) when (Filter())
        {
            Console.WriteLine(e.Message + " " + Local.Value);
            return 42;
        }
        return 1;
    }

    static int Main() => Caller().GetAwaiter().GetResult();
}
