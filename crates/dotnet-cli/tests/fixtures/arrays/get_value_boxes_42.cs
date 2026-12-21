using System;
enum E { A, B }
struct S { public int X; public string N; }
class P { static int Main(){
 Array a = new int[]{42, 7}; object o = a.GetValue(0); Console.WriteLine(o.GetType() + " " + o);
 Console.WriteLine(((Array)new E[]{E.A,E.B}).GetValue(1).GetType());
 Console.WriteLine(((Array)new E[]{E.A,E.B}).GetValue(1));
 Array s = new S[]{new S{X=3,N="n"}}; var sv = (S)s.GetValue(0); Console.WriteLine(sv.X + sv.N);
 Array n = new int?[]{null, 5}; Console.WriteLine(n.GetValue(0) == null); Console.WriteLine(n.GetValue(1).GetType());
 Array str = new string[]{"x", null}; Console.WriteLine(str.GetValue(0)); Console.WriteLine(str.GetValue(1) == null);
 Array d = new double[]{1.5}; Console.WriteLine(d.GetValue(0L)); Array c = new char[]{'c'}; Console.WriteLine(c.GetValue(new[]{0}));
 Console.WriteLine(Array.IndexOf(new[]{E.A,E.B}, E.B)); Console.WriteLine(Array.IndexOf((Array)new[]{1,2,3}, 3));
 foreach (object x in (System.Collections.IEnumerable)new bool[]{true}) Console.WriteLine(x.GetType());
 a.SetValue(9, 1); Console.WriteLine(a.GetValue(1));
 return 42; } }
