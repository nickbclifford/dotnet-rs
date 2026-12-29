# Plan 41 evidence: array shapes

## Baseline probe, 2026-12-27

Working tree: `main` at `0a75a62d` plus the uncommitted slice 4 and `System.Array` fallback changes.
The probe below was built for `net10.0` and run once per case (`CASE=<name>`), on `dotnet` 10.0.16
with `DOTNET_SYSTEM_GLOBALIZATION_INVARIANT=1` and on `target/debug/dotnet-rs`. 7 of 40 cases match
(an earlier version of this file said 8, a miscount of the table below).
VM lines are the last line of output, cut at 230 characters.

```text
DIFF clr: New 2 6 3 2 0 6
     vm:  New IndexOutOfRangeException
DIFF clr: Set ok
     vm:  Internal VM error: Type resolution failed: Method not found: could not find void Set(int, int, int) in type DotnetRs.Array
DIFF clr: Get 0
     vm:  Internal VM error: Type resolution failed: Method not found: could not find int Get(int, int) in type DotnetRs.Array
OK   Init 6
DIFF clr: InitGet 5
     vm:  Internal VM error: Type resolution failed: Method not found: could not find int Get(int, int) in type DotnetRs.Array
DIFF clr: Addr 6
     vm:  Internal VM error: Type resolution failed: Method not found: could not find ref int Address(int, int) in type DotnetRs.Array
DIFF clr: RefElem xTrue
     vm:  Internal VM error: Type resolution failed: Method not found: could not find void Set(int, int, string) in type DotnetRs.Array
DIFF clr: StructElem (4, 4)
     vm:  Internal VM error: Type resolution failed: Method not found: could not find void Set(int, int, valuetype [System.Runtime]System.ValueTuple`2<int, long>) in type DotnetRs.Array
DIFF clr: OOB IndexOutOfRangeException
     vm:  Internal VM error: Type resolution failed: Method not found: could not find int Get(int, int) in type DotnetRs.Array
DIFF clr: OOB2 IndexOutOfRangeException
     vm:  Internal VM error: Type resolution failed: Method not found: could not find int Get(int, int) in type DotnetRs.Array
DIFF clr: NegLen OverflowException
     vm:  note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace
DIFF clr: Foreach 1234
     vm:  Foreach IndexOutOfRangeException
DIFF clr: Rank3 9 24
     vm:  Internal VM error: Type resolution failed: Method not found: could not find void Set(int, int, int, int) in type DotnetRs.Array
OK   TypeName System.Int32[,] 2 System.Int32 True
DIFF clr: IsCheck True False True True False
     vm:  IsCheck False True True True True
DIFF clr: CastFail InvalidCastException
     vm:  CastFail 6
DIFF clr: Covariant True
     vm:  Covariant False
DIFF clr: Jagged 4
     vm:  Jagged ArrayTypeMismatchException
DIFF clr: GetValue 6 2
     vm:  GetValue ArgumentException
DIFF clr: SetValue 8
     vm:  SetValue ArgumentException
DIFF clr: GetValue1 ArgumentException
     vm:  GetValue1 0
OK   Clear 0
OK   ClearRange 1,0,0,4
OK   Copy 1,2,3,4
DIFF clr: CopyTo1D RankException
     vm:  CopyTo1D 1,2,3,4
DIFF clr: Clone 2 2 System.Int32[,]
     vm:  Clone InvalidCastException
DIFF clr: IndexOf RankException
     vm:  IndexOf 0
OK   Enumerator 2
DIFF clr: Create2 2 6 System.Int32[,]
     vm:  Internal VM error: Method execution failed: Not implemented: System.RuntimeType.m_handle is not modeled by support stub DotnetRs.RuntimeType (accessed from System.RuntimeType.GetUnderlyingNativeHandle); implement that method on th
