using System;
using System.Collections.Generic;

// A filter runs while a `finally`, fault or `catch` block is running, and its code enters and
// leaves protected blocks. Every block below the filter goes on when the filter has ended. Each
// place where a filter can run is combined with each kind of filter.
public class Program
{
    static readonly List<string> Events = new List<string>();
    static int _failures;

    static void Note(string text) => Events.Add(text);
    static int Boom(int d) => throw new InvalidOperationException("boom" + d);
    static void Handles(Exception e) => Note("handled " + e.Message);

    // ---- What a filter does. `answer` is what it returns, if it returns.

    static bool Plain(bool answer) { Note("f"); return answer; }

    static bool Cleanup(bool answer)
    {
        try { Note("f"); return answer; }
        finally { Note("f-finally"); }
    }

    // The exceptions of the unwinds that the filter interrupted stay alive.
    static bool Collects(bool answer)
    {
        try { GC.Collect(); Note("f"); return answer; }
        finally { GC.Collect(); Note("f-finally"); }
    }

    static bool CatchesOwn(bool answer)
    {
        try { Boom(71); }
        catch (InvalidOperationException e) { Note("f-catch " + e.Message); }
        return answer;
    }

    static bool CatchesFromCallee(bool answer)
    {
        try { Cleanups(1); }
        catch (InvalidOperationException e) { Note("f-catch " + e.Message); }
        finally { Note("f-finally"); }
        return answer;
    }
    static void Cleanups(int depth)
    {
        try { if (depth == 0) Boom(72); Cleanups(depth - 1); }
        finally { Note("f-" + depth); }
    }

    static bool NestedAccepts(bool answer)
    {
        try { Boom(73); }
        catch (Exception) when (Cleanup(true)) { Note("n-catch"); }
        return Cleanup(answer);
    }

    static bool NestedDeclines(bool answer)
    {
        try
        {
            try { Boom(74); }
            catch (Exception) when (Cleanup(false)) { Note("wrong"); }
            finally { Note("n-finally"); }
        }
        catch (Exception) when (CatchesOwn(true)) { Note("n-catch"); }
        return answer;
    }

    // The filter has a running `finally` itself, and a filter runs inside that.
    static bool NestedInFinally(bool answer)
    {
        try { Note("f"); }
        finally
        {
            try { Boom(75); }
            catch (Exception) when (Cleanup(true)) { Note("n-catch"); }
            Note("f-end");
        }
        return answer;
    }

    static bool NestedThrows(bool answer)
    {
        try { Boom(76); }
        catch (Exception) when (Throws(true)) { Note("wrong"); }
        catch (Exception) { Note("n-catch"); }
        return answer;
    }

    static bool Throws(bool answer)
    {
        try { return Boom(77) == 0; }
        finally { Note("f-finally"); }
    }

    static bool ThrowsFromFinally(bool answer)
    {
        try { Boom(78); }
        catch (InvalidOperationException e) { Note("f-catch " + e.Message); }
        try { return answer; }
        finally { Cleanups(0); }
    }

    static bool Callback(bool answer)
    {
        Array.ForEach(new[] { 1, 2 }, i => Cleanup(answer));
        return answer;
    }

    static bool Reflection(bool answer)
    {
        try { typeof(Program).GetMethod("PublicBoom")!.Invoke(null, null); }
        catch (System.Reflection.TargetInvocationException e) { Note("f-catch " + e.InnerException!.Message); }
        return answer;
    }
    public static void PublicBoom()
    {
        try { Boom(79); }
        finally { Note("f-finally"); }
    }

    // ---- Where the filter runs.

    static void FinallyAfterLeave(Func<bool> filter)
    {
        try { Note("body"); }
        finally
        {
            try { Boom(1); }
            catch (Exception e) when (filter()) { Handles(e); }
            Note("end");
        }
    }

    static void FinallyOfException(Func<bool> filter)
    {
        try { Boom(1); }
        finally
        {
            try { Boom(2); }
            catch (Exception e) when (filter()) { Handles(e); }
            Note("end");
        }
    }

    // The next handler of the same method takes what the filter declines.
    static void FinallyWithNextHandler(Func<bool> filter)
    {
        try { Boom(1); }
        finally
        {
            try
            {
                try { Boom(2); }
                catch (Exception e) when (filter()) { Handles(e); }
                finally { Note("inner"); }
            }
            catch (InvalidOperationException e) { Note("next " + e.Message); }
            try { Note("again"); }
            finally { Note("end"); }
        }
    }

