using System;
using System.Collections.Generic;
using System.Linq;
using System.Reflection;

public class Box<T> { public enum Side { Left, Right } }
public ref struct OnStack { public int Value; }

// A type that is not the runtime's, whatever it is asked for.
public class Foreign : TypeDelegator
{
    public Foreign() : base(typeof(int)) { }
    public override Type UnderlyingSystemType => null!;
}

// What Array.CreateInstance and CreateInstanceFromArrayType refuse, and in what order they check.
public static class Program
{
    private const string Null = nameof(ArgumentNullException);
    private const string Range = nameof(ArgumentOutOfRangeException);
    private const string Argument = nameof(ArgumentException);
    private const string Unsupported = nameof(NotSupportedException);
    private const string Memory = nameof(OutOfMemoryException);

    private static int failures;

    // `expected` is the exception's type and, after a colon, its ParamName, then text its message has.
    private static void Check(string name, string expected, string message, Func<Array> create)
    {
        string actual;
        string text = "";
        try { actual = create().GetType().ToString(); }
        catch (Exception e)
        {
            actual = e.GetType().Name;
            text = e.Message;
            if (e is ArgumentException { ParamName: not null } argument) actual += ":" + argument.ParamName;
        }
        if (actual == expected && text.Contains(message)) return;
        Console.WriteLine(name + ": " + actual + " (" + text + "), expected " + expected + " (" + message + ")");
        failures++;
    }

    private static void ElementTypes()
    {
        const string Open = "Cannot create arrays of open type.";
        const string ByRefLike = "Cannot create arrays of ByRef-like values.";
        const string Other = "Type is not supported.";
        Type parameter = typeof(List<>).GetGenericArguments()[0];
        var refused = new (Type Type, string Message)[]
        {
            (typeof(void), "Arrays of System.Void are not supported."),
            (typeof(int).MakeByRefType(), Other),
            (parameter, Other),
            (parameter.MakeByRefType(), Other),
            (typeof(List<>), Open),
            (typeof(Box<>.Side), Open),
            (parameter.MakeArrayType(), Open),
            (typeof(Span<int>), ByRefLike),
            (typeof(Span<>), ByRefLike),
            (typeof(OnStack), ByRefLike),
            (typeof(TypedReference), ByRefLike),
        };
        int[] tooMany = Enumerable.Repeat(1, 33).ToArray();
        foreach (var (type, message) in refused)
        {
            Check(type + ", length", Unsupported, message, () => Array.CreateInstance(type, 1));
            Check(type + ", two lengths", Unsupported, message, () => Array.CreateInstance(type, 1, 1));
            Check(type + ", bounds", Unsupported, message, () => Array.CreateInstance(type, new[] { 1 }, new[] { 1 }));
            // Signs come before the element type, which comes before the rank and the size.
            Check(type + ", negative", Range + ":length", "", () => Array.CreateInstance(type, -1));
            Check(type + ", rank 33", Unsupported, message, () => Array.CreateInstance(type, tooMany));
            Check(type + ", too long", Unsupported, message, () => Array.CreateInstance(type, int.MaxValue));
        }
        Check("rank 33", nameof(TypeLoadException), "'System.Int32[,,,,,,,,,,,,,,,,,,,,,,,,,,,,,,,,]' from assembly 'System.Private.CoreLib, Version=", () => Array.CreateInstance(typeof(int), tooMany));
        tooMany[0] = tooMany[1] = 1 << 16;
        Check("rank 33 before size", nameof(TypeLoadException), "too many dimensions", () => Array.CreateInstance(typeof(int), tooMany));

        Type foreign = new Foreign();
        Check("foreign", Argument + ":elementType", "provided by the runtime", () => Array.CreateInstance(foreign, 1));
        Check("foreign, negative int", Range + ":length2", "", () => Array.CreateInstance(foreign, 1, -1));
        Check("foreign, negative int[]", Argument + ":elementType", "", () => Array.CreateInstance(foreign, new[] { 1, -1 }));
        Check("foreign, no lengths", Argument, "at least one rank", () => Array.CreateInstance(foreign, new int[0]));
    }

