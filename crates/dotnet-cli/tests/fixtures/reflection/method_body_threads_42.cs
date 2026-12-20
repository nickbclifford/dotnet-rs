using System;
using System.Reflection;
using System.Threading;

public class Subject
{
    public static int Work(string text)
    {
        string local = text;
        try { return local.Length; }
        catch (NullReferenceException) { return -1; }
    }
}

public static class Program
{
    private static readonly bool[] Good = new bool[8];
    private static readonly Type[] LocalTypes = new Type[8];
    private static readonly Type[] CatchTypes = new Type[8];
    private static readonly FieldInfo[] Fields = new FieldInfo[8];
    private static void Worker(object arg)
    {
        int index = (int)arg;
        MethodBody body = typeof(Subject).GetMethod("Work").GetMethodBody();
        foreach (var local in body.LocalVariables)
            if (local.LocalType == typeof(string)) LocalTypes[index] = local.LocalType;
        CatchTypes[index] = body.ExceptionHandlingClauses[0].CatchType;
        Fields[index] = typeof(string).GetField("Empty");
        GC.Collect();
        Good[index] = body.GetILAsByteArray().Length > 0 && LocalTypes[index] == typeof(string)
            && CatchTypes[index] == typeof(NullReferenceException)
            && ReferenceEquals(Fields[index].DeclaringType, typeof(string))
            && ReferenceEquals(Fields[index].GetValue(null), string.Empty);
    }
    public static int Main()
    {
        var threads = new Thread[Good.Length];
        for (int i = 0; i < threads.Length; i++) { threads[i] = new Thread(Worker); threads[i].Start(i); }
        foreach (var thread in threads) thread.Join();
        bool success = true;
        for (int i = 0; i < Good.Length; i++)
            success &= Good[i] && ReferenceEquals(LocalTypes[0], LocalTypes[i])
                && ReferenceEquals(CatchTypes[0], CatchTypes[i]) && ReferenceEquals(Fields[0], Fields[i]);
        Console.WriteLine(success);
        return success ? 42 : 1;
    }
}
