# Arrays with rank and lower bounds

**Status:** Complete
**Outcome:** An array object knows whether it is a vector (`T[]`) or a general array (`T[,]`, `T[*]`)
and, for a general array, the lower bound and length of every dimension. Element access through the
`Get`, `Set` and `Address` methods the VES supplies for array types works, casts and store checks
respect rank, and the public `System.Array` members that take or produce a general array match
`dotnet` in differential fixtures.

**Dependencies:** none queued. Builds on the uncommitted `System.Array` fallback change
(`try_resolve_method_via_corelib_fallback` asking `stubbed_corelib_type` first), which should land
before slice 1.

## Problem

`new int[2, 3]` allocates, and `a[1, 2] = 7` on the next line stops the VM:

```text
Internal VM error: Type resolution failed: Method not found: could not find void Set(int, int, int) in type DotnetRs.Array
```

A 40-case probe run on `dotnet` 10.0.16 and on the VM matches in 7 cases
([evidence](evidence/41-array-shapes.md)). The 33 differences have four causes.

1. **The array object records lengths only.** `Vector::dims` (`crates/dotnet-value/src/object/types.rs`)
   is a `Box<[usize]>` of lengths. There is no lower bound, and "is this a vector" is inferred from
   `dims.len() <= 1` (`crates/dotnet-vm/src/intrinsics/object_ops.rs:301`), so a rank-1 array with a
   lower bound (`System.Int32[*]`) cannot exist. Several readers ignore `dims` altogether:
   `get_Rank` returns 1 for every array, and `GetLowerBound`, `GetUpperBound` and the stub's
   `GetLength` throw `IndexOutOfRangeException` for any dimension but 0
   (`crates/dotnet-intrinsics-core/src/array_ops.rs`, `support/Array.cs:24`). `foreach` over
   `int[,]` fails for that reason, because the compiler lowers it to `GetUpperBound` per dimension.
2. **Type checks ignore rank.** `vector_matches_array_type`
   (`crates/dotnet-vm-ops/src/array_assignability.rs`) is given the element type and nothing else,
   so for an `int[2, 3]` object `a is int[]` is true, `a is int[,]` is false, `(int[])a` succeeds
   and returns an array of length 6, and storing an `int[,]` into an `int[][,]` throws
   `ArrayTypeMismatchException`. `Clone()` on `int[,]` then fails its own cast back.
3. **Only the first of the five VES-supplied members resolves.** ECMA-335 II.14.2 gives every
   non-vector array type two constructors (lengths; lower-bound and length pairs) and `Get`, `Set`
   and `Address`. `locate_method` (`crates/dotnet-assemblies/src/resolution.rs:728`) maps `.ctor`
   to the stub method `CtorArraySentinel` and `new_object` handles it
   (`crates/dotnet-vm/src/instructions/objects/mod.rs:107`), reading one length per dimension. The
   pair constructor is read as if it were the length constructor, and a negative length is cast to
   `usize` and panics with "attempt to multiply with overflow" where the CLR throws
   `OverflowException`. `Get`, `Set` and `Address` are looked up as ordinary methods and not found.
4. **`System.Array` members assume a vector.** `GetValue`/`SetValue` are registered for `(int)`,
   `(long)` and `(int[])` and read only the first index, so `a.GetValue(1)` on a rank-2 array
   returns 0 where the CLR throws `ArgumentException`, and the two- and three-index overloads fall
   to CoreLib and throw. `Array.Copy` from `int[,]` to `int[]` and `Array.IndexOf` on `int[,]`
   succeed where the CLR throws `RankException`. Every `Array.CreateInstance` overload except
   `(Type, int)`, and `CreateInstanceFromArrayType`, runs CoreLib's body into `RuntimeType.m_handle`,
   which the support `RuntimeType` does not model. `Buffer.ByteLength` reaches the bodiless
   `Array.GetCorElementTypeOfElementType`. The stub's `IStructuralEquatable` and
   `IStructuralComparable` members throw `NotImplementedException` for every array, vectors included.

