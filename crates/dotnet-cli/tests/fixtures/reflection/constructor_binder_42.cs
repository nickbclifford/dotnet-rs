using System;
using System.Globalization;
using System.Reflection;

public class Target
{
    public Target(int value) { }
    public Target(string value) { }
}
public sealed class ChoosingBinder : Binder
{
    public bool ReturnMethod;
    public bool SawArguments;
    public override MethodBase? SelectMethod(BindingFlags flags, MethodBase[] matches, Type[] types, ParameterModifier[]? modifiers)
    {
        SawArguments = matches.Length == 2 && types[0] == typeof(int) && modifiers?.Length == 1
            && modifiers[0][0] && (flags & BindingFlags.ExactBinding) == 0;
        if (ReturnMethod) return typeof(Program).GetMethod(nameof(Program.Main));
        foreach (var method in matches)
            if (method.GetParameters()[0].ParameterType == typeof(string)) return method;
        return null;
    }
    public override MethodBase BindToMethod(BindingFlags flags, MethodBase[] match, ref object?[] args, ParameterModifier[]? modifiers, CultureInfo? culture, string[]? names, out object? state) => throw new NotSupportedException();
    public override FieldInfo BindToField(BindingFlags flags, FieldInfo[] match, object value, CultureInfo? culture) => throw new NotSupportedException();
    public override object ChangeType(object value, Type type, CultureInfo? culture) => throw new NotSupportedException();
    public override void ReorderArgumentArray(ref object?[] args, object state) => throw new NotSupportedException();
    public override PropertyInfo? SelectProperty(BindingFlags flags, PropertyInfo[] match, Type? returnType, Type[]? indexes, ParameterModifier[]? modifiers) => throw new NotSupportedException();
}
public static class Program
{
    public static int Main()
    {
        var modifiers = new[] { new ParameterModifier(1) };
        modifiers[0][0] = true;
        var flags = BindingFlags.Instance | BindingFlags.Public;
        var binder = new ChoosingBinder();
        var selected = typeof(Target).GetConstructor(flags, binder, CallingConventions.Standard, new[] { typeof(int) }, modifiers)!;
        bool ok = binder.SawArguments && selected.GetParameters()[0].ParameterType == typeof(string);
        ok &= typeof(Target).GetConstructor(flags, new ChoosingBinder { ReturnMethod = true }, CallingConventions.Any, new[] { typeof(int) }, modifiers) == null;
        ok &= typeof(Target).GetConstructor(flags, null, CallingConventions.VarArgs, new[] { typeof(int) }, null) != null;
        var exactBinder = new ChoosingBinder();
        ok &= typeof(Target).GetConstructor(flags | BindingFlags.ExactBinding, exactBinder, CallingConventions.Any, new[] { typeof(int) }, modifiers)!.GetParameters()[0].ParameterType == typeof(int);
        ok &= !exactBinder.SawArguments;
        ok &= typeof(Target).GetConstructor(flags | BindingFlags.ExactBinding, null, CallingConventions.Any, new[] { typeof(short) }, null) == null;
        return ok ? 42 : 1;
    }
}
