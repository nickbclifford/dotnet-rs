using System; using System.Collections.Generic;
struct Plain { public int X; }
struct Padded { public byte B; public long L; }
struct WithRef { public string S; public int N; }
struct WithFloat { public double D; }
struct Nested { public Plain P; public WithRef R; }
struct Gen<T> { public T V; }
struct Empty { }
class P { static int Main(){
 object a = new Plain{X=1};
 Console.WriteLine(a.Equals(new Plain{X=1})); Console.WriteLine(new Plain{X=1}.Equals(new Plain{X=2}));
 Console.WriteLine(new Plain{X=7}.GetHashCode() == new Plain{X=7}.GetHashCode());
 Console.WriteLine(a.Equals(null)); Console.WriteLine(a.Equals(1)); Console.WriteLine(a.Equals(new Gen<int>{V=1}));
 Console.WriteLine(new Padded{B=1,L=2}.Equals(new Padded{B=1,L=2})); Console.WriteLine(new Padded{B=1,L=2}.Equals(new Padded{B=1,L=3}));
 Console.WriteLine(new WithRef{S="a"+1,N=2}.Equals(new WithRef{S="a1",N=2})); Console.WriteLine(new WithRef{S=null,N=2}.Equals(new WithRef{S="x",N=2}));
 Console.WriteLine(new WithRef{S="q",N=2}.GetHashCode() == new WithRef{S="q",N=2}.GetHashCode());
 Console.WriteLine(new WithFloat{D=0.0}.Equals(new WithFloat{D=-0.0})); Console.WriteLine(new WithFloat{D=double.NaN}.Equals(new WithFloat{D=double.NaN}));
 Console.WriteLine(new Nested{P=new Plain{X=3},R=new WithRef{S="z"}}.Equals(new Nested{P=new Plain{X=3},R=new WithRef{S="z"}}));
 Console.WriteLine(new Gen<int>{V=1}.Equals(new Gen<long>{V=1})); Console.WriteLine(new Gen<string>{V="k"}.Equals(new Gen<string>{V="k"}));
 Console.WriteLine(new Empty().Equals(new Empty())); Console.WriteLine(new Empty().GetHashCode() == new Empty().GetHashCode());
 var d = new Dictionary<Plain,int>{{new Plain{X=5},50}}; Console.WriteLine(d[new Plain{X=5}]);
 var s = new HashSet<WithRef>{new WithRef{S="a",N=1}}; Console.WriteLine(s.Contains(new WithRef{S="a",N=1}) + " " + s.Contains(new WithRef{S="a",N=2}));
 Console.WriteLine((1,"a").Equals((1,"a")) + " " + new KeyValuePair<int,string>(1,"a").Equals(new KeyValuePair<int,string>(1,"a")));
 return 42; } }