    static void FinallyCallsMethod(Func<bool> filter)
    {
        try { Boom(1); }
        finally
        {
            try { Filtered(filter); }
            finally { Note("end"); }
        }
    }
    static void Filtered(Func<bool> filter)
    {
        try { Boom(2); }
        catch (Exception e) when (filter()) { Handles(e); }
        finally { Note("callee"); }
    }

    sealed class Resource : IDisposable
    {
        public Func<bool> Filter = null!;
        public void Dispose() { Filtered(Filter); Note("disposed"); }
    }
    static void Using(Func<bool> filter)
    {
        using (new Resource { Filter = filter }) { Boom(1); }
    }

    // The compiler guards MoveNext with a fault block that calls Dispose.
    static IEnumerable<int> Iterator(Func<bool> filter)
    {
        try { yield return 1; Boom(1); }
        finally { Filtered(filter); Note("iterator"); }
    }
    static void Fault(Func<bool> filter)
    {
        foreach (int i in Iterator(filter)) Note("item " + i);
    }

    static readonly object Gate = new object();
    static void Lock(Func<bool> filter)
    {
        try
        {
            lock (Gate)
            {
                try { Boom(1); }
                finally { Filtered(filter); }
            }
        }
        finally { Note("held " + System.Threading.Monitor.IsEntered(Gate)); }
    }

    static void Catch(Func<bool> filter)
    {
        try { Boom(1); }
        catch (InvalidOperationException)
        {
            try { Boom(2); }
            catch (Exception e) when (filter()) { Handles(e); }
            throw;
        }
        finally { Note("end"); }
    }

    static void CatchInFinally(Func<bool> filter)
    {
        try { Note("body"); }
        finally
        {
            try { Boom(1); }
            catch (InvalidOperationException outer)
            {
                try { Boom(2); }
                catch (Exception e) when (filter()) { Handles(e); }
                Note("holds " + outer.Message);
            }
            finally { Note("end"); }
        }
    }

    // ---- The exception comes from a `finally` in a frame that the filter suspends.

    static void ThrowsInFinally(bool pending)
    {
        try
        {
            try { if (pending) Boom(1); }
            finally { Boom(2); }
        }
        finally
        {
            // Runs after the filter has ended, and leaves blocks of its own.
            try { Boom(3); }
            catch (InvalidOperationException e) { Note("deep " + e.Message); }
        }
    }
    static void SuspendedAfterLeave(Func<bool> filter)
    {
        try { ThrowsInFinally(false); }
        catch (Exception e) when (filter()) { Handles(e); }
        finally { Note("end"); }
    }
    static void SuspendedOfException(Func<bool> filter)
    {
        try { ThrowsInFinally(true); }
        catch (Exception e) when (filter()) { Handles(e); }
        finally { Note("end"); }
    }

    static void SameFrame(Func<bool> filter)
    {
        try
        {
            try { Boom(1); }
            finally { Boom(2); }
        }
        catch (Exception e) when (filter()) { Handles(e); }
        finally { Note("end"); }
    }

    // A `finally` is running below the filter, in its frame, and in two frames above it.
    static void Everywhere(Func<bool> filter)
    {
        try { Boom(4); }
        finally
        {
            try
            {
                try { Note("body"); }
                finally { Outer(); }
            }
            catch (Exception e) when (filter()) { Handles(e); }
            finally { Note("inner"); }
            Note("end");
        }
    }
    static void Outer()
    {
        try { Boom(5); }
        finally { ThrowsInFinally(true); }
    }

    // Two filters see the same exception. The upper one declines or accepts.
    static void TwoFilters(Func<bool> filter)
    {
        try { Boom(4); }
        finally
        {
            try { UpperFilter(filter); }
            catch (Exception) when (Cleanup(true)) { Note("lower"); }
            Note("end");
        }
    }
    static void UpperFilter(Func<bool> filter)
    {
        try { ThrowsInFinally(true); }
        catch (Exception e) when (filter()) { Handles(e); }
        finally { Note("upper"); }
    }

    // A native method calls the code that throws, from a `finally`.
    static void SuspendedNative(Func<bool> filter)
    {
        try
        {
            try { Note("body"); }
            finally { Array.ForEach(new[] { 1, 2 }, i => ThrowsInFinally(true)); }
        }
        catch (Exception e) when (filter()) { Handles(e); }
        finally { Note("end"); }
    }

    static void Loop(Func<bool> filter)
    {
        for (int i = 0; i < 2; i++)
        {
            try { if (i == 1) continue; }
            finally
            {
                try { ThrowsInFinally(i == 0); }
                catch (Exception e) when (filter()) { Handles(e); }
                catch (InvalidOperationException) { Note("next"); }
            }
        }
    }

    // ---- The combinations.

