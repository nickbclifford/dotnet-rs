using System;
using System.Linq;
using System.Reflection;
using System.Threading;

// Threads that ask for the methods of an array type at the same time get the same objects.
public static class Program
{
    public static int Main()
    {
        var found = new MethodInfo[4];
        using var start = new ManualResetEventSlim();
        var threads = Enumerable.Range(0, found.Length).Select(n => new Thread(() =>
        {
            start.Wait();
            found[n] = typeof(DateTime[,,]).GetMethod("Set");
        })).ToArray();
        foreach (var thread in threads) thread.Start();
        start.Set();
        foreach (var thread in threads) thread.Join();
        return found[0] is not null && found.All(method => ReferenceEquals(method, found[0])) ? 42 : 1;
    }
}
