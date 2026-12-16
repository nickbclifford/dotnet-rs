using System.Reflection;

public class InvokeMemberBase
{
    public int Inherited() => 42;
    public int Clash() => 42;
}

public sealed class InvokeMemberFixture : InvokeMemberBase
{
    public int Field = 1;
    public int Value { get; set; } = 2;
    public new int Clash => 1;

    public InvokeMemberFixture() { }
    public InvokeMemberFixture(int value) => Field = value;

    public int Add(int value) => Field + value;
    public int Select(int value) => value + 1;
    public string Select(string value) => value;
}

public static class Program
{
    private static bool Throws<T>(Action action) where T : Exception
    {
        try
        {
            action();
            return false;
        }
        catch (T)
        {
            return true;
        }
    }

    public static int Main()
    {
        const BindingFlags instance = BindingFlags.Public | BindingFlags.Instance;
        var type = typeof(InvokeMemberFixture);
        var target = new InvokeMemberFixture { Field = 40 };
        var invoked = (int)type.InvokeMember(
            nameof(InvokeMemberFixture.Add), BindingFlags.InvokeMethod | instance,
            null, target, new object?[] { 2 })!;
        var selected = (int)type.InvokeMember(
            nameof(InvokeMemberFixture.Select), BindingFlags.InvokeMethod | instance,
            null, target, new object?[] { 41 })!;
        type.InvokeMember(nameof(InvokeMemberFixture.Value), BindingFlags.SetProperty | instance,
            null, target, new object?[] { 42 });
        var property = (int)type.InvokeMember(
            nameof(InvokeMemberFixture.Value), BindingFlags.GetProperty | instance,
            null, target, null)!;
        type.InvokeMember(nameof(InvokeMemberFixture.Field), BindingFlags.SetField | instance,
            null, target, new object?[] { 42 });
        var field = (int)type.InvokeMember(
            nameof(InvokeMemberFixture.Field), BindingFlags.GetField | instance,
            null, target, null)!;
        var created = (InvokeMemberFixture)type.InvokeMember(
            null!, BindingFlags.CreateInstance | instance, null, null, new object?[] { 42 })!;
        var defaultLookup = (int)type.InvokeMember(
            nameof(InvokeMemberFixture.Add), BindingFlags.InvokeMethod,
            null, target, new object?[] { 0 })!;
        var fieldAndMethod = (int)type.InvokeMember(
            nameof(InvokeMemberFixture.Field), BindingFlags.GetField | BindingFlags.InvokeMethod | instance,
            null, target, null)!;
        var propertyAndMethod = (int)type.InvokeMember(
            nameof(InvokeMemberFixture.Value), BindingFlags.GetProperty | BindingFlags.InvokeMethod | instance,
            null, target, null)!;
        var methodBeforeProperty = (int)type.InvokeMember(
            nameof(InvokeMemberFixture.Clash), BindingFlags.GetProperty | BindingFlags.InvokeMethod | instance,
            null, target, null)!;
        var propertyAfterMissingField = (int)type.InvokeMember(
            nameof(InvokeMemberFixture.Value), BindingFlags.GetField | BindingFlags.GetProperty | instance,
            null, target, null)!;
        var inherited = (int)type.InvokeMember(
            nameof(InvokeMemberBase.Inherited), BindingFlags.InvokeMethod | instance,
            null, target, null)!;
        bool nullNameRejected = Throws<ArgumentNullException>(() => type.InvokeMember(
            null!, BindingFlags.InvokeMethod | instance, null, target, null));
        bool conflictingFlagsRejected = Throws<ArgumentException>(() => type.InvokeMember(
            nameof(InvokeMemberFixture.Field), BindingFlags.GetField | BindingFlags.SetField | instance,
            null, target, new object?[] { 42 }));
        bool extraFieldArgumentRejected = Throws<ArgumentException>(() => type.InvokeMember(
            nameof(InvokeMemberFixture.Field), BindingFlags.GetField | instance,
            null, target, new object?[] { 42 }));
        bool missingPropertyRejected = Throws<MissingMethodException>(() => type.InvokeMember(
            "Missing", BindingFlags.GetProperty | instance, null, target, null));
        bool ok = invoked == 42 && selected == 42 && property == 42 && field == 42
            && created.Field == 42 && defaultLookup == 42 && fieldAndMethod == 42
            && propertyAndMethod == 42 && inherited == 42 && nullNameRejected
            && methodBeforeProperty == 42 && propertyAfterMissingField == 42
            && conflictingFlagsRejected && extraFieldArgumentRejected && missingPropertyRejected;
        Console.WriteLine(ok);
        return ok ? 42 : 1;
    }
}
