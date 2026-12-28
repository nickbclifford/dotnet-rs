using System.Collections.Generic;
using System.Threading.Tasks;

// Awaits inside try, catch and finally blocks, with the exception arriving after a suspension.
static class Program
{
    static async Task<int> Fails(Task gate, string message)
    {
        await gate;
        throw new ArgumentException(message);
    }

    static async Task<string> Handlers(Task[] gates)
    {
        var log = new List<string>();
        try
        {
            log.Add("try");
            await Fails(gates[0], "first");
            log.Add("unreached");
        }
        catch (ArgumentException e)
        {
            log.Add("catch " + e.Message);
            await gates[1];
            log.Add("after await in catch");
        }
        finally
        {
            await gates[2];
            log.Add("finally");
        }

        try
        {
            try
            {
                await Fails(gates[3], "second");
            }
            finally
            {
                log.Add("inner finally");
            }
        }
        catch (Exception e) when (e.Message.EndsWith("second"))
        {
            log.Add("filtered");
        }

        try
        {
            await gates[4];
            log.Add("no throw");
        }
        finally
        {
            log.Add("last finally");
        }
        return string.Join(",", log);
    }

    static int Main()
    {
        var sources = new TaskCompletionSource[5];
        var gates = new Task[5];
        for (int i = 0; i < sources.Length; i++)
        {
            sources[i] = new TaskCompletionSource();
            gates[i] = sources[i].Task;
        }
        Task<string> handlers = Handlers(gates);
        foreach (var source in sources)
        {
            Console.WriteLine("pending " + !handlers.IsCompleted);
            source.SetResult();
        }
        Console.WriteLine(handlers.Result);
        string expected =
            "try,catch first,after await in catch,finally,inner finally,filtered,no throw,last finally";
        return handlers.Result == expected ? 42 : 1;
    }
}
