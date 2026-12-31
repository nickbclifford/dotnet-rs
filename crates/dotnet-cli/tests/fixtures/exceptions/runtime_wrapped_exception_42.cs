using System;
using System.Reflection;
using System.Runtime.CompilerServices;
using System.Threading.Tasks;

// A thrown object that does not derive from Exception arrives in a RuntimeWrappedException.
public static class Program
{
    private const string Message =
        "An object that does not derive from System.Exception has been wrapped in a RuntimeWrappedException.";

    private static int s_failures;

    private static void ThrowObject(object o) => throw Unsafe.As<Exception>(o);

    private static void Expect(bool condition, string label)
    {
        if (!condition)
        {
            Console.WriteLine($"FAIL {label}");
            s_failures++;
        }
    }

    private static void Wraps(string label, object thrown)
    {
        try
        {
            ThrowObject(thrown);
            Expect(false, $"{label}: nothing thrown");
        }
        catch (Exception e)
        {
            Expect(e.GetType() == typeof(RuntimeWrappedException), $"{label}: type {e.GetType()}");
            Expect(e.HResult == unchecked((int)0x8013153E), $"{label}: HResult 0x{e.HResult:X8}");
            Expect(e.Message == Message, $"{label}: message {e.Message}");
            Expect(
                e is RuntimeWrappedException w && ReferenceEquals(w.WrappedException, thrown),
                $"{label}: wrapped object");
            Expect(e.StackTrace != null && e.StackTrace.Contains("ThrowObject"), $"{label}: trace {e.StackTrace}");
        }
    }

    private static async Task Async(object o)
    {
        await Task.CompletedTask;
        ThrowObject(o);
    }

    public static int Main()
    {
        object boxed = 5;
        Wraps("object", new object());
        Wraps("string", "text");
        Wraps("boxed", boxed);
        Wraps("array", new int[2]);

        bool caught = false;
        try { ThrowObject("s"); } catch { caught = true; }
        Expect(caught, "bare catch");

        caught = false;
        try { ThrowObject("s"); } catch (Exception e) when (e is RuntimeWrappedException) { caught = true; }
        Expect(caught, "filter");

        try
        {
            try { ThrowObject("s"); } catch { throw; }
            Expect(false, "rethrow: nothing thrown");
        }
        catch (RuntimeWrappedException e)
        {
            Expect((string)e.WrappedException == "s", "rethrow");
        }

        bool ranFinally = false;
        try
        {
            try { ThrowObject("s"); } finally { ranFinally = true; }
        }
        catch (RuntimeWrappedException e)
        {
            Expect(ranFinally && (string)e.WrappedException == "s", "finally");
        }

        // Each throw makes a new wrapper, and a wrapper that is thrown is not wrapped again.
        RuntimeWrappedException? first = null, second = null;
        object same = new object();
        try { ThrowObject(same); } catch (RuntimeWrappedException e) { first = e; }
        try { ThrowObject(same); } catch (RuntimeWrappedException e) { second = e; }
        Expect(first != null && second != null && !ReferenceEquals(first, second), "distinct wrappers");
        try { throw first!; } catch (RuntimeWrappedException e) { Expect(ReferenceEquals(first, e), "wrapper thrown"); }

        Task task = Async("x");
        Expect(
            task.IsFaulted && task.Exception!.InnerException is RuntimeWrappedException,
            $"task {task.Status}");

        try
        {
            ((Action)(() => ThrowObject("d"))).DynamicInvoke();
            Expect(false, "DynamicInvoke: nothing thrown");
        }
        catch (TargetInvocationException e)
        {
            Expect(e.InnerException is RuntimeWrappedException, "DynamicInvoke");
        }

        try
        {
            typeof(Program)
                .GetMethod(nameof(ThrowObject), BindingFlags.NonPublic | BindingFlags.Static)!
                .Invoke(null, new object[] { "r" });
            Expect(false, "Invoke: nothing thrown");
        }
        catch (TargetInvocationException e)
        {
            Expect(e.InnerException is RuntimeWrappedException, "Invoke");
        }

        Console.WriteLine(s_failures == 0 ? "ok" : $"{s_failures} failures");
        return s_failures == 0 ? 42 : 1;
    }
}
