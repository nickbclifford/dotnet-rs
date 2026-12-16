using System.Reflection;
using System.Runtime.InteropServices;

public sealed class MemberQueryFixture
{
    public int PublicField = 40;
    private int PrivateField = 1;
    public static int PublicStaticField = 2;
    public int PublicProperty { get; set; } = 3;
    private int PrivateProperty { get; set; } = 4;
    public void PublicMethod() { }
    private static void PrivateStaticMethod() { }

    public sealed class PublicNested { }
    private sealed class PrivateNested { }
}

[Guid("01234567-89ab-cdef-0123-456789abcdef")]
public sealed class AttributedGuidFixture { }

public static class Program
{
    public static int Main()
    {
        const BindingFlags declared = BindingFlags.DeclaredOnly;
        const BindingFlags publicInstance = BindingFlags.Public | BindingFlags.Instance | declared;
        const BindingFlags all = BindingFlags.Public | BindingFlags.NonPublic |
                                 BindingFlags.Instance | BindingFlags.Static | declared;
        var type = typeof(MemberQueryFixture);
        var publicMembers = type.GetMembers(publicInstance);
        var allMembers = type.GetMembers(all);
        var publicNested = type.GetNestedTypes(BindingFlags.Public);
        var privateNested = type.GetNestedTypes(BindingFlags.NonPublic);
        var nested = type.GetNestedType("publicnested", BindingFlags.Public | BindingFlags.IgnoreCase);

        bool supportedKinds = type.MemberType == MemberTypes.TypeInfo
            && publicMembers.Any(member => member.Name == nameof(MemberQueryFixture.PublicField) && member.MemberType == MemberTypes.Field)
            && publicMembers.Any(member => member.Name == nameof(MemberQueryFixture.PublicProperty) && member.MemberType == MemberTypes.Property)
            && publicMembers.Any(member => member.Name == nameof(MemberQueryFixture.PublicMethod) && member.MemberType == MemberTypes.Method)
            && !publicMembers.Any(member => member.Name == "PrivateField")
            && allMembers.Any(member => member.Name == "PrivateField")
            && allMembers.Any(member => member.Name == nameof(MemberQueryFixture.PublicStaticField))
            && allMembers.Any(member => member.Name == "PrivateStaticMethod")
            && allMembers.Any(member => member.Name == nameof(MemberQueryFixture.PublicNested) && member.MemberType == MemberTypes.NestedType);
        bool nestedTypes = publicNested.Length == 1 && publicNested[0].Name == nameof(MemberQueryFixture.PublicNested)
            && privateNested.Length == 1 && privateNested[0].Name == "PrivateNested"
            && nested == typeof(MemberQueryFixture.PublicNested);
        bool eventless = type.GetEvent("Missing", all) == null && type.GetEvents(all).Length == 0;
        bool guid = typeof(AttributedGuidFixture).GUID.ToString() == "01234567-89ab-cdef-0123-456789abcdef";
        var generatedGuid = typeof(MemberQueryFixture).GUID;
        Console.WriteLine(generatedGuid);
        var qualifiedNameValue = typeof(MemberQueryFixture).AssemblyQualifiedName!;
        Console.WriteLine(qualifiedNameValue);
        bool qualifiedName = qualifiedNameValue.Contains("MemberQueryFixture");
        bool comObject = !type.IsCOMObject;

        Console.WriteLine($"{supportedKinds} {nestedTypes} {eventless} {guid} {qualifiedName} {comObject}");
        bool ok = supportedKinds && nestedTypes && eventless && guid && generatedGuid != Guid.Empty && qualifiedName && comObject;
        Console.WriteLine(ok);
        return ok ? 42 : 1;
    }
}
