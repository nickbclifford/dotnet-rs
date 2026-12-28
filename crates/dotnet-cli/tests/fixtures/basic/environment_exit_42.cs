using System;

// Environment.Exit raises ProcessExit, then ends the process without running a finally or catch
// block. A handler sees the code in Environment.ExitCode and can replace it.
static class Program
{
    static int Main()
    {
        if (Environment.ExitCode != 0) return 1;
        Environment.ExitCode = 5;
        if (Environment.ExitCode != 5) return 2;

        AppDomain.CurrentDomain.ProcessExit += (sender, args) =>
        {
            if (!ReferenceEquals(sender, AppDomain.CurrentDomain)) Environment.ExitCode = 11;
            else Environment.ExitCode = Environment.ExitCode == 300 ? 42 : 12;
        };
        try
        {
            Environment.Exit(300);
            return 3;
        }
        catch
        {
            Environment.ExitCode = 4;
            return 4;
        }
        finally
        {
            Environment.ExitCode = 6;
        }
    }
}
