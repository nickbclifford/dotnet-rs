using System;
using System.Threading;

// Every constructor and Start overload, and what a thread takes from the one that starts it.
static class Program
{
    static bool Throws<T>(Action action) where T : Exception
    {
        try { action(); return false; }
        catch (T) { return true; }
    }

    static int Main()
    {
        object seen = null;
        ThreadStart plain = () => seen = "plain";
        ParameterizedThreadStart parameterized = argument => seen = argument;

        foreach (int size in new[] { 0, 1, 64 * 1024, 16 * 1024 * 1024 })
        {
            seen = null;
            var one = new Thread(plain, size);
            one.Start();
            one.Join();
            if ((string)seen != "plain") return 1;
            var two = new Thread(parameterized, size);
            two.Start(size);
            two.Join();
            if ((int)seen != size) return 2;
        }
        if (!Throws<ArgumentOutOfRangeException>(() => new Thread(plain, -1))) return 3;
        if (!Throws<ArgumentNullException>(() => new Thread((ThreadStart)null, 0))) return 4;
        if (!Throws<InvalidOperationException>(() => new Thread(plain).Start("argument"))) return 5;

        // A parameterized thread started without an argument receives null.
        seen = "stale";
        var bare = new Thread(parameterized);
        bare.Start();
        bare.Join();
        if (seen != null) return 6;

        var unsafeStart = new Thread(parameterized);
        unsafeStart.UnsafeStart("unsafe");
        unsafeStart.Join();
        if ((string)seen != "unsafe") return 10;
        if (!Throws<ThreadStateException>(() => unsafeStart.UnsafeStart("again"))) return 11;
        if (!Throws<ThreadStateException>(() => unsafeStart.Start())) return 12;

        // Start flows the ExecutionContext and UnsafeStart does not.
        var ambient = new AsyncLocal<int> { Value = 5 };
        int flowed = -1;
        var safe = new Thread(() => { flowed = ambient.Value; ambient.Value = 6; });
        safe.Start();
        safe.Join();
        if (flowed != 5 || ambient.Value != 5) return 20;
        var isolated = new Thread(() => flowed = ambient.Value);
        isolated.UnsafeStart();
        isolated.Join();
        if (flowed != 0) return 21;
        return 42;
    }
}
