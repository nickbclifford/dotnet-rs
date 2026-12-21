using System; using System.Linq.Expressions;
class Q { public int F; }
class P { static int Main(){ int x = 5; Expression<Func<int>> e = () => x + 1; Console.WriteLine(e.Compile()()); Expression<Func<Q>> f = () => new Q { F = 3 }; Console.WriteLine(f.Compile()().F); return 42; } }
