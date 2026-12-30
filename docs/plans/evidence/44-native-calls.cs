// Cases for a thread inside a P/Invoke that does not return. CASE selects one.
using System;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Threading;

public static unsafe class Program {
    [DllImport("libc")] static extern int pause();
    [DllImport("libc")] static extern int getpid();
    [DllImport("libc")] static extern int usleep(uint us);
    [DllImport("libc")] static extern int pipe(int* fds);
    [DllImport("libc")] static extern nint read(int fd, byte* buffer, nint count);
    [DllImport("libc", EntryPoint = "read")] static extern nint readArray(int fd, byte[] buffer, nint count);
    [DllImport("libc")] static extern nint write(int fd, byte* buffer, nint count);
    [DllImport("libc")] static extern void qsort(int* items, nint count, nint size, delegate* unmanaged<int*, int*, int> compare);

    [DllImport("libc", SetLastError = true)] static extern int close(int fd);
    [DllImport("libm.so.6")] static extern double sqrt(double value);
    [DllImport("libc")] static extern long time(out long now);
    delegate double Sqrt(double value);

    [UnmanagedCallersOnly] static int Compare(int* a, int* b) { GC.Collect(); return a->CompareTo(*b); }

    static Thread Start(ThreadStart body, bool background) {
        var thread = new Thread(body) { IsBackground = background };
        thread.Start();
        Thread.Sleep(200);
        return thread;
    }

    sealed class Tracked { ~Tracked() => Console.WriteLine("finalized"); }
    sealed class Blocks { ~Blocks() { Console.WriteLine("blocking"); pause(); } }
    static void MakeBlocks() { new Blocks(); }
    static void Garbage() { for (int i = 0; i < 1000; i++) new Tracked(); }
    static object shared;

    public static int Main() {
        switch (Environment.GetEnvironmentVariable("CASE")) {
            case "exit":                    // a background thread never returns from native code
                Start(() => pause(), true);
                break;
            case "collect":                 // a collection while it is there
                Start(() => pause(), true);
                GC.Collect();
                Console.WriteLine("collected");
                break;
            case "foreground-exit":         // Environment.Exit with a foreground thread in native code
                Start(() => pause(), false);
                Console.WriteLine("exiting");
                Environment.Exit(3);
                break;
            case "main-in-native":          // Environment.Exit while the main thread is in native code
                new Thread(() => { Thread.Sleep(200); Console.WriteLine("exiting"); Environment.Exit(4); }).Start();
                pause();
                break;
            case "throw-main-in-native":    // an unhandled exception while the main thread is there
                new Thread(() => { Thread.Sleep(200); throw new InvalidOperationException("boom"); }).Start();
                pause();
                break;
            case "roots": {                 // the blocked thread's locals and pinned buffer survive
                int* fds = stackalloc int[2];
                pipe(fds);
                int input = fds[0];
                var thread = Start(() => {
                    var kept = new object[] { "kept", new int[] { 1, 2, 3 } };
                    var buffer = new byte[16];
                    nint n;
                    fixed (byte* p = buffer) n = read(input, p, 16);
                    Console.WriteLine($"{n} {buffer[0]} {buffer[3]} {kept[0]} {((int[])kept[1])[2]}");
                }, false);
                for (int i = 0; i < 5; i++) { for (int j = 0; j < 20000; j++) shared = new byte[64]; GC.Collect(); }
                byte* data = stackalloc byte[4] { 10, 20, 30, 40 };
                write(fds[1], data, 4);
                thread.Join();
                break;
            }
            case "array": {                 // another thread writes the array that native code fills
                int* fds = stackalloc int[2];
                pipe(fds);
                int input = fds[0];
                var buffer = new byte[16];
                var thread = Start(() => Console.WriteLine($"{readArray(input, buffer, 4)} {buffer[0]} {buffer[8]}"), false);
                buffer[8] = 7;
                Console.WriteLine("wrote");
                byte* data = stackalloc byte[4] { 10, 20, 30, 40 };
                write(fds[1], data, 4);
                thread.Join();
                break;
            }
            case "return-during-gc":        // many returns that race with collections
                for (int t = 0; t < 3; t++)
                    Start(() => { for (int i = 0; ; i++) { shared = new byte[32]; usleep(50); } }, true);
                for (int i = 0; i < 200; i++) { shared = new object(); GC.Collect(); }
                break;
            case "finalizer":               // finalizers run while a thread is in native code
                Start(() => pause(), true);
                new Tracked();
                Garbage1();
                GC.Collect(); GC.WaitForPendingFinalizers();
                break;
            case "finalizer-in-native":     // the finalizer thread never returns from native code
                if (Environment.GetEnvironmentVariable("WARM") != null) Console.WriteLine("done");
                MakeBlocks();
                GC.Collect();
                Thread.Sleep(200);
                break;
            case "exit-race":               // exit while threads enter and leave native code
                for (int t = 0; t < 3; t++)
                    new Thread(() => { while (true) usleep(20); }) { IsBackground = true }.Start();
                Thread.Sleep(20);
                break;
            case "shapes": {                // other ways to reach a P/Invoke, results and errno
                int closed = close(-1), error = Marshal.GetLastPInvokeError();
                Console.WriteLine($"{closed} {error}");
                Sqrt viaDelegate = sqrt;
                var method = typeof(Program).GetMethod("sqrt", System.Reflection.BindingFlags.NonPublic | System.Reflection.BindingFlags.Static);
                Console.WriteLine($"{sqrt(16)} {viaDelegate(25)} {method.Invoke(null, new object[] { 36.0 })}");
                long result = time(out long now);
                Console.WriteLine($"{result > 0} {now > 0}");
                break;
            }
            case "callback": {              // reverse P/Invoke, with a collection inside the callback
                int* items = stackalloc int[4] { 3, 1, 4, 2 };
                qsort(items, 4, 4, &Compare);
                Console.WriteLine($"{items[0]}{items[1]}{items[2]}{items[3]}");
                break;
            }
            case "loop": case "empty": {    // cost of a call
                int n = int.Parse(Environment.GetEnvironmentVariable("N") ?? "100000"), sum = 0;
                bool call = Environment.GetEnvironmentVariable("CASE") == "loop";
                var clock = Stopwatch.StartNew();
                for (int i = 0; i < n; i++) sum += call ? getpid() & 1 : i & 1;
                Console.WriteLine($"{(clock.Elapsed.TotalNanoseconds / n):F0} ns");
                break;
            }
        }
        Console.WriteLine("done");
        return 0;
    }
    static void Garbage1() { new Tracked(); }
}
