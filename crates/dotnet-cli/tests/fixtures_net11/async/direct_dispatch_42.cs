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

#pragma warning disable CS1998 // The callees never suspend.

// Every kind of call that can be followed at once by an await, to methods that never await.
interface IShape
{
    Task<int> Area(int scale);
    async Task<string> Describe(string prefix) => prefix + " " + GetType().Name;
}

interface IParser<TSelf> where TSelf : IParser<TSelf>
{
    static abstract Task<TSelf> Parse(string text);
}

struct Square : IShape, IParser<Square>
{
    public int Side;
    public async Task<int> Area(int scale) => Side * Side * scale;
    public async ValueTask<int> Perimeter() => 4 * Side;
    public static async Task<Square> Parse(string text) => new Square { Side = int.Parse(text) };
}

class Animal
{
    public virtual async Task<string> Name(int n) => "animal" + n;
    public virtual async Task Touch(int[] log) => log[0] += 1;
    public virtual async ValueTask<object> Self() => this;
    public virtual Task Covariant(int[] log) { log[0] += 10; return Task.CompletedTask; }
}

sealed class Dog : Animal
{
    public override async Task<string> Name(int n) => "dog" + n;
    public override async Task<int> Covariant(int[] log) => log[0] += 100;
}

sealed class StateMachineCat : Animal
{
    [RuntimeAsyncMethodGeneration(false)]
    public override async Task<string> Name(int n) => "cat" + n;
}

sealed class PlainFish : Animal
{
    public override Task<string> Name(int n) => Task.FromResult("fish" + n);
    public override Task Touch(int[] log) { log[0] += 1000; return Task.CompletedTask; }
}

sealed class Box<T>
{
    readonly T _value;
    public Box(T value) => _value = value;
    public async Task<T> Get() => _value;
    public async ValueTask<(T, U)> Pair<U>(U other) => (_value, other);
}

struct Wide { public long A, B, C; public string Text; }

static class Program
{
    static int _failures;

    static void Check<T>(string what, T actual, T expected)
    {
        Console.WriteLine(what + " = " + actual);
        if (!Equals(actual, expected)) { _failures++; Console.WriteLine("  expected " + expected); }
    }

    static async Task Void(int[] log) => log[0]++;
    static async ValueTask ValueVoid(int[] log) => log[0]++;
    static async Task<int> Int(int x) => x + 1;
    static async ValueTask<string> Text(string s) => s + "!";
    static async Task<T> Echo<T>(T value) => value;
    static async Task<Wide> MakeWide(int x) => new Wide { A = x, B = x + 1, C = x + 2, Text = "w" + x };
    static async Task<int> ManyArguments(int a, long b, double c, string d, Wide e, object f) =>
        a + (int)b + (int)c + d.Length + (int)e.C + (f == null ? 1 : 0);

    static async Task<int> AreaOf<T>(T shape) where T : IShape => await shape.Area(3);
    static async Task<T> ParseAs<T>(string text) where T : IParser<T> => await T.Parse(text);

    static async Task Statics()
    {
        var log = new int[1];
        await Void(log);
        await ValueVoid(log);
        Check("void callees", log[0], 2);
        Check("int", await Int(4), 5);
        Check("operands below the call", 100 + await Int(1) * (await Int(2) + await Int(3)), 114);
        Check("string", await Text("hey"), "hey!");
        Check("echo byte", await Echo((byte)200), (byte)200);
        Check("echo sbyte", await Echo((sbyte)-3), (sbyte)-3);
        Check("echo float", await Echo(1.5f), 1.5f);
        Check("echo long", await Echo(1L << 40), 1L << 40);
        Check("echo null", await Echo<string>(null), null);
        Check("echo nullable", await Echo<int?>(7), 7);
        Check("echo enum", await Echo(DayOfWeek.Friday), DayOfWeek.Friday);
        Wide wide = await MakeWide(5);
        Check("wide", wide.A + wide.B + wide.C + wide.Text, "18w5");
        Check("many arguments", await ManyArguments(1, 2, 3.5, "four", wide, null), 18);
        await Int(9); // The result is discarded.
        var kept = Int(20);
        Check("stored task", await kept + await kept, 42);
        int calls = log[0];
        Check("one arm", await (calls > 1 ? Int(1) : Int(2)), 2);
        Check("other arm", await (calls > 5 ? Int(1) : Int(2)), 3);
    }

    static async Task Instances()
    {
        var log = new int[1];
        foreach (Animal animal in new[] { new Animal(), new Dog(), new StateMachineCat(), new PlainFish() })
        {
            Console.WriteLine(await animal.Name(1));
            await animal.Touch(log);
            await animal.Covariant(log);
            Check("self", ReferenceEquals(await animal.Self(), animal), true);
        }
        Check("touched", log[0], 1133);

        var square = new Square { Side = 3 };
        Check("struct", await square.Area(2), 18);
        Check("struct value task", await square.Perimeter(), 12);
        IShape boxed = square;
        Check("boxed", await boxed.Area(1), 9);
        Check("default interface method", await boxed.Describe("a"), "a Square");
        Check("constrained", await AreaOf(square), 27);
        Check("constrained to interface", await AreaOf(boxed), 27);
        Check("static abstract", (await ParseAs<Square>("6")).Side, 6);

        Check("generic class", await new Box<string>("s").Get(), "s");
        Check("generic both", await new Box<int>(1).Pair("two"), (1, "two"));

        Animal none = null;
        try { await none.Name(1); Check("null receiver", "no exception", ""); }
        catch (NullReferenceException) { Console.WriteLine("null receiver throws"); }
    }

    static async Task Delegates()
    {
        Func<int, Task<int>> open = Int;
        Check("static target", await open(1), 2);
        Animal dog = new Dog();
        Func<int, Task<string>> closed = dog.Name;
        Check("virtual target", await closed(2), "dog2");
        Func<Task<string>> bound = "bound".Shout;
        Check("closed over first argument", await bound(), "BOUND");
        int captured = 5;
        Func<int, ValueTask<int>> lambda = async x => x + captured;
        Check("lambda", await lambda(6), 11);
        var unbound = typeof(Animal).GetMethod("Name").CreateDelegate<Func<Animal, int, Task<string>>>();
        Check("open instance target", await unbound(new Animal(), 3), "animal3");
        Func<int, Task<int>> both = null;
        var order = new System.Collections.Generic.List<string>();
        both += async x => { order.Add("first"); return x; };
        both += async x => { order.Add("second"); return -x; };
        Check("multicast", await both(4), -4);
        Check("multicast order", string.Join(",", order), "first,second");
    }

    static async Task<string> Shout(this string text) => text.ToUpperInvariant();

    static int Main()
    {
        Statics().GetAwaiter().GetResult();
        Instances().GetAwaiter().GetResult();
        Delegates().GetAwaiter().GetResult();
        return _failures == 0 ? 42 : 1;
    }
}
