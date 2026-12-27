using System;

// Spans cannot be boxed, so their Object overrides exist only to throw. The compiler emits these
// calls as `constrained. Span<T>` + `callvirt Object::GetHashCode`, which must reach the span's
// own override instead of boxing the receiver for System.ValueType's implementation.
public static class Program
{
#pragma warning disable CS0809, CS0618
    static bool HashThrows<T>(Span<T> span)
    {
        try
        {
            span.GetHashCode();
            return false;
        }
        catch (NotSupportedException)
        {
            return true;
        }
    }

    static bool ReadOnlyHashThrows<T>(ReadOnlySpan<T> span)
    {
        try
        {
            span.GetHashCode();
            return false;
        }
        catch (NotSupportedException)
        {
            return true;
        }
    }

    static bool EqualsThrows(Span<int> span)
    {
        try
        {
            span.Equals(null);
            return false;
        }
        catch (NotSupportedException)
        {
            return true;
        }
    }
#pragma warning restore CS0809, CS0618

    public static int Main()
    {
        Span<int> ints = stackalloc int[2];
        if (!HashThrows(ints)) return 1;
        if (!HashThrows(new Span<string>(new[] { "a" }))) return 2;
        if (!ReadOnlyHashThrows<int>(ints)) return 3;
        if (!EqualsThrows(ints)) return 4;

        ReadOnlySpan<char> chars = "span";
        if (chars.ToString() != "span") return 5;
        if (ints.ToString() != "System.Span<Int32>[2]") return 6;
        return 42;
    }
}
