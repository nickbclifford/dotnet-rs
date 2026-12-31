using System.Collections.Generic;
using System.Threading;
using System.Threading.Tasks;

// Handlers of runtime-async methods start with an empty evaluation stack: the exception arrives
// at an await or a call while operands are on it, before a suspension and after one.
static class Program
{
    static readonly List<string> Events = new List<string>();
    static readonly AsyncLocal<string> Local = new AsyncLocal<string>();
    static TaskCompletionSource _gate;
    static int _failures;

    static void Note(string text) => Events.Add(text);
    static int Boom(int d) => throw new InvalidOperationException("boom" + d);
    static bool Filter(bool answer) { GC.Collect(); Note("filter"); return answer; }

    static async Task<int> Leaf(int d, bool suspend)
    {
        try
        {
            if (suspend) await _gate.Task;
            return d + Boom(d);
        }
        finally { GC.Collect(); Note("leaf"); }
    }

    // Leaves another value in the context, which is restored during the unwind.
    static async ValueTask<int> SetsLocal(int d, bool suspend)
    {
        Local.Value = "changed";
        return d + await Leaf(d, suspend);
    }

    static async Task<int> Finally(int d, bool suspend)
    {
        try { return d * (d + await SetsLocal(d, suspend)); }
        finally { Note("finally " + (Local.Value ?? "none")); }
    }

    static async Task<string> References(string text, bool suspend)
    {
        try { return string.Concat(new string('x', d(text)), text + "!", (await Finally(1, suspend)).ToString()); }
        finally { GC.Collect(); Note("references " + text); }
        static int d(string s) => s.Length;
    }

    static async Task<int> Catch(int d, bool suspend)
    {
        try { return d + await Finally(d, suspend); }
        catch (InvalidOperationException e) { Note("catch " + e.Message); return d + Math.Abs(-1); }
        finally { Note("after catch"); }
    }

    static async Task<int> Filtered(int d, bool suspend)
    {
        try
        {
            try { return d + await SetsLocal(d, suspend); }
            catch (InvalidOperationException) when (Filter(false)) { return -1; }
        }
        catch (InvalidOperationException) when (Filter(true)) { return d + Math.Abs(-2); }
    }

    static async Task<int> AwaitInFinally(int d, bool suspend)
    {
        try { return d + await Leaf(d, suspend); }
        finally { await Task.CompletedTask; Note("awaited"); }
    }

    static async Task<int> ThrowInsideFinally(int d, bool suspend)
    {
        try { return d + await Leaf(d, suspend); }
        finally
        {
            try { Note((d + await Leaf(d + 1, false)).ToString()); }
            catch (InvalidOperationException e) { Note("inside " + e.Message); }
        }
    }

    static async Task<int> Rethrow(int d, bool suspend)
    {
        try
        {
            try { return d + await Leaf(d, suspend); }
            catch (InvalidOperationException) { Note("catch"); throw; }
        }
        finally { Note("outer"); }
    }

    static void Check<T>(string name, Func<bool, Task<T>> run, string expected)
    {
        foreach (bool suspend in new[] { false, true })
        {
            Events.Clear();
            _gate = new TaskCompletionSource();
            Task<T> task = run(suspend);
            Note("pending " + !task.IsCompleted);
            _gate.SetResult();
            try { Note("returned " + task.GetAwaiter().GetResult()); }
            catch (Exception e) { Note("threw " + e.GetType().Name + " " + e.Message); }
            bool pending = Events.Remove("pending True");
            Events.Remove("pending False");
            string actual = string.Join(", ", Events);
            Console.WriteLine(name + " " + pending + ": " + actual);
            if (pending != suspend || actual != expected)
            {
                Console.WriteLine("  expected " + expected);
                _failures++;
            }
        }
    }

    static int Main()
    {
        const string Threw = "threw InvalidOperationException boom";
        Check("finally", s => Finally(2, s), "leaf, finally none, " + Threw + "2");
        Check("references", s => References("text", s), "leaf, finally none, references text, " + Threw + "1");
        Check("catch", s => Catch(2, s), "leaf, finally none, catch boom2, after catch, returned 3");
        Check("await in finally", s => AwaitInFinally(2, s), "leaf, awaited, " + Threw + "2");
        Check("throw inside finally", s => ThrowInsideFinally(2, s), "leaf, leaf, inside boom3, " + Threw + "2");
        Check("rethrow", s => Rethrow(2, s), "leaf, catch, outer, " + Threw + "2");
        // The filters run before the callee's finally block only if the callee did not suspend.
        Events.Clear();
        Console.WriteLine("filtered " + Filtered(2, false).Result + ": " + string.Join(", ", Events));
        if (string.Join(", ", Events) != "filter, filter, leaf") _failures++;
        return _failures == 0 ? 42 : 1;
    }
}
