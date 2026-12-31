// The finalizer thread is in pause(2) for good. The main thread and a new thread then use string literals and Type
// objects for the first time. After Main returns, the process waits for the finalizer.
using System;
using System.Runtime.CompilerServices;
using System.Runtime.InteropServices;
using System.Threading;

public class Program {
    [DllImport("libc")] static extern int pause();

    sealed class Blocks { ~Blocks() { entered = true; pause(); } }
    sealed class OnMain<T> { }
    sealed class OnWorker<T> { }

    static volatile bool entered;

    [MethodImpl(MethodImplOptions.NoInlining)]
    static void Create() => new Blocks();

    public static void Main() {
        Create();
        while (!entered) { GC.Collect(); Thread.Yield(); }
        Console.WriteLine("a new literal");
        Console.WriteLine(typeof(OnMain<Program[]>));
        var worker = new Thread(() => Console.WriteLine(typeof(OnWorker<Program[]>)));
        worker.Start();
        worker.Join();
        Console.WriteLine("returning");
    }
}
