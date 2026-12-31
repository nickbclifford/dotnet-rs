//! Focused Rust-level baselines for runtime hot paths that are hidden by whole-VM fixtures.
//!
//! Keep these separate from `end_to_end`: they deliberately avoid IL dispatch, method
//! resolution, and managed fixture setup so stack and vector changes can be measured directly.

use criterion::{Criterion, criterion_group, criterion_main};
use dotnet_assemblies::AssemblyLoader;
use dotnet_types::{TypeDescription, generics::ConcreteType, resolution::ResolutionS};
use dotnet_utils::{
    ArenaId, ByteOffset,
    gc::{GCHandle, ThreadSafeLock},
    sync::Arc,
};
use dotnet_value::{
    layout::{
        ArrayLayoutManager, FieldKey, FieldLayout, FieldLayoutManager, GcDesc, HasLayout,
        LayoutManager, Scalar,
    },
    object::{HeapStorage, Object, ObjectInner, ObjectRef, Vector},
    storage::FieldStorage,
};
use dotnet_vm::{
    CallStack, EvalStackOps, GCArena,
    dispatch::ExecutionEngine,
    state::{ArenaLocalState, SharedGlobalState},
};
use dotnetdll::prelude::BaseType;
use gc_arena::{Arena, Collect, Gc, GcWeak, Rootable, collect::Trace};
use std::hint::black_box;
use std::mem::size_of;

const PRIMITIVE_VECTOR_LENGTH: usize = 64 * 1024;

struct NoopTrace;

impl<'gc> Trace<'gc> for NoopTrace {
    fn trace_gc(&mut self, _gc: Gc<'gc, ()>) {}

    fn trace_gc_weak(&mut self, _gc: GcWeak<'gc, ()>) {}
}

#[derive(Default)]
struct CountTrace(usize);

impl<'gc> Trace<'gc> for CountTrace {
    fn trace_gc(&mut self, _gc: Gc<'gc, ()>) {
        self.0 += 1;
    }

    fn trace_gc_weak(&mut self, _gc: GcWeak<'gc, ()>) {}
}

#[allow(
    clippy::arc_with_non_send_sync,
    reason = "the no-MT benchmark confines its one arena to the invoking thread"
)]
fn new_stack_arena() -> GCArena {
    let loader = Arc::new(
        AssemblyLoader::new_bare("runtime-primitives-benchmark".to_owned())
            .expect("benchmark loader must initialize"),
    );
    let shared = Arc::new(SharedGlobalState::new(loader));

    GCArena::new(|_| ExecutionEngine::new(CallStack::new(shared, ArenaLocalState::new())))
}

fn primitive_i32_vector() -> Vector<'static> {
    Vector::new(
        ConcreteType::new(ResolutionS::NULL, BaseType::Int32),
        ArrayLayoutManager {
            element_layout: Arc::new(LayoutManager::Scalar(Scalar::Int32)),
            length: PRIMITIVE_VECTOR_LENGTH,
        },
        vec![0; PRIMITIVE_VECTOR_LENGTH * size_of::<i32>()],
    )
}

fn ref_and_int_layout() -> FieldLayoutManager {
    let fields = [
        ("reference", 0, Scalar::ObjectRef),
        ("value", ObjectRef::SIZE, Scalar::Int32),
    ]
    .into_iter()
    .map(|(name, offset, scalar)| {
        (
            FieldKey {
                owner: TypeDescription::NULL,
                name: name.into(),
            },
            FieldLayout {
                position: ByteOffset::new(offset),
                layout: Arc::new(LayoutManager::Scalar(scalar)),
            },
        )
    })
    .collect();
    let mut gc_desc = GcDesc::default();
    gc_desc.set(0);
    FieldLayoutManager {
        fields,
        total_size: ObjectRef::SIZE * 2,
        alignment: ObjectRef::SIZE,
        gc_desc,
        has_ref_fields: false,
    }
}

