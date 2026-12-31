using System.Collections;
using System.Runtime.CompilerServices;
using System.Threading;

namespace DotnetRs;

// What System.Environment asks of the process, which the VM owns.
internal static class Process
{
    // Environment.Exit. The process ends without running another finally or catch block, so
    // no path returns to the caller.
    internal static void Exit(int exitCode)
    {
        if (BeginExit(exitCode))
        {
            try
            {
                RaiseProcessExit();
            }
            catch (Exception exception)
            {
                FailExit(exception.GetType().FullName!, exception.Message, exception.StackTrace);
            }
            CompleteExit();
        }
        // Either the VM is stopping this thread, or another call to Exit is still running
        // handlers (perhaps one of them made this call, which then never ends, as on the CLR).
        while (true)
        {
            try
            {
                Thread.Sleep(Timeout.Infinite);
            }
            catch (ThreadInterruptedException)
            {
            }
        }
    }

    // An exception that no handler takes. The VM calls this on the thread that threw, before
    // the thread ends. An exception that leaves the handlers is dropped, as on the CLR.
    internal static void NotifyUnhandledException(object exception)
    {
        try
        {
            RaiseUnhandledException(exception);
        }
        catch
        {
        }
    }

    // Environment.GetEnvironmentVariables.
    internal static IDictionary EnvironmentVariables()
    {
        var variables = new Hashtable();
        string block = EnvironmentBlock();
        int start = 0;
        while (start < block.Length)
        {
            int equals = block.IndexOf('=', start);
            int end = block.IndexOf('\0', equals);
            variables[block.Substring(start, equals - start)] =
                block.Substring(equals + 1, end - equals - 1);
            start = end + 1;
        }
        return variables;
    }

    // Sets Environment.ExitCode. False if another call has already begun the exit.
    [MethodImpl(MethodImplOptions.InternalCall)]
    private static extern bool BeginExit(int exitCode);

    // AppContext.OnProcessExit(), which raises AppDomain.ProcessExit.
    [MethodImpl(MethodImplOptions.InternalCall)]
    private static extern void RaiseProcessExit();

    // AppContext.OnUnhandledException(object), which raises AppDomain.UnhandledException.
    [MethodImpl(MethodImplOptions.InternalCall)]
    private static extern void RaiseUnhandledException(object exception);

    // End the process with Environment.ExitCode as it is now.
    [MethodImpl(MethodImplOptions.InternalCall)]
    private static extern void CompleteExit();

    // End the process as for an unhandled exception.
    [MethodImpl(MethodImplOptions.InternalCall)]
    private static extern void FailExit(string typeName, string message, string? stackTrace);

    // Every variable as "name=value\0".
    [MethodImpl(MethodImplOptions.InternalCall)]
    private static extern string EnvironmentBlock();
}
