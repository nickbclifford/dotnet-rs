using System.Collections.Generic;
using System.Diagnostics;
using System.Linq;
using System.Threading;
using System.Threading.Tasks;

// An exception thrown after a chain of direct calls was suspended reaches each caller at its
// await, passing the ones that have no handler there.
static class Program
{
    static void Log(string text) => Console.WriteLine(text);

    static TaskCompletionSource _gate;

    static async Task<int> Leaf(string message, bool suspend)
    {
        try
        {
            if (suspend) await _gate.Task;
            throw new InvalidOperationException(message);
        }
        finally { Log("  leaf finally"); }
    }

    static async ValueTask<int> Passes(string message, bool suspend) => await Leaf(message, suspend) + 1;

    static async Task<int> Finally(string message, bool suspend)
    {
        try { return await Passes(message, suspend); }
        finally { Log("  middle finally"); }
    }

    static async Task<int> WrongCatch(string message, bool suspend)
    {
        try { return await Finally(message, suspend); }
        catch (FormatException) { Log("  not reached"); return -1; }
    }

    static bool Filter(string text, bool answer)
    {
        Log("  filter " + text);
        return answer;
    }

    static async Task<int> FilterSaysNo(string message, bool suspend)
    {
        try { return await WrongCatch(message, suspend); }
        catch (InvalidOperationException) when (Filter("no", false)) { return -1; }
    }

    static async Task<string> CatchesAtTop(string message, bool suspend)
    {
        try { return "returned " + await FilterSaysNo(message, suspend); }
        catch (InvalidOperationException e) when (Filter("yes", true)) { return "caught " + e.Message; }
    }

    static async Task<string> Rethrows(bool suspend)
    {
        try
        {
            try { await Passes("first", suspend); }
            catch (InvalidOperationException) { Log("  rethrowing"); throw; }
            return "nothing";
        }
        catch (InvalidOperationException e) { return "again " + e.Message; }
    }

    // The callee's failure is replaced by one from the caller's handler, which the next caller
    // sees; the outermost goes on with more direct calls.
    static async Task<int> Replaces(bool suspend)
    {
        try { return await Passes("original", suspend); }
        catch (InvalidOperationException e) { throw new ArgumentException("replaced", e); }
    }

    static async ValueTask<string> Recovers(bool suspend)
    {
        string seen;
        try { seen = "value " + await Replaces(suspend); }
        catch (ArgumentException e) { seen = e.Message + " < " + e.InnerException.Message; }
        return seen + ", then " + await CatchesAtTop("second", suspend);
    }

    static async Task CanceledLeaf(CancellationToken token)
    {
        await _gate.Task;
        token.ThrowIfCancellationRequested();
    }

    static async ValueTask CanceledMid(CancellationToken token)
    {
        try { await CanceledLeaf(token); }
        finally { Log("  canceled finally"); }
    }

    static async Task CanceledTop(CancellationToken token) => await CanceledMid(token);

    // Awaiting a task that has faulted: the exception comes out of the innermost await.
    static async Task<int> AwaitsFailure(Task<int> task) => await task;
    static async Task<string> FailureTop(Task<int> task)
    {
        try { return (await AwaitsFailure(task)).ToString(); }
        catch (Exception e) { return e.GetType().Name + " " + e.Message; }
    }

    static async Task<int> TraceLeaf(bool suspend)
    {
        if (suspend) await _gate.Task;
        throw new InvalidOperationException("trace");
    }
    static async Task<int> TraceA(bool suspend) => await TraceLeaf(suspend);
    static async ValueTask<int> TraceB(bool suspend)
    {
        try { return await TraceA(suspend); }
        finally { Log("  trace finally"); }
    }
    static async Task<int> TraceC(bool suspend) => await TraceB(suspend);
    static async Task<string> TraceCaught(bool suspend)
    {
        try { return "" + await TraceC(suspend); }
        catch (InvalidOperationException e) { return Methods(e); }
    }

    // CoreCLR ends the trace of a task that faulted after a suspension in its dispatcher.
    static string Methods(Exception e) => string.Join(" < ",
        new StackTrace(e, false).ToString().Split('\n')
            .Select(line => line.Trim())
            .Where(line => line.Length > 0 && !line.Contains("DispatchContinuations"))
            .Select(line => line.StartsWith("at ") ? line.Substring(3).Split('(')[0] : line));

    static T Run<T>(string name, Func<T> start) where T : Task
    {
        Log(name);
        _gate = new TaskCompletionSource();
        T task = start();
        if (!task.IsCompleted)
        {
            Log("  suspended");
            _gate.SetResult();
        }
        return task;
    }

    static int Main()
    {
        bool ok = true;
        foreach (bool suspend in new[] { false, true })
        {
            string top = Run("top", () => CatchesAtTop("boom", suspend)).Result;
            Log(top);
            Log(Run("rethrow", () => Rethrows(suspend)).Result);
            string recovered = Run("recovers", () => Recovers(suspend).AsTask()).Result;
            Log(recovered);
            Log(Run("trace caught", () => TraceCaught(suspend)).Result);
            Task<int> escaped = Run("trace escapes", () => TraceC(suspend));
            Log(escaped.Status + " " + escaped.Exception.InnerExceptions.Count + " "
                + Methods(escaped.Exception.InnerException));
            Task<int> passed = Run("no handler", () => Passes("free", suspend).AsTask());
            Log(passed.Status + " " + passed.Exception.InnerException.Message);
            ok &= top == "caught boom" && escaped.IsFaulted && passed.IsFaulted
                && recovered == "replaced < original, then caught second";
        }

        var source = new CancellationTokenSource();
        source.Cancel();
        Task canceled = Run("canceled", () => CanceledTop(source.Token));
        string status = canceled.Status.ToString();
        try { canceled.GetAwaiter().GetResult(); }
        catch (OperationCanceledException e) { status += " " + (e.CancellationToken == source.Token); }
        Log(status);

        var failing = new TaskCompletionSource<int>();
        Task<string> failure = FailureTop(failing.Task);
        failing.SetException(new NotSupportedException("from the task"));
        Log(failure.Result);
        var canceling = new TaskCompletionSource<int>();
        failure = FailureTop(canceling.Task);
        canceling.SetCanceled();
        Log(failure.Result);

        return ok && status == "Canceled True" ? 42 : 1;
    }
}
