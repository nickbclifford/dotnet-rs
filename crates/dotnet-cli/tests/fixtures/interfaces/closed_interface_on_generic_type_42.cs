using System;
using System.Collections.Generic;

// The interface arguments a generic type implements an interface with are not the type's own
// arguments, also when both lists have the same length.
interface ISource<T> { T Get(short token); }

class Explicit<T> : ISource<bool> {
    bool ISource<bool>.Get(short token) => token == 3;
}

class Implicit<T> : ISource<bool> {
    public bool Get(short token) => token == 4;
}

class Swapped<TKey, TValue> : IEnumerable<KeyValuePair<TValue, TKey>>, ISource<TValue> {
    public TValue Value;
    public TValue Get(short token) => Value;
    public IEnumerator<KeyValuePair<TValue, TKey>> GetEnumerator() {
        yield return new KeyValuePair<TValue, TKey>(Value, default);
    }
    System.Collections.IEnumerator System.Collections.IEnumerable.GetEnumerator() => GetEnumerator();
}

class Derived : Implicit<string> { }

public class Program {
    public static int Main() {
        ISource<bool> source = new Explicit<int>();
        if (!source.Get(3) || source.Get(4)) return 1;
        source = new Implicit<int>();
        if (!source.Get(4) || source.Get(3)) return 2;
        source = new Derived();
        if (!source.Get(4)) return 3;
        var swapped = new Swapped<string, int> { Value = 38 };
        ISource<int> number = swapped;
        int total = number.Get(0);
        foreach (KeyValuePair<int, string> pair in swapped) total += pair.Key == 38 ? 4 : 0;
        // Variance still selects the implemented instantiation.
        IEnumerable<object> objects = new List<string> { "a" };
        foreach (object o in objects) if ((string)o != "a") return 4;
        return total;
    }
}
