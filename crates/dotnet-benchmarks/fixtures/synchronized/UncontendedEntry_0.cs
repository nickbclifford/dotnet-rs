using System.Runtime.CompilerServices;

sealed class Gate
{
    public int Value;
    public static int StaticValue;

    [MethodImpl(MethodImplOptions.Synchronized)]
    public void InstanceEntry() => Value++;

    [MethodImpl(MethodImplOptions.Synchronized)]
    public static void StaticEntry() => StaticValue++;
}

static class Program
{
    static int Main()
    {
        var gate = new Gate();
        for (int i = 0; i < 10000; i++)
        {
            gate.InstanceEntry();
            Gate.StaticEntry();
        }
        return gate.Value == 10000 && Gate.StaticValue == 10000 ? 0 : 1;
    }
}
