using System;
using System.Globalization;
using System.Reflection;

[assembly: AssemblyMetadata("probe", "value")]

public sealed class Generic<T>
{
    public T Value = default!;
    public Generic() { }
    public static U Echo<U>(U value) => value;
    public int Add(int value) => value + 1;
}

public sealed class FakeMethod : MethodInfo
{
    public override string Name => "fake";
    public override Type? DeclaringType => null;
    public override Type? ReflectedType => null;
    public override MethodAttributes Attributes => MethodAttributes.Public;
    public override RuntimeMethodHandle MethodHandle => default;
    public override Type ReturnType => typeof(int);
    public override ICustomAttributeProvider ReturnTypeCustomAttributes => this;
    public override MethodInfo GetBaseDefinition() => this;
    public override MethodImplAttributes GetMethodImplementationFlags() => 0;
    public override ParameterInfo[] GetParameters() => Array.Empty<ParameterInfo>();
    public override object[] GetCustomAttributes(bool inherit) => Array.Empty<object>();
    public override object[] GetCustomAttributes(Type type, bool inherit) => Array.Empty<object>();
    public override bool IsDefined(Type type, bool inherit) => false;
    public override object? Invoke(object? obj, BindingFlags flags, Binder? binder, object?[]? args, CultureInfo? culture) => null;
}
public sealed class FakeAssembly : Assembly { }
public static class Program
{
    static bool Throws<T>(Action action) where T : Exception
    {
        try { action(); return false; } catch (T) { return true; }
    }
    public static int Main()
    {
        MethodBase m = typeof(Generic<int>).GetMethod("Echo")!;
        bool ok = m.IsGenericMethod && m.IsGenericMethodDefinition && m.ContainsGenericParameters
            && m.GetGenericArguments().Length == 1 && m.CallingConvention == CallingConventions.Standard;
        var made = ((MethodInfo)m).MakeGenericMethod(typeof(string));
        ok &= made.IsGenericMethod && !made.IsGenericMethodDefinition && !made.ContainsGenericParameters
            && made.ReturnType == typeof(string);
        ok &= typeof(Generic<>).GetMethod("Add")!.ContainsGenericParameters;
        ok &= typeof(Generic<>).GetConstructors()[0].ContainsGenericParameters;
        var instance = new Generic<int>();
        var add = typeof(Generic<int>).GetMethod("Add")!;
        ok &= ((Func<int, int>)add.CreateDelegate(typeof(Func<int, int>), instance))(41) == 42;
        ok &= ((Func<int, int>)Delegate.CreateDelegate(typeof(Func<int, int>), instance, add))(41) == 42;
        var echo = typeof(Generic<int>).GetMethod("Echo")!.MakeGenericMethod(typeof(int));
        ok &= ((Func<int, int>)Delegate.CreateDelegate(typeof(Func<int, int>), echo))(42) == 42;
        ok &= add.CreateDelegate<Func<int, int>>(instance)(41) == 42;
        ok &= ReferenceEquals(typeof(Generic<int>).GetField("Value")!.DeclaringType, typeof(Generic<int>));
        var fake = new FakeMethod();
        ok &= !fake.IsGenericMethod && !fake.IsGenericMethodDefinition && !fake.ContainsGenericParameters;
        ok &= Throws<InvalidOperationException>(() => fake.GetMethodBody());
        ok &= Throws<NotSupportedException>(() => fake.GetGenericArguments());
        ok &= Throws<NotSupportedException>(() => fake.CreateDelegate(typeof(Action)));
        var asm = typeof(Program).Assembly;
        Assembly.SetEntryAssembly(asm);
        ok &= ReferenceEquals(asm, typeof(Generic<int>).Assembly) && ReferenceEquals(asm, Assembly.GetEntryAssembly());
        ok &= asm.GetName().Name == "SingleFile";
        ok &= asm.GetCustomAttributes(typeof(AssemblyMetadataAttribute), false).Length == 1;
        ok &= asm.GetCustomAttributes(false).Length > 0;
        ok &= asm.GetManifestResourceStream("no.such.resource") == null;
        ok &= Throws<NotImplementedException>(() => new FakeAssembly().GetCustomAttributes(typeof(AssemblyMetadataAttribute), false));
        return ok ? 42 : 1;
    }
}
