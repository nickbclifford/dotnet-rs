using System;
using System.Collections;
using System.Collections.Generic;
using System.Linq;
using System.Reflection;

public struct Named { public string? Name; public int Id; }
public class Box<T> { public enum Side { Left, Right } }

// Arrays created from a Type, and what the members of System.Array do with their lower bounds.
public static class Program
{
    private static int failures;

    private static void Check(string name, string expected, object? value)
    {
        string actual = value?.ToString() ?? "null";
        if (actual == expected) return;
        Console.WriteLine(name + ": " + actual + ", expected " + expected);
        failures++;
    }

    // The type and, for each dimension, its lower bound, upper bound and length.
    private static string Shape(Array array)
    {
        string shape = array.GetType().ToString();
        for (int i = 0; i < array.Rank; i++)
        {
            shape += " " + array.GetLowerBound(i) + ".." + array.GetUpperBound(i) + "=" + array.GetLength(i);
        }
        return shape;
    }

    private static string List(Array array) => string.Join(",", array.Cast<object?>());

    private static void Shapes()
    {
        Type i = typeof(int);
        Check("int", "System.Int32[] 0..2=3", Shape(Array.CreateInstance(i, 3)));
        Check("int empty", "System.Int32[] 0..-1=0", Shape(Array.CreateInstance(i, 0)));
        Check("int, int", "System.Int32[,] 0..1=2 0..2=3", Shape(Array.CreateInstance(i, 2, 3)));
        Check("int, int, int", "System.Int32[,,] 0..1=2 0..-1=0 0..3=4", Shape(Array.CreateInstance(i, 2, 0, 4)));
        Check("int[1]", "System.Int32[] 0..3=4", Shape(Array.CreateInstance(i, new[] { 4 })));
        Check("int[4]", "System.String[,,,] 0..0=1 0..1=2 0..0=1 0..1=2", Shape(Array.CreateInstance(typeof(string), 1, 2, 1, 2)));
        Check("long[]", "System.Int32[,] 0..1=2 0..2=3", Shape(Array.CreateInstance(i, 2L, 3L)));
        Check("bounds", "System.Int32[,] 5..6=2 -1..1=3", Shape(Array.CreateInstance(i, new[] { 2, 3 }, new[] { 5, -1 })));
        Check("zero bounds", "System.Int32[,] 0..1=2 0..2=3", Shape(Array.CreateInstance(i, new[] { 2, 3 }, new[] { 0, 0 })));

        // One dimension is a vector from 0, and T[*] from anywhere else.
        Array star = Array.CreateInstance(i, new[] { 2 }, new[] { 5 });
        Check("one bound", "System.Int32[*] 5..6=2", Shape(star));
        Check("T[*] type", "True", star.GetType() == i.MakeArrayType(1));
        Check("T[*] is T[]", "False False True", (star is int[]) + " " + (star is IList<int>) + " " + (star is IList));
        Array vector = Array.CreateInstance(i, new[] { 2 }, new[] { 0 });
        Check("bound 0", "System.Int32[] 0..1=2", Shape(vector));
        Check("vector is T[]", "True True", (vector is int[]) + " " + (vector is IList<int>));

        Check("lowest bound", "System.Int32[*] -2147483648..-2147483648=1", Shape(Array.CreateInstance(i, new[] { 1 }, new[] { int.MinValue })));
        Check("highest bound", "System.Int32[*] 2147483647..2147483647=1", Shape(Array.CreateInstance(i, new[] { 1 }, new[] { int.MaxValue })));
        Check("rank 32", "32", Array.CreateInstance(i, Enumerable.Repeat(1, 32).ToArray()).Rank);

        Check("vectors", "System.Int32[][,] 0..0=1 0..1=2", Shape(Array.CreateInstance(typeof(int[]), 1, 2)));
        Check("matrices", "System.Int32[,][] 0..1=2", Shape(Array.CreateInstance(typeof(int[,]), 2)));
        Check("nested enum", "Box`1+Side[System.String][] 0..1=2", Shape(Array.CreateInstance(typeof(Box<string>.Side), 2)));
        Check("nullable", "System.Nullable`1[System.Int32][*] 1..2=2", Shape(Array.CreateInstance(typeof(int?), new[] { 2 }, new[] { 1 })));
        Check("pointers", "System.Int32*[,] 0..1=2 0..1=2", Shape(Array.CreateInstance(typeof(int*), 2, 2)));
        Check("delegator", "System.Int32[] 0..1=2", Shape(Array.CreateInstance(new TypeDelegator(i), 2)));
    }

