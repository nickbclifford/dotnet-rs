using System;
enum E { A = 1, B = 2, C = 4 }
class P { static int Main(){
  foreach (var v in Enum.GetValues<E>()) Console.Write(v + " "); Console.WriteLine();
  foreach (var v in Enum.GetValues(typeof(E))) Console.Write(v + " "); Console.WriteLine();
  int[] a = {1,2,3,4,5}; Array.Copy(a, 0, a, 1, 4); Console.WriteLine(string.Join(",", a));
  string[] s = {"a","b","c","d"}; Array.Copy(s, 0, s, 1, 3); Console.WriteLine(string.Join(",", s));
  Array.Copy(s, 1, s, 0, 3); Console.WriteLine(string.Join(",", s));
  int[] i = {1,2,3}; long[] l = new long[3]; Array.Copy(i, l, 3); Console.WriteLine(string.Join(",", l));
  object[] o = new object[3]; Array.Copy(i, o, 3); Console.WriteLine(string.Join(",", o));
  int[] back = new int[3]; Array.Copy(o, back, 3); Console.WriteLine(string.Join(",", back));
  E[] e = {E.A, E.C}; int[] ei = new int[2]; Array.Copy(e, ei, 2); Console.WriteLine(string.Join(",", ei));
  uint[] u = new uint[3]; Array.Copy(i, u, 3); Console.WriteLine(string.Join(",", u));
  double[] d = {1.5, 2.5}; double[] d2 = new double[2]; Array.Copy(d, d2, 2); Console.WriteLine(d2[1]);
  return 42; } }
