using System;

// A void Main leaves the process's status to Environment.ExitCode.
static class Program
{
    static void Main() => Environment.ExitCode = 42;
}
