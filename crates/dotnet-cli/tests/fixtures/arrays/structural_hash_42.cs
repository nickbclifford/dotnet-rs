using System;
using System.Collections;
using System.Linq;

// The hash code of IStructuralEquatable on arrays. HashCode seeds itself through P/Invoke, which
// the fuzzing feature denies, so this is separate from structural_comparison_42.
public static class Program
{
    private static int failures;

    // `expected` is the result as text, or the exception's type and, after a colon, its ParamName.
    private static void Check(string name, string expected, Func<object?> run)
    {
        string actual;
        try { actual = Show(run()); }
        catch (ArgumentException e) when (e.ParamName != null) { actual = e.GetType().Name + ":" + e.ParamName; }
        catch (Exception e) { actual = e.GetType().Name; }
        if (actual == expected) return;
        Console.WriteLine(name + ": " + actual + ", expected " + expected);
        failures++;
    }

    private static string Show(object? value) => value switch
    {
        null => "null",
        Array array => string.Join(",", array.Cast<object?>().Select(Show)),
        _ => value.ToString()!,
    };

    public static int Main()
    {
        IEqualityComparer equality = StructuralComparisons.StructuralEqualityComparer;
        // Hash codes are seeded per process. Only the last eight elements take part.
        int[] numbers = Enumerable.Range(0, 9).ToArray();
        int[] firstChanged = numbers.ToArray();
        firstChanged[0] = 77;
        Check("same hash", "True", () => equality.GetHashCode(numbers) == equality.GetHashCode(firstChanged));
        Check("hash without comparer", "ArgumentNullException:comparer", () => ((IStructuralEquatable)numbers).GetHashCode(null!));
        Check("grid hash", "ArgumentException", () => equality.GetHashCode(new int[2, 2]));
        return failures == 0 ? 42 : 1;
    }
}
