using System.Collections.Generic;
using System.Threading.Tasks;

// Generic async methods and async methods of generic types, over reference and value types.
sealed class Box<T>
{
    readonly T _value;
    public Box(T value) => _value = value;

    public async Task<T> Get(Task gate)
    {
        await gate;
        return _value;
    }

    public async Task<KeyValuePair<T, U>> With<U>(U other, Task gate)
    {
        T mine = await Get(gate);
        await gate;
        return new KeyValuePair<T, U>(mine, other);
    }

    public static async Task<string> Name(Task gate)
    {
        await gate;
        return typeof(T).Name;
    }
}

static class Program
{
    // One gate per awaiting method: a task with several awaiters runs only one of their
    // continuations on the completing thread.
    static readonly List<TaskCompletionSource> Gates = new();

    static Task NewGate()
    {
        var gate = new TaskCompletionSource();
        Gates.Add(gate);
        return gate.Task;
    }

    static async Task<T[]> Swap<T>(T a, T b, Task gate)
    {
        T first = await new Box<T>(a).Get(gate);
        T second = await new Box<T>(b).Get(gate);
        return new[] { second, first };
    }

    static async Task<string> TypeOf<T>(Task gate) where T : new()
    {
        var made = new T();
        await gate;
        return typeof(T).Name + ":" + made;
    }

    static async Task<int> Count<T>(IEnumerable<Task<T>> items)
    {
        int n = 0;
        foreach (Task<T> item in items)
        {
            if (!EqualityComparer<T>.Default.Equals(await item, default)) n++;
        }
        return n;
    }

    static int Main()
    {
        Task<string[]> strings = Swap("x", "y", NewGate());
        Task<int[]> ints = Swap(1, 2, NewGate());
        Task<(long, string)[]> tuples = Swap((1L, "a"), (2L, "b"), NewGate());
        Task<string> typeOfInt = TypeOf<int>(NewGate());
        Task<string> typeOfGuid = TypeOf<TimeSpan>(NewGate());
        Task<KeyValuePair<string, double>> with = new Box<string>("k").With(2.5, NewGate());
        Task<string> name = Box<List<int>>.Name(NewGate());
        var pending = new TaskCompletionSource<int>();
        Task<int> count = Count(new[] { Task.FromResult(0), pending.Task, Task.FromResult(3) });
        Console.WriteLine("pending " + !strings.IsCompleted + " " + !count.IsCompleted);

        foreach (var gate in Gates) gate.SetResult();
        pending.SetResult(4);

        Console.WriteLine("strings " + string.Join(",", strings.Result));
        Console.WriteLine("ints " + string.Join(",", ints.Result));
        Console.WriteLine("tuples " + string.Join(",", tuples.Result));
        Console.WriteLine("typeof " + typeOfInt.Result + " " + typeOfGuid.Result);
        Console.WriteLine("with " + with.Result.Key + "=" + with.Result.Value);
        Console.WriteLine("name " + name.Result);
        Console.WriteLine("count " + count.Result);

        bool ok = strings.Result[0] == "y" && ints.Result[0] == 2 && tuples.Result[1].Item2 == "a"
            && count.Result == 2 && name.Result == "List`1";
        return ok ? 42 : 1;
    }
}
