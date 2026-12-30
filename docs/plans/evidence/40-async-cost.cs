using System;
using System.Runtime.CompilerServices;
using System.Threading.Tasks;

static class P
{
    static Action pending;

    struct Yielder : INotifyCompletion
    {
        public Yielder GetAwaiter() => this;
        public bool IsCompleted => false;
        public void OnCompleted(Action a) { pending = a; }
        public void GetResult() { }
    }

#pragma warning disable CS1998
    static async Task<int> Leaf(int x) { return x + 1; }
    static async ValueTask<int> LeafVT(int x) { return x + 1; }
    static async Task LeafVoid(int x) { }
#pragma warning restore CS1998
    static async Task<int> SyncMid(int x) { return await Leaf(x) + 1; }
    static async Task<int> SyncTop(int x) { return await SyncMid(x) + 1; }

    static async Task<int> SyncLoop(int n) { int s = 0; for (int i = 0; i < n; i++) s += await Leaf(i); return s; }
    static async Task<int> SyncVTLoop(int n) { int s = 0; for (int i = 0; i < n; i++) s += await LeafVT(i); return s; }
    static async Task<int> SyncDeepLoop(int n) { int s = 0; for (int i = 0; i < n; i++) s += await SyncTop(i); return s; }
    static async Task<int> SyncConfiguredLoop(int n) { int s = 0; for (int i = 0; i < n; i++) s += await Leaf(i).ConfigureAwait(false); return s; }
    static async Task<int> SyncVTConfiguredLoop(int n) { int s = 0; for (int i = 0; i < n; i++) s += await LeafVT(i).ConfigureAwait(false); return s; }
    static async Task<int> CompletedLoop(int n) { var t = Task.FromResult(1); int s = 0; for (int i = 0; i < n; i++) s += await t; return s; }

    static async Task<int> SuspendLoop(int n) { int s = 0; for (int i = 0; i < n; i++) { await new Yielder(); s += i; } return s; }
    static async Task<int> SuspendLeaf(int x) { await new Yielder(); return x + 1; }
    static async ValueTask<int> SuspendLeafVT(int x) { await new Yielder(); return x + 1; }
    static async Task<int> SuspendMid(int x) { return await SuspendLeaf(x) + 1; }
    static async Task<int> SuspendTop(int x) { return await SuspendMid(x) + 1; }
    static async Task<int> SuspendCallLoop(int n) { int s = 0; for (int i = 0; i < n; i++) s += await SuspendLeaf(i); return s; }
    static async Task<int> SuspendConfiguredLoop(int n) { int s = 0; for (int i = 0; i < n; i++) s += await SuspendLeaf(i).ConfigureAwait(false); return s; }
    static async Task<int> SuspendVTConfiguredLoop(int n) { int s = 0; for (int i = 0; i < n; i++) s += await SuspendLeafVT(i).ConfigureAwait(false); return s; }
    static async Task<int> SuspendDeepLoop(int n) { int s = 0; for (int i = 0; i < n; i++) s += await SuspendTop(i); return s; }

    static Task<int> TaskLeaf(int x) { return Task.FromResult(x + 1); }
    static Task CompletedLeaf(int x) { return Task.CompletedTask; }
    static ValueTask<int> VTLeaf(int x) { return new ValueTask<int>(x + 1); }
    static async Task<int> TaskLeafLoop(int n) { int s = 0; for (int i = 0; i < n; i++) s += await TaskLeaf(i); return s; }
    static async Task<int> VTLeafLoop(int n) { int s = 0; for (int i = 0; i < n; i++) s += await VTLeaf(i); return s; }
    static int PlainLeaf(int x) { return x + 1; }
    static int PlainLoop(int n) { int s = 0; for (int i = 0; i < n; i++) s += PlainLeaf(i); return s; }

    // Calls whose task something other than the next await can see.
    static int BlockingLoop(int n) { int s = 0; for (int i = 0; i < n; i++) s += Leaf(i).GetAwaiter().GetResult(); return s; }
    static async Task<int> StoredLoop(int n) { int s = 0; for (int i = 0; i < n; i++) { var t = Leaf(i); s++; s += await t; } return s; }
    static async Task<int> StoredVTLoop(int n) { int s = 0; for (int i = 0; i < n; i++) { var t = LeafVT(i); s++; s += await t; } return s; }
    static async Task<int> StoredVoidLoop(int n) { int s = 0; for (int i = 0; i < n; i++) { var t = LeafVoid(i); s++; await t; } return s; }
    static async Task<int> VoidLeafLoop(int n) { int s = 0; for (int i = 0; i < n; i++) { var t = CompletedLeaf(i); s++; await t; } return s; }

    static async Task<int> Thrower(int x) { throw new Exception(); }
    static int ThrownLoop(int n) { int s = 0; for (int i = 0; i < n; i++) if (Thrower(i).IsFaulted) s++; return s; }
    static int PlainThrow(int x) { throw new Exception(); }
    static int CaughtLoop(int n) { int s = 0; for (int i = 0; i < n; i++) { try { PlainThrow(i); } catch (Exception e) { if (Task.FromException<int>(e).IsFaulted) s++; } } return s; }
    static int TaskSuspendLoop(int n) { int s = 0; for (int i = 0; i < n; i++) { var t = SuspendLeaf(i); var a = pending; pending = null; a(); s += t.Result; } return s; }
    static int BlockingTaskLeafLoop(int n) { int s = 0; for (int i = 0; i < n; i++) s += TaskLeaf(i).GetAwaiter().GetResult(); return s; }

    static int Main()
    {
        string c = Environment.GetEnvironmentVariable("CASE") ?? "none";
        int n = int.Parse(Environment.GetEnvironmentVariable("N") ?? "0");
        Task<int> t;
        switch (c)
        {
            case "plain": t = Task.FromResult(PlainLoop(n)); break;
            case "taskleaf": t = TaskLeafLoop(n); break;
            case "vtleaf": t = VTLeafLoop(n); break;
            case "sync": t = SyncLoop(n); break;
            case "syncvt": t = SyncVTLoop(n); break;
            case "syncdeep": t = SyncDeepLoop(n); break;
            case "synccfg": t = SyncConfiguredLoop(n); break;
            case "syncvtcfg": t = SyncVTConfiguredLoop(n); break;
            case "blocking": t = Task.FromResult(BlockingLoop(n)); break;
            case "stored": t = StoredLoop(n); break;
            case "storedvt": t = StoredVTLoop(n); break;
            case "storedvoid": t = StoredVoidLoop(n); break;
            case "voidleaf": t = VoidLeafLoop(n); break;
            case "thrown": t = Task.FromResult(ThrownLoop(n)); break;
            case "caught": t = Task.FromResult(CaughtLoop(n)); break;
            case "tasksuspend": t = Task.FromResult(TaskSuspendLoop(n)); break;
            case "blockingleaf": t = Task.FromResult(BlockingTaskLeafLoop(n)); break;
            case "completed": t = CompletedLoop(n); break;
            case "suspend": t = SuspendLoop(n); break;
            case "suspendcall": t = SuspendCallLoop(n); break;
            case "suspendcfg": t = SuspendConfiguredLoop(n); break;
            case "suspendvtcfg": t = SuspendVTConfiguredLoop(n); break;
            case "suspenddeep": t = SuspendDeepLoop(n); break;
            default: return 2;
        }
        while (!t.IsCompleted) { var a = pending; pending = null; a(); }
        Console.WriteLine(t.Result);
        return 0;
    }
}
