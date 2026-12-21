using System;
class P { static void T(string n, Func<object> f){ try { Console.WriteLine(n + "=" + f()); } catch (Exception e) { Console.WriteLine(n + " threw " + e.GetType().Name); } }
 static int Main(){
  var t = typeof(double[]); var m = typeof(int[,]); var j = typeof(int[][]);
  T("rank", () => t.GetArrayRank()); T("rank2", () => m.GetArrayRank()); T("rankj", () => j.GetArrayRank());
  T("sz", () => t.IsSZArray); T("sz2", () => m.IsSZArray); T("var", () => m.IsVariableBoundArray);
  T("elem", () => t.GetElementType()); T("isarr", () => t.IsArray); T("has", () => t.HasElementType);
  T("name", () => m.Name); T("full", () => j.FullName); T("base", () => t.BaseType == typeof(Array));
  T("ifaces", () => t.GetInterfaces().Length > 0);
  T("gen", () => t.IsGenericType); T("mk", () => typeof(double).MakeArrayType(2)); T("asm", () => t.Assembly == typeof(double).Assembly);
  T("norank", () => typeof(int).GetArrayRank());
  return 42; } }
