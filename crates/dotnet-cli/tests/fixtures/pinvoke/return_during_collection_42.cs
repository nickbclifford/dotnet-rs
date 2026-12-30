// Three threads make short native calls, which return at any point of the main thread's collections.
using System;
using System.Runtime.InteropServices;
using System.Threading;

public static class Program {
    [DllImport("libc")] static extern int usleep(uint us);

    static volatile bool stop;
    static int failures;

    sealed class Node { public Node Next; public int Value; }

    static void Work() {
        int calls = 0;
        do {
            Node list = null;
            for (int i = 0; i < 8; i++) {
                list = new Node { Next = list, Value = i };
                usleep(20);
            }
            for (int i = 7; i >= 0; i--, list = list.Next)
                if (list.Value != i) Interlocked.Increment(ref failures);
            calls++;
        } while (!stop || calls < 2);
    }

    public static int Main() {
        var threads = new Thread[3];
        for (int i = 0; i < threads.Length; i++) (threads[i] = new Thread(Work)).Start();
        for (int i = 0; i < 50; i++) GC.Collect();
        stop = true;
        foreach (var thread in threads) thread.Join();
        return failures == 0 ? 42 : 1;
    }
}
