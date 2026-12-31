// AppDomain.UnhandledException for an exception that leaves Main. Every handler runs on the
// throwing thread before its finally blocks, also after a handler that throws, and a handler
// may end the process with its own exit code.
using System;

public class Program
{
    static int first;
    static bool finallyRan;
    static int throwingThread;

    static void Fail(int code)
    {
        Console.WriteLine("failed check " + code);
        Environment.Exit(code);
    }

    public static int Main()
    {
        AppDomain.CurrentDomain.UnhandledException += (sender, e) =>
        {
            first++;
            // The next handler still runs.
            throw new InvalidOperationException("from the first handler");
        };
        AppDomain.CurrentDomain.UnhandledException += (sender, e) =>
        {
            if (first != 1) Fail(1);
            if (sender != null) Fail(2);
            if (!e.IsTerminating) Fail(3);
            if (Environment.CurrentManagedThreadId != throwingThread) Fail(4);
            // Raised before any finally block of the thread runs.
            if (finallyRan) Fail(5);
            if (e.ExceptionObject is not ArgumentException { Message: "nobody catches this" }) Fail(7);
            Environment.Exit(42);
        };

        Throw();
        return 9;
    }

    static void Throw()
    {
        throwingThread = Environment.CurrentManagedThreadId;
        try
        {
            try { throw new FormatException("caught below"); } catch (FormatException) { }
            throw new ArgumentException("nobody catches this");
        }
        finally
        {
            finallyRan = true;
        }
    }
}
