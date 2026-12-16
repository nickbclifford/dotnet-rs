using System.Reflection;
using System.Runtime.CompilerServices;

public sealed class MethodFlagsFixture
{
    public int Field;

    [MethodImpl(MethodImplOptions.NoInlining)]
    public static int NoInline() => 42;

    [MethodImpl(MethodImplOptions.AggressiveInlining | MethodImplOptions.AggressiveOptimization)]
    public static int Aggressive() => 43;

    public static int Other() => 1;

    public MethodFlagsFixture() { }
}

public sealed class OverloadedFlagsFixture
{
    public OverloadedFlagsFixture() { }
    public int Property { [MethodImpl(MethodImplOptions.NoInlining)] get => 0; }
    public event Action Event
    {
        [MethodImpl(MethodImplOptions.NoInlining)] add { }
        [MethodImpl(MethodImplOptions.NoOptimization)] remove { }
    }

    [MethodImpl(MethodImplOptions.NoInlining)] public void Method() { }
    [MethodImpl(MethodImplOptions.AggressiveInlining | MethodImplOptions.AggressiveOptimization)] public void Method(int value) { }
    [MethodImpl(MethodImplOptions.NoOptimization)] public void Method(long value) { }
}

public static class Program
{
    public static int Main()
    {
        unsafe
        {
            delegate* managed<int> first = &MethodFlagsFixture.NoInline;
            delegate* managed<int> second = &MethodFlagsFixture.Other;
            if (first() != 42 || second() != 1) return 2;
            var reflected = (delegate* managed<int>)typeof(MethodFlagsFixture)
                .GetMethod(nameof(MethodFlagsFixture.NoInline))!.MethodHandle.GetFunctionPointer();
            if (reflected() != 42) return 3;
        }

        var method = typeof(MethodFlagsFixture).GetMethod(nameof(MethodFlagsFixture.NoInline))!;
        var other = typeof(MethodFlagsFixture).GetMethod(nameof(MethodFlagsFixture.Other))!;
        var aggressive = typeof(MethodFlagsFixture).GetMethod(nameof(MethodFlagsFixture.Aggressive))!;
        var constructor = typeof(MethodFlagsFixture).GetConstructor(Type.EmptyTypes)!;
        var returnProvider = method.ReturnTypeCustomAttributes;
        var returnParameter = method.ReturnParameter;
        var firstPointer = method.MethodHandle.GetFunctionPointer();
        var samePointer = method.MethodHandle.GetFunctionPointer();
        var otherPointer = other.MethodHandle.GetFunctionPointer();
        var nullTypeHandle = System.RuntimeTypeHandle.FromIntPtr(IntPtr.Zero);
        var typeHandle = typeof(MethodFlagsFixture).TypeHandle;
        var restoredTypeHandle = System.RuntimeTypeHandle.FromIntPtr(typeHandle.Value);
        var fieldHandle = typeof(MethodFlagsFixture).GetField(nameof(MethodFlagsFixture.Field))!.FieldHandle;
        var fieldToken = fieldHandle.Value;
        var restoredFieldHandle = System.RuntimeFieldHandle.FromIntPtr(fieldToken);
        bool nullFieldHandleRejected = false;
        try
        {
            _ = System.RuntimeFieldHandle.FromIntPtr(IntPtr.Zero);
        }
        catch (ArgumentNullException)
        {
            nullFieldHandleRejected = true;
        }

        bool nullMethodHandleRejected = false;
        try
        {
            _ = default(RuntimeMethodHandle).GetFunctionPointer();
        }
        catch (ArgumentNullException)
        {
            nullMethodHandleRejected = true;
        }

        var overloaded = typeof(OverloadedFlagsFixture);
        var accessorFlags = new System.Collections.Generic.Dictionary<string, int>();
        foreach (var member in overloaded.GetMethods(BindingFlags.Public | BindingFlags.Instance | BindingFlags.DeclaredOnly))
        {
            if (member.IsSpecialName)
                accessorFlags[member.Name] = (int)member.GetMethodImplementationFlags();
        }
        bool ok = (int)overloaded.GetMethod("Method", Type.EmptyTypes)!.GetMethodImplementationFlags() == 0x8
            && (int)overloaded.GetMethod("Method", new[] { typeof(int) })!.GetMethodImplementationFlags() == 0x300
            && (int)overloaded.GetMethod("Method", new[] { typeof(long) })!.GetMethodImplementationFlags() == 0x40
            && accessorFlags["get_Property"] == 0x8
            && accessorFlags["add_Event"] == 0x8
            && accessorFlags["remove_Event"] == 0x40
            && method.Attributes.HasFlag(MethodAttributes.Public | MethodAttributes.Static)
            && (method.GetMethodImplementationFlags() & MethodImplAttributes.NoInlining) != 0
            && (constructor.GetMethodImplementationFlags() & MethodImplAttributes.CodeTypeMask) == MethodImplAttributes.IL
            && (int)aggressive.GetMethodImplementationFlags() == 0x300
            && returnProvider is ParameterInfo
            && returnParameter.Member == method
            && returnParameter.Position == -1
            && returnParameter.ParameterType == typeof(int)
            && firstPointer != IntPtr.Zero
            && firstPointer == samePointer
            && firstPointer != otherPointer
            && System.RuntimeTypeHandle.ToIntPtr(nullTypeHandle) == IntPtr.Zero
            && Type.GetTypeFromHandle(Type.GetTypeHandle(new System.Collections.Generic.List<int>()))
                == typeof(System.Collections.Generic.List<int>)
            && Type.GetTypeFromHandle(Type.GetTypeHandle(new int[0])) == typeof(int[])
            && typeHandle.Value != IntPtr.Zero
            && Type.GetTypeFromHandle(restoredTypeHandle) == typeof(MethodFlagsFixture)
            && fieldToken != IntPtr.Zero
            && restoredFieldHandle.Value == fieldToken
            && nullFieldHandleRejected
            && nullMethodHandleRejected;

        Console.WriteLine(ok);
        return ok ? 42 : 1;
    }
}
