using System.Runtime.CompilerServices;
using System.Threading;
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

#pragma warning disable CS1998 // Most callees never suspend.
#pragma warning disable CA2012 // Some value tasks are read twice, to see what the local holds.

// Calls awaited with ConfigureAwait(bool). A filter in the caller tells how the callee ran: it sees
// the callee's AsyncLocal value, before the callee's `finally`, only if there was no task.
interface IWork
{
    Task<int> Work(int x);
    ValueTask<int> ValueWork(int x);
    static abstract ValueTask<int> StaticWork(int x);
}

struct Counter : IWork
{
    int _count;
    public async Task<int> Work(int x) => x + ++_count;
    public async ValueTask<int> ValueWork(int x) => x * 10;
    public static async ValueTask<int> StaticWork(int x) => x * 100;
}

class Animal
{
    public virtual async ValueTask<string> Name() => "animal";
}

class Cat : Animal
{
    public override async ValueTask<string> Name() => "cat, not " + await base.Name().ConfigureAwait(false);
}

class Stone : Animal
{
    public override ValueTask<string> Name() => new ValueTask<string>("stone");
}

class Machine : Animal
{
    [RuntimeAsyncMethodGeneration(false)]
    public override async ValueTask<string> Name() { await Task.CompletedTask; return "machine"; }
}

static class Program
{
    static readonly AsyncLocal<string> Local = new AsyncLocal<string>();

    static void Log(string text) => Console.WriteLine("  " + text);

    static bool Filter(string where)
    {
        Log("filter " + where + " sees " + Local.Value);
        return true;
    }

    static async Task Fails()
    {
        Local.Value = "callee";
        try { throw new InvalidOperationException("Fails"); }
        finally { Log("finally"); }
    }

    static async Task<int> FailsOf() { await Fails().ConfigureAwait(false); return 0; }

    static async ValueTask ValueFails()
    {
        Local.Value = "callee";
        try { throw new InvalidOperationException("ValueFails"); }
        finally { Log("finally"); }
    }

    static async ValueTask<int> ValueFailsOf() { await ValueFails().ConfigureAwait(true); return 0; }

    static async Task<int> Two() => 2;
    static async ValueTask Nothing() { }
    static async ValueTask<int> ValueTwo() => 2;
    static async ValueTask<T> Echo<T>(T value) => value;

    // The order of filters and `finally` blocks for each shape.

    static async Task<int> TaskShape()
    {
        try { await Fails().ConfigureAwait(false); }
        catch (Exception e) when (Filter("Task")) { Log(e.Message + " " + Local.Value); }
        try { return await FailsOf().ConfigureAwait(true); }
        catch (Exception e) when (Filter("Task<int>")) { Log(e.Message + " " + Local.Value); }
        return 1;
    }

    static async Task<int> ValueTaskShape()
    {
        try { await ValueFails().ConfigureAwait(false); }
        catch (Exception e) when (Filter("ValueTask")) { Log(e.Message + " " + Local.Value); }
        try { return await ValueFailsOf().ConfigureAwait(false); }
        catch (Exception e) when (Filter("ValueTask<int>")) { Log(e.Message + " " + Local.Value); }
        return 1;
    }

    // The options None and ContinueOnCapturedContext are the two Booleans. Any other has a task.
    static async Task<int> OptionsShape()
    {
        try { await Fails().ConfigureAwait(ConfigureAwaitOptions.None); }
        catch (Exception e) when (Filter("None")) { Log(e.Message + " " + Local.Value); }
        try { return await FailsOf().ConfigureAwait(ConfigureAwaitOptions.ContinueOnCapturedContext); }
        catch (Exception e) when (Filter("ContinueOnCapturedContext")) { Log(e.Message + " " + Local.Value); }
        try { await Fails().ConfigureAwait(ConfigureAwaitOptions.ForceYielding); }
        catch (Exception e) when (Filter("ForceYielding")) { Log(e.Message + " " + Local.Value); }
        await Fails().ConfigureAwait(ConfigureAwaitOptions.SuppressThrowing);
        return await Two().ConfigureAwait(ConfigureAwaitOptions.None)
            + await Two().ConfigureAwait(ConfigureAwaitOptions.ContinueOnCapturedContext);
    }

    // The call and the await are not in one basic block, so there is a task.
    static async Task<int> Conditional(bool fails)
    {
        int sum = 0;
        try { sum += await (fails ? FailsOf() : Two()); }
        catch (Exception) when (Filter("plain")) { sum += 10; }
        try { sum += await (fails ? FailsOf() : Two()).ConfigureAwait(false); }
        catch (Exception) when (Filter("configured")) { sum += 10; }
        try { sum += await (fails ? ValueFailsOf() : ValueTwo()).ConfigureAwait(false); }
        catch (Exception) when (Filter("configured value")) { sum += 10; }
        return sum;
    }

    // The callee fails outside the protected region and its exception arrives inside.
    static async Task<int> AwaitedInRegion()
    {
        ValueTask<int> task = ValueFailsOf();
        try { return await task.ConfigureAwait(false); }
        catch (Exception) when (Filter("region")) { return 1; }
    }

