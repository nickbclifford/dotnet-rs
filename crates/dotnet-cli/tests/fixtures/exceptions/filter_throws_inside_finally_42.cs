using System;
using System.Collections.Generic;

// An exception that leaves a filter ends the filter, not its method. The `finally` and fault
// blocks around the filter run once, when the first exception unwinds.
public class Program
{
    static readonly List<string> Events = new List<string>();
    static int _failures;

    static void Note(string text) => Events.Add(text);
    static int Boom(int d) => throw new InvalidOperationException("boom" + d);
    static bool Noted(string name, bool answer) { Note("filter " + name); return answer; }

    static void Finally()
    {
        try { Boom(1); }
        catch (Exception) when (Boom(2) == 0) { Note("wrong"); }
        finally { Note("finally"); }
    }

    static void ThrowInFilterItself(string text)
    {
        try { Boom(1); }
        catch (Exception) when (text.Length == 0) { Note("wrong"); }
        finally { Note("finally"); }
    }

    static void Nested()
    {
        try
        {
            try
            {
                try { Boom(1); }
                finally { Note("inside"); }
            }
            catch (Exception) when (Boom(2) == 0) { Note("wrong"); }
            finally { Note("1"); }
        }
        finally { Note("2"); }
    }

    static void OuterHandlesInSameMethod()
    {
        try
        {
            try { Boom(1); }
            catch (Exception) when (Boom(2) == 0) { Note("wrong"); }
            finally { Note("finally"); }
        }
        catch (InvalidOperationException e) when (Noted("outer", true)) { Note("caught " + e.Message); }
        finally { Note("outer finally"); }
    }

    static void NextClause()
    {
        try { Boom(1); }
        catch (InvalidOperationException) when (Boom(2) == 0) { Note("wrong"); }
        catch (InvalidOperationException) when (Boom(3) == 0) { Note("wrong"); }
        catch (InvalidOperationException e) { Note("next " + e.Message); }
        finally { Note("finally"); }
    }

    static bool FilterWithCleanup(int depth)
    {
        try
        {
            if (depth == 0) Boom(9);
            return FilterWithCleanup(depth - 1);
        }
        finally { Note("cleanup " + depth); }
    }
    static void CleanupInsideFilter()
    {
        try { Boom(1); }
        catch (Exception) when (FilterWithCleanup(2)) { Note("wrong"); }
        finally { Note("finally"); }
    }

    // The filter of one method runs while the frames of others are above it.
    static void Across()
    {
        try { Middle(); }
        catch (Exception) when (Boom(3) == 0) { Note("wrong"); }
        finally { Note("across"); }
    }
    static void Middle()
    {
        try { Deepest(); }
        catch (Exception) when (Boom(2) == 0) { Note("wrong"); }
        finally { Note("middle"); }
    }
    static void Deepest()
    {
        try { Boom(1); }
        finally { Note("deepest"); }
    }

    // A filter that throws inside a filter that throws.
    static bool ThrowingFilter(int depth)
    {
        try { Boom(depth); }
        catch (Exception) when (depth > 0 ? ThrowingFilter(depth - 1) : Boom(9) == 0) { Note("wrong"); }
        finally { Note("nested " + depth); }
        return true;
    }
    static void FiltersInFilters()
    {
        try { Boom(1); }
        catch (Exception) when (ThrowingFilter(2)) { Note("wrong"); }
        finally { Note("finally"); }
    }

    // The exception of the filter is handled inside the filter.
    static bool Handled()
    {
        try
        {
            try { Boom(4); }
            catch (Exception) when (Boom(5) == 0) { Note("wrong"); }
            finally { Note("inner"); }
        }
        catch (InvalidOperationException e) { Note("handled " + e.Message); }
        return true;
    }
    static void HandledInsideFilter()
    {
        try { Boom(1); }
        catch (InvalidOperationException e) when (Handled()) { Note("caught " + e.Message); }
        finally { Note("finally"); }
    }

    // The exception that the outer catch holds is still the current one after the filter ended.
    static void InsideCatch()
    {
        try { Boom(1); }
        catch (InvalidOperationException)
        {
            try
            {
                try { Boom(2); }
                catch (Exception) when (Boom(3) == 0) { Note("wrong"); }
                finally { Note("inner"); }
            }
            catch (InvalidOperationException e) { Note("caught " + e.Message); }
            throw;
        }
        finally { Note("outer"); }
    }

    static void InsideFinally()
    {
        try { Boom(1); }
        finally
        {
            try
            {
                try { Boom(2); }
                catch (Exception) when (Boom(3) == 0) { Note("wrong"); }
                finally { Note("inner"); }
            }
            catch (InvalidOperationException e) { Note("caught " + e.Message); }
            Note("end");
        }
    }

    static void LeavesFinally()
    {
        try { Boom(1); }
        finally
        {
            try { Boom(2); }
            catch (Exception) when (Boom(3) == 0) { Note("wrong"); }
            finally { Note("inner"); }
        }
    }

