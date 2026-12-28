using System.Threading.Tasks;

// An async instance method on a struct runs on a copy of `this`, before and after a suspension.
struct Counter
{
    public int Value;
    public string Name;

    public async Task<int> AddLater(Task<int> gate)
    {
        Value += 1;
        int n = await gate;
        Value += n;
        return Value;
    }

    public async Task<string> Describe(Task gate)
    {
        await gate;
        return Name + "=" + Value;
    }
}

readonly struct Wrapper<T>
{
    readonly T _item;
    public Wrapper(T item) => _item = item;

    public async ValueTask<T> Unwrap(Task gate)
    {
        await gate;
        return _item;
    }
}

static class Program
{
    static int Main()
    {
        var gates = new TaskCompletionSource<int>[4];
        for (int i = 0; i < gates.Length; i++) gates[i] = new TaskCompletionSource<int>();
        var counter = new Counter { Value = 40, Name = "c" };
        Task<int> add = counter.AddLater(gates[0].Task);
        Task<string> describe = counter.Describe(gates[1].Task);
        Task<string> text = new Wrapper<string>("text").Unwrap(gates[2].Task).AsTask();
        Task<decimal> number = new Wrapper<decimal>(1.5m).Unwrap(gates[3].Task).AsTask();
        Console.WriteLine("pending " + !add.IsCompleted + " " + !text.IsCompleted);
        counter.Value = 0;
        counter.Name = "changed";
        foreach (var gate in gates) gate.SetResult(1);

        Console.WriteLine("add " + add.Result);
        Console.WriteLine("describe " + describe.Result);
        Console.WriteLine("caller " + counter.Value);
        Console.WriteLine("wrapper " + text.Result + " " + number.Result);

        bool ok = add.Result == 42 && describe.Result == "c=40" && counter.Value == 0;
        return ok ? 42 : 1;
    }
}
