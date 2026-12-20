using System;
using System.Linq;
using System.Reflection;
using System.Runtime.CompilerServices;

public sealed class Sample
{
    public int Field;
    public void Method() { }
}

public static class Program
{
    public static int Main()
    {
        Type t = typeof(Sample);
        TypeInfo ti = t.GetTypeInfo();
        bool shape = t is TypeInfo && ReferenceEquals(t, ti) && ReferenceEquals(t, ti.AsType());
        bool canonical = ReferenceEquals(t, typeof(Sample)) && ReferenceEquals(typeof(string), typeof(string));
        string expectedName = RuntimeFeature.IsDynamicCodeCompiled ? "System.RuntimeType" : "DotnetRs.RuntimeType";
        bool implementationName = t.GetType().FullName == expectedName;
        bool declared = ti.DeclaredMembers.Any(m => m.Name == nameof(Sample.Field) && m.MemberType == MemberTypes.Field)
            && ti.DeclaredMembers.Any(m => m.Name == nameof(Sample.Method) && m.MemberType == MemberTypes.Method);
        Console.WriteLine($"{shape} {canonical} {implementationName} {declared}");
        return shape && canonical && implementationName && declared ? 42 : 1;
    }
}
