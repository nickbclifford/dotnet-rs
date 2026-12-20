using System;
using System.Reflection;
using System.Runtime.CompilerServices;

interface IBody { void Missing(); }
class BodyFixture<T>
{
    public BodyFixture() { int x = 7; GC.KeepAlive(x); }
    public int Number { get { int value = 4; return value; } }
    public static int Static => 1;
    public T this[int index] => default(T);
    public event Action Changed { add { } remove { } }
    [MethodImpl(MethodImplOptions.NoInlining)]
    public static int Tiny() => 42;
    [MethodImpl(MethodImplOptions.NoInlining)]
    public static void FatWithoutLocals()
    {
        try { Console.WriteLine("try"); }
        finally { Console.WriteLine("finally"); }
    }
    [MethodImpl(MethodImplOptions.NoInlining)]
    public static int Work(int input)
    {
        int local = input + 37;
        try { return 100 / local; }
        catch (DivideByZeroException) { return -2; }
        finally { GC.KeepAlive(local); }
    }
    [MethodImpl(MethodImplOptions.NoInlining)]
    public static U Generic<U>(T input, U second) { T first = input; GC.KeepAlive(first); return second; }
    [MethodImpl(MethodImplOptions.NoInlining)]
    public static unsafe int Pin(byte[] bytes) { fixed (byte* p = bytes) { return *p; } }
    [MethodImpl(MethodImplOptions.NoInlining)]
    public static int RefLocal(ref int input) { ref int value = ref input; return value; }
    [MethodImpl(MethodImplOptions.NoInlining)]
    public static int Filter(int x)
    {
        try { return 5 / x; }
        catch (Exception ex) when (ex is DivideByZeroException) { return -3; }
    }
}
class Program
{
    static void Dump(MethodBase method)
    {
        MethodBody body = method.GetMethodBody();
        Console.WriteLine("body " + method.Name + " " + (body != null));
        if (body == null) return;
        Console.WriteLine("header " + body.InitLocals + " " + body.MaxStackSize + " " + body.LocalSignatureMetadataToken.ToString("X8"));
        byte[] il = body.GetILAsByteArray();
        Console.WriteLine("il " + Convert.ToHexString(il));
        if (il.Length > 0) { byte old = il[0]; il[0] ^= 255; Console.WriteLine("copy " + (body.GetILAsByteArray()[0] == old)); }
        Console.WriteLine("readonly " + body.LocalVariables.IsReadOnly + " " + body.ExceptionHandlingClauses.IsReadOnly);
        foreach (LocalVariableInfo local in body.LocalVariables)
            Console.WriteLine("local " + local.LocalIndex + " " + local.LocalType + " " + local.IsPinned + " " + local.ToString());
        foreach (ExceptionHandlingClause clause in body.ExceptionHandlingClauses)
        {
            Console.WriteLine("clause " + clause.Flags + " " + clause.TryOffset + " " + clause.TryLength + " " + clause.HandlerOffset + " " + clause.HandlerLength);
            Console.WriteLine("description " + clause.ToString());
            if (clause.Flags == ExceptionHandlingClauseOptions.Clause) Console.WriteLine("catch " + clause.CatchType);
            if (clause.Flags == ExceptionHandlingClauseOptions.Filter) Console.WriteLine("filter " + clause.FilterOffset);
            if (clause.Flags != ExceptionHandlingClauseOptions.Filter)
                try { Console.WriteLine(clause.FilterOffset); } catch (InvalidOperationException) { Console.WriteLine("no filter"); }
            if (clause.Flags != ExceptionHandlingClauseOptions.Clause)
                try { Console.WriteLine(clause.CatchType); } catch (InvalidOperationException) { Console.WriteLine("no catch"); }
        }
    }
    static int Main()
    {
        Type t = typeof(BodyFixture<string>);
        Dump(t.GetMethod("Tiny"));
        Dump(t.GetMethod("FatWithoutLocals"));
        Dump(t.GetMethod("Work"));
        Dump(t.GetMethod("Filter"));
        Dump(t.GetMethod("Pin"));
        Dump(t.GetMethod("RefLocal"));
        Dump(t.GetMethod("Generic").MakeGenericMethod(typeof(int)));
        Dump(typeof(BodyFixture<>).GetMethod("Generic"));
        Dump(t.GetConstructor(Type.EmptyTypes));
        Dump(t.GetProperty("Number").GetGetMethod());
        Dump(t.GetEvent("Changed").GetAddMethod());
        Dump(t.GetEvent("Changed").GetRemoveMethod());
        Dump(typeof(IBody).GetMethod("Missing"));
        Type s = typeof(string);
        var field = s.GetField("Empty"); var prop = s.GetProperty("Length");
        Console.WriteLine("string " + (field != null) + " " + (prop != null));
        Console.WriteLine("declaring " + ReferenceEquals(field.DeclaringType, s) + " " + ReferenceEquals(prop.DeclaringType, s));
        Console.WriteLine("fieldtype " + (field.FieldType == s) + " propertytype " + (prop.PropertyType == typeof(int)));
        Console.WriteLine("values " + (field.GetValue(null) as string == "") + " " + prop.GetValue("hello"));
        try { field.SetValue(null, "changed"); Console.WriteLine("writable"); }
        catch (FieldAccessException) { Console.WriteLine("readonly field"); }
        var chars = s.GetProperty("Chars");
        Console.WriteLine("indexer " + chars.GetIndexParameters().Length + " " + chars.GetValue("hello", new object[] { 1 }));
        Console.WriteLine("lookup " + (s.GetFields().Length > 0) + " " + (s.GetProperties().Length > 0) + " " + (s.GetMember("Empty").Length > 0) + " " + (s.GetMember("Length").Length > 0));
        return 42;
    }
}
