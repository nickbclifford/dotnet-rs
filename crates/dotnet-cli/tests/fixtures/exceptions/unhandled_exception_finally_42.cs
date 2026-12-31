// The finally blocks of a thread run after AppDomain.UnhandledException has been raised for
// the exception that ends it.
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
        };

        try
        {
            Throw();
        }
        finally
        {
            // The handlers have returned, and the finally blocks of the thread run.
            if (first == 1 && finallyRan) Environment.Exit(42);
        }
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
