using System; using System.Collections.Generic; using System.Linq;
enum E { A, B }
struct S : IEquatable<S> { public int X; public bool Equals(S o) => X == o.X; public override int GetHashCode() => X; }
struct Plain { public int X; }
class P { static int Main(){
 Console.WriteLine(EqualityComparer<string>.Default.GetType());
 Console.WriteLine(ReferenceEquals(EqualityComparer<string>.Default, EqualityComparer<string>.Default));
 Console.WriteLine(EqualityComparer<int>.Default.GetType());
 Console.WriteLine(EqualityComparer<E>.Default.GetType());
 Console.WriteLine(EqualityComparer<int?>.Default.GetType());
 Console.WriteLine(EqualityComparer<S>.Default.GetType());
 Console.WriteLine(EqualityComparer<Plain>.Default.GetType());
 Console.WriteLine(EqualityComparer<object>.Default.GetType());
 Console.WriteLine(Comparer<int>.Default.GetType());
 Console.WriteLine(Comparer<E>.Default.GetType());
 Console.WriteLine(Comparer<int?>.Default.GetType());
 Console.WriteLine(Comparer<object>.Default.GetType());
 Console.WriteLine(EqualityComparer<E>.Default.Equals(E.A, E.A) + " " + EqualityComparer<E>.Default.Equals(E.A, E.B) + " " + EqualityComparer<E>.Default.GetHashCode(E.B));
 Console.WriteLine(Comparer<E>.Default.Compare(E.A, E.B));
 Console.WriteLine(EqualityComparer<int?>.Default.Equals(1, null) + " " + EqualityComparer<int?>.Default.Equals(2, 2));
 Console.WriteLine(EqualityComparer<Plain>.Default.Equals(new Plain{X=1}, new Plain{X=1}));
 Console.WriteLine(EqualityComparer<S>.Default.Equals(new S{X=1}, new S{X=2}));
 Console.WriteLine(Comparer<string>.Default.Compare("a","b") < 0);
 var d = new Dictionary<E,int>{{E.B,2}}; Console.WriteLine(d[E.B]);
 var hs = new HashSet<string>{"x"}; Console.WriteLine(hs.GetAlternateLookup<ReadOnlySpan<char>>().Contains("x"));
 Console.WriteLine(new[]{3,1,2}.OrderBy(x=>x).First() + " " + new[]{E.B,E.A}.Distinct().Count() + " " + Array.IndexOf(new[]{E.A,E.B}, E.B) + " " + new List<S>{new S{X=4}}.Contains(new S{X=4}));
 return 42; } }
