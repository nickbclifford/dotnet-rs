using System.Collections.Generic;
using System.Linq;
using System.Reflection;
using System.Runtime.CompilerServices;
using System.Threading.Tasks;

namespace System.Runtime.CompilerServices
{
    // CoreLib keeps this attribute internal; the compiler recognises it by name.
    [AttributeUsage(AttributeTargets.Method)]
    sealed class RuntimeAsyncMethodGenerationAttribute : Attribute
    {
        public RuntimeAsyncMethodGenerationAttribute(bool runtimeAsync) => RuntimeAsync = runtimeAsync;
        public bool RuntimeAsync { get; }
    }
}

// Every way to call a method can be part of a suspended chain, and a method that needs a task in
// the middle of one splits it: a stored task, a state machine, reflection, a method that is not
// async.
static class Gates
{
    static readonly Queue<TaskCompletionSource<int>> Waiting = new();

    public static Task<int> Next()
    {
        var source = new TaskCompletionSource<int>();
        Waiting.Enqueue(source);
        return source.Task;
    }

    public static int Drive(Task task)
    {
        int opened = 0;
        while (!task.IsCompleted) Waiting.Dequeue().SetResult(++opened);
        return opened;
    }
}

interface IStep
{
    Task<string> Step(int n);
    async ValueTask<string> Default(int n) => "default(" + await Step(n) + ")";
}

interface IMaker<TSelf> where TSelf : IMaker<TSelf>
{
    static abstract ValueTask<string> Make(int n);
    static virtual async Task<string> MakeTwice(int n) => await TSelf.Make(n) + await TSelf.Make(n + 1);
}

class Base : IStep
{
    protected int Seen;
    public virtual async Task<string> Step(int n)
    {
        int got = await Gates.Next();
        Seen += n;
        return "base" + n + "@" + (got > 0) + Seen;
    }
}

class Derived : Base, IMaker<Derived>
{
    // A base call from an override, in the same chain.
    public override async Task<string> Step(int n) => "derived<" + await base.Step(n * 2) + ">" + Seen;

    public static async ValueTask<string> Make(int n)
    {
        await Gates.Next();
        return "made" + n;
    }
}

sealed class StateMachine : Base
{
    [RuntimeAsyncMethodGeneration(false)]
    public override async Task<string> Step(int n) => "machine<" + await base.Step(n) + ">";
}

sealed class NotAsync : Base
{
    public override Task<string> Step(int n) => base.Step(n + 100);
}

struct Counter : IStep
{
    public int Count;
    public Counter(int count) => Count = count;

    public async Task<string> Step(int n)
    {
        int before = Count;
        await Gates.Next();
        return "struct" + before + "/" + n;
    }
}

sealed class Box<T>
{
    public readonly T Value;
    public Box(T value) => Value = value;

    public async Task<(T, U)> Pair<U>(Func<Task<U>> other)
    {
        await Gates.Next();
        return (Value, await other());
    }
}

static class Program
{
    static async Task<string> Through(IStep step, int n) => await step.Step(n) + ";" + await step.Default(n);

    static async Task<string> Constrained<T>(T step, int n) where T : IStep =>
        await step.Step(n) + "," + await step.Step(n + 1);

    static async Task<string> StaticAbstract<T>() where T : IMaker<T> => await T.MakeTwice(1);

    static async Task<string> Delegates(Base target)
    {
        Func<int, Task<string>> closed = target.Step;
        Func<int, Task<string>> lambda = async n => "lambda<" + await target.Step(n) + ">";
        Func<Base, int, Task<string>> open =
            typeof(Base).GetMethod("Step").CreateDelegate<Func<Base, int, Task<string>>>();
        return await closed(1) + await lambda(2) + await open(new Base(), 3);
    }

    static async Task<string> Generic() =>
        (await new Box<string>("v").Pair(async () => { await Gates.Next(); return 1.5; })).ToString()
            + await new Box<int>(3).Pair(() => Task.FromResult("done"));

    static async Task<string> Leaf(string text)
    {
        await Gates.Next();
        return text;
    }

    static async Task<string> Stored(string text)
    {
        Task<string> task = Leaf(text + "1");
        bool completed = task.IsCompleted;
        string direct = await Leaf(text + "2");
        return completed + direct + await task;
    }

    [RuntimeAsyncMethodGeneration(false)]
    static async Task<string> Machine(string text) => "machine " + await Stored(text);

    static async Task<string> Reflected(string text)
    {
        MethodInfo method = typeof(Program).GetMethod("Machine", BindingFlags.NonPublic | BindingFlags.Static);
        return await (Task<string>)method.Invoke(null, new object[] { text });
    }

    static Task<string> Forwards(string text) => Reflected(text);

    static async ValueTask<string> Mixed() => await Forwards("m") + "|" + await Leaf("after");

    static async Task<string> MixedTop()
    {
        string first = await Mixed();
        string[] all = await Task.WhenAll(Stored("x"), Mixed().AsTask(), Leaf("y"));
        return first + "|" + string.Join("|", all);
    }

    static string Finish(string name, Task<string> task)
    {
        int opened = Gates.Drive(task);
        Console.WriteLine(name + ": " + opened + " gates, " + task.Result);
        return task.Result;
    }

    static int Main()
    {
        string last = "";
        Finish("base", Through(new Base(), 1));
        Finish("derived", Through(new Derived(), 1));
        Finish("state machine", Through(new StateMachine(), 1));
        Finish("not async", Through(new NotAsync(), 1));
        Finish("struct", Through(new Counter(4), 1));
        Finish("constrained struct", Constrained(new Counter(6), 1));
        Finish("constrained class", Constrained(new Derived(), 1));
        Finish("static abstract", StaticAbstract<Derived>());
        Finish("delegates", Delegates(new Derived()));
        Finish("generic", Generic());
        last = Finish("mixed", MixedTop());
        return last == "machine Falsem2m1|after|Falsex2x1|machine Falsem2m1|after|y" ? 42 : 1;
    }
}
