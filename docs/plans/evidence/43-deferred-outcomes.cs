// How a call of a runtime-async method that needs a task ends, as the caller sees it: contexts,
// AsyncLocal notifications, filter and finally order, task status, type and identity, stack traces.
// Built for net11.0 in Release with runtime-async=on. See 43-deferred-activation.md.
using System.Diagnostics; using System.Runtime.CompilerServices; using System.Runtime.ExceptionServices;
class SC(string n) : SynchronizationContext { public override string ToString()=>n; public override void Post(SendOrPostCallback d, object s){ Console.WriteLine($"  post to {n}"); d(s);} }
struct Pend : ICriticalNotifyCompletion { public static Action A; public Pend GetAwaiter()=>this; public bool IsCompleted=>false; public void GetResult(){} public void OnCompleted(Action a)=>A=a; public void UnsafeOnCompleted(Action a)=>A=a; }
struct ThrowingAwaiter : ICriticalNotifyCompletion { public ThrowingAwaiter GetAwaiter()=>this; public bool IsCompleted=>false; public void GetResult(){} public void OnCompleted(Action a)=>throw new Exception("oncompleted"); public void UnsafeOnCompleted(Action a)=>throw new Exception("oncompleted"); }
struct InlineAwaiter : ICriticalNotifyCompletion { public InlineAwaiter GetAwaiter()=>this; public bool IsCompleted=>false; public void GetResult(){} public void OnCompleted(Action a)=>a(); public void UnsafeOnCompleted(Action a)=>a(); }
class BadCctor { static BadCctor(){ throw new Exception("cctor"); } public static async Task<int> M(){ return 1; } }
static class P {
  static AsyncLocal<int> L = new(c => Console.WriteLine($"  notify {c.PreviousValue}->{c.CurrentValue} changed={c.ThreadContextChanged}"));
  static void H(string s)=>Console.WriteLine("== "+s);
  static string Sc()=> SynchronizationContext.Current?.ToString() ?? "null";
  static bool F(string s){ Console.WriteLine($"  filter {s} L={L.Value} sc={Sc()}"); return true; }
  static async Task<int> Ret(){ L.Value=5; SynchronizationContext.SetSynchronizationContext(new SC("callee")); return 100; }
  static async Task<int> Thr(){ L.Value=6; SynchronizationContext.SetSynchronizationContext(new SC("callee")); try { throw new InvalidOperationException("x"); } finally { Console.WriteLine($"  finally L={L.Value} sc={Sc()}"); } }
  static async Task<int> DeepThr(){ L.Value=8; try { return await Thr(); } finally { Console.WriteLine($"  outer finally L={L.Value} sc={Sc()}"); } }
  static async Task<int> CatchIn(){ try { return await Thr(); } catch (Exception) when (F("inner")) { Console.WriteLine($"  caught L={L.Value}"); return 3; } }
  static async Task<int> Sus(){ L.Value=7; SynchronizationContext.SetSynchronizationContext(new SC("callee")); await new Pend(); Console.WriteLine($"  resumed L={L.Value} sc={Sc()}"); return 200; }
  static async Task<int> SusDeep(){ L.Value=9; int r= await Sus(); Console.WriteLine($"  deep L={L.Value} sc={Sc()}"); return r+1; }
  static async Task V(){ } static async ValueTask VV(){ } static async Task VT(){ throw new Exception("v"); } static async Task VC(){ throw new OperationCanceledException("oce"); }
  static async Task<T> Id<T>(T t){ return t; } static async ValueTask<T> VId<T>(T t){ return t; }
  static async Task<int> C(CancellationToken t){ t.ThrowIfCancellationRequested(); throw new TaskCanceledException("tce"); }
  static async ValueTask<int> VTh(){ throw new Exception("vt"); } static async ValueTask VTh0(){ throw new OperationCanceledException(); }
  static async Task<int> Tr(){ Console.WriteLine(new StackTrace().ToString().Replace("\r","")); return 1; }
  static async Task<int> Supp(){ ExecutionContext.SuppressFlow(); return 1; }
  static async Task<int> TA(){ await new ThrowingAwaiter(); return 1; }
  static async Task<int> IA(){ L.Value=11; await new InlineAwaiter(); Console.WriteLine($"  inline L={L.Value}"); return 12; }
  static void Show(string n, Task t){ Console.WriteLine($"  {n}: {t.Status} type={(t.GetType().Name)} gen={(t.GetType().IsGenericType? t.GetType().GetGenericArguments()[0].Name:"-")} state={t.AsyncState==null} opts={t.CreationOptions} ex={t.Exception?.InnerException?.GetType().Name} ctx L={L.Value} sc={Sc()}"); }
  static void Call(string n, Func<Task> f){ H(n); Task t=null; try { t=f(); } catch (Exception e) when (F("caller "+e.GetType().Name)) { Console.WriteLine("  threw "+e.GetType().Name); return; } finally { Console.WriteLine("  caller finally"); } Show(n,t); }
  static bool InFilter(){ var t=Thr(); Console.WriteLine("  in filter "+t.Status); return t.IsFaulted; }
  static bool InFilterS(){ var t=Sus(); Console.WriteLine("  in filter "+t.Status); var a=Pend.A; Pend.A=null; a(); Console.WriteLine("  in filter "+t.Status); return true; }
  static void Main(){
    SynchronizationContext.SetSynchronizationContext(new SC("main")); L.Value=1;
    Call("ret", ()=>Ret()); Call("thr", ()=>Thr()); Call("deepthr", ()=>DeepThr()); Call("catchin", ()=>CatchIn());
    Call("sus", ()=>Sus()); { var a=Pend.A; Pend.A=null; a(); Console.WriteLine($"  after L={L.Value} sc={Sc()}"); }
    Call("susdeep", ()=>SusDeep()); { var a=Pend.A; Pend.A=null; a(); Console.WriteLine($"  after L={L.Value} sc={Sc()}"); }
    Call("void", ()=>V()); Call("voidthrow", ()=>VT()); Call("voidcancel", ()=>VC());
    var cts=new CancellationTokenSource(); cts.Cancel(); Call("cancel", ()=>C(cts.Token)); Call("cancel none", ()=>C(default));
    try { C(cts.Token).GetAwaiter().GetResult(); } catch (OperationCanceledException e) { Console.WriteLine($"  tok same={e.CancellationToken==cts.Token}"); }
    try { VC().Wait(); } catch (AggregateException e) { Console.WriteLine($"  {e.InnerException.GetType().Name} {e.InnerException.Message}"); }
    try { VC().GetAwaiter().GetResult(); } catch (Exception e) { Console.WriteLine($"  {e.GetType().Name} {e.Message}"); }
    H("vt"); Show("vth", VTh().AsTask()); Show("vth0", VTh0().AsTask()); Show("vv", VV().AsTask()); Console.WriteLine($"  vv default={VV().Equals(default)} vv cs={ReferenceEquals(VV().AsTask(),Task.CompletedTask)}");
    H("identity"); Console.WriteLine($"  completed={ReferenceEquals(V(),Task.CompletedTask)} self={ReferenceEquals(V(),V())}");
    foreach (var i in new[]{-2,-1,0,8,9}) Console.WriteLine($"  int {i} {ReferenceEquals(Id(i),Id(i))} fromresult={ReferenceEquals(Id(i),Task.FromResult(i))}");
    Console.WriteLine($"  bool {ReferenceEquals(Id(true),Id(true))} {ReferenceEquals(Id(false),Task.FromResult(false))} null {ReferenceEquals(Id<string>(null),Task.FromResult<string>(null))} str {ReferenceEquals(Id("a"),Id("a"))} long0 {ReferenceEquals(Id(0L),Task.FromResult(0L))} dec0 {ReferenceEquals(Id(0m),Id(0m))} nullable {ReferenceEquals(Id<int?>(null),Id<int?>(null))} guid {ReferenceEquals(Id(Guid.Empty),Id(Guid.Empty))}");
    H("cctor"); for(int i=0;i<2;i++) Call("cctor", ()=>BadCctor.M());
    H("trace"); var th=DeepThr(); Console.WriteLine(new StackTrace(th.Exception.InnerException,false).ToString()+new StackTrace(th.Exception.InnerException,false).FrameCount);
    try { th.GetAwaiter().GetResult(); } catch (Exception e) { Console.WriteLine(new StackTrace(e,false)); }
    try { th.GetAwaiter().GetResult(); } catch (Exception e) { Console.WriteLine(new StackTrace(e,false)); }
    H("running trace"); Tr(); Tr().GetAwaiter().GetResult();
    H("in filter"); try { throw new Exception("o"); } catch when (InFilter()) { Console.WriteLine($"  L={L.Value} sc={Sc()}"); }
    try { throw new Exception("o"); } catch when (InFilterS()) { Console.WriteLine($"  L={L.Value} sc={Sc()}"); }
    H("in finally"); try { } finally { Show("f", Thr()); }
    H("suppress"); Supp(); Console.WriteLine($"  suppressed={ExecutionContext.IsFlowSuppressed()} L={L.Value}");
    H("reflection"); var r=(Task<int>)typeof(P).GetMethod("Thr", System.Reflection.BindingFlags.NonPublic|System.Reflection.BindingFlags.Static).Invoke(null,null); Show("refl", r);
    H("inline"); Call("inline", ()=>IA());
    H("null this"); P2 n=null; Call("null", ()=>n.I());
    H("same exception"); var ex=new Exception("shared"); var t1=Sh(ex); var t2=Sh(ex); Console.WriteLine($"  {new StackTrace(t1.Exception.InnerException,false).ToString().Split('\n').Length}");
    H("edi"); try { Edi().GetAwaiter().GetResult(); } catch (Exception e) { Console.WriteLine(new StackTrace(e,false)); }
  }
  static async Task<int> Sh(Exception e){ throw e; }
  static async Task<int> Edi(){ ExceptionDispatchInfo d=null; try { await Thr(); } catch (Exception e) { d=ExceptionDispatchInfo.Capture(e); } d.Throw(); return 0; }
}
class P2 { public async Task<int> I(){ return 1; } }
