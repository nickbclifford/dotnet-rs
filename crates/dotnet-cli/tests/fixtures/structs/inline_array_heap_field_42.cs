using System.Runtime.CompilerServices;

[InlineArray(2)]
public struct Pair
{
    private object? first;

    public object? First
    {
        get => first;
        set => first = value;
    }
}

public sealed class Holder
{
    public Pair Values;
}

public sealed class Payload(int number)
{
    public readonly int Number = number;
}

public struct Entry
{
    public int Offset;
    public Payload? Value;
}

[InlineArray(2)]
public struct Entries
{
    private Entry first;
}

public sealed class NestedHolder
{
    public Entries Values;
}

static class Program
{
    static int Main()
    {
        var holder = new Holder();
        if (holder.Values[0] is not null) return 1;
        if (holder.Values[1] is not null) return 2;

        var first = new object();
        var second = new object();
        holder.Values[1] = second;
        holder.Values.First = first;
        if (!ReferenceEquals(holder.Values[0], first)) return 3;

        var replacement = new object();
        holder.Values[0] = replacement;
        if (!ReferenceEquals(holder.Values.First, replacement)) return 4;
        if (!ReferenceEquals(holder.Values[1], second)) return 5;

        var nested = new NestedHolder();
        if (nested.Values[1].Value is not null) return 6;
        nested.Values[0].Value = new Payload(12);
        nested.Values[1].Value = new Payload(20);
        nested.Values[1].Offset = 10;
        GC.Collect();
        if (nested.Values[0].Value?.Number != 12) return 7;
        if (nested.Values[1].Value?.Number != 20) return 8;
        return nested.Values[1].Offset == 10 ? 42 : 9;
    }
}
