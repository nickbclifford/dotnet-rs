using System;
using System.Collections.Generic;
using System.Reflection;

public sealed class Wrapper : TypeDelegator
{
    public Wrapper(Type type) : base(type) { }
    public override string? Namespace => "custom.namespace";
    public override bool IsGenericType => true;
    public override MemberInfo[] GetMember(string name, MemberTypes type, BindingFlags flags)
    {
        Console.WriteLine("custom GetMember " + type);
        return Array.Empty<MemberInfo>();
    }
}

public interface IMarker { }

public static class Program
{
    static string Error(Action action)
    {
        try { action(); return "none"; }
        catch (Exception error) { return error.GetType().Name; }
    }
    public static int Main()
    {
        Console.WriteLine(typeof(int).IsPrimitive + ":" + typeof(string).IsPrimitive + ":" + typeof(IMarker).IsInterface + ":" + typeof(int).IsInterface);
        Type wrapped = new Wrapper(typeof(List<int>));
        Type plain = new TypeDelegator(typeof(List<int>));
        Console.WriteLine(wrapped.Namespace);
        Console.WriteLine(wrapped.IsGenericType + ":" + plain.IsGenericType);
        Console.WriteLine(plain.IsConstructedGenericType + ":" + plain.IsValueType + ":" + plain.IsInterface);
        Console.WriteLine(Error(() => plain.GetGenericArguments()));
        Console.WriteLine(Error(() => plain.GetGenericTypeDefinition()));
        Console.WriteLine(Error(() => plain.MakeArrayType()));
        Console.WriteLine(Error(() => plain.GetEnumValuesAsUnderlyingType()));
        Console.WriteLine(ReferenceEquals(wrapped, wrapped.GetTypeInfo()) + ":" + ReferenceEquals(wrapped, wrapped.GetTypeInfo().AsType()));
        Console.WriteLine(wrapped.GetMember("Count", BindingFlags.Public | BindingFlags.Instance | BindingFlags.DeclaredOnly).Length);
        return 42;
    }
}
