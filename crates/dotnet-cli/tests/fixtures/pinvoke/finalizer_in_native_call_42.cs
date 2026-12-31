// A finalizer waits in read(2). Other threads meanwhile use string literals and reflection objects for the first time,
// and collect. The finalizer then does the same.
using System;
using System.Runtime.CompilerServices;
using System.Runtime.InteropServices;
using System.Threading;

public static unsafe class Program {
    [DllImport("libc")] static extern int pipe(int* fds);
    [DllImport("libc")] static extern nint read(int fd, byte* buffer, nint count);
    [DllImport("libc")] static extern nint write(int fd, byte* buffer, nint count);

    sealed class Waits {
        ~Waits() {
            byte data;
            entered = true;
            nint count = read(input, &data, 1);
            returned = true;
            fromFinalizer = count == 1 && data == 7 ? "from the finalizer " + typeof(Box<Waits>).Name : "failed";
        }
    }

    sealed class Box<T> { public int Value; public void Method() { } }

    static volatile bool entered, returned;
    static volatile string fromFinalizer;
    static int input;

    [MethodImpl(MethodImplOptions.NoInlining)]
    static void Create() => new Waits();

    static bool UseNewObjects<T>(string literal, string expected) {
        var type = typeof(Box<T>);
        return literal + type.GetGenericArguments()[0].Name == expected
            && type.GetMethod("Method").DeclaringType == type
            && type.GetField("Value").FieldType == typeof(int);
    }

    public static int Main() {
        int* fds = stackalloc int[2];
        if (pipe(fds) != 0) return 1;
        input = fds[0];
        Create();
        while (!entered) { GC.Collect(); Thread.Yield(); }

        // The finalizer cannot return before the write below.
        if (!UseNewObjects<long>("main ", "main Int64")) return 2;
        GC.Collect();
        bool worked = false;
        var worker = new Thread(() => worked = UseNewObjects<short>("worker ", "worker Int16"));
        worker.Start();
        worker.Join();
        if (!worked) return 3;
        GC.Collect();
        if (returned) return 4;

        byte data = 7;
        if (write(fds[1], &data, 1) != 1) return 5;
        GC.WaitForPendingFinalizers();
        return fromFinalizer == "from the finalizer Box`1" ? 42 : 6;
    }
}
