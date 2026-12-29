using System;

// C# compiles a member call or an `in` argument on `a[i, j]` to `readonly. call T[,]::Address`
// when `T` is a type parameter.
public class Program
{
    private interface ICounter
    {
        void Add(int amount);
        int Value { get; }
    }

    private struct Counter : ICounter
    {
        private int _value;
        public void Add(int amount) => _value += amount;
        public int Value => _value;
        public override string ToString() => "counter " + _value;
    }

    private sealed class BoxedCounter : ICounter
    {
        private int _value;
        public void Add(int amount) => _value += amount;
        public int Value => _value;
    }

    private static string Text<T>(T[,] grid, int i, int j) => grid[i, j].ToString();

    private static int Hash<T>(T[,,] cube, int i, int j, int k) => cube[i, j, k].GetHashCode();

    private static void Add<T>(T[,] grid, int i, int j, int amount) where T : ICounter =>
        grid[i, j].Add(amount);

    private static bool Same<T>(in T left, in T right) where T : IEquatable<T> => left.Equals(right);

    private static bool SameElements<T>(T[,] grid) where T : IEquatable<T> =>
        Same(in grid[0, 0], in grid[1, 1]);

    public static int Main()
    {
        var numbers = new int[2, 2];
        numbers[0, 1] = 7;
        if (Text(numbers, 0, 1) != "7") return 1;

        var names = new string[1, 2];
        names[0, 1] = "name";
        if (Text(names, 0, 1) != "name") return 2;

        var cube = new int[2, 2, 2];
        cube[1, 0, 1] = 12345;
        if (Hash(cube, 1, 0, 1) != 12345) return 3;

        // A struct element is changed in place, not in a copy.
        var counters = new Counter[2, 2];
        Add(counters, 1, 0, 3);
        Add(counters, 1, 0, 4);
        if (counters[1, 0].Value != 7) return 4;
        if (counters[0, 0].Value != 0) return 5;
        if (Text(counters, 1, 0) != "counter 7") return 6;

        var boxed = new BoxedCounter[1, 1];
        boxed[0, 0] = new BoxedCounter();
        Add(boxed, 0, 0, 5);
        if (boxed[0, 0].Value != 5) return 7;

        numbers[0, 0] = 9;
        numbers[1, 1] = 9;
        if (!SameElements(numbers)) return 8;
        numbers[1, 1] = 8;
        if (SameElements(numbers)) return 9;

        // The prefix lets the call take the address in an array of a derived element type, which
        // a plain `Address` refuses.
        object[,] objects = new string[1, 1];
        objects[0, 0] = "derived";
        if (Text(objects, 0, 0) != "derived") return 10;
        try
        {
            ref object slot = ref objects[0, 0];
            return 11;
        }
        catch (ArrayTypeMismatchException)
        {
        }

        try
        {
            Text(numbers, 2, 0);
            return 12;
        }
        catch (IndexOutOfRangeException)
        {
        }

        try
        {
            Text<string>(null, 0, 0);
            return 13;
        }
        catch (NullReferenceException)
        {
        }

        return 42;
    }
}