    private static void FromArrayType()
    {
        Type star = typeof(int).MakeArrayType(1);
        Check("from T[]", "System.Int32[] 0..1=2", Shape(Array.CreateInstanceFromArrayType(typeof(int[]), 2)));
        Check("from T[], lengths", "System.Int32[] 0..1=2", Shape(Array.CreateInstanceFromArrayType(typeof(int[]), new[] { 2 })));
        Check("from T[], bound 0", "System.Int32[] 0..1=2", Shape(Array.CreateInstanceFromArrayType(typeof(int[]), new[] { 2 }, new[] { 0 })));
        Check("from T[*]", "System.Int32[] 0..1=2", Shape(Array.CreateInstanceFromArrayType(star, 2)));
        Check("from T[*], bound 0", "System.Int32[] 0..1=2", Shape(Array.CreateInstanceFromArrayType(star, new[] { 2 }, new[] { 0 })));
        Check("from T[*], bound 5", "System.Int32[*] 5..6=2", Shape(Array.CreateInstanceFromArrayType(star, new[] { 2 }, new[] { 5 })));
        Check("from T[,]", "System.String[,] 0..1=2 0..2=3", Shape(Array.CreateInstanceFromArrayType(typeof(string[,]), 2, 3)));
        Check("from T[,], bounds", "System.String[,] 1..2=2 -4..-2=3", Shape(Array.CreateInstanceFromArrayType(typeof(string[,]), new[] { 2, 3 }, new[] { 1, -4 })));
        Check("from T[][,]", "System.Int32[,][] 0..1=2", Shape(Array.CreateInstanceFromArrayType(typeof(int[][,]), 2)));
    }

    private static void Elements()
    {
        var words = (string[,])Array.CreateInstance(typeof(string), new[] { 2, 2 }, new[] { -1, 10 });
        words[-1, 11] = "x";
        words.SetValue("y", 0, 10);
        Check("elements", "y x null", words[0, 10] + " " + words.GetValue(-1, 11) + " " + (words[0, 11] ?? "null"));
        Check("covariant", "True False", (words is object[,]) + " " + ((object)words is object[]));
        string outside = "none";
        try { words[0, 0] = "z"; }
        catch (IndexOutOfRangeException) { outside = "thrown"; }
        Check("index below the bound", "thrown", outside);

        // References inside structs survive until they are read back.
        Array named = Array.CreateInstance(typeof(Named), new[] { 3 }, new[] { 1 });
        for (int i = 1; i <= 3; i++) named.SetValue(new Named { Name = new string('n', i), Id = i }, i);
        GC.Collect();
        Check("structs", "n1 nn2 nnn3", string.Join(" ", named.Cast<Named>().Select(n => n.Name + n.Id)));

        Array numbers = Array.CreateInstance(typeof(int), new[] { 5 }, new[] { 3 });
        for (int i = 3; i < 8; i++) numbers.SetValue(i * 7 % 10, i);
        Check("values", "1,8,5,2,9", List(numbers));
        Check("IndexOf", "5 2", Array.IndexOf(numbers, 5) + " " + Array.IndexOf(numbers, 4));
        Check("LastIndexOf", "7 2", Array.LastIndexOf(numbers, 9) + " " + Array.LastIndexOf(numbers, 4));
        Check("IList", "8 True", ((IList)numbers)[4] + " " + ((IList)numbers).Contains(2));
        Array clone = (Array)numbers.Clone();
        Array.Sort(numbers);
        Check("Sort", "1,2,5,8,9", List(numbers));
        Check("BinarySearch", "6 -6", Array.BinarySearch(numbers, 8) + " " + Array.BinarySearch(numbers, 3));
        Array.Reverse(numbers, 4, 3);
        Check("Reverse", "1,8,5,2,9", List(numbers));
        Array.Clear(numbers, 3, 2);
        Check("Clear", "0,0,5,2,9", List(numbers));
        Check("Clone", "System.Int32[*] 3..7=5 1,8,5,2,9", Shape(clone) + " " + List(clone));
        var target = new int[6];
        clone.CopyTo(target, 1);
        Array.Copy(clone, 7, target, 0, 1);
        Check("CopyTo", "9,1,8,5,2,9", List(target));
        long[] wide = new long[2];
        Array.Copy(clone, 4, wide, 0, 2);
        Check("Copy widens", "8,5", List(wide));
    }

    // CoreLib and reflection call the overloads too.
    private static void Callers()
    {
        Check("ArrayList", "System.Int32[] 0..1=2", Shape(new ArrayList { 1, 2 }.ToArray(typeof(int))));
        Check("Enum.GetValues", "System.DayOfWeek[] 0..6=7", Shape(Enum.GetValues(typeof(DayOfWeek))));
        Func<Type, int[], int[], Array> create = Array.CreateInstance;
        Check("delegate", "System.Int32[*] 1..1=1", Shape(create(typeof(int), new[] { 1 }, new[] { 1 })));
        var method = typeof(Array).GetMethod("CreateInstance", new[] { typeof(Type), typeof(int), typeof(int) })!;
        Check("Invoke", "System.Int32[,] 0..0=1 0..1=2", Shape((Array)method.Invoke(null, new object[] { typeof(int), 1, 2 })!));
    }

    public static int Main()
    {
        Shapes();
        FromArrayType();
        Elements();
        Callers();
        return failures == 0 ? 42 : 1;
    }
}
