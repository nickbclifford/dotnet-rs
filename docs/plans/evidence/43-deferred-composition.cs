// Calls that need a task combined with multicast delegates, reflection, direct chains, running
// handlers and filters, AsyncLocal handlers, collections and threads. Built like
// 43-deferred-outcomes.cs. With TA set it runs only an awaiter whose OnCompleted throws.
using System.Diagnostics; using System.Runtime.CompilerServices; using System.Reflection;
struct Pend : ICriticalNotifyCompletion { public static Queue<Action> Q=new(); public Pend GetAwaiter()=>this; public bool IsCompleted=>false; public void GetResult(){} public void OnCompleted(Action a)=>Q.Enqueue(a); public void UnsafeOnCompleted(Action a)=>Q.Enqueue(a); }
struct ThrowingAwaiter : ICriticalNotifyCompletion { public ThrowingAwaiter GetAwaiter()=>this; public bool IsCompleted=>false; public void GetResult(){} public void OnCompleted(Action a)=>throw new Exception("oncompleted"); public void UnsafeOnCompleted(Action a)=>throw new Exception("oncompleted"); }
struct S { public int X; public async Task<int> Inc(){ X++; return X; } public async Task<int> IncS(){ X++; await new Pend(); X++; return X; } }
interface IA { Task<int> G(); static abstract Task<int> SA(); }
class Im : IA { public async Task<int> G()=>5; public static async Task<int> SA()=>6; }
class G<T> { public async Task<T> R(T t){ await new Pend(); return t; } public async ValueTask<T> VR(T t){ return t; } }
static class P {
  static bool Hook; static AsyncLocal<int> L = new(c => { Console.WriteLine($"  notify {c.PreviousValue}->{c.CurrentValue}"); if (Hook) { Hook=false; var t=Plain(); Console.WriteLine($"  hook {t.Status}"); try { throw new Exception("h"); } catch { Console.WriteLine("  hook caught"); } } });
  static void H(string s)=>Console.WriteLine("== "+s);
  static void Pump(){ while(Pend.Q.TryDequeue(out var a)) a(); }
  static async Task<int> Plain(){ throw new InvalidOperationException("plain"); }
  static async Task<int> Thr(){ L.Value=6; throw new InvalidOperationException("x"); }
  static async Task<int> Sus(){ L.Value=7; await new Pend(); return 200; }
  static async Task<int> SusThr(){ L.Value=8; int r=await Sus(); throw new Exception("late"+r); }
  static async Task<int> Mid(){ return await SusThr(); }
  static async Task<int> R(int d){ if(d==0) return 0; var t=R(d-1); int k=1; if (d%7==0) k=1; return await t + k; }
  static async Task<int> RS(int d){ if(d==0){ await new Pend(); return 0; } var t=RS(d-1); int k=1; if (d%7==0) k=1; return await t + k; }
  static async Task<int> FinThrow(){ try { throw new Exception("first"); } finally { throw new Exception("second"); } }
  static async Task<int> InnerFilterThrows(){ try { throw new Exception("a"); } catch when (Bad()) { return 1; } }
  static bool Bad(){ var t=Plain(); Console.WriteLine("  bad "+t.Status); throw new Exception("filter"); }
  static async Task<int> TryFin(List<string> l){ try { await new Pend(); l.Add("a"); throw new Exception("tf"); } finally { l.Add("f"); } }
  static async Task<int> TA(){ await new ThrowingAwaiter(); return 1; }
  static void St(string n, Task t){ Console.WriteLine($"  {n} {t.Status} {(t.IsCompletedSuccessfully && t is Task<int> i ? i.Result.ToString():"")} {t.Exception?.InnerException?.Message} L={L.Value}"); if (t.Exception!=null) Console.Write(new StackTrace(t.Exception.InnerException,false).ToString().Split("\n").Where(x=>!x.Contains("DispatchContinuations")).Aggregate("",(a,b)=>a+(b.Trim().Length>0?b+"\n":""))); }
  static async Task<int> Gen<TI>() where TI: IA, new() { var a=TI.SA(); var b=new TI().G(); return await a+await b; }
  static void Main(){
    if (Environment.GetEnvironmentVariable("TA")!=null){ AppDomain.CurrentDomain.UnhandledException += (_,e)=>Console.WriteLine("unhandled "+((Exception)e.ExceptionObject).Message); var t=TA(); Console.WriteLine("returned "+t.Status); Thread.Sleep(300); Console.WriteLine("end"); return; }
    L.Value=1;
    H("multicast"); Func<Task<int>> f=Thr; f+=Sus; f+=Thr; St("mc",f()); Pump(); f=Thr; f+=Sus; var mt=f(); St("mc2",mt); Pump(); St("mc2",mt);
    H("reflect"); var m=typeof(P).GetMethod("SusThr",BindingFlags.NonPublic|BindingFlags.Static); var rt=(Task)m.Invoke(null,null); St("r",rt); Pump(); St("r",rt); foreach (var n in new[]{"Plain","FinThrow","InnerFilterThrows"}) St(n,(Task)typeof(P).GetMethod(n,BindingFlags.NonPublic|BindingFlags.Static).Invoke(null,null));
    H("chain"); var c=Mid(); St("c",c); Pump(); St("c",c);
    H("recursion"); St("rec",R(400)); var rs=RS(300); Pump(); St("recs",rs);
    H("nested"); St("fin",FinThrow()); St("ift",InnerFilterThrows());
    H("hook"); Hook=true; St("hook",Thr()); Hook=true; var hs=Sus(); Pump(); St("hs",hs);
    H("handlers"); try { try { throw new Exception("o"); } finally { St("in finally",Thr()); var s=Sus(); Pump(); St("in finally s",s); } } catch (Exception e) { St("in catch",Plain()); Console.WriteLine("  "+e.Message); }
    H("tryfin"); var l=new List<string>(); var tf=TryFin(l); Pump(); St("tf",tf); Console.WriteLine("  "+string.Join(",",l));
    H("structs"); var v=new S(); St("inc",v.Inc()); Console.WriteLine("  X="+v.X); var vs=v.IncS(); Pump(); St("incs",vs); Console.WriteLine("  X="+v.X);
    H("generic"); St("gen",Gen<Im>()); var g=new G<string>().R("s"); Pump(); Console.WriteLine("  "+g.Result+new G<(int,string)>().VR((1,"t")).Result);
    H("gc"); var big=new G<byte[]>().R(new byte[1000]); for(int i=0;i<5;i++){ GC.Collect(); var q=new G<string>().R("x"+i); } GC.Collect(); Pump(); Console.WriteLine("  "+big.Result.Length);
    H("aggregate"); var all=Task.WhenAll(Thr(),Plain(),Sus()); Pump(); Console.WriteLine($"  {all.Status} {all.Exception.InnerExceptions.Count} L={L.Value}");
    H("thread"); var th=new Thread(()=>{ L.Value=40; St("t",Thr()); var s=Sus(); Pump(); St("t",s); }); th.Start(); th.Join();
    H("target"); Console.WriteLine("  "+Plain().Exception.InnerException.TargetSite.Name);
    H("unobserved"); TaskScheduler.UnobservedTaskException += (_,e)=>{ Console.WriteLine("  unobserved "+e.Exception.InnerException.Message); e.SetObserved(); }; Leak(); GC.Collect(); GC.WaitForPendingFinalizers(); GC.Collect(); GC.WaitForPendingFinalizers(); Console.WriteLine("  done");
  }
  [MethodImpl(MethodImplOptions.NoInlining)] static void Leak(){ Plain(); }
}
