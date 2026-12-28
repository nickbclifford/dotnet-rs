using System;
using System.Collections;
using System.Collections.Generic;

// Static System.Array members. The generic ones run CoreLib's IL; the non-generic Sort,
// BinarySearch and Reverse overloads and ConstrainedCopy are the support library's.
public class Program
{
    static int[] Data() => new[] { 5, 3, 9, 1, 7 };

    static string Join<T>(IEnumerable<T> values) => string.Join(",", values);

    static int failures;

    static void Check(string name, string actual, string expected)
    {
        if (actual != expected)
        {
            Console.WriteLine($"{name}: got {actual}, expected {expected}");
            failures++;
        }
    }

    sealed class Descending : IComparer
    {
        public int Compare(object? x, object? y) => Comparer.Default.Compare(y, x);
    }

    public static int Main()
    {
        int[] a = Data();
        Array.Sort(a);
        Check("Sort<T>", Join(a), "1,3,5,7,9");

        a = Data();
        Array.Sort(a, 1, 3);
        Check("Sort<T> range", Join(a), "5,1,3,9,7");

        a = Data();
        Array.Sort(a, Comparer<int>.Create((x, y) => y - x));
        Check("Sort<T> comparer", Join(a), "9,7,5,3,1");

        a = Data();
        string[] items = { "five", "three", "nine", "one", "seven" };
        Array.Sort(a, items);
        Check("Sort<TKey,TValue>", Join(items), "one,three,five,seven,nine");

        Array boxed = Data();
        Array.Sort(boxed);
        Check("Sort(Array)", Join((int[])boxed), "1,3,5,7,9");

        boxed = Data();
        Array.Sort(boxed, new Descending());
        Check("Sort(Array, IComparer)", Join((int[])boxed), "9,7,5,3,1");

        boxed = Data();
        Array.Sort(boxed, 1, 3);
        Check("Sort(Array, int, int)", Join((int[])boxed), "5,1,3,9,7");

        boxed = Data();
        Array boxedItems = new[] { "five", "three", "nine", "one", "seven" };
        Array.Sort(boxed, boxedItems);
        Check("Sort(Array, Array)", Join((string[])boxedItems), "one,three,five,seven,nine");

        int[] sorted = { 1, 3, 5, 7, 9 };
        Check("BinarySearch<T> hit", Array.BinarySearch(sorted, 7).ToString(), "3");
        Check("BinarySearch<T> miss", Array.BinarySearch(sorted, 4).ToString(), "-3");
        Check("BinarySearch(Array) hit", Array.BinarySearch((Array)sorted, 7).ToString(), "3");
        Check("BinarySearch(Array) miss", Array.BinarySearch((Array)sorted, 10).ToString(), "-6");
        Check("BinarySearch(Array) range", Array.BinarySearch((Array)sorted, 1, 3, 5).ToString(), "2");

        a = Data();
        Array.Reverse(a, 1, 3);
        Check("Reverse<T> range", Join(a), "5,1,9,3,7");

        boxed = Data();
        Array.Reverse(boxed);
        Check("Reverse(Array)", Join((int[])boxed), "7,1,9,3,5");

        boxed = Data();
        Array.Reverse(boxed, 0, 2);
        Check("Reverse(Array, int, int)", Join((int[])boxed), "3,5,9,1,7");

        a = Data();
        Check("Find", Array.Find(a, x => x > 5).ToString(), "9");
        Check("FindLast", Array.FindLast(a, x => x > 5).ToString(), "7");
        Check("FindIndex", Array.FindIndex(a, x => x == 1).ToString(), "3");
        Check("FindAll", Join(Array.FindAll(a, x => x > 4)), "5,9,7");
        Check("Exists", Array.Exists(a, x => x == 9).ToString(), "True");
        Check("TrueForAll", Array.TrueForAll(a, x => x > 1).ToString(), "False");
        Check("ConvertAll", Join(Array.ConvertAll(a, x => x * 2)), "10,6,18,2,14");
        Check("AsReadOnly", Array.AsReadOnly(a).Count.ToString(), "5");

        int total = 0;
        Array.ForEach(a, x => total += x);
        Check("ForEach", total.ToString(), "25");

        int[] destination = new int[5];
        Array.ConstrainedCopy(a, 0, destination, 1, 3);
        Check("ConstrainedCopy", Join(destination), "0,5,3,9,0");

        string thrown = "none";
        try
        {
            Array.ConstrainedCopy(a, 0, new long[5], 0, 3);
        }
        catch (ArrayTypeMismatchException)
        {
            thrown = "ArrayTypeMismatchException";
        }
        Check("ConstrainedCopy widening", thrown, "ArrayTypeMismatchException");

        object[] objects = new object[2];
        Array.ConstrainedCopy(new[] { "x", "y" }, 0, objects, 0, 2);
        Check("ConstrainedCopy to base", Join(objects), "x,y");

        long[] longs = new long[3];
        Array.Copy(new long[] { 4, 5, 6 }, 0L, longs, 0L, 3L);
        a.CopyTo(destination, 0L);
        Check("long-index Copy", Join(longs) + "|" + Join(destination), "4,5,6|5,3,9,1,7");

        Check("MaxLength", Array.MaxLength.ToString(), "2147483591");

        return failures == 0 ? 42 : 1;
    }
}
