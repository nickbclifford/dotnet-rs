using System;
using System.Diagnostics.CodeAnalysis;
using System.Linq;
using System.Reflection;

[AttributeUsage(AttributeTargets.Method | AttributeTargets.ReturnValue, AllowMultiple = true)]
public class MarkerAttribute : Attribute
{
    public int Value;
    public MarkerAttribute(int value) { Value = value; }
}

public class KindAttribute : Attribute { }

[AttributeUsage(AttributeTargets.ReturnValue)]
public sealed class SpecificKindAttribute : KindAttribute { }

[AttributeUsage(AttributeTargets.ReturnValue)]
public sealed class OtherAttribute : Attribute { }

[AttributeUsage(AttributeTargets.Parameter)]
public sealed class ParameterOnlyAttribute : Attribute { }

public abstract class Fixture
{
    [return: Marker(7)]
    public static int Marked() => 0;

    [Marker(1)]
    public static int MethodOnly() => 0;

    [Marker(1)]
    [return: Marker(2)]
    public static int Both() => 0;

    [return: Marker(3)]
    [return: Other]
    public static string Multiple() => "";

    [return: SpecificKind]
    public static int Derived() => 0;

    [return: NotNull]
    public static string? External() => "";

    [return: Marker(5)]
    public static void NoValue() { }

    public static int Unmarked() => 0;

    public static int ParameterMarked([ParameterOnly] int value) => value;

    [return: Marker(6)]
    public abstract int Abstract();
}

public sealed class Generic<T>
{
    [return: Marker(8)]
    public T Get() => default!;
}

public static class Program
{
    private static string Describe(object[] values) =>
        values.Length + ":" + string.Join(",", values
            .Select(value => value.GetType().Name + (value is MarkerAttribute marker ? "=" + marker.Value : ""))
            .OrderBy(name => name, StringComparer.Ordinal));

    private static string Guard(Func<object> action)
    {
        try { return action().ToString()!; }
        catch (Exception e) { return e.GetType().Name; }
    }

    private static void Report(string label, MethodInfo method)
    {
        ICustomAttributeProvider provider = method.ReturnTypeCustomAttributes;
        ParameterInfo parameter = method.ReturnParameter;
        Console.WriteLine(label + " untyped:" + Describe(provider.GetCustomAttributes(false)));
        Console.WriteLine(label + " untyped inherit:" + Describe(provider.GetCustomAttributes(true)));
        Console.WriteLine(label + " parameter untyped:" + Describe(parameter.GetCustomAttributes(false)));
        Console.WriteLine(label + " marker:" + Describe(provider.GetCustomAttributes(typeof(MarkerAttribute), false)));
        Console.WriteLine(label + " specific:" + Describe(provider.GetCustomAttributes(typeof(SpecificKindAttribute), false)));
        Console.WriteLine(label + " kind:" + Describe(provider.GetCustomAttributes(typeof(KindAttribute), false)));
        Console.WriteLine(label + " other:" + Describe(provider.GetCustomAttributes(typeof(OtherAttribute), false)));
        Console.WriteLine(label + " attribute:" + Describe(provider.GetCustomAttributes(typeof(Attribute), false)));
        Console.WriteLine(label + " parameter-only:" + Describe(provider.GetCustomAttributes(typeof(ParameterOnlyAttribute), false)));
        Console.WriteLine(label + " defined:" + provider.IsDefined(typeof(MarkerAttribute), false)
            + "," + provider.IsDefined(typeof(KindAttribute), false)
            + "," + provider.IsDefined(typeof(OtherAttribute), false)
            + "," + provider.IsDefined(typeof(Attribute), true)
            + "," + parameter.IsDefined(typeof(MarkerAttribute), false)
            + "," + provider.IsDefined(typeof(ParameterOnlyAttribute), false));
    }

    public static int Main()
    {
        Report("marked", typeof(Fixture).GetMethod(nameof(Fixture.Marked))!);
        Report("method-only", typeof(Fixture).GetMethod(nameof(Fixture.MethodOnly))!);
        Report("both", typeof(Fixture).GetMethod(nameof(Fixture.Both))!);
        Report("multiple", typeof(Fixture).GetMethod(nameof(Fixture.Multiple))!);
        Report("derived", typeof(Fixture).GetMethod(nameof(Fixture.Derived))!);
        Report("novalue", typeof(Fixture).GetMethod(nameof(Fixture.NoValue))!);
        Report("unmarked", typeof(Fixture).GetMethod(nameof(Fixture.Unmarked))!);
        Report("abstract", typeof(Fixture).GetMethod(nameof(Fixture.Abstract))!);
        Report("generic", typeof(Generic<int>).GetMethod(nameof(Generic<int>.Get))!);
        Report("parameter-marked", typeof(Fixture).GetMethod(nameof(Fixture.ParameterMarked))!);

        var external = typeof(Fixture).GetMethod(nameof(Fixture.External))!;
        Console.WriteLine("external defined:" + external.ReturnTypeCustomAttributes.IsDefined(typeof(NotNullAttribute), false));
        Console.WriteLine("external typed:" + external.ReturnTypeCustomAttributes.GetCustomAttributes(typeof(NotNullAttribute), false).Length);

        var marked = typeof(Fixture).GetMethod(nameof(Fixture.Marked))!;
        var provider = marked.ReturnTypeCustomAttributes;
        Console.WriteLine("null typed:" + Guard(() => provider.GetCustomAttributes(null!, false)));
        Console.WriteLine("null defined:" + Guard(() => provider.IsDefined(null!, false)));

        var parameter = typeof(Fixture).GetMethod(nameof(Fixture.ParameterMarked))!.GetParameters()[0];
        Console.WriteLine("parameter position:" + parameter.Position + ":" + marked.ReturnParameter.Position);
        Console.WriteLine("method attributes:" + Describe(typeof(Fixture).GetMethod(nameof(Fixture.Both))!.GetCustomAttributes(false)));
        return 42;
    }
}
