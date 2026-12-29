using System.Collections.Generic;
using System.Runtime.CompilerServices;
using System.Threading.Tasks;

// Methods that await each other at once form a chain on one stack. When the innermost suspends,
// all of them are taken off it, and each goes on when the one it awaits has finished.
struct Gate : INotifyCompletion
{
    static readonly Queue<Action> Waiting = new Queue<Action>();

    public Gate GetAwaiter() => this;
    public bool IsCompleted => false;
    public void OnCompleted(Action continuation) => Waiting.Enqueue(continuation);
    public void GetResult() { }

    // Completes gates until the task has finished. Returns how many it took.
    public static int Drive(Task task)
    {
        int opened = 0;
        while (!task.IsCompleted)
        {
            Waiting.Dequeue()();
            opened++;
        }
        return opened;
    }
}

struct Wide
{
    public long A, B, C;
    public string Name;
    public override string ToString() => A + "," + B + "," + C + "," + Name;
}

static class Program
{
    static void Log(string text) => Console.WriteLine(text);

    static void Bump(ref int value) => value++;

    // The homed local and the operands under the await are live at every suspension.
    static async Task<int> Leaf(int gates)
    {
        int homed = 0;
        for (int i = 0; i < gates; i++)
        {
            await new Gate();
            Bump(ref homed);
        }
        return homed;
    }

    static async ValueTask<int> Lower(int gates, string tag)
    {
        int homed = 10;
        Bump(ref homed);
        int sum = homed * 2 + await Leaf(gates) + tag.Length;
        Bump(ref homed);
        return sum + homed;
    }

    static async Task<string> Upper(int gates)
    {
        int homed = 100;
        string text = "[" + homed + "|" + await Lower(gates, "ab") + "|" + await Lower(0, "abc") + "]";
        Bump(ref homed);
        return text + homed;
    }

    static async Task<string> Top(int first, int second)
    {
        var kept = new List<string>();
        kept.Add(await Upper(first));
        // The caller has been resumed; this is a new direct call from it, which suspends again.
        kept.Add(await Upper(second));
        kept.Add(await Upper(0));
        return string.Join(" ", kept);
    }

    static async Task<Wide> WideLeaf(int seed)
    {
        await new Gate();
        return new Wide { A = seed, B = seed * 2L, C = long.MaxValue, Name = "n" + seed };
    }

    static async ValueTask<Wide> WideMid(int seed)
    {
        Wide before = new Wide { A = 1, Name = "before" };
        Wide wide = await WideLeaf(seed);
        wide.B += before.A;
        return wide;
    }

    static async Task<string> WideTop() => (await WideMid(5)) + " " + (await WideMid(6));

    static async Task<T> Generic<T>(T value, int depth)
    {
        if (depth == 0)
        {
            await new Gate();
            return value;
        }
        return await Generic(value, depth - 1);
    }

    static async Task<string> Generics() =>
        await Generic("text", 3) + await Generic(7, 2) + await Generic<object>(null, 1)
            + await Generic((1, "pair"), 4);

    static async Task NothingLeaf(List<string> log, string name)
    {
        log.Add(name + " starts");
        await new Gate();
        log.Add(name + " ends");
    }

    static async ValueTask NothingMid(List<string> log)
    {
        await NothingLeaf(log, "a");
        log.Add("between");
        await NothingLeaf(log, "b");
    }

    static async Task NothingTop(List<string> log)
    {
        log.Add("top starts");
        await NothingMid(log);
        log.Add("top ends");
    }

    // Suspended with 200 callers.
    static async Task<int> Deep(int depth)
    {
        if (depth == 0)
        {
            await new Gate();
            await new Gate();
            return 0;
        }
        return 1 + await Deep(depth - 1);
    }

    // The awaiter's completion runs inside OnCompleted, before the suspension has returned.
    struct Immediate : ICriticalNotifyCompletion
    {
        public Immediate GetAwaiter() => this;
        public bool IsCompleted => false;
        public void OnCompleted(Action continuation) => continuation();
        public void UnsafeOnCompleted(Action continuation) => continuation();
        public void GetResult() { }
    }

    static async Task<int> ImmediateLeaf(int n)
    {
        for (int i = 0; i < n; i++) await new Immediate();
        return n;
    }

    static async Task<int> ImmediateTop(int n) =>
        await ImmediateLeaf(n) * 10 + await ImmediateLeaf(n + 1);

    static T Finish<T>(string name, Task<T> task)
    {
        bool completed = task.IsCompleted;
        int opened = Gate.Drive(task);
        Log(name + ": completed at once " + completed + ", gates " + opened + ", " + task.Result);
        return task.Result;
    }

    static int Main()
    {
        bool ok = true;
        ok &= Finish("no suspension", Top(0, 0)) == "[100|36|37]101 [100|36|37]101 [100|36|37]101";
        ok &= Finish("one", Top(1, 0)) == "[100|37|37]101 [100|36|37]101 [100|36|37]101";
        ok &= Finish("many", Top(5, 3)) == "[100|41|37]101 [100|39|37]101 [100|36|37]101";
        Finish("wide", WideTop());
        Finish("generics", Generics());
        ok &= Finish("deep", Deep(200)) == 200;
        ok &= Finish("immediate", ImmediateTop(3)) == 34;

        var log = new List<string>();
        Task nothing = NothingTop(log);
        log.Add("main");
        Log("nothing: gates " + Gate.Drive(nothing) + ", " + nothing.Status + ": " + string.Join(", ", log));
        ok &= nothing.IsCompletedSuccessfully && log.Count == 8;

        // Two chains suspended at the same time, finished in turns.
        Task<string> first = Top(2, 1), second = Top(1, 2);
        Log("interleaved: gates " + Gate.Drive(Task.WhenAll(first, second)));
        Log(first.Result + " / " + second.Result);
        return ok ? 42 : 1;
    }
}
