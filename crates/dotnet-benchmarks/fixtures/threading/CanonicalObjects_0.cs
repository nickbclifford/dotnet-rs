using System;
using System.Reflection;

public sealed class CanonicalTarget
{
    public int Value;
    public int Add(int left, int right) => left + right + Value;
}

public static class CanonicalObjectsBenchmark
{
    public static int Main()
    {
        var expectedType = typeof(CanonicalTarget);
        var expectedMethod = expectedType.GetMethod(nameof(CanonicalTarget.Add));
        var expectedField = expectedType.GetField(nameof(CanonicalTarget.Value));
        if (expectedMethod == null || expectedField == null) return 1;

        for (var i = 0; i < 128; i++)
        {
            Type type = typeof(CanonicalTarget);
            MethodInfo? method = type.GetMethod(nameof(CanonicalTarget.Add));
            FieldInfo? field = type.GetField(nameof(CanonicalTarget.Value));
            if (!ReferenceEquals(type, expectedType) ||
                !ReferenceEquals(method, expectedMethod) ||
                !ReferenceEquals(field, expectedField)) return 2;
        }
        return 0;
    }
}