What already matches: array initializers (`new int[,] {{1,2,3},{4,5,6}}`), `Length`, `GetType()` and
`typeof(int[,])` names and rank, `MakeArrayType(rank)` including `Int32[*]`, `Array.Clear`,
same-rank `Array.Copy`, and the non-generic enumerator.

## Scope

**In**

- The shape of an array object: vector or general, with per-dimension lower bound and length.
- `newobj` with both array constructors, and `call`/`callvirt` of `Get`, `Set` and `Address` on an
  array type, for any element type including generic parameters.
- `castclass`, `isinst`, the `stelem` store check and `GetType()` for general arrays, with the
  same-rank covariance of ECMA-335 I.8.7.1 rule 6.
- `System.Array` public members where rank or bounds change the answer: `Rank`, `GetLength`,
  `GetLongLength`, `GetLowerBound`, `GetUpperBound`, every `GetValue` and `SetValue` overload,
  `Copy`, `ConstrainedCopy`, `CopyTo`, `Clone`, `IndexOf`, `LastIndexOf`, `Reverse`, `Sort`,
  `BinarySearch` (the last five throw `RankException` for rank above 1), every `CreateInstance`
  overload, `CreateInstanceFromArrayType`, and `Buffer.ByteLength`/`Buffer.BlockCopy`.
- Reflection over the members of an array type: `typeof(int[,]).GetConstructors()` returns 2 and
  `GetMethods()` lists `Get`, `Set` and `Address` on the CLR, and the VM returns none.
- `IStructuralEquatable` and `IStructuralComparable` on the `Array` stub. They are rank-independent
  but sit in the same file and the probe found them unimplemented.

**Out**

- Marshalling general arrays through P/Invoke.
- Signature bounds. `ArrayShape` in metadata can carry sizes and lower bounds
  (`int32[0...3, 1...]`); the CLR ignores them for type identity and so does this plan. Only rank
  takes part in identity.
- Speed. General arrays get a correct bounds-checked index computation and no call-site caching
  beyond what `call` already does for any method.

## Design

### Shape belongs to the object

Replace `Vector::dims: Box<[usize]>` with one value that says which kind of array this is:

```rust
pub enum ArrayShape {
    /// `T[]`: one dimension, lower bound 0.
    Vector { length: usize },
    /// `T[,]`, `T[,,]`, `T[*]`: one entry per dimension, rank >= 1.
    General { dimensions: Box<[Dimension]> },
}

pub struct Dimension {
    pub lower_bound: i32,
    pub length: usize,
}
```

Rank, total length, the runtime type (`RuntimeType::Vector` or `RuntimeType::Array(_, rank)`) and the
flattened index of an index tuple are methods on `ArrayShape`. `General` with one dimension is
`T[*]` whatever its lower bound, which is what the CLR reports for
`Array.CreateInstance(typeof(int), new[] { 2 }, new[] { 5 })` (`System.Int32[*]`, `is int[]` false).
The CLR returns a true vector from that call when the lower bound is 0; `CreateInstance` makes that
choice, not the shape type.

Storage stays one flat row-major `Vec<u8>` (I.8.9.1 requires row-major order), so `ldelem`-family
instructions, `Array.Clear`, the blit path and the GC trace are unchanged. The `Vector` type keeps
its name in this plan; renaming it touches every crate that matches on `HeapStorage` and changes no behaviour.

Every reader that today infers the kind from `dims.len()` asks the shape instead: `StoredType::of`
and `StoreCheckMemo::slot` in `instructions/objects/arrays.rs`, `runtime_type_of_object` in
`intrinsics/object_ops.rs`, the `Debug` rendering in `heap_storage.rs`.

### Type checks take the shape

