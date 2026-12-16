using System;
using System.Linq;
using System.Reflection;

public class Ancestor<T>
{
    public T Field = default!;
    public T Property { get; set; } = default!;
    public T Method() => Field;
    public static int StaticField;
    private int PrivateField;
    protected int ProtectedField;
    internal int InternalField;
    public virtual string GenericLabel<TValue>(TValue value) => "base";
    public int MixedAccess { get; protected set; }
    protected int ProtectedMethod() => 42;
    protected int ProtectedProperty => 42;
    public virtual string Label() => "base";
    public string Hidden() => "base";
    public virtual string NewSlot() => "base";
    public string Overload(int value) => "base";
}

public class Middle : Ancestor<int>
{
    public int MiddleField;
}

public class Descendant : Middle
{
    public int OwnField;
    public override string GenericLabel<TValue>(TValue value) => "derived";
    public override string Label() => "derived";
    public new string Hidden() => "derived";
    public new virtual string NewSlot() => "derived";
    public string Overload(string value) => "derived";
    public override string ToString() => "descendant";
}

public sealed class PlainDescendant : Middle { }

public class IndexedBase
{
    public int this[int index] => index + 40;
}
public sealed class IndexedDescendant : IndexedBase { }
public sealed class OverloadedIndex : IndexedBase
{
    public int this[string index] => 43;
}

[DefaultMember("Number")]
public class DefaultFieldBase { public int Number = 42; }
public sealed class DefaultFieldDescendant : DefaultFieldBase { }

[DefaultMember("Answer")]
public class DefaultMethodBase
{
    public int Answer() => 42;
}
public sealed class DefaultMethodDescendant : DefaultMethodBase { }

public static class Program
{
    public static int Main()
    {
        const BindingFlags flags = BindingFlags.Public | BindingFlags.Instance;
        var type = typeof(Descendant);
        var members = type.GetMembers(flags);
        var declared = type.GetMembers(flags | BindingFlags.DeclaredOnly);
        bool Has(MemberInfo[] list, string name, MemberTypes kind, Type owner) =>
            list.Any(m => m.Name == name && m.MemberType == kind && m.DeclaringType == owner);
        bool inherited = Has(members, "Field", MemberTypes.Field, typeof(Ancestor<int>))
            && Has(members, "Property", MemberTypes.Property, typeof(Ancestor<int>))
            && Has(members, "Method", MemberTypes.Method, typeof(Ancestor<int>))
            && Has(members, "MiddleField", MemberTypes.Field, typeof(Middle))
            && Has(members, "OwnField", MemberTypes.Field, type)
            && !members.Any(m => m.Name == "PrivateField" || m.Name == "StaticField");
        bool declaredOnly = Has(declared, "OwnField", MemberTypes.Field, type)
            && !declared.Any(m => m.Name == "Field" || m.Name == "Property" || m.Name == "Method" || m.Name == "MiddleField");
        bool objectMethod = Has(typeof(PlainDescendant).GetMembers(flags), "ToString", MemberTypes.Method, typeof(object))
            && !typeof(PlainDescendant).GetMembers(flags | BindingFlags.DeclaredOnly).Any(m => m.Name == "ToString");
        bool overrides = members.Count(m => m.Name == "Label" && m.MemberType == MemberTypes.Method) == 1
            && members.Count(m => m.Name == "GenericLabel" && m.MemberType == MemberTypes.Method) == 1
            && members.Count(m => m.Name == "ToString" && m.MemberType == MemberTypes.Method) == 1
            && members.Count(m => m.Name == "Hidden" && m.MemberType == MemberTypes.Method) == 2
            && members.Count(m => m.Name == "NewSlot" && m.MemberType == MemberTypes.Method) == 2
            && members.Count(m => m.Name == "Overload" && m.MemberType == MemberTypes.Method) == 2;
        bool statics = type.GetMembers(BindingFlags.Public | BindingFlags.Static | BindingFlags.FlattenHierarchy)
            .Any(m => m.Name == "StaticField" && m.DeclaringType == typeof(Ancestor<int>))
            && !type.GetMembers(BindingFlags.Public | BindingFlags.Static).Any(m => m.Name == "StaticField");
        var nonpublic = type.GetMembers(BindingFlags.NonPublic | BindingFlags.Instance);
        bool nonpublicInherited = nonpublic.Any(m => m.Name == "ProtectedField")
            && nonpublic.Any(m => m.Name == "InternalField")
            && !nonpublic.Any(m => m.Name == "PrivateField" || m.Name == "MixedAccess")
            && nonpublic.Any(m => m.Name == "set_MixedAccess");
        var target = new Descendant();
        const BindingFlags inheritedNonpublic = BindingFlags.NonPublic | BindingFlags.Instance;
        bool nonpublicInvoke = (int)type.InvokeMember("ProtectedMethod", inheritedNonpublic | BindingFlags.InvokeMethod, null, target, null)! == 42
            && (int)type.InvokeMember("ProtectedProperty", inheritedNonpublic | BindingFlags.GetProperty, null, target, null)! == 42
            && (int)type.InvokeMember("ProtectedField", inheritedNonpublic | BindingFlags.GetField, null, target, null)! == 0;
        bool fallback = (string)type.InvokeMember("", flags | BindingFlags.InvokeMethod, null, target, null)! == "descendant"
            && (string)type.InvokeMember("[DISPID=0]", flags | BindingFlags.InvokeMethod, null, target, null)! == "descendant";
        var plain = new PlainDescendant();
        bool objectFallback = (string)typeof(PlainDescendant).InvokeMember("", flags | BindingFlags.InvokeMethod, null, plain, null)! == plain.ToString();
        var indexed = new IndexedDescendant();
        bool indexer = (int)typeof(IndexedBase).InvokeMember("", flags | BindingFlags.GetProperty, null, indexed, new object[] { 2 })! == 42
            && (int)typeof(IndexedDescendant).InvokeMember("[DISPID=0]", flags | BindingFlags.GetProperty, null, indexed, new object[] { 2 })! == 42;
        var overloaded = new OverloadedIndex();
        bool overloadedIndexer = (int)typeof(OverloadedIndex).InvokeMember("Item", flags | BindingFlags.GetProperty, null, overloaded, new object[] { 2 })! == 42
            && (int)typeof(OverloadedIndex).InvokeMember("Item", flags | BindingFlags.GetProperty, null, overloaded, new object[] { "probe" })! == 43;
        bool defaultMethod = (int)typeof(DefaultMethodDescendant).InvokeMember("", flags | BindingFlags.InvokeMethod, null, new DefaultMethodDescendant(), null)! == 42;
        var fieldTarget = new DefaultFieldDescendant();
        bool defaultField = (int)typeof(DefaultFieldDescendant).InvokeMember("[DISPID=0]", flags | BindingFlags.GetField, null, fieldTarget, null)! == 42;
        Console.WriteLine($"{inherited} {declaredOnly} {objectMethod} {overrides} {statics} {nonpublicInherited}");
        Console.WriteLine($"{fallback} {objectFallback} {indexer} {defaultMethod} {defaultField} {nonpublicInvoke} {overloadedIndexer}");
        return inherited && declaredOnly && objectMethod && overrides && statics && fallback && objectFallback && indexer && defaultMethod && defaultField && nonpublicInherited && nonpublicInvoke && overloadedIndexer ? 42 : 1;
    }
}