    readonly struct Filter
    {
        public readonly string Name, Events;
        public readonly Func<bool, bool> Run;
        public readonly bool Ends;
        public Filter(string name, Func<bool, bool> run, string events, bool ends = true)
        {
            Name = name; Run = run; Events = events; Ends = ends;
        }
    }

    // `accepted` and `declined` are the expected events; `*` stands for those of the filter. The
    // filter runs more than once when an exception that a `finally` replaces has passed it before.
    static void Check(string name, Action<Func<bool>> place, string accepted, string declined)
    {
        foreach (Filter filter in Filters)
        {
            foreach (bool answer in new[] { true, false })
            {
                Events.Clear();
                try { place(() => filter.Run(answer)); Note("returned"); }
                catch (InvalidOperationException e) { Note("threw " + e.Message); }
                string actual = string.Join(", ", Events);
                string expected = (answer && filter.Ends ? accepted : declined).Replace("*", filter.Events);
                string title = name + " / " + filter.Name + " " + answer;
                Console.WriteLine(title + ": " + actual);
                if (actual != expected)
                {
                    Console.WriteLine("  expected " + expected);
                    _failures++;
                }
            }
        }
    }

    static readonly Filter[] Filters =
    {
        new Filter("plain", Plain, "f"),
        new Filter("cleanup", Cleanup, "f, f-finally"),
        new Filter("collects", Collects, "f, f-finally"),
        new Filter("catches", CatchesOwn, "f-catch boom71"),
        new Filter("catches from callee", CatchesFromCallee, "f-0, f-1, f-catch boom72, f-finally"),
        new Filter("nested accepts", NestedAccepts, "f, f-finally, n-catch, f, f-finally"),
        new Filter("nested declines", NestedDeclines, "f, f-finally, f-catch boom71, n-finally, n-catch"),
        new Filter("nested in finally", NestedInFinally, "f, f, f-finally, n-catch, f-end"),
        new Filter("nested throws", NestedThrows, "f-finally, n-catch"),
        new Filter("throws", Throws, "f-finally", false),
        new Filter("throws from finally", ThrowsFromFinally, "f-catch boom78, f-0", false),
        new Filter("callback", Callback, "f, f-finally, f, f-finally"),
        new Filter("reflection", Reflection, "f-finally, f-catch boom79"),
    };

    public static int Main()
    {
        Check("finally after leave", FinallyAfterLeave,
            "body, *, handled boom1, end, returned", "body, *, threw boom1");
        Check("finally of exception", FinallyOfException,
            "*, handled boom2, end, threw boom1", "*, threw boom2");
        Check("next handler", FinallyWithNextHandler,
            "*, handled boom2, inner, again, end, threw boom1", "*, inner, next boom2, again, end, threw boom1");
        Check("finally calls method", FinallyCallsMethod,
            "*, handled boom2, callee, end, threw boom1", "*, callee, end, threw boom2");
        Check("using", Using,
            "*, handled boom2, callee, disposed, threw boom1", "*, callee, threw boom2");
        Check("fault", Fault,
            "item 1, *, handled boom2, callee, iterator, threw boom1", "item 1, *, callee, threw boom2");
        Check("lock", Lock,
            "*, handled boom2, callee, held False, threw boom1", "*, callee, held False, threw boom2");
        Check("catch", Catch,
            "*, handled boom2, end, threw boom1", "*, end, threw boom2");
        Check("catch in finally", CatchInFinally,
            "body, *, handled boom2, holds boom1, end, returned", "body, *, end, threw boom2");
        Check("suspended after leave", SuspendedAfterLeave,
            "*, deep boom3, handled boom2, end, returned", "*, deep boom3, end, threw boom2");
        Check("suspended of exception", SuspendedOfException,
            "*, *, deep boom3, handled boom2, end, returned", "*, *, deep boom3, end, threw boom2");
        Check("same frame", SameFrame,
            "*, *, handled boom2, end, returned", "*, *, end, threw boom2");
        Check("everywhere", Everywhere,
            "body, *, *, *, deep boom3, handled boom2, inner, end, threw boom4", "body, *, *, *, deep boom3, inner, threw boom2");
        Check("two filters", TwoFilters,
            "*, *, deep boom3, handled boom2, upper, end, threw boom4",
            "*, f, f-finally, *, f, f-finally, deep boom3, upper, lower, end, threw boom4");
        Check("suspended native", SuspendedNative,
            "body, *, *, deep boom3, handled boom2, end, returned", "body, *, *, deep boom3, end, threw boom2");
        Check("loop", Loop,
            "*, *, deep boom3, handled boom2, *, deep boom3, handled boom2, returned",
            "*, *, deep boom3, next, *, deep boom3, next, returned");
        return _failures == 0 ? 42 : 1;
    }
}
