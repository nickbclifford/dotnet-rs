using System;
using System.Runtime;
using System.Runtime.CompilerServices;

// Every public member of DependentHandle, on an allocated and on a default handle.
static class Program
{
    static bool Throws(Action action)
    {
        try { action(); return false; }
        catch (InvalidOperationException) { return true; }
    }

    [MethodImpl(MethodImplOptions.NoInlining)]
    static DependentHandle ForDeadKey() => new DependentHandle(new object(), "value");

    static int Main()
    {
        DependentHandle none = default;
        if (none.IsAllocated) return 1;
        if (!Throws(() => _ = none.Target)) return 2;
        if (!Throws(() => _ = none.Dependent)) return 3;
        if (!Throws(() => _ = none.TargetAndDependent)) return 4;
        if (!Throws(() => none.Target = null)) return 5;
        if (!Throws(() => none.Dependent = "x")) return 6;
        none.Dispose();

        var key = new object();
        var handle = new DependentHandle(key, "first");
        if (!handle.IsAllocated || handle.Target != key || (string)handle.Dependent != "first") return 10;
        handle.Dependent = "second";
        var (target, dependent) = handle.TargetAndDependent;
        if (target != key || (string)dependent != "second") return 11;
        // The target can only be cleared, and clearing it drops the dependent for good.
        if (!Throws(() => handle.Target = "other") || handle.Target != key) return 12;
        handle.Target = null;
        if (handle.Target != null || handle.Dependent != null) return 13;
        handle.Dependent = "third";
        if (handle.Dependent != null) return 14;
        handle.Dispose();
        handle.Dispose();
        if (handle.IsAllocated || !Throws(() => _ = handle.Target)) return 15;

        using var untargeted = new DependentHandle(null, "orphan");
        if (!untargeted.IsAllocated || untargeted.Dependent != null) return 20;

        using var dead = ForDeadKey();
        GC.Collect();
        GC.WaitForPendingFinalizers();
        GC.Collect();
        if (dead.Target != null || dead.Dependent != null) return 21;
        GC.KeepAlive(key);

        // ConditionalWeakTable keeps its entries in DependentHandles.
        var table = new ConditionalWeakTable<object, string>();
        table.Add(key, "entry");
        table.AddOrUpdate(key, "replaced");
        if (!table.TryGetValue(key, out string entry) || entry != "replaced") return 30;
        if (!table.Remove(key) || table.TryGetValue(key, out _)) return 31;
        return 42;
    }
}
