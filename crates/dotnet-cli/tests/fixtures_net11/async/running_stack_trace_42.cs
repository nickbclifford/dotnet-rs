using System.Diagnostics;
using System.Threading.Tasks;

#pragma warning disable CS1998 // The methods never suspend.

// A stack trace taken inside an async method that has not suspended names the methods of the
// program only, whether its caller awaits it or gets a task.
static class Program
{
    static string Trace() => new StackTrace(false).ToString().ReplaceLineEndings("\n");

    static async Task<string> Leaf() => Trace();
    static async Task LeafVoid() => Console.Write(Trace());
    static async ValueTask<string> ValueLeaf() => Trace();
    static async ValueTask ValueLeafVoid() => Console.Write(Trace());
    static async Task<T> Generic<T>(T value)
    {
        Console.Write(Trace());
        return value;
    }

    static async Task<string> Direct() => await Leaf();

    static async Task<string> Stored()
    {
        Task<string> task = Direct();
        GC.KeepAlive(task);
        return await task;
    }

    static Task<string> NotAsync() => Stored();

    static int Main()
    {
        Console.WriteLine("task\n" + Leaf().Result);
        Console.WriteLine("task without a result");
        LeafVoid();
        Console.WriteLine("value task\n" + ValueLeaf().Result);
        Console.WriteLine("value task without a result");
        ValueLeafVoid();
        Console.WriteLine("generic");
        Generic(1);
        Console.WriteLine("direct\n" + Direct().Result);
        Console.WriteLine("stored\n" + NotAsync().Result);
        return 42;
    }
}