    static async Task<int> NotConstant(bool captured)
    {
        try { return await FailsOf().ConfigureAwait(captured); }
        catch (Exception) when (Filter("not constant")) { return 1; }
    }

    // A delegate's target has a task of its own, and the local gets it.
    static async Task<int> ThroughDelegate(Func<ValueTask<int>> fails, Func<ValueTask<int>> two)
    {
        try { await fails().ConfigureAwait(false); }
        catch (Exception) when (Filter("delegate")) { Log("caught"); }
        ValueTask<int> task = two();
        await task.ConfigureAwait(false);
        return task.Result;
    }

    // The local of the value-task shape. A direct call does not write it.

    static async Task<int> LeavesLocal()
    {
        ValueTask<int> task = ValueTwo();
        int awaited = await task.ConfigureAwait(false);
        return awaited * 10 + task.Result;
    }

    static async Task<int> LeavesLocalTrue()
    {
        ValueTask<int> task = ValueTwo();
        await task.ConfigureAwait(true);
        return task.Result;
    }

    static async Task<int> KeepsEarlierValue()
    {
        int digits = 0;
        ValueTask<int> task = default;
        for (int i = 0; i < 3; i++)
        {
            if (i % 2 == 0)
            {
                task = new ValueTask<int>(5 + i);
                await task.ConfigureAwait(false);
            }
            else
            {
                task = ValueTwo();
                await task.ConfigureAwait(false);
            }
            digits = digits * 10 + task.Result;
        }
        return digits;
    }

    static async Task<int> WritesLocalInRegion()
    {
        ValueTask<int> task = ValueTwo();
        try { await task.ConfigureAwait(false); }
        catch (Exception) { return -1; }
        return task.Result;
    }

    static async Task<int> LeavesReferenceLocal()
    {
        ValueTask<string> task = Echo("text");
        string awaited = await task.ConfigureAwait(false);
        return awaited.Length * 10 + (task.Result == null ? 0 : 1);
    }

    // Dispatch.

    static async Task<string> Dispatches<T>(T work, IWork boxed) where T : IWork
    {
        int a = await work.Work(1).ConfigureAwait(false);
        int b = await work.Work(1).ConfigureAwait(false);
        int c = await work.ValueWork(2).ConfigureAwait(false);
        int d = await T.StaticWork(3).ConfigureAwait(false);
        int e = await boxed.ValueWork(4).ConfigureAwait(false);
        await boxed.Work(1).ConfigureAwait(false);
        int f = await boxed.Work(1).ConfigureAwait(true);
        Func<int, ValueTask<int>> target = boxed.ValueWork;
        int g = await target(5).ConfigureAwait(false);
        Func<int, ValueTask<int>> lambda = async x => x + await Two().ConfigureAwait(false);
        int h = await lambda(6).ConfigureAwait(false);
        return string.Join(",", a, b, c, d, e, f, g, h);
    }

    static async Task<string> Overrides()
    {
        string names = "";
        foreach (Animal animal in new[] { new Animal(), new Cat(), new Stone(), new Machine() })
            names += await animal.Name().ConfigureAwait(false) + ";";
        await Nothing().ConfigureAwait(false);
        return names;
    }

    static async Task<int> NullReceiver()
    {
        Animal none = null;
        try { return (await none.Name().ConfigureAwait(false)).Length; }
        catch (NullReferenceException) { return 1; }
    }

    static async Task<int> Handlers()
    {
        int sum = 0;
        try { sum += await FailsOf().ConfigureAwait(false); }
        catch (InvalidOperationException) { sum += await ValueTwo().ConfigureAwait(false); }
        finally { sum += await Two().ConfigureAwait(false) * 10; }
        return sum;
    }

    static bool Check<T>(string name, Func<Task<T>> run, T expected)
    {
        Console.WriteLine(name);
        Local.Value = "caller";
        T result = run().Result;
        Log(result + " " + Local.Value);
        return Equals(result, expected);
    }

    static int Main()
    {
        bool ok = Check("task", TaskShape, 1);
        ok &= Check("value task", ValueTaskShape, 1);
        ok &= Check("options", OptionsShape, 4);
        ok &= Check("conditional, first arm", () => Conditional(true), 30);
        ok &= Check("conditional, second arm", () => Conditional(false), 6);
        ok &= Check("awaited in a region", AwaitedInRegion, 1);
        ok &= Check("not constant", () => NotConstant(false), 1);
        ok &= Check("delegate", () => ThroughDelegate(ValueFailsOf, ValueTwo), 2);
        ok &= Check("leaves the local", LeavesLocal, 20);
        ok &= Check("leaves the local, captured", LeavesLocalTrue, 0);
        ok &= Check("keeps an earlier value", KeepsEarlierValue, 557);
        ok &= Check("writes the local", WritesLocalInRegion, 2);
        ok &= Check("leaves a reference", LeavesReferenceLocal, 40);
        ok &= Check("dispatch", () => Dispatches(new Counter(), new Counter()), "2,2,20,300,40,2,50,8");
        ok &= Check("overrides", Overrides, "animal;cat, not animal;stone;machine;");
        ok &= Check("null receiver", NullReceiver, 1);
        ok &= Check("handlers", Handlers, 22);
        return ok ? 42 : 1;
    }
}