DIFF clr: CreateBounds 5 1 4 System.Int32[,]
     vm:  Internal VM error: Method execution failed: Not implemented: System.RuntimeType.m_handle is not modeled by support stub DotnetRs.RuntimeType (accessed from System.RuntimeType.GetUnderlyingNativeHandle); implement that method on th
DIFF clr: CreateBounds1 5 4 System.Int32[*] False
     vm:  Internal VM error: Method execution failed: Not implemented: System.RuntimeType.m_handle is not modeled by support stub DotnetRs.RuntimeType (accessed from System.RuntimeType.GetUnderlyingNativeHandle); implement that method on th
OK   MakeArrayType System.Int32[,] System.Int32[*] System.Int32[] False
DIFF clr: CreateFromArrayType 6 System.Int32[,]
     vm:  Internal VM error: Method execution failed: Not implemented: System.RuntimeType.m_handle is not modeled by support stub DotnetRs.RuntimeType (accessed from System.RuntimeType.GetUnderlyingNativeHandle); implement that method on th
DIFF clr: Static 16
     vm:  Internal VM error: Method execution failed: Not implemented: no body in executing method: System.Array.GetCorElementTypeOfElementType
DIFF clr: Equals True
     vm:  Equals NotImplementedException
DIFF clr: Generic System.String[,]
     vm:  Internal VM error: Type resolution failed: Method not found: could not find void Set(int, int, T0) in type DotnetRs.Array
DIFF clr: Ctor2 2 Get|Set|Address
     vm:  Ctor2 0 
DIFF clr: Span 4
     vm:  Internal VM error: Type resolution failed: Method not found: could not find ref int Address(int, int) in type DotnetRs.Array
DIFF clr: Bool True False
     vm:  Internal VM error: Type resolution failed: Method not found: could not find void Set(int, int, bool) in type DotnetRs.Array
DIFF clr: Double 3
     vm:  Internal VM error: Type resolution failed: Method not found: could not find void Set(int, int, double) in type DotnetRs.Array
```

`NegLen` panics the VM: "attempt to multiply with overflow" in the `dims.iter().product()` of
`new_object` (`crates/dotnet-vm/src/instructions/objects/mod.rs`), after a negative length was cast to
`usize`.

## After slice 1, 2026-12-28

Same probe and `dotnet`, on the slice 1 branch from `main` at `840063cb`. The baseline on `840063cb`
itself was identical to the table above. 13 of 40 cases match; `New`, `NegLen`, `IsCheck`,
`CastFail`, `Covariant` and `Clone` are new. `Foreach`, `Jagged`, `GetValue` and `SetValue` still
differ, with a different VM result. No case that matched before differs now.

```text
OK   New 2 6 3 2 0 6
DIFF clr: Set ok
     vm:  Internal VM error: Type resolution failed: Method not found: could not find void Set(int, int, int) in type DotnetRs.Array
DIFF clr: Get 0
     vm:  Internal VM error: Type resolution failed: Method not found: could not find int Get(int, int) in type DotnetRs.Array
OK   Init 6
DIFF clr: InitGet 5
     vm:  Internal VM error: Type resolution failed: Method not found: could not find int Get(int, int) in type DotnetRs.Array
DIFF clr: Addr 6
     vm:  Internal VM error: Type resolution failed: Method not found: could not find ref int Address(int, int) in type DotnetRs.Array
DIFF clr: RefElem xTrue
     vm:  Internal VM error: Type resolution failed: Method not found: could not find void Set(int, int, string) in type DotnetRs.Array
