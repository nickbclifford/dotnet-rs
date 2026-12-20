using System;
using System.Reflection;
using System.Threading;

[AttributeUsage(AttributeTargets.All)]
public sealed class MarkerAttribute : Attribute
{
    public MarkerAttribute(int value) { }
}

[Marker(17)]
public class Subject
{
    [Marker(23)] public event Action Changed { add { } remove { } }
    public void Method([Marker(29)] int value) { }
}

public static class Program
{
    private static readonly ConstructorInfo?[] Constructors = new ConstructorInfo?[8];
    private static readonly bool[] Good = new bool[8];
    private static CustomAttributeData Marker(System.Collections.Generic.IList<CustomAttributeData> attributes)
    {
        foreach (var attribute in attributes)
            if (attribute.AttributeType == typeof(MarkerAttribute)) return attribute;
        throw new Exception("marker missing");
    }
    private static void Worker(object? arg)
    {
        int i = (int)arg!;
        var typeData = Marker(typeof(Subject).GetCustomAttributesData());
        var eventData = Marker(typeof(Subject).GetEvent("Changed")!.GetCustomAttributesData());
        var parameterData = Marker(typeof(Subject).GetMethod("Method")!.GetParameters()[0].GetCustomAttributesData());
        Constructors[i] = typeData.Constructor;
        GC.Collect();
        Good[i] = (int)typeData.ConstructorArguments[0].Value! == 17
            && (int)eventData.ConstructorArguments[0].Value! == 23
            && (int)parameterData.ConstructorArguments[0].Value! == 29
            && ReferenceEquals(typeData.Constructor, eventData.Constructor)
            && ReferenceEquals(typeData.Constructor, parameterData.Constructor);
    }
    public static int Main()
    {
        var threads = new Thread[Good.Length];
        for (int i = 0; i < threads.Length; i++) { threads[i] = new Thread(Worker); threads[i].Start(i); }
        foreach (var thread in threads) thread.Join();
        bool success = true;
        for (int i = 0; i < Good.Length; i++) success &= Good[i] && ReferenceEquals(Constructors[0], Constructors[i]);
        Console.WriteLine(success);
        return success ? 42 : 1;
    }
}
