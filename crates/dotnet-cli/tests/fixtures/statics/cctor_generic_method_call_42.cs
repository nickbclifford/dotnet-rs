using System;

// Calls whose call-site generics exceed the declaring type's arity must still observe the type
// as initialized after its static constructor ran, rather than re-requesting initialization.
public class GenericMethodHost
{
    public static int V;
    static GenericMethodHost() { V = 5; }
    public static T Echo<T>(T value) { return value; }
    public static int Count<T>(T[] values) { return values.Length + V; }
}

public class GenericTypeHost<T>
{
    public static int V;
    static GenericTypeHost() { V = 7; }
    public static U Pair<U>(U value, T other) { return value; }
    public static int Size() { return V; }
}

public struct ValueHost
{
    public int X;
    public static int V;
    static ValueHost() { V = 11; }
    public int Sum<T>(T extra) { return X + V; }
}

public class Program
{
    public static int Main()
    {
        if (GenericMethodHost.Echo<string>("a") != "a") return 1;
        if (GenericMethodHost.Count<int>(new int[3]) != 8) return 2;
        if (GenericTypeHost<long>.Pair<string>("b", 1L) != "b") return 3;
        if (GenericTypeHost<long>.Size() != 7) return 4;
        if (GenericTypeHost<string>.Pair<int>(9, "x") != 9) return 5;
        ValueHost v = default;
        v.X = 1;
        if (v.Sum<string>("s") != 12) return 6;
        return 42;
    }
}