fn reference_vector<'gc>(
    element: BaseType<ConcreteType>,
    layout: LayoutManager,
    reference: ObjectRef<'gc>,
) -> Vector<'gc> {
    let stride = layout.size().as_usize();
    let mut storage = vec![0; stride * PRIMITIVE_VECTOR_LENGTH];
    for element in storage.chunks_exact_mut(stride) {
        reference.write(element);
    }
    Vector::new(
        ConcreteType::new(ResolutionS::NULL, element),
        ArrayLayoutManager {
            element_layout: Arc::new(layout),
            length: PRIMITIVE_VECTOR_LENGTH,
        },
        storage,
    )
}

fn bench_trace<'gc>(
    c: &mut Criterion,
    name: &'static str,
    storage: &impl Collect<'gc>,
    expected_references: usize,
) {
    let mut trace = CountTrace::default();
    storage.trace(&mut trace);
    assert_eq!(trace.0, expected_references);
    c.bench_function(name, |b| {
        b.iter(|| {
            let mut trace = CountTrace::default();
            black_box(storage).trace(&mut trace);
            black_box(trace.0);
        });
    });
}

fn runtime_primitives(c: &mut Criterion) {
    c.bench_function("runtime_primitives/eval_stack_push_i32_pop_safe", |b| {
        let mut arena = new_stack_arena();

        b.iter(|| {
            arena.mutate_root(|gc, engine| {
                let gc_handle = GCHandle::new(
                    gc,
                    #[cfg(feature = "multithreading")]
                    // SAFETY: F1.GcHandleRooted — the call stack is rooted in this arena and this benchmark mutates
                    // it only through this arena's `mutate_root` callback.
                    unsafe {
                        engine.stack.arena_inner_gc()
                    },
                    #[cfg(feature = "memory-validation")]
                    ArenaId::INVALID,
                );
                let mut ctx = engine.ves_context(gc_handle);

                ctx.push(dotnet_value::StackValue::Int32(black_box(17)));
                black_box(
                    ctx.pop_safe()
                        .expect("push immediately followed by pop_safe cannot underflow")
                        .as_i32(),
                );
            });
        });
    });

    c.bench_function("runtime_primitives/vector_trace_i32", |b| {
        let vector = primitive_i32_vector();

        b.iter(|| {
            let mut trace = NoopTrace;
            black_box(&vector).trace(&mut trace);
        });
    });

    let arena = Arena::<Rootable![()]>::new(|_| ());
    arena.mutate(|gc, _| {
        // Keep the target local to this arena so the benchmark measures slot traversal.
        let target = ObjectRef(Some(Gc::new(
            gc,
            ThreadSafeLock::new(ObjectInner::new(
                HeapStorage::Opaque(None),
                ArenaId::INVALID,
            )),
        )));
        let references = reference_vector(BaseType::Object, Scalar::ObjectRef.into(), target);
        bench_trace(
            c,
            "runtime_primitives/vector_trace_object_refs",
            &references,
            PRIMITIVE_VECTOR_LENGTH,
        );

        let field_layout = ref_and_int_layout();
        let structures = reference_vector(
            // Trace uses the supplied layout, so this type never resolves metadata.
            BaseType::valuetype(TypeDescription::NULL.index),
            field_layout.clone().into(),
            target,
        );
        bench_trace(
            c,
            "runtime_primitives/vector_trace_ref_and_i32",
            &structures,
            PRIMITIVE_VECTOR_LENGTH,
        );

        let mut bytes = vec![0; field_layout.total_size];
        target.write(&mut bytes);
        let object = Object::new(
            TypeDescription::NULL,
            Default::default(),
            FieldStorage::new(Arc::new(field_layout), bytes),
        );
        bench_trace(c, "runtime_primitives/object_trace_ref_and_i32", &object, 1);
    });
}

criterion_group!(benches, runtime_primitives);
criterion_main!(benches);