DIFF clr: StructElem (4, 4)
     vm:  Internal VM error: Type resolution failed: Method not found: could not find void Set(int, int, valuetype [System.Runtime]System.ValueTuple`2<int, long>) in type DotnetRs.Array
DIFF clr: OOB IndexOutOfRangeException
     vm:  Internal VM error: Type resolution failed: Method not found: could not find int Get(int, int) in type DotnetRs.Array
DIFF clr: OOB2 IndexOutOfRangeException
     vm:  Internal VM error: Type resolution failed: Method not found: could not find int Get(int, int) in type DotnetRs.Array
OK   NegLen OverflowException
DIFF clr: Foreach 1234
     vm:  Internal VM error: Type resolution failed: Method not found: could not find int Get(int, int) in type DotnetRs.Array
DIFF clr: Rank3 9 24
     vm:  Internal VM error: Type resolution failed: Method not found: could not find void Set(int, int, int, int) in type DotnetRs.Array
OK   TypeName System.Int32[,] 2 System.Int32 True
OK   IsCheck True False True True False
OK   CastFail InvalidCastException
OK   Covariant True
DIFF clr: Jagged 4
     vm:  Internal VM error: Type resolution failed: Method not found: could not find void Set(int, int, int) in type DotnetRs.Array
DIFF clr: GetValue 6 2
     vm:  GetValue IndexOutOfRangeException
DIFF clr: SetValue 8
     vm:  SetValue IndexOutOfRangeException
DIFF clr: GetValue1 ArgumentException
     vm:  GetValue1 0
OK   Clear 0
OK   ClearRange 1,0,0,4
OK   Copy 1,2,3,4
DIFF clr: CopyTo1D RankException
     vm:  CopyTo1D 1,2,3,4
OK   Clone 2 2 System.Int32[,]
DIFF clr: IndexOf RankException
     vm:  IndexOf 0
OK   Enumerator 2
DIFF clr: Create2 2 6 System.Int32[,]
     vm:  Internal VM error: Method execution failed: Not implemented: System.RuntimeType.m_handle is not modeled by support stub DotnetRs.RuntimeType (accessed from System.RuntimeType.GetUnderlyingNativeHandle); implement that method on th
DIFF clr: CreateBounds 5 1 4 System.Int32[,]
     vm:  Internal VM error: Method execution failed: Not implemented: System.RuntimeType.m_handle is not modeled by support stub DotnetRs.RuntimeType (accessed from System.RuntimeType.GetUnderlyingNativeHandle); implement that method on th
DIFF clr: CreateBounds1 5 4 System.Int32[*] False
     vm:  Internal VM error: Method execution failed: Not implemented: System.RuntimeType.m_handle is not modeled by support stub DotnetRs.RuntimeType (accessed from System.RuntimeType.GetUnderlyingNativeHandle); implement that method on th
OK   MakeArrayType System.Int32[,] System.Int32[*] System.Int32[] False
DIFF clr: CreateFromArrayType 6 System.Int32[,]
     vm:  Internal VM error: Method execution failed: Not implemented: System.RuntimeType.m_handle is not modeled by support stub DotnetRs.RuntimeType (accessed from System.RuntimeType.GetUnderlyingNativeHandle); implement that method on th
DIFF clr: Static 16
     vm:  Internal VM error: Method execution failed: Not implemented: no body in executing method: System.Array.GetCorElementTypeOfElementType
DIFF clr: Equals True
     vm:  Equals NotImplementedException
DIFF clr: Generic System.String[,]
     vm:  Internal VM error: Type resolution failed: Method not found: could not find void Set(int, int, T0) in type DotnetRs.Array
DIFF clr: Ctor2 2 Get|Set|Address
     vm:  Ctor2 0 
DIFF clr: Span 4
     vm:  Internal VM error: Type resolution failed: Method not found: could not find ref int Address(int, int) in type DotnetRs.Array
DIFF clr: Bool True False
     vm:  Internal VM error: Type resolution failed: Method not found: could not find void Set(int, int, bool) in type DotnetRs.Array
DIFF clr: Double 3
     vm:  Internal VM error: Type resolution failed: Method not found: could not find void Set(int, int, double) in type DotnetRs.Array
```

### Wall time

Release builds of `840063cb` and slice 1, whole process, interleaved, 15 runs each after a warm-up,
load average 1.0 to 1.6. Medians in milliseconds.

| Program | Before | After |
|---|---:|---:|
| Vector `ldelem`, `stelem` and `newarr` loops | 461 | 447 |
| `linq/linq_allocation_pressure_pipeline_42` | 969 | 966 |
| `GenericsStress_0` from the `end_to_end` benchmarks | 4688 | 4683 |

Twelve more `end_to_end` programs, 9 runs each, moved between -2.6% and +0.5%. They were run as
whole processes, not through Criterion.

## After slice 2, 2026-12-28

Same probe and `dotnet`, on the slice 2 branch from `main` at `d7000acc`. `d7000acc` itself gave the
slice 1 table above. 28 of 40 cases match; the 15 new ones are `Set`, `Get`, `InitGet`, `Addr`,
`RefElem`, `StructElem`, `OOB`, `OOB2`, `Foreach`, `Rank3`, `Jagged`, `Generic`, `Span`, `Bool` and
`Double`. The other 12 have the same VM result as before, and no case that matched before differs now.

```text
OK   New 2 6 3 2 0 6
OK   Set ok
OK   Get 0
OK   Init 6
OK   InitGet 5
OK   Addr 6
OK   RefElem xTrue
OK   StructElem (4, 4)
OK   OOB IndexOutOfRangeException
OK   OOB2 IndexOutOfRangeException
OK   NegLen OverflowException
OK   Foreach 1234
OK   Rank3 9 24
OK   TypeName System.Int32[,] 2 System.Int32 True
OK   IsCheck True False True True False
OK   CastFail InvalidCastException
OK   Covariant True
OK   Jagged 4
DIFF clr: GetValue 6 2
     vm:  GetValue IndexOutOfRangeException
DIFF clr: SetValue 8
     vm:  SetValue IndexOutOfRangeException
DIFF clr: GetValue1 ArgumentException
     vm:  GetValue1 0
OK   Clear 0
OK   ClearRange 1,0,0,4
OK   Copy 1,2,3,4
DIFF clr: CopyTo1D RankException
     vm:  CopyTo1D 1,2,3,4
OK   Clone 2 2 System.Int32[,]
DIFF clr: IndexOf RankException
     vm:  IndexOf 0
OK   Enumerator 2
DIFF clr: Create2 2 6 System.Int32[,]
     vm:  Internal VM error: Method execution failed: Not implemented: System.RuntimeType.m_handle is not modeled by support stub DotnetRs.RuntimeType (accessed from System.RuntimeType.GetUnderlyingNativeHandle); implement that meth
DIFF clr: CreateBounds 5 1 4 System.Int32[,]
     vm:  Internal VM error: Method execution failed: Not implemented: System.RuntimeType.m_handle is not modeled by support stub DotnetRs.RuntimeType (accessed from System.RuntimeType.GetUnderlyingNativeHandle); implement that meth
DIFF clr: CreateBounds1 5 4 System.Int32[*] False
     vm:  Internal VM error: Method execution failed: Not implemented: System.RuntimeType.m_handle is not modeled by support stub DotnetRs.RuntimeType (accessed from System.RuntimeType.GetUnderlyingNativeHandle); implement that meth
OK   MakeArrayType System.Int32[,] System.Int32[*] System.Int32[] False
DIFF clr: CreateFromArrayType 6 System.Int32[,]
     vm:  Internal VM error: Method execution failed: Not implemented: System.RuntimeType.m_handle is not modeled by support stub DotnetRs.RuntimeType (accessed from System.RuntimeType.GetUnderlyingNativeHandle); implement that meth
DIFF clr: Static 16
     vm:  Internal VM error: Method execution failed: Not implemented: no body in executing method: System.Array.GetCorElementTypeOfElementType
DIFF clr: Equals True
     vm:  Equals NotImplementedException
OK   Generic System.String[,]
DIFF clr: Ctor2 2 Get|Set|Address
     vm:  Ctor2 0 
OK   Span 4
OK   Bool True False
OK   Double 3
```

### Instructions

User-mode instructions of the whole process (`perf stat -e instructions:u`), release builds, medians
in billions. "Before" is `d7000acc`.

| Program | Runs each | Before | After |
|---|---:|---:|---:|
| 100,000 iterations of a static, an instance, a virtual and a generic call | 5 | 3.829 | 3.807 |
| Vector `ldelem`, `stelem` and `newarr` loops | 5 | 3.648 | 3.648 |
| `GenericsStress_0` | 8 | 80.47 | 79.89 |

`GenericsStress_0` varies by up to 1.3 billion (1.6%) between runs of one binary. `840063cb`, the
commit before slice 1, spans 79.8 to 81.1 billion with a median of 80.39, and `d7000acc` spans the
same range. The increase from 80.0 to 81.0 billion noted for slice 1 is within that spread.

### Wall time

Release builds of `d7000acc` and slice 2, whole process, interleaved, 15 runs each after a warm-up.
The machine was busy with other work (load average 70 to 77), so these runs can hide a difference of
a few percent; the instruction counts above are the better comparison. Medians in milliseconds.

| Program | Wall before | Wall after | CPU before | CPU after |
|---|---:|---:|---:|---:|
| Call loop | 574 | 550 | 503 | 484 |
| Vector `ldelem`, `stelem` and `newarr` loops | 462 | 460 | 407 | 404 |
| `linq/linq_allocation_pressure_pipeline_42` | 1728 | 1701 | 1619 | 1607 |
| 250,000 `Set` and 250,000 `Get` on `int[100, 10]` | n/a | 508 | n/a | 481 |

`dotnet` runs the last program in 28 ms wall, 19 ms CPU.

## After slice 3, 2026-12-28

Same probe and `dotnet`, on the slice 3 branch from `main` at `50dfaa78`. 35 of 40 cases match; the
seven new ones are `GetValue`, `SetValue`, `GetValue1`, `CopyTo1D`, `IndexOf`, `Static` and `Equals`.
No case that matched before differs now.

```text
OK   New 2 6 3 2 0 6
OK   Set ok
OK   Get 0
OK   Init 6
OK   InitGet 5
OK   Addr 6
OK   RefElem xTrue
OK   StructElem (4, 4)
OK   OOB IndexOutOfRangeException
OK   OOB2 IndexOutOfRangeException
OK   NegLen OverflowException
OK   Foreach 1234
OK   Rank3 9 24
OK   TypeName System.Int32[,] 2 System.Int32 True
OK   IsCheck True False True True False
OK   CastFail InvalidCastException
OK   Covariant True
OK   Jagged 4
OK   GetValue 6 2
OK   SetValue 8
OK   GetValue1 ArgumentException
OK   Clear 0
OK   ClearRange 1,0,0,4
OK   Copy 1,2,3,4
OK   CopyTo1D RankException
OK   Clone 2 2 System.Int32[,]
OK   IndexOf RankException
OK   Enumerator 2
DIFF clr: Create2 2 6 System.Int32[,]
     vm:  Internal VM error: Method execution failed: Not implemented: System.RuntimeType.m_handle is not modeled by support stub DotnetRs.RuntimeType (accessed from System.RuntimeType.GetUnderlyingNativeHandle); impleme
DIFF clr: CreateBounds 5 1 4 System.Int32[,]
     vm:  Internal VM error: Method execution failed: Not implemented: System.RuntimeType.m_handle is not modeled by support stub DotnetRs.RuntimeType (accessed from System.RuntimeType.GetUnderlyingNativeHandle); impleme
DIFF clr: CreateBounds1 5 4 System.Int32[*] False
     vm:  Internal VM error: Method execution failed: Not implemented: System.RuntimeType.m_handle is not modeled by support stub DotnetRs.RuntimeType (accessed from System.RuntimeType.GetUnderlyingNativeHandle); impleme
OK   MakeArrayType System.Int32[,] System.Int32[*] System.Int32[] False
DIFF clr: CreateFromArrayType 6 System.Int32[,]
     vm:  Internal VM error: Method execution failed: Not implemented: System.RuntimeType.m_handle is not modeled by support stub DotnetRs.RuntimeType (accessed from System.RuntimeType.GetUnderlyingNativeHandle); impleme
OK   Static 16
OK   Equals True
OK   Generic System.String[,]
DIFF clr: Ctor2 2 Get|Set|Address
     vm:  Ctor2 0
OK   Span 4
OK   Bool True False
OK   Double 3
```

A second program printed 370 results of the `System.Array` and `System.Buffer` members, with
exception type, message, `ParamName` and inner exception, on `dotnet` 10 and 11 and on the VM. 364
are identical. The other six differ in the message only: three `InvalidCastException` messages, which
name the two types on the CLR, and the "Actual value was -1." line of three `Buffer.BlockCopy`
errors. The program does not start on the VM for `net8.0`, before this slice either.

### Instructions

User-mode instructions of the whole process (`perf stat -e instructions:u`), release builds, one run
each, in millions. "Before" is `50dfaa78`. An empty program takes 382.

| Program | Before | After |
|---|---:|---:|
| 20,000 `Array.GetValue(int)` on `int[100]` | 741 | 1088 |
| 20,000 `Array.SetValue(object, int)` on `int[100]` | 573 | 945 |
| 20,000 `Array.Clear(array, 0, 100)` on `int[100]` | 505 | 1093 |
| 20,000 `Array.Copy` of `int[100]` | 3002 | 2697 |
| 2,000 `Array.Copy` of `C[100]`, a class | 4663 | 645 |
| 20,000 `Array.Copy` of `C[4]` | 4695 | 2616 |
| 200 `foreach` over an `int[100]` typed `Array` | 1580 | 1648 |
| 200 `foreach` over an `int[100]` typed `IEnumerable<int>` | 1714 | 1745 |
| 200 `List<C>`, each grown to 100 | 1817 | 1374 |
| 200 `Array.IndexOf(Array, object)` over 100 elements | 1155 | 1204 |
| 200 `Array.Sort(Array)` of 100 elements | 13717 | 13717 |

## After slice 4, 2026-12-28

Same probe, on the slice 4 branch from `main` at `52ca06df`, built for `net10.0` and `net11.0` and
compared with `dotnet` 10.0.16 and 11.0.1. 39 of 40 cases match on each. The four new ones are below;
only `Ctor2`, slice 5's case, differs.

```text
OK   Create2 2 6 System.Int32[,]
OK   CreateBounds 5 1 4 System.Int32[,]
OK   CreateBounds1 5 4 System.Int32[*] False
OK   CreateFromArrayType 6 System.Int32[,]
DIFF clr: Ctor2 2 Get|Set|Address
     vm:  Ctor2 0
```

A second program printed 938 lines for the `CreateInstance` and `CreateInstanceFromArrayType`
overloads: 45 element types, signs, bounds, sizes and ranks up to 40, with the shape of the result or
the exception's type, message, `ParamName` and `ActualValue`. 929 are identical on `dotnet` and the
VM, on both runtimes. The other nine create the right shape and differ in how the VM names the
element type: `void*` prints as `System.IntPtr`, a function pointer as `System.Object` and `Array` as
`DotnetRs.Array`, as they did before this slice.

### Instructions

As for slice 3, in millions. "Before" is `52ca06df`. An empty program takes 423.

| Program | Before | After |
|---|---:|---:|
| 20,000 `Array.CreateInstance(typeof(int), 4)` | 990 | 1996 |
| 20,000 `Array.CreateInstance(typeof(int), 2, 2)` | fails | 2111 |
| 20,000 `Array.CreateInstance(typeof(int), lengths, lowerBounds)`, rank 2 | fails | 2930 |
| 200 `Enum.GetValues(typeof(DayOfWeek))` | 598 | 618 |

## After slice 5, 2026-12-29

Same probe, on the slice 5 branch from `120602f3`, built for `net10.0` and `net11.0` and compared
with `dotnet` 10.0.16 and 11.0.1. 40 of 40 cases match on each. The new one:

```text
OK   Ctor2 2 Get|Set|Address
```

A second program printed 1468 lines about array types on `net10.0` and 1472 on `net11.0`: their
constructors and methods, every property of those, `Invoke` with good and bad arguments,
`Activator`, delegates and expression trees. Ignoring the order within a group, the VM prints all but
91 of them identically on each runtime. Those 91 have the causes listed under "Not yet planned" in
the [plans index](../README.md#not-yet-planned), or name the reflection classes themselves
(`DotnetRs.MethodInfo` for `RuntimeMethodInfo`).

### Instructions

Thousands of user-mode instructions per call in the debug build, from 2,000 calls less an empty
program. "Before" is `120602f3`. `X` has two constructors and three methods.

| Call | Before | After |
|---|---:|---:|
| `typeof(X).GetMethod("Bar")` | 69 | 565 |
| `typeof(X).GetMethod("Foo", types)`, two overloads | 461 | 3009 |
| `typeof(X).GetMethods()` | 100 | 372 |
| `Activator.CreateInstance(typeof(X), 1, "a")` | 500 | 7938 |
| `Activator.CreateInstance(typeof(X))` | 360 | 360 |
| `typeof(string).GetProperty("Length")` | 535 | 564 |
| `typeof(int[,]).GetMethod("Get").Invoke(array, indices)` | fails | 13043 |

## Probe source

```csharp
using System;
using System.Collections;
using System.Linq;
string c = Environment.GetEnvironmentVariable("CASE") ?? "";
void T(string n, Func<object> f) { if (c != n) return; try { Console.WriteLine(n + " " + f()); } catch (Exception e) { Console.WriteLine(n + " " + e.GetType().Name); } }
T("New", () => { var a = new int[2,3]; return a.Rank+" "+a.Length+" "+a.GetLength(1)+" "+a.GetUpperBound(1)+" "+a.GetLowerBound(1)+" "+a.LongLength; });
T("Set", () => { var a = new int[2,3]; a[1,2] = 7; return "ok"; });
T("Get", () => { var a = new int[2,3]; return a[1,2]; });
T("Init", () => { var a = new int[,] {{1,2,3},{4,5,6}}; return a.Length; });
T("InitGet", () => { var a = new int[,] {{1,2,3},{4,5,6}}; return a[1,1]; });
T("Addr", () => { var a = new int[2,3]; ref int r = ref a[1,2]; r = 5; a[0,0]++; return a[1,2]+a[0,0]; });
T("RefElem", () => { var a = new string[2,2]; a[1,1] = "x"; return a[1,1] + (a[0,0] == null); });
T("StructElem", () => { var a = new (int,long)[2,2]; a[1,0] = (3,4); a[1,0].Item1++; return a[1,0]; });
T("OOB", () => { var a = new int[2,3]; return a[2,0]; });
T("OOB2", () => { var a = new int[2,3]; return a[0,3]; });
T("NegLen", () => new int[2,int.Parse("-1")].Length);
T("Foreach", () => { var a = new int[,] {{1,2},{3,4}}; int s = 0; foreach (var x in a) s = s*10+x; return s; });
T("Rank3", () => { var a = new int[2,3,4]; a[1,2,3] = 9; return a[1,2,3] + " " + a.Length; });
T("TypeName", () => new int[2,3].GetType() + " " + typeof(int[,]).GetArrayRank() + " " + typeof(int[,]).GetElementType() + " " + (typeof(int[,]) == new int[1,1].GetType()));
T("IsCheck", () => { object a = new int[2,3]; return (a is int[,]) + " " + (a is int[]) + " " + (a is Array) + " " + (a is IList) + " " + (a is System.Collections.Generic.IList<int>); });
T("CastFail", () => { object a = new int[2,3]; return ((int[])a).Length; });
T("Covariant", () => { object a = new string[2,2]; return (a is object[,]); });
T("Jagged", () => { var a = new int[2][,]; a[0] = new int[1,2]; a[0][0,1] = 4; return a[0][0,1]; });
T("GetValue", () => { var a = new int[,] {{1,2,3},{4,5,6}}; return a.GetValue(1,2) + " " + a.GetValue(new[]{0,1}); });
T("SetValue", () => { var a = new int[2,3]; a.SetValue(8, 1, 1); return a.GetValue(1,1); });
T("GetValue1", () => { var a = new int[2,3]; return a.GetValue(1); });
T("Clear", () => { var a = new int[,] {{1,2},{3,4}}; Array.Clear(a); return a.Cast<int>().Sum(); });
T("ClearRange", () => { var a = new int[,] {{1,2},{3,4}}; Array.Clear(a, 1, 2); return string.Join(",", a.Cast<int>()); });
T("Copy", () => { var a = new int[,] {{1,2},{3,4}}; var b = new int[2,2]; Array.Copy(a, b, 4); return string.Join(",", b.Cast<int>()); });
T("CopyTo1D", () => { var a = new int[,] {{1,2},{3,4}}; var b = new int[4]; Array.Copy(a, b, 4); return string.Join(",", b); });
T("Clone", () => { var a = new int[,] {{1,2},{3,4}}; var b = (int[,])a.Clone(); return b.Rank + " " + b.GetLength(1) + " " + b.GetType(); });
T("IndexOf", () => { var a = new int[2,2]; return Array.IndexOf(a, 0); });
T("Enumerator", () => { var a = new int[,] {{1,2},{3,4}}; var e = a.GetEnumerator(); e.MoveNext(); e.MoveNext(); return e.Current; });
T("Create2", () => { var a = Array.CreateInstance(typeof(int), 2, 3); return a.Rank+" "+a.Length+" "+a.GetType(); });
T("CreateBounds", () => { var a = Array.CreateInstance(typeof(int), new[]{2,3}, new[]{5,-1}); a.SetValue(4, 6, 1); return a.GetLowerBound(0)+" "+a.GetUpperBound(1)+" "+a.GetValue(6,1)+" "+a.GetType(); });
T("CreateBounds1", () => { var a = Array.CreateInstance(typeof(int), new[]{2}, new[]{5}); a.SetValue(4, 6); return a.GetLowerBound(0)+" "+a.GetValue(6)+" "+a.GetType()+" "+(a is int[]); });
T("MakeArrayType", () => typeof(int).MakeArrayType(2) + " " + typeof(int).MakeArrayType(1) + " " + typeof(int).MakeArrayType() + " " + (typeof(int).MakeArrayType(1) == typeof(int[])));
T("CreateFromArrayType", () => { var a = Array.CreateInstanceFromArrayType(typeof(int[,]), new[]{2,3}); return a.Length+" "+a.GetType(); });
T("Static", () => { var a = new int[,] {{1,2},{3,4}}; return Buffer.ByteLength(a); });
T("Equals", () => { var a = new int[,] {{1,2},{3,4}}; return StructuralComparisons.StructuralEqualityComparer.Equals(new[]{1,2}, new[]{1,2}); });
T("Generic", () => G<string>.Make(2,2).GetType());
T("Ctor2", () => { var t = typeof(int[,]); return t.GetConstructors().Length + " " + string.Join("|", t.GetMethods().Where(m => m.DeclaringType == t).Select(m => m.Name)); });
T("Span", () => { var a = new int[,] {{1,2},{3,4}}; return System.Runtime.InteropServices.MemoryMarshal.CreateSpan(ref a[0,0], 4)[3]; });
T("Bool", () => { var a = new bool[3,3]; a[2,2] = true; return a[2,2] + " " + a[2,1]; });
T("Double", () => { var a = new double[2,2]; a[1,1] = 1.5; a[1,1] *= 2; return a[1,1]; });
class G<T> { public static T[,] Make(int x, int y) { var a = new T[x,y]; a[0,0] = default!; return a; } }
```
