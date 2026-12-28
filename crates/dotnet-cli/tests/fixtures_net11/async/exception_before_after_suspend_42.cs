using System.Threading.Tasks;

// An exception thrown before the first suspension and one thrown after it both fault the task.
static class Program
{
    static async Task<int> ThrowsEarly(Task gate)
    {
        if (gate != null) throw new InvalidOperationException("early");
        await gate;
        return 1;
    }

    static async Task<int> ThrowsLate(Task gate)
    {
        await gate;
        throw new FormatException("late");
    }

    static async Task VoidThrowsLate(Task gate)
    {
        await gate;
        throw new NotSupportedException("void late");
    }

    static async Task<string> Rethrows(Task gate)
    {
        try
        {
            await ThrowsLate(gate);
            return "no exception";
        }
        catch (FormatException e)
        {
            throw new ApplicationException("wrapped " + e.Message, e);
        }
    }

    static async ValueTask<int> ValueThrows(Task gate)
    {
        await gate;
        throw new IndexOutOfRangeException("value");
    }

    static string Fault(Task task)
    {
        ((IAsyncResult)task).AsyncWaitHandle.WaitOne();
        Exception e = task.Exception.InnerException;
        string inner = e.InnerException == null ? "" : " <- " + e.InnerException.GetType().Name;
        return task.Status + " " + e.GetType().Name + " " + e.Message + inner;
    }

    static int Main()
    {
        var gates = new TaskCompletionSource[5];
        for (int i = 0; i < gates.Length; i++) gates[i] = new TaskCompletionSource();

        Task<int> early = ThrowsEarly(gates[0].Task);
        Console.WriteLine("early " + Fault(early));

        Task<int> late = ThrowsLate(gates[1].Task);
        Task voidLate = VoidThrowsLate(gates[2].Task);
        Task<string> rethrows = Rethrows(gates[3].Task);
        Task<int> value = ValueThrows(gates[4].Task).AsTask();
        Console.WriteLine("late pending " + !late.IsCompleted + " " + !rethrows.IsCompleted);
        foreach (var gate in gates) gate.SetResult();
        Console.WriteLine("late " + Fault(late));
        Console.WriteLine("void " + Fault(voidLate));
        Console.WriteLine("rethrows " + Fault(rethrows));
        Console.WriteLine("value " + Fault(value));

        int caught = 0;
        try
        {
            late.GetAwaiter().GetResult();
        }
        catch (FormatException)
        {
            caught++;
        }
        try
        {
            _ = late.Result;
        }
        catch (AggregateException e) when (e.InnerException is FormatException)
        {
            caught++;
        }
        Console.WriteLine("caught " + caught);
        return caught == 2 && early.IsFaulted && rethrows.IsFaulted ? 42 : 1;
    }
}