    // The compiler guards MoveNext with a fault block that calls Dispose.
    static IEnumerable<int> Iterator()
    {
        try
        {
            yield return 1;
            try { Boom(1); }
            catch (Exception) when (Boom(2) == 0) { Note("wrong"); }
            yield return 2;
        }
        finally { Note("iterator finally"); }
    }
    static void Fault() { foreach (int i in Iterator()) Note("item " + i); }

    sealed class Resource : IDisposable { public void Dispose() => Note("dispose"); }
    static void Using()
    {
        using (new Resource())
        {
            try { Boom(1); }
            catch (Exception) when (Boom(2) == 0) { Note("wrong"); }
        }
    }

    // A lock that was released twice would throw SynchronizationLockException.
    static void Lock(object gate)
    {
        lock (gate)
        {
            try { Boom(1); }
            catch (Exception) when (Boom(2) == 0) { Note("wrong"); }
        }
    }
    static void LockInFilter(object gate)
    {
        try { Boom(1); }
        catch (Exception) when (Locked(gate)) { Note("wrong"); }
        finally { Note("held " + System.Threading.Monitor.IsEntered(gate)); }
    }
    static bool Locked(object gate) { lock (gate) { return Boom(2) == 0; } }

    static int Operands(int d)
    {
        try { return d + (d * Boom(1)); }
        catch (Exception) when (d + Boom(2) == 0) { return -1; }
        finally { Note("finally " + Math.Max(d, 3)); }
    }

    static void Callback()
    {
        try { Array.ForEach(new[] { 1, 2 }, i => Boom(i)); }
        catch (Exception) when (Array.TrueForAll(new[] { 7 }, i => Boom(i) == 0)) { Note("wrong"); }
        finally { Note("finally"); }
    }

    public static bool PublicBoom() => Boom(8) == 0;
    static void Reflection()
    {
        try { Boom(1); }
        catch (Exception) when ((bool)typeof(Program).GetMethod("PublicBoom")!.Invoke(null, null)!) { Note("wrong"); }
        finally { Note("finally"); }
    }

    static class BadInit
    {
        public static bool Value = Boom(6) == 0;
        public static bool Get() => Value;
    }
    static void Initializer()
    {
        try { Boom(1); }
        catch (Exception) when (BadInit.Get()) { Note("wrong"); }
        finally { Note("finally"); }
    }

    static void Loop()
    {
        int count = 0;
        for (int i = 0; i < 50; i++)
        {
            try
            {
                try { Boom(i); }
                catch (Exception) when (Boom(i) == 0) { count += 1000; }
                finally { count++; }
            }
            catch (InvalidOperationException) { count++; }
        }
        Note("count " + count);
    }

    static void Check(string name, Action run, string expected)
    {
        Events.Clear();
        try { run(); Note("returned"); }
        catch (Exception e) { Note("threw " + e.GetType().Name + " " + e.Message); }
        string actual = string.Join(", ", Events);
        Console.WriteLine(name + ": " + actual);
        if (actual != expected)
        {
            Console.WriteLine("  expected " + expected);
            _failures++;
        }
    }

    public static int Main()
    {
        const string Threw = "threw InvalidOperationException boom1";
        Check("finally", Finally, "finally, " + Threw);
        Check("throw in filter itself", () => ThrowInFilterItself(null!), "finally, " + Threw);
        Check("nested regions", Nested, "inside, 1, 2, " + Threw);
        Check("outer handler", OuterHandlesInSameMethod, "filter outer, finally, caught boom1, outer finally, returned");
        Check("next clause", NextClause, "next boom1, finally, returned");
        Check("cleanup inside filter", CleanupInsideFilter, "cleanup 0, cleanup 1, cleanup 2, finally, " + Threw);
        Check("across frames", Across, "deepest, middle, across, " + Threw);
        Check("filters in filters", FiltersInFilters, "nested 0, nested 1, nested 2, finally, " + Threw);
        Check("handled inside filter", HandledInsideFilter, "inner, handled boom4, caught boom1, finally, returned");
        Check("inside catch", InsideCatch, "inner, caught boom2, outer, " + Threw);
        Check("inside finally", InsideFinally, "inner, caught boom2, end, " + Threw);
        Check("leaves finally", LeavesFinally, "inner, threw InvalidOperationException boom2");
        Check("fault", Fault, "item 1, iterator finally, " + Threw);
        Check("using", Using, "dispose, " + Threw);
        Check("lock", () => Lock(new object()), Threw);
        Check("lock in filter", () => LockInFilter(new object()), "held False, " + Threw);
        Check("operands", () => Operands(2), "finally 3, " + Threw);
        Check("callback", Callback, "finally, " + Threw);
        Check("reflection", Reflection, "finally, " + Threw);
        Check("initializer", Initializer, "finally, " + Threw);
        Check("loop", Loop, "count 100, returned");
        return _failures == 0 ? 42 : 1;
    }
}
