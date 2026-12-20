using System;
using System.Linq;
using System.Reflection;

public class Base<T>
{
    public event Action<T> Changed { add { } remove { } }
    protected event Action Protected { add { } remove { } }
    private event Action Private { add { } remove { } }
    public static event Action Static { add { } remove { } }
    public event Action HiddenByPrivate { add { } remove { } }
    public event Action Mixed { add { } remove { } }
}

public class Target : Base<int>
{
    public new int Mixed;
    private Action? listeners;
    private static Action? staticListeners;
    public static event Action Global { add { staticListeners += value; } remove { staticListeners -= value; } }
    public static void FireGlobal() => staticListeners?.Invoke();
    public new event Action Changed { add { listeners += value; } remove { listeners -= value; } }
    public event Action changed { add { } remove { } }
    public event Action Åland { add { } remove { } }
    private event Action Hidden { add { } remove { } }
    private new event Action HiddenByPrivate { add { } remove { } }
    public void Fire() => listeners?.Invoke();
}

public static class Program
{
    public static int Main()
    {
        const BindingFlags all = BindingFlags.Public | BindingFlags.NonPublic | BindingFlags.Instance | BindingFlags.Static;
        var type = typeof(Target);
        var changed = type.GetEvent("Changed", all)!;
        var hidden = type.GetEvent("Hidden", all)!;
        var inherited = type.GetEvent("Protected", all)!;
        bool shape = changed.MemberType == MemberTypes.Event && changed.Name == "Changed"
            && changed.DeclaringType == type && changed.EventHandlerType == typeof(Action)
            && changed.ToString() == "System.Action Changed" && changed.GetAddMethod()!.Name == "add_Changed" && changed.GetRemoveMethod()!.Name == "remove_Changed"
            && changed.GetRaiseMethod(true) == null && changed.GetOtherMethods(true).Length == 0 && changed.Attributes == EventAttributes.None
            && hidden.GetAddMethod() == null && hidden.GetAddMethod(true)!.IsPrivate
            && inherited.DeclaringType == typeof(Base<int>) && inherited.GetAddMethod(true)!.IsFamily
            && typeof(Base<int>).GetEvent("Changed")!.EventHandlerType == typeof(Action<int>);
        var mixed = type.GetMember("Mixed", all);
        bool selection = mixed.Length == 2 && mixed[0].MemberType == MemberTypes.Event && mixed[1].MemberType == MemberTypes.Field
            && type.GetEvents(all).Count(e => e.Name == "Changed") == 1
            && type.GetEvent("Private", all) == null && type.GetEvent("Static", all) == null
            && type.GetEvent("Static", all | BindingFlags.FlattenHierarchy) != null
            && type.GetEvent("Protected", all | BindingFlags.DeclaredOnly) == null
            && type.GetEvents(BindingFlags.Public | BindingFlags.Instance | BindingFlags.DeclaredOnly).Length == 3
            && type.GetMember("Changed", MemberTypes.Event, all).Length == 1
            && type.GetMember("Protected", MemberTypes.Event, all).Length == 1
            && type.GetMember("Chang*", MemberTypes.Event, all | BindingFlags.IgnoreCase).Length == 2
            && type.GetEvent("Chang*", all) == null
            && type.GetEvent("åLAND", all | BindingFlags.IgnoreCase)!.Name == "Åland"
            && type.GetMember("ål*", MemberTypes.Event, all | BindingFlags.IgnoreCase).Length == 1
            && type.GetMembers(all).Any(m => m.MemberType == MemberTypes.Event && m.Name == "Changed")
            && type.GetEvent("HiddenByPrivate", BindingFlags.Public | BindingFlags.Instance) == null
            && type.GetEvent("missing", all) == null;
        bool nullName = false;
        try { type.GetEvent(null!, all); }
        catch (ArgumentNullException) { nullName = true; }
        selection &= nullName;
        bool ambiguous = false;
        try { type.GetEvent("changed", all | BindingFlags.IgnoreCase); }
        catch (AmbiguousMatchException) { ambiguous = true; }
        int calls = 0;
        Action listener = () => calls++;
        var target = new Target();
        changed.AddEventHandler(target, listener);
        target.Fire();
        changed.RemoveEventHandler(target, listener);
        target.Fire();
        type.InvokeMember("add_Changed", BindingFlags.InvokeMethod | BindingFlags.Public | BindingFlags.Instance,
            null, target, new object[] { listener });
        target.Fire();
        type.InvokeMember("remove_Changed", BindingFlags.InvokeMethod | BindingFlags.Public | BindingFlags.Instance,
            null, target, new object[] { listener });
        target.Fire();
        type.InvokeMember("add_Global", BindingFlags.InvokeMethod | BindingFlags.Public | BindingFlags.Static,
            null, null, new object[] { listener });
        Target.FireGlobal();
        type.InvokeMember("remove_Global", BindingFlags.InvokeMethod | BindingFlags.Public | BindingFlags.Static,
            null, null, new object[] { listener });
        Target.FireGlobal();
        bool missing = false;
        try { type.InvokeMember("Changed", BindingFlags.InvokeMethod | BindingFlags.Public | BindingFlags.Instance, null, target, new object[] { listener }); }
        catch (MissingMethodException) { missing = true; }
        bool binding = calls == 3 && missing;
        return shape && selection && ambiguous && binding ? 42 : 1;
    }
}
