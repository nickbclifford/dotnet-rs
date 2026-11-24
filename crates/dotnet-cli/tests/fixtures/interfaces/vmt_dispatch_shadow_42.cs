using System;

interface IGetter<out T> { T Get(); }
sealed class Getter : IGetter<string> { public string Get() => "ok"; }
interface IProjector { T Project<T>(T value); }
sealed class Projector : IProjector { public T Project<T>(T value) => value; }
interface IValue { int GetValue(); }
struct Value : IValue { public int GetValue() => 7; }
sealed class ReferenceValue : IValue { public int GetValue() => 0; }
interface IDefault { int GetValue() => 5; }
sealed class DefaultValue : IDefault { }
class Base { public virtual int Add(int x) => x; }
sealed class Derived : Base { public override int Add(int x) => x + 1; }

public class Program {
    static int Constrained<T>(T value) where T : struct, IValue => value.GetValue();
    static int ConstrainedReference<T>(T value) where T : class, IValue => value.GetValue();
    public static int Main() {
        IGetter<object> getter = new Getter();
        IProjector projector = new Projector();
        IDefault defaultValue = new DefaultValue();
        Base instance = new Derived();
        Func<int, int> closed = instance.Add;
        Func<int, int> multicast = closed + closed;
        int total = 0;
        for (int i = 0; i < 3; i++) {
            if ((string)getter.Get() != "ok") return 1;
            total += projector.Project<int>(1);
            if (projector.Project<string>("ok") != "ok") return 1;
            total += Constrained(new Value());
            total += ConstrainedReference(new ReferenceValue());
            total += defaultValue.GetValue();
            total += multicast(0);
        }
        return total == 42 ? 42 : 2;
    }
}
