// Calls through unmanaged function pointers.
using System;
using System.Runtime.InteropServices;
using System.Text;

public static unsafe class Program {
    [DllImport("libc")] static extern nint dlopen(byte[] path, int flags);
    [DllImport("libc")] static extern nint dlsym(nint library, byte[] name);

    static nint Export(string library, string name) =>
        dlsym(dlopen(Encoding.ASCII.GetBytes(library + "\0"), 2), Encoding.ASCII.GetBytes(name + "\0"));

    static int Nested(delegate* unmanaged[Cdecl]<int, int> abs, int count) =>
        count == 0 ? 0 : abs(-count) + Nested(abs, count - 1);

    public static int Main() {
        var abs = (delegate* unmanaged[Cdecl]<int, int>)Export("libc.so.6", "abs");
        var time = (delegate* unmanaged<long*, long>)Export("libc.so.6", "time");
        var srand = (delegate* unmanaged<uint, void>)Export("libc.so.6", "srand");
        var rand = (delegate* unmanaged<int>)Export("libc.so.6", "rand");
        var close = (delegate* unmanaged<int, int>)Export("libc.so.6", "close");
        var pow = (delegate* unmanaged<double, double, double>)Export("libm.so.6", "pow");

        // Values below the arguments stay on the evaluation stack during the call.
        if (100 - abs(-58) * abs(1) != 42 || Nested(abs, 10) != 55) return 1;
        long now;
        if (time(&now) != now || now <= 0) return 2;
        if (pow(2, 10) != 1024) return 3;

        srand(7);
        int first = rand();
        srand(7);
        if (rand() != first) return 4;

        Marshal.GetLastSystemError();
        int closed = close(-1);
        int error = Marshal.GetLastSystemError();
        if (closed != -1 || error != 9) return 5;

        try { return abs(-1) / (abs(1) - 1); } catch (DivideByZeroException) { }
        return abs(-42);
    }
}
