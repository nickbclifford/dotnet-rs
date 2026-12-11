using System;
using System.Runtime.CompilerServices;
using System.Threading;

sealed class InstanceGate
{
    [MethodImpl(MethodImplOptions.Synchronized)]
    public int Reenter(int depth)
    {
        if (!Monitor.IsEntered(this)) return -1;
        return depth == 0 ? 0 : 1 + Reenter(depth - 1);
    }

    [MethodImpl(MethodImplOptions.Synchronized)]
    public int CatchInside()
    {
        try { throw new InvalidOperationException(); }
        catch (InvalidOperationException) { return Monitor.IsEntered(this) ? 42 : -1; }
    }
}

sealed class GenericGate<T>
{
    [MethodImpl(MethodImplOptions.Synchronized)]
    public static bool CrossCheck() =>
        Monitor.IsEntered(typeof(GenericGate<T>)) && !ProbeString();

    public static bool ProbeString() => Monitor.IsEntered(typeof(GenericGate<string>));
}

static class Program
{
    [MethodImpl(MethodImplOptions.Synchronized)]
    static bool StaticEntered() => Monitor.IsEntered(typeof(Program));

    static int Main()
    {
        var gate = new InstanceGate();
        if (gate.Reenter(4) != 4) return 1;
        if (gate.CatchInside() != 42) return 2;
        if (Monitor.IsEntered(gate)) return 3;
        if (!StaticEntered() || Monitor.IsEntered(typeof(Program))) return 4;
        if (!GenericGate<int>.CrossCheck() || GenericGate<string>.CrossCheck()) return 5;
        return 42;
    }
}