`vector_matches_array_type(loader, element, target)` becomes a function of the source shape as well.
A general array of rank r matches `BaseType::Array` targets of rank r. A vector matches
`BaseType::Vector` targets and also `T[*]`, which is what `dotnet` answers; `T[*]` does not match
`T[]`. Element compatibility is the existing array-element-compatible-with test in every case, and
it applies the same rules again when the elements are arrays (`string[][,]` is an `object[][,]`). `System.Array`, `object`, `ICloneable`, `IList`, `IStructuralComparable` and
`IStructuralEquatable` accept both kinds. The generic `IList<T>` family accepts vectors only (the
probe's `a is IList<int>` is false for `int[,]` on the CLR and true on the VM today).

### The five VES-supplied members

A member reference whose parent is `BaseType::Array` can name one of five things that have no metadata
row. They are represented as a value, `ArrayAccessor`
(`crates/dotnet-runtime-resolver/src/array_accessor.rs`):

```rust
pub enum ArrayAccessor {
    /// `.ctor(int32 × rank)`; a vector of vectors also takes one length per nesting level
    ConstructWithLengths { lengths: usize },
    /// `.ctor((int32 lower, int32 length) × rank)`
    ConstructWithBounds,
    /// `Get(int32 × rank) : T`
    Get,
    /// `Set(int32 × rank, T) : void`
    Set,
    /// `Address(int32 × rank) : T&`
    Address,
}
```

Classification is by name and parameter count against the rank in the signature. A reference that
matches none of the five goes to ordinary lookup, so `int32[,]::get_Length` finds the member
inherited from `System.Array`. Vectors have the accessors too. `CtorArraySentinel` could not be
extended to cover this: one stub method has one signature, and these signatures vary with rank and
element type.

`find_generic_method` returns a `MethodTokenTarget`, either a method with its lookup or an
`ArrayAccessorTarget` (accessor, array kind, element type), and the method-token cache holds either.
`newobj`, `call` and `callvirt` run an accessor inline
(`crates/dotnet-vm/src/instructions/objects/array_accessors.rs`): pop the indices, compute the
flattened index through `ArrayShape`, then share the element read, write and address code with
`ldelem`, `stelem` and `ldelema`. What `dotnet` 10.0.16 does, and the VM matches:

- `Set` and `Address` check the type before the indices, where `stelem` checks the index first.
- `Address` throws `ArrayTypeMismatchException` unless the array's element type is exactly the
  reference type named. Value types are not checked.
- A native int index is truncated to 32 bits.
- The constructors throw `OverflowException` for a negative length, `ArgumentOutOfRangeException` when
  a lower bound plus its length passes `int.MaxValue`, and `OutOfMemoryException` ("Array dimensions
  exceeded supported range.") for a length or a total that is too large.
- The constructors of `T[*]` return a vector when the lower bound is 0.

`ldftn`, `ldvirtftn`, `ldtoken`, `jmp` and `constrained.` calls of an accessor fail with a
"not implemented" error that names it. The C# compiler never emits one.

#### Open before slice 2

Closed on 2026-12-28: see "Decisions". The question and the slice 1 report are kept below.

The maintainer deferred the choice between this value and more sentinel stub methods until the call
path has been read. `call` and `callvirt` go through `unified_dispatch` and `dispatch_callvirt`
(`crates/dotnet-vm/src/instructions/calls.rs`), which resolve a `MethodSource` to a
`MethodDescription` and cache it per call site; an accessor has no `MethodDescription`. During
slice 1, read that path and report:

- where an accessor would be recognised (before the cache is consulted, or as a second kind of
  cache entry), and what each costs an ordinary call in instructions;
- what the sentinel alternative needs instead: three stub methods on `DotnetRs.Array` matched by
  name only, and where rank, element type and generic element types (`T[,]` inside `G<T>`) are then
  checked;
- which of the two slice 5 can build reflection objects on.

Slice 2 does not start until the maintainer has picked one.

Findings from reading the call path in slice 1:

- **Recognition.** The reference's parent is syntactically an array type, even inside `G<T>`, so no
  generic substitution is needed to recognise an accessor. Every path resolves through
  `find_generic_method` (`crates/dotnet-runtime-resolver/src/methods.rs`, nine callers), which owns
  the method-token cache. A check before the cache costs every call: a throwaway version in `call`
  and `dispatch_callvirt` added 170 to 190 instructions per call (1.3% to 1.9% of a call loop), most
  likely from building the execution context a second time. A second kind of cache entry should cost
  an ordinary call one discriminant test after the hit, and lets an accessor reuse its resolved
  array type. That cost is inferred, not measured.
- **Sentinels.** Ordinary calls pay nothing, but a stub method has one fixed signature.
  `dispatch_callvirt` and `unified_dispatch_common` count the arguments from it,
  `dispatch_resolved_method` finds the operand base from it, and `complete_immediate_dispatch`
  checks the stack against it, so each needs an override by rank. The method also loses the array
  type: `find_generic_method` clears the type arguments because `System.Array` has none, so rank and
  element type would have to be carried in the lookup by a special case.
- **Reflection.** The runtime method table and `CanonicalKey::Method` hold a `MethodDescription` and
  a `GenericLookup`. An accessor value needs a second variant there. A sentinel fits the table as
  it is, but its name, parameters, return type and declaring type are wrong and need overrides
  wherever they are read.
- **A third form.** A generated generic stub type per rank (`MdArray2<T>`, up to rank 32) gives real
  signatures, so dispatch, `ldftn` and reflection work unchanged apart from the declaring type and
  constructor names. It costs up to 160 generated methods in the support assembly.

The slice 1 recommendation is the `ArrayAccessor` value as a second kind of cache entry. The third
form becomes the better choice if delegates over accessors have to work.

### Reflection over array-type members

`GetConstructors`, `GetMethods`, `GetMethod` and `GetConstructor` on an array `RuntimeType` of a
general array return the two constructors and `Get`, `Set`, `Address`, with parameter and return
types built from the rank and element type, and `Invoke` on them runs the accessor. The reflection
object model from plan 39 builds `MethodInfo` and `ConstructorInfo` from a metadata method; these
five have no metadata row, so the method identity those objects hold needs a second case for an
array accessor on a given array type. Vectors keep what the CLR reports for `typeof(int[])`, which
slice 5 probes first: the baseline probe covers `int[,]` only.

### `System.Array` members are written once, in the stub, over primitives

CoreLib implements `GetValue`, `SetValue`, `Copy`, `CreateInstance` and `Clone` over private natives
and code that reads the array's `MethodTable` (`InternalGetValue`, `InternalSetValue`,
`GetFlattenedIndex`, `CanAssignArrayType`, `InternalCreate`, `GetCorElementTypeOfElementType`). None
of those is handled. The public members are declared on the `DotnetRs.Array` stub in C#, where
argument checks and exception types follow CoreLib's source, over VM primitives on
`DotnetRs.ArrayOps`. The primitives take a position in the array's storage, so they do not depend on
rank or bounds, and each one either completes or throws:

| Primitive | Used by |
|---|---|
| `int FlatIndex(object, int)` and `int FlatIndex(object, int[])` | `GetValue`, `SetValue` |
| `object? GetFlat(object, int)` | `GetValue`, the enumerators, boxing copies, `IndexOf` and friends |
| `void SetFlat(object, int, object?)`, with the store check and the conversions of `SetValue` | `SetValue`, unboxing and casting copies |
| `void ClearFlat(object, int, int)` | `Clear` |
| `int ClassifyCopy(object, object)`, an `ArrayCopyKind` | `Copy`, `ConstrainedCopy` |
| `void CopyFlat(...)` and `void WidenFlat(...)` | copies of kind `Unchanged` and `Widen` |
| `Array Create(Type elementType, int[] lengths, int[]? lowerBounds)` | the `CreateInstance` and `CreateInstanceFromArrayType` overloads |

`Rank`, `Length`, `GetLength` and `GetLowerBound` stay intrinsics that read the shape. The six
`CreateInstance` overloads and the three of `CreateInstanceFromArrayType` are C# over `Create`,
which returns a vector for one dimension from 0 and a general array otherwise.
`CreateInstanceFromArrayType` takes the element type from the array `Type` and compares its rank with
the lengths.

`Create` is above CoreLib's `InternalCreate`, the managed wrapper of the QCall, and does not have its
shape: no pointers, no `fromArrayType` flag, no out handle. Only the overloads call it. The checks
that need nothing but the arguments are in C#. The checks on the element type are in `Create`, where
the CLR has them, so it is safe for any runtime type. No public
CoreLib method reaches a `System.Array` native any more (`reachable_natives_are_known`, on .NET 10
and 11). It lives in
`crates/dotnet-intrinsics-reflection/src/types/type_construction.rs`, next to the code that reads
runtime types, and allocates with `new_array` (`crates/dotnet-vm-ops/src/array_allocation.rs`), which
the constructors of slice 2 use too.

`Buffer.ByteLength` and `Buffer.BlockCopy` are intrinsics at those public members. The other members
of `System.Buffer` run CoreLib's IL.

`IStructuralEquatable` and `IStructuralComparable` are ported from CoreLib's `Array.cs`; they use
`GetValue` and `Length` only, so two different arrays of rank 2 throw `ArgumentException`, as on
`dotnet`.

## Slices

Each slice ends with the probe cases it names moved into `crates/dotnet-cli/tests/fixtures/arrays/`
as differential fixtures, and the full check matrix green.

1. **Shape. Done.** Introduce `ArrayShape`, convert every constructor and reader of `Vector::dims`,
   make `get_Rank`, `GetLength`, `GetLowerBound`, `GetUpperBound` read it, and pass the shape to the
   cast and store checks. No new way to create a general array yet, so C# cannot reach `T[*]`; IL
   that called `int32[*]::.ctor(int32)` got one, where `dotnet` returns a vector (slice 2 fixed it).
   Probe cases fixed: `New`, `IsCheck`, `CastFail`, `Covariant`, `Clone`, and `NegLen` from slice 2.
   `Foreach` and `Jagged` still stop, now at the missing `Get` and `Set`: their bounds reads and
   array store match `dotnet`, and slice 2 finishes them. See "What slice 1 found".
2. **Accessors. Done.** `ArrayAccessor`, its classification, and execution in `newobj`, `call` and
   `callvirt`; `CtorArraySentinel` is gone. Probe cases fixed: `Set`, `Get`, `InitGet`, `Addr`,
   `RefElem`, `StructElem`, `OOB`, `OOB2`, `Foreach`, `Jagged`, `Rank3`, `Generic`, `Span`, `Bool`,
   `Double`. 28 of 40 match. The constructors with lower bounds and nested lengths, which C# cannot
   express, are covered by IL assemblies the tests build
   (`crates/dotnet-cli/tests/integration_tests_impl/array_constructors.rs`).
   `readonly.` on `call Address` came after the slice, with dotnetdll 0.6.0. See "What slice 2
   found".
3. **`System.Array` members. Done.** `GetFlat`/`SetFlat`, the `GetValue`/`SetValue` overloads, rank
   checks, `Buffer`, structural comparison. Probe cases fixed: `GetValue`, `SetValue`, `GetValue1`,
   `CopyTo1D`, `IndexOf`, `Static`, `Equals`. 35 of 40 match. Arrays with lower bounds are covered by
   IL in `array_constructors.rs`, and since slice 4 by C# as well. See "What slice 3 found".
4. **Creation by type. Done.** `ArrayOps.Create`, the `CreateInstance` overloads,
   `CreateInstanceFromArrayType`, lower bounds end to end. Probe cases fixed: `Create2`,
   `CreateBounds`, `CreateBounds1`, `CreateFromArrayType`. 39 of 40 match, on .NET 10 and 11.
   Covered by `tests/fixtures/arrays/create_instance_42.cs` and `create_instance_checks_42.cs`. See
   "What slice 4 found".
5. **Reflection over array-type members. Done.** `GetConstructors`, `GetMethods` and the lookups by
   name on every array type, `Invoke`, delegates, and `Activator.CreateInstance` with lengths. Probe
   case fixed: `Ctor2`. 40 of 40 match, on .NET 10 and 11. Covered by
   `tests/fixtures/arrays/reflection_constructors_42.cs`, `reflection_methods_42.cs` and
   `tests/fixtures/threading/array_type_members_mt_42.cs`, and by
   `tests/fixtures/reflection/inherited_members_42.cs`, `activator_arguments_42.cs` and
   `is_assignable_from_42.cs`. See "What slice 5 found".

Slices 1 and 2 are the ones user code hits most. All five are committed to.

### What slice 1 found

- **The type comparer ignored rank too.** `int[,]` and `int[,,]` parameters were one signature, so an
  override of one replaced the other. Conversely, `ConcreteType` equality included the lower bounds
  C# writes in signatures, so `G<int[,]>` and the same type built with `MakeArrayType(2)` had
  separate statics. Both now compare the element type and rank.
- **Two-index `GetValue` and `SetValue` failed differently until slice 3.** `Rank` is now right, so
  CoreLib's bodies pass their rank check and go on to read the array's bounds from the object's
  memory, where the VM keeps elements. The accesses are checked and the call always ends in an
  exception, but which one depends on the element values: `IndexOutOfRangeException`,
  `NotSupportedException` or `AccessViolationException`, where it was `ArgumentException`. Slice 3
  declared these overloads on the stub.
- **`Sort`, `Reverse`, `BinarySearch` and `CopyTo` throw `RankException` for general arrays already.**
  Their rank checks were in the stub or CoreLib and only needed a correct `Rank`. `Copy` and
  `IndexOf` got theirs in slice 3.
- **Left as they were, for vectors and general arrays alike:** `Type.IsAssignableFrom` knows no array
  covariance, and `string[]` is not an `IList<object>`. See "Not yet planned" in the
  [plans index](README.md#not-yet-planned).
- The Miri test in "Verification" writes through `Address`, so it belongs to slice 2.

### What slice 2 found

- **Generic code that takes an element's address did not run. Fixed.** For `T[,]` with a generic
  `T`, C# compiles `a[i, j].ToString()` and passing `in a[i, j]` to
  `readonly. call T[,]::Address`. dotnetdll 0.5.2 accepted `readonly.` before `ldelema` only, so the
  whole method body failed to decode and the VM stopped with "no body in executing method".
  dotnetdll 0.6.0 decodes the prefix as `Instruction::CallReadonly` and `CallVirtualReadonly`. The
  VM runs both, and `Address` skips its type check for them (`ElementTypeCheck::Skipped`), so a
  `string[,]` seen as `object[,]` is accepted. On a method that is not an array accessor the prefix
  is ignored. The dynamic-method decoder accepts the prefix too. Covered by
  `tests/fixtures/arrays/general_array_readonly_address_42.cs`. A body that fails to decode now
  ends the VM with dotnetdll's reason after the method name.
- **`ldelema` has no exact-type check to share.** An earlier version of this plan said `Address` runs
  the same one. `Address` has its own; `ldelema` is still listed under "Not yet planned".
- **Arrays the VM refuses.** The VM allocates at most 0x40000000 elements and 0x7FFFFFFF bytes for one
  array. Above that a general array throws `OutOfMemoryException`, where `dotnet` may allocate it.
  `newarr` still stops the VM with "Massive allocation" where `dotnet` throws for `new int[int.MaxValue]`.
- **`GetValue` and `SetValue` with several indices were unchanged:** both probe cases ended in
  `IndexOutOfRangeException` until slice 3.

### What slice 3 found

- **Declaring a member on the stub is not enough.** CoreLib's own IL calls these members through
  their definitions, which skips the stub. `locate_method` already redirected `Array.Copy`; it now
  redirects every non-generic `System.Array` member the stub implements in IL. The generic members
  (`IndexOf<T>`, `Resize<T>`) work on a `T[]` and keep CoreLib's bodies.
- **`Buffer` is not a stub.** A `DotnetRs.Buffer` type was tried first. It made `typeof(Buffer)` print
  the stub's name and list only the stub's members, so the two members became intrinsics.
- **`Array.Copy` decides from the types before it copies.** `ClassifyCopy` gives one of six kinds.
  A copy that can never succeed throws `ArrayTypeMismatchException` even for length 0; one that fails
  on an element throws `InvalidCastException` and keeps what it had copied. `ConstrainedCopy` accepts
  only `Unchanged`. References and structs are now copied as a block, where they were boxed one by
  one.
- **`SetValue` stored references unchecked.** An `int` could be put in a `string[]`. The old
  intrinsic also wrote the bytes directly, without recording a reference to an object of another
  arena. `SetFlat` checks the type and writes through `RawMemoryOps::write_bytes`.
- **Three differences outside `System.Array`, fixed:** `ArgumentNullException.ThrowIfNull` left
  `ParamName` null; reflection did not widen `ushort` to `char`; the `IList<T>` indexer of a vector
  threw `NotSupportedException` on a store and `IndexOutOfRangeException` for a bad index.
- **Some calls cost more.** C# bodies run in the interpreter. `GetValue`, `SetValue` and `Clear` on a
  small vector take about 2 to 6 times the instructions they did, and a copy of 100 references takes
  about a sixteenth. See the [evidence](evidence/41-array-shapes.md#after-slice-3-2026-12-28).
- **Not fixed:** exception messages that name types, `ActualValue` of `Buffer.BlockCopy`'s sign
  errors, and `Array.Initialize`. See "Not yet planned" in the
  [plans index](README.md#not-yet-planned).

### What slice 4 found

- **`CreateInstanceFromArrayType` is not in .NET 8.** CoreLib 8.0.34 has the six `CreateInstance`
  overloads; 10.0.16 and 11.0.1 have all nine, with the same bodies. The stub follows those. The
  VM does not start a `net8.0` program (`String.FastAllocateString` has no body), so the older checks
  of .NET 8 are not modelled: another message for a negative length, and `ArgumentException` before
  `ArgumentNullException` for a null type with an empty `long[]`.
- **One dimension from 0 is a vector even when the type asked for is `T[*]`.** So `Create` needs no
  array type, only an element type. `ArrayShape::from_bounds` holds the rule for `Create` and the
  constructors.
- **The two families refuse open types differently.** For a type parameter `T`,
  `CreateInstance(T, 1)` says "Type is not supported." and `CreateInstanceFromArrayType(T[], 1)` says
  "Cannot create arrays of open type.". The CLR also creates a `T*[]` from `T*`, but not from `T*[]`.
- **The old `CreateInstance(Type, int)` intrinsic was too lenient.** It created arrays of `void`,
  `List<>` and `Span<int>`, left `ParamName` null, and stopped the VM for a length it does not
  allocate. That length now throws `OutOfMemoryException`.
- **`CreateInstance(Type, int)` costs more.** Its checks run in the interpreter, so a call takes about
  2.8 times the instructions it did. See the
  [evidence](evidence/41-array-shapes.md#after-slice-4-2026-12-28).
- **`-int.MinValue` panicked** in builds with overflow checks. Printing a lower bound of `int.MinValue`
  reached it. `neg` now wraps.
- **Not fixed:** `MakeArrayType` accepts what the CLR refuses, `MakePointerType` is missing, and
  `void*` and function pointers lose their names as element types. See "Not yet planned" in the
  [plans index](README.md#not-yet-planned).

### What slice 5 found

- **The members are C# classes, not entries in the VM's method table.** `ArrayConstructorInfo` and
  `ArrayMethodInfo` (`support/ArrayTypeMembers.cs`) derive everything they report from the array
  type's rank and element, and each array type's `RuntimeType` keeps one set, so reflection returns the
  same objects each time. The alternative was a second variant of the Rust table of runtime methods,
  which is indexed by metadata rows that these members do not have.
- **Four operations cross into Rust**, `DotnetRs.ArrayAccessors::Construct`, `Get`, `Set` and `Address`
  (`crates/dotnet-vm/src/intrinsics/array_accessors.rs`), plus `HandleOf` for `MethodHandle`. Each
  ends in the `construct_array` or `call_accessor` that `newobj` and `call` use. The argument checks
  are C#; the conversion of one argument is `RuntimeType.CheckValue`, a CoreLib method, which runs the
  rules `Invoke` applies to other methods.
- **Queries start at `System.Array`.** `RuntimeType` adds the array members to those the VM reads from
  metadata. The metadata queries now walk base types themselves, so `GetMethods`, `GetFields` and
  `GetProperties` list inherited members on every type, `Object`'s included. That closed the entry
  "`Type.GetMethods()` omits the methods inherited from `Object`".
- **`Activator.CreateInstance(Type, object[])` was a second constructor binder, in Rust.** It chose
  another overload than the CLR for a `char` or an enum, and knew no `params`. It is gone: CoreLib's
  body runs down to the support library's `RuntimeType.CreateInstanceImpl`, like the other overloads.
  Creating an abstract class or a `ref struct` through `ConstructorInfo.Invoke` used to succeed and
  now throws.
- **Generic variance accepted value types.** `new List<int>() is IEnumerable<object>` was true, so
  `Cast<object>()` returned its source and the next call through it stopped the VM. The comparer now
  requires references on both sides. `Type.IsAssignableFrom` uses the comparer for closed types, which
  gives it array covariance and variance.
- **`Array.Initialize`** is declared on the stub and runs the element type's parameterless constructor.
- **Lookups by name and `Activator` cost more**, because overload resolution runs in the interpreter.
  See the [evidence](evidence/41-array-shapes.md#after-slice-5-2026-12-29).
- **Not fixed:** `ldftn`, `ldvirtftn` and `ldtoken` of an accessor, function pointers of array
  members, delegates to `Address`, and general reflection gaps the comparison showed. See "Not yet
  planned" in the [plans index](README.md#not-yet-planned).

## Verification

- The 40 probe cases match `dotnet` on `net10.0`, and the same sources match when built for
  `net11.0` in the net11 lane.
- Existing fixtures and the three nextest lanes pass unchanged; `arrays/multidim_array_4.cs` stays.
- A unit test on `ArrayShape` covers flattened-index computation with non-zero lower bounds, the
  per-dimension bounds failure, and length overflow.
- Miri: `reference_written_through_address_reads_back_through_get` in
  `crates/dotnet-vm/src/array_accessor_tests.rs` allocates a rank-2 array of object references with
  lower bounds, writes through `Address`, collects, and reads back through `Get`. No CI shard
  selects it: the shards list tests by exact name. The same holds for
  `references_written_by_set_flat_and_copy_flat_are_traced` in
  `crates/dotnet-vm/src/array_ops_tests.rs`, which collects after `SetFlat` and `CopyFlat` have
  stored the only reference to an object.
- Interleaved wall time on the `end_to_end` benchmarks before and after slice 1, since the store
  check memo and every `Vector` allocation change shape. A regression above noise blocks the slice.

## Decisions

Taken by the maintainer on 2026-12-27.

1. **Accessor representation:** the `ArrayAccessor` value, stored as a second kind of method-token
   cache entry. Decided on 2026-12-28 from the slice 1 call-path report, over sentinel stub methods
   and one generated generic stub type per rank.
2. **Naming:** the heap type stays `Vector` and the variant `HeapStorage::Vec`. A doc comment on the
   type says it also holds general arrays.
3. **Array-type reflection:** in, as slice 5.
4. **Extent:** all slices are in this plan.
