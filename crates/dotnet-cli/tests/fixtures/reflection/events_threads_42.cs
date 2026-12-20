using System;
using System.Reflection;
using System.Threading;

public class EventBase { public event Action Mixed { add { } remove { } } }
public class EventOwner<T> : EventBase
{
    public new int Mixed;
    public event Action<T> Changed { add { } remove { } }
    public event Action Other { add { } remove { } }
}

public static class Program
{
    static readonly EventInfo?[] Events = new EventInfo?[4];
    static readonly bool[] Good = new bool[4];
    static void Worker(object? state)
    {
        int index = (int)state!;
        var type = typeof(EventOwner<int>);
        var mixed = type.GetMember("Mixed", BindingFlags.Public | BindingFlags.Instance);
        var events = type.GetEvents(BindingFlags.Public | BindingFlags.Instance | BindingFlags.DeclaredOnly);
        var members = type.GetMembers(BindingFlags.Public | BindingFlags.Instance | BindingFlags.DeclaredOnly);
        var member = type.GetMember("Changed", MemberTypes.Event, BindingFlags.Public | BindingFlags.Instance);
        var found = type.GetEvent("Changed")!;
        GC.Collect();
        Events[index] = found;
        bool hasOther = false;
        foreach (var m in members)
            if (m.MemberType == MemberTypes.Event && m.Name == "Other") hasOther = true;
        Good[index] = mixed.Length == 2 && mixed[0].MemberType == MemberTypes.Event
            && mixed[1].MemberType == MemberTypes.Field && events.Length == 2 && member.Length == 1 && found.EventHandlerType == typeof(Action<int>)
            && found.GetAddMethod()!.GetParameters()[0].ParameterType == typeof(Action<int>) && hasOther;
    }
    public static int Main()
    {
        var workers = new Thread[Events.Length];
        for (int i = 0; i < workers.Length; i++) { workers[i] = new Thread(Worker); workers[i].Start(i); }
        foreach (var worker in workers) worker.Join();
        bool ok = true;
        foreach (var value in Good) ok &= value;
        foreach (var value in Events) ok &= ReferenceEquals(value, Events[0]);
        Console.WriteLine(ok);
        return ok ? 42 : 1;
    }
}
