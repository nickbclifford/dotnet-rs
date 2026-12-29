using System;
using System.Collections.Generic;
using System.Linq;
using System.Reflection;
using System.Runtime.CompilerServices;

public class Base
{
    public int Field;
    public int Hidden;
    private int secret;
    public static int Shared;
    public int Prop { get; set; }
    public virtual int Virtual { get; set; }
    public virtual void V() { }
    public void M() { }
    public void Over(int a) { secret = a; }
    private void Private() { secret++; }
    public static void Static() { }
}

public class Derived : Base
{
    public new int Hidden;
    public int Own { get; set; }
    public int this[int i] => i;
    public override int Virtual { get; set; }
    public override void V() { }
    public new void M() { }
    public void Over(string a) { }
    public void Pick(int a) { }
    public void Pick(object a) { }
}

// Members inherited from base types, up to Object, in the Type.Get* methods.
public static class Program
{
    private static int failures;

    private static void Check(string expected, Func<object> f, [CallerLineNumber] int line = 0)
    {
        string actual;
        try { actual = Text(f()); }
        catch (Exception e)
        {
            actual = e.GetType().Name;
            if (e is TargetInvocationException) actual += " <- " + e.InnerException.GetType().Name;
        }
        if (actual == expected) return;
        Console.WriteLine($"line {line}: {actual}, expected {expected}");
        failures++;
    }

    private static string Text(object value)
    {
        if (value is null) return "null";
        if (value is string || value is not System.Collections.IEnumerable items) return value.ToString();
        var texts = new List<string>();
        foreach (var item in items) texts.Add(Text(item));
        return string.Join(";", texts);
    }

    private const BindingFlags Instance = BindingFlags.Public | BindingFlags.Instance;

    private static IEnumerable<string> Names(IEnumerable<MemberInfo> members) =>
        members.Select(m => m.DeclaringType.Name + "." + m.Name).OrderBy(n => n, StringComparer.Ordinal);

    public static int Main()
    {
        Check("Base.M;Base.Over;Base.V;Base.get_Prop;Base.get_Virtual;Base.set_Prop;Base.set_Virtual;Object.Equals;Object.GetHashCode;Object.GetType;Object.ToString",
            () => Names(typeof(Base).GetMethods(Instance)));
        Check("Base.M;Base.Over;Base.get_Prop;Base.set_Prop;Derived.M;Derived.Over;Derived.Pick;Derived.Pick;Derived.V;Derived.get_Item;Derived.get_Own;Derived.get_Virtual;Derived.set_Own;Derived.set_Virtual;Object.Equals;Object.GetHashCode;Object.GetType;Object.ToString",
            () => Names(typeof(Derived).GetMethods(Instance)));
        Check("Derived.M;Derived.Over;Derived.Pick;Derived.Pick;Derived.V;Derived.get_Item;Derived.get_Own;Derived.get_Virtual;Derived.set_Own;Derived.set_Virtual",
            () => Names(typeof(Derived).GetMethods(Instance | BindingFlags.DeclaredOnly)));
        Check("", () => typeof(Derived).GetMethods(BindingFlags.Public | BindingFlags.Static));
        Check("Base.Static", () => Names(typeof(Derived).GetMethods(BindingFlags.Public | BindingFlags.Static | BindingFlags.FlattenHierarchy)).Where(n => n.StartsWith("Base")));
        Check("False", () => typeof(Derived).GetMethods(BindingFlags.NonPublic | BindingFlags.Instance).Any(m => m.Name == "Private"));
        Check("", () => Names(typeof(IDisposable).GetMethods()).Where(n => n.StartsWith("Object")));

        Check("Derived", () => typeof(Derived).GetMethod("M").DeclaringType);
        Check("Derived", () => typeof(Derived).GetMethod("V").DeclaringType);
        Check("AmbiguousMatchException", () => typeof(Derived).GetMethod("Over"));
        Check("Void Over(Int32)", () => typeof(Derived).GetMethod("Over", new[] { typeof(int) }));
        Check("Void Pick(Int32)", () => typeof(Derived).GetMethod("Pick", new[] { typeof(short) }));
        Check("Void Pick(System.Object)", () => typeof(Derived).GetMethod("Pick", new[] { typeof(string) }));
        Check("null", () => typeof(Derived).GetMethod("Pick", Instance | BindingFlags.ExactBinding, null, new[] { typeof(short) }, null));
        Check("System.String ToString()", () => typeof(Derived).GetMethod("ToString"));

        Check("Base.Field;Base.Hidden;Derived.Hidden", () => Names(typeof(Derived).GetFields()));
        Check("Derived", () => typeof(Derived).GetField("Hidden").DeclaringType);
        Check("Int32 Field", () => typeof(Derived).GetField("Field"));
        Check("null", () => typeof(Derived).GetField("secret", BindingFlags.NonPublic | BindingFlags.Instance));
        Check("null", () => typeof(Derived).GetField("Shared"));
        Check("Base.Prop;Derived.Item;Derived.Own;Derived.Virtual", () => Names(typeof(Derived).GetProperties()));
        Check("Base", () => typeof(Derived).GetProperty("Prop").DeclaringType);
        Check("Int32 Item [Int32]", () => typeof(Derived).GetProperty("Item"));
        Check("Int32 Item [Int32]", () => typeof(Derived).GetDefaultMembers());

        Check("Array.GetLength;Array.GetLongLength;Array.GetLowerBound;Array.GetUpperBound;Object.GetHashCode;Object.GetType",
            () => Names(typeof(int[,]).GetMethods()).Distinct().Where(n => n.Contains(".GetL") || n.Contains(".GetU") || n.Contains(".GetT") || n.Contains(".GetH")));
        Check("Array.IsFixedSize;Array.IsReadOnly;Array.IsSynchronized;Array.Length;Array.LongLength;Array.Rank;Array.SyncRoot", () => Names(typeof(int[,]).GetProperties()));
        Check("", () => typeof(int[,]).GetFields());
        Check("Int32 Get(Int32, Int32)", () => typeof(int[,]).GetMember("Get"));
        Check(".ctor;.ctor", () => typeof(int[,]).GetMember(".ctor").Select(m => m.Name));
        Check("3", () => typeof(int[,]).GetMethod("GetLength").Invoke(new int[2, 3], new object[] { 1 }));
        Check("6", () => typeof(int[,]).GetProperty("Length").GetValue(new int[2, 3]));
        return failures == 0 ? 42 : 1;
    }
}