    private static void Dimensions()
    {
        Type i = typeof(int);
        const string Counts = "Number of lengths and lowerBounds must match.";
        const string Upper = "Higher indices will exceed Int32.MaxValue";
        Check("null type", Null + ":elementType", "", () => Array.CreateInstance(null!, -1));
        Check("null type, null lengths", Null + ":elementType", "", () => Array.CreateInstance(null!, (int[])null!));
        Check("null type, null long lengths", Null + ":lengths", "", () => Array.CreateInstance(null!, (long[])null!));
        Check("null type, long too large", Range + ":len", "larger than 2GB", () => Array.CreateInstance(null!, 1L << 40));
        Check("null lengths", Null + ":lengths", "", () => Array.CreateInstance(i, null!, new[] { 1 }));
        Check("null bounds", Null + ":lowerBounds", "", () => Array.CreateInstance(i, new int[0], null!));
        Check("counts", Argument, Counts, () => Array.CreateInstance(i, new[] { 1, 2 }, new[] { 1 }));
        Check("counts before empty", Argument, Counts, () => Array.CreateInstance(i, new int[0], new[] { 1 }));
        Check("empty", Argument, "Must provide at least one rank.", () => Array.CreateInstance(i, new int[0], new int[0]));
        Check("empty long", Argument, "Must provide at least one rank.", () => Array.CreateInstance(i, new long[0]));

        Check("length", Range + ":length", "length ('-1') must be a non-negative value.", () => Array.CreateInstance(i, -1));
        Check("length1", Range + ":length1", "Actual value was -1.", () => Array.CreateInstance(i, -1, -2));
        Check("length2", Range + ":length2", "", () => Array.CreateInstance(i, 0, -2, -3));
        Check("length3", Range + ":length3", "", () => Array.CreateInstance(i, 0, 0, -3));
        Check("lengths[1]", Range + ":lengths[1]", "Non-negative number required.", () => Array.CreateInstance(i, 1, -1, 1, -2));
        Check("long lengths[0]", Range + ":lengths[0]", "", () => Array.CreateInstance(i, -1L));
        Check("lengths[0], bounds", Range + ":lengths[0]", "", () => Array.CreateInstance(i, new[] { -1 }, new[] { int.MaxValue }));

        Check("upper bound", Range, Upper, () => Array.CreateInstance(i, new[] { 2 }, new[] { int.MaxValue }));
        Check("upper bound before size", Range, Upper, () => Array.CreateInstance(i, new[] { 5, 1 << 16, 1 << 16 }, new[] { int.MaxValue, 0, 0 }));
        Check("size before upper bound", Memory, "", () => Array.CreateInstance(i, new[] { 1 << 16, 1 << 16, 5 }, new[] { 0, 0, int.MaxValue }));
        Check("too long", Memory, "Array dimensions exceeded supported range.", () => Array.CreateInstance(typeof(byte), int.MaxValue));
        Check("too long and empty", Memory, "", () => Array.CreateInstance(typeof(byte), int.MaxValue, 0));
    }

    private static void ArrayTypes()
    {
        Type vector = typeof(int[]);
        Type grid = typeof(int[,]);
        Type open = typeof(List<>).GetGenericArguments()[0];
        const string Indices = "Indices length does not match the array rank.";
        Check("from null", Null + ":arrayType", "", () => Array.CreateInstanceFromArrayType(null!, -1));
        Check("from null, null lengths", Null + ":arrayType", "", () => Array.CreateInstanceFromArrayType(null!, null!));
        Check("from, null lengths", Null + ":lengths", "", () => Array.CreateInstanceFromArrayType(vector, null!));
        Check("from, null bounds", Null + ":lowerBounds", "", () => Array.CreateInstanceFromArrayType(vector, new[] { 1 }, null!));
        Check("from int", Argument + ":arrayType", "Must be an array type.", () => Array.CreateInstanceFromArrayType(typeof(int), 1));
        Check("from int, negative", Range + ":length", "", () => Array.CreateInstanceFromArrayType(typeof(int), -1));
        Check("from int, negative int[]", Argument + ":arrayType", "", () => Array.CreateInstanceFromArrayType(typeof(int), new[] { -1 }));
        Check("from int, counts", Argument, "Number of lengths", () => Array.CreateInstanceFromArrayType(typeof(int), new[] { 1, 1 }, new[] { 1 }));
        Check("from delegator", Argument + ":arrayType", "provided by the runtime", () => Array.CreateInstanceFromArrayType(new TypeDelegator(vector), 1));
        Check("from T[,], one length", Argument + ":arrayType", "Only single dimensional", () => Array.CreateInstanceFromArrayType(grid, 1));
        Check("from T[,], one of two", Argument, Indices, () => Array.CreateInstanceFromArrayType(grid, new[] { -1 }));
        Check("from T[], none", Argument, Indices, () => Array.CreateInstanceFromArrayType(vector, new int[0], new int[0]));
        Check("from T[], bound", Argument, "lower bound of target array must be zero", () => Array.CreateInstanceFromArrayType(vector, new[] { -1 }, new[] { 1 }));
        Check("from T[,], negative", Range + ":lengths[1]", "", () => Array.CreateInstanceFromArrayType(grid, 1, -1));
        Check("from T[,], upper bound", Range, "", () => Array.CreateInstanceFromArrayType(grid, new[] { 1, 2 }, new[] { 0, int.MaxValue }));
        Check("from T[,], size", Memory, "", () => Array.CreateInstanceFromArrayType(grid, 1 << 16, 1 << 16));
        foreach (Type type in new[] { open.MakeArrayType(), typeof(List<>).MakeArrayType() })
        {
            Check("from " + type, Unsupported, "Cannot create arrays of open type.", () => Array.CreateInstanceFromArrayType(type, 1));
        }
        Check("from open T[,]", Unsupported, "Cannot create arrays of open type.", () => Array.CreateInstanceFromArrayType(open.MakeArrayType(2), 1, 1));
    }

    public static int Main()
    {
        ElementTypes();
        Dimensions();
        ArrayTypes();
        return failures == 0 ? 42 : 1;
    }
}
