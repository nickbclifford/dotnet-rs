//! Native replacements for CoreLib's `System.SpanHelpers` search and ordering loops.
//!
//! CoreLib implements these with `Vector128`/`Vector256` paths the JIT compiles to SIMD. The VM
//! reports no vector acceleration, so CoreLib takes its scalar fallback, where every element
//! comparison is a constrained `op_Equality` call plus a `TNegator.NegateIfNeeded` call. Under
//! the interpreter that is about fifty instructions per element. Intercepting at this layer
//! covers every caller at once: `String`, `Span<T>`, `MemoryExtensions` and `Array.IndexOf`.

use crate::{SpanIntrinsicHost, equality::with_chunk_data};
use dotnet_macros::dotnet_intrinsic;
use dotnet_types::{generics::GenericLookup, members::MethodDescription};
use dotnet_value::{
    StackValue,
    layout::{HasLayout, LayoutManager, Scalar},
    pointer::ManagedPtr,
};
use dotnet_vm_data::StepResult;

/// The most values any `IndexOfAny*ValueType` overload takes.
const MAX_NEEDLES: usize = 5;

/// An integer element of a searched buffer.
trait Element: Copy + Eq + Ord {
    const WIDTH: usize;
    fn read(bytes: &[u8]) -> Self;
    /// Truncates an evaluation-stack value to the element's width.
    fn from_bits(bits: u64) -> Self;
    fn to_i64(self) -> i64;
}

macro_rules! impl_element {
    ($($ty:ty),*) => {$(
        impl Element for $ty {
            const WIDTH: usize = size_of::<$ty>();
            #[inline]
            fn read(bytes: &[u8]) -> Self {
                let mut raw = [0u8; size_of::<$ty>()];
                raw.copy_from_slice(bytes);
                <$ty>::from_ne_bytes(raw)
            }
            #[inline]
            fn from_bits(bits: u64) -> Self {
                bits as $ty
            }
            #[inline]
            fn to_i64(self) -> i64 {
                self as i64
            }
        }
    )*};
}
impl_element!(u8, u16, u32, u64);

#[inline]
fn elements<'a, E: Element + 'a>(
    bytes: &'a [u8],
) -> impl DoubleEndedIterator<Item = E> + ExactSizeIterator + 'a {
    bytes.chunks_exact(E::WIDTH).map(E::read)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Direction {
    First,
    Last,
}

/// Which elements a value search accepts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Accept {
    /// An element equal to any of the values (`IndexOfAny`).
    AnyOf,
    /// An element equal to none of the values (`IndexOfAnyExcept`).
    NoneOf,
}

/// A search for one of up to [`MAX_NEEDLES`] values, each held as zero-extended bits.
#[derive(Clone, Copy, Debug)]
struct ValueQuery {
    needles: [u64; MAX_NEEDLES],
    count: usize,
    accept: Accept,
}

impl ValueQuery {
    fn accepts<E: Element>(&self) -> impl Fn(E) -> bool {
        let mut needles = [E::from_bits(0); MAX_NEEDLES];
        for (slot, bits) in needles.iter_mut().zip(self.needles) {
            *slot = E::from_bits(bits);
        }
        let count = self.count;
        let wanted = self.accept == Accept::AnyOf;
        move |element| needles[..count].contains(&element) == wanted
    }

    fn position<E: Element>(&self, bytes: &[u8], direction: Direction) -> Option<usize> {
        let accepts = self.accepts::<E>();
        match direction {
            Direction::First => elements::<E>(bytes).position(accepts),
            Direction::Last => elements::<E>(bytes).rposition(accepts),
        }
    }

    fn count<E: Element>(&self, bytes: &[u8]) -> usize {
        let accepts = self.accepts::<E>();
        elements::<E>(bytes)
            .filter(|&element| accepts(element))
            .count()
    }
}

/// Runs `$body` with `$E` bound to the unsigned integer type of `$width` bytes.
macro_rules! with_element {
    ($width:expr, $E:ident => $body:expr) => {
        match $width {
            1 => {
                type $E = u8;
                $body
            }
            2 => {
                type $E = u16;
                $body
            }
            4 => {
                type $E = u32;
                $body
            }
            8 => {
                type $E = u64;
                $body
            }
            other => unreachable!("element width {other} was rejected by `element_width`"),
        }
    };
}

/// The element index of `needle` in `haystack`, both holding `E`-sized elements.
fn sequence_position<E: Element>(
    haystack: &[u8],
    needle: &[u8],
    direction: Direction,
) -> Option<usize> {
    let haystack_len = haystack.len() / E::WIDTH;
    let needle_len = needle.len() / E::WIDTH;
    if needle_len > haystack_len {
        return None;
    }
    let matches_at = |index: usize| {
        let start = index * E::WIDTH;
        &haystack[start..start + needle.len()] == needle
    };
    let mut candidates = 0..=haystack_len - needle_len;
    match direction {
        Direction::First => candidates.find(|&index| matches_at(index)),
        Direction::Last => candidates.rfind(|&index| matches_at(index)),
    }
}

/// `SpanHelpers.SequenceCompareTo`: the difference of the first unequal elements, else the
/// difference of the lengths. `char.CompareTo` and `byte.CompareTo` both return the difference.
fn sequence_compare<E: Element>(first: &[u8], second: &[u8]) -> i32 {
    for (a, b) in elements::<E>(first).zip(elements::<E>(second)) {
        if a != b {
            return (a.to_i64() - b.to_i64()) as i32;
        }
    }
    (first.len() / E::WIDTH) as i32 - (second.len() / E::WIDTH) as i32
}

fn index_result(position: Option<usize>) -> i32 {
    position.map_or(-1, |index| index as i32)
}

/// The zero-extended bits of an integer operand, or `None` for a non-integer value.
fn operand_bits(value: &StackValue<'_>, width: usize) -> Option<u64> {
    let bits = match value {
        StackValue::Int32(v) => *v as u32 as u64,
        StackValue::Int64(v) => *v as u64,
        StackValue::NativeInt(v) => *v as usize as u64,
        _ => return None,
    };
    Some(if width == 8 {
        bits
    } else {
        bits & ((1u64 << (width * 8)) - 1)
    })
}

/// The byte width of the method's first generic argument when it is an integer scalar.
fn element_width<'gc, T: SpanIntrinsicHost<'gc>>(
    ctx: &T,
    method: &MethodDescription,
    generics: &GenericLookup,
) -> Result<usize, StepResult> {
    let element = method
        .cloned_own_method_arg(generics, 0)
        .map_err(|error| StepResult::Error(error.into()))?;
    let layout = ctx
        .span_type_layout(element)
        .map_err(|error| StepResult::Error(error.into()))?;
    match layout.as_ref() {
        LayoutManager::Scalar(
            Scalar::Int8
            | Scalar::UInt8
            | Scalar::Int16
            | Scalar::UInt16
            | Scalar::Int32
            | Scalar::Int64
            | Scalar::NativeInt,
        ) => Ok(layout.size().as_usize()),
        other => Err(StepResult::not_implemented(format!(
            "SpanHelpers.{} over a non-integer element layout: {other:?}",
            method.method().name
        ))),
    }
}

/// Whether the method searches for elements outside its value set. Only the public one-generic
/// wrappers are registered, and they say so in their name; the `<TValue, TNegator>` workers
/// they would otherwise call are never reached.
fn accept_mode(method: &MethodDescription) -> Accept {
    if method.method().name.contains("Except") {
        Accept::NoneOf
    } else {
        Accept::AnyOf
    }
}

/// The operands of `(ref T searchSpace, T value0, …, int length)`, popped.
struct ValueSearch<'gc> {
    space: ManagedPtr<'gc>,
    query: ValueQuery,
    /// Zero when the managed length was not positive.
    byte_len: usize,
    width: usize,
}

fn pop_value_search<'gc, T: SpanIntrinsicHost<'gc>>(
    ctx: &mut T,
    method: &MethodDescription,
    width: usize,
    accept: Accept,
) -> Result<ValueSearch<'gc>, StepResult> {
    let count = method.signature().parameters.len() - 2;
    debug_assert!((1..=MAX_NEEDLES).contains(&count));
    let length = ctx.pop_i32().max(0) as usize;
    let mut needles = [0u64; MAX_NEEDLES];
    for slot in needles[..count].iter_mut().rev() {
        let value = ctx.pop();
        *slot = operand_bits(&value, width).ok_or_else(|| {
            StepResult::not_implemented(format!(
                "SpanHelpers.{} with a non-integer value operand: {value:?}",
                method.method().name
            ))
        })?;
    }
    let space = ctx.pop_managed_ptr();
    Ok(ValueSearch {
        space,
        query: ValueQuery {
            needles,
            count,
            accept,
        },
        byte_len: length * width,
        width,
    })
}

/// What a value search pushes.
#[derive(Clone, Copy)]
enum ValueResult {
    Index(Direction),
    Contains,
    Count,
}

fn run_value_search<'gc, T: SpanIntrinsicHost<'gc>>(
    ctx: &mut T,
    search: ValueSearch<'gc>,
    result: ValueResult,
) -> StepResult {
    let ValueSearch {
        space,
        query,
        byte_len,
        width,
    } = search;
    let computed = if byte_len == 0 {
        Ok(match result {
            ValueResult::Index(_) => -1,
            ValueResult::Contains | ValueResult::Count => 0,
        })
    } else {
        with_chunk_data(&*ctx, &space, byte_len, |bytes| {
            Ok(with_element!(width, E => match result {
                ValueResult::Index(direction) => {
                    index_result(query.position::<E>(bytes, direction))
                }
                ValueResult::Contains => {
                    i32::from(query.position::<E>(bytes, Direction::First).is_some())
                }
                ValueResult::Count => query.count::<E>(bytes) as i32,
            }))
        })
    };
    match computed {
        Ok(value) => {
            ctx.push_i32(value);
            StepResult::Continue
        }
        Err(step) => step,
    }
}

fn generic_value_search<'gc, T: SpanIntrinsicHost<'gc>>(
    ctx: &mut T,
    method: MethodDescription,
    generics: &GenericLookup,
    result: ValueResult,
) -> StepResult {
    let width = match element_width(ctx, &method, generics) {
        Ok(width) => width,
        Err(step) => return step,
    };
    let accept = accept_mode(&method);
    match pop_value_search(ctx, &method, width, accept) {
        Ok(search) => run_value_search(ctx, search, result),
        Err(step) => step,
    }
}

#[dotnet_intrinsic("static int System.SpanHelpers::IndexOfValueType<T>(T&, T, int)")]
#[dotnet_intrinsic("static int System.SpanHelpers::IndexOfAnyExceptValueType<T>(T&, T, int)")]
#[dotnet_intrinsic("static int System.SpanHelpers::IndexOfAnyValueType<T>(T&, T, T, int)")]
#[dotnet_intrinsic("static int System.SpanHelpers::IndexOfAnyExceptValueType<T>(T&, T, T, int)")]
#[dotnet_intrinsic("static int System.SpanHelpers::IndexOfAnyValueType<T>(T&, T, T, T, int)")]
#[dotnet_intrinsic("static int System.SpanHelpers::IndexOfAnyExceptValueType<T>(T&, T, T, T, int)")]
#[dotnet_intrinsic("static int System.SpanHelpers::IndexOfAnyValueType<T>(T&, T, T, T, T, int)")]
#[dotnet_intrinsic(
    "static int System.SpanHelpers::IndexOfAnyExceptValueType<T>(T&, T, T, T, T, int)"
)]
#[dotnet_intrinsic("static int System.SpanHelpers::IndexOfAnyValueType<T>(T&, T, T, T, T, T, int)")]
#[dotnet_intrinsic(
    "static int System.SpanHelpers::IndexOfAnyExceptValueType<T>(T&, T, T, T, T, T, int)"
)]
pub fn intrinsic_span_helpers_index_of_value_type<'gc, T: SpanIntrinsicHost<'gc>>(
    ctx: &mut T,
    method: MethodDescription,
    generics: &GenericLookup,
) -> StepResult {
    generic_value_search(ctx, method, generics, ValueResult::Index(Direction::First))
}

#[dotnet_intrinsic("static int System.SpanHelpers::LastIndexOfValueType<T>(T&, T, int)")]
#[dotnet_intrinsic("static int System.SpanHelpers::LastIndexOfAnyExceptValueType<T>(T&, T, int)")]
#[dotnet_intrinsic("static int System.SpanHelpers::LastIndexOfAnyValueType<T>(T&, T, T, int)")]
#[dotnet_intrinsic(
    "static int System.SpanHelpers::LastIndexOfAnyExceptValueType<T>(T&, T, T, int)"
)]
#[dotnet_intrinsic("static int System.SpanHelpers::LastIndexOfAnyValueType<T>(T&, T, T, T, int)")]
#[dotnet_intrinsic(
    "static int System.SpanHelpers::LastIndexOfAnyExceptValueType<T>(T&, T, T, T, int)"
)]
#[dotnet_intrinsic(
    "static int System.SpanHelpers::LastIndexOfAnyValueType<T>(T&, T, T, T, T, int)"
)]
#[dotnet_intrinsic(
    "static int System.SpanHelpers::LastIndexOfAnyExceptValueType<T>(T&, T, T, T, T, int)"
)]
#[dotnet_intrinsic(
    "static int System.SpanHelpers::LastIndexOfAnyValueType<T>(T&, T, T, T, T, T, int)"
)]
#[dotnet_intrinsic(
    "static int System.SpanHelpers::LastIndexOfAnyExceptValueType<T>(T&, T, T, T, T, T, int)"
)]
pub fn intrinsic_span_helpers_last_index_of_value_type<'gc, T: SpanIntrinsicHost<'gc>>(
    ctx: &mut T,
    method: MethodDescription,
    generics: &GenericLookup,
) -> StepResult {
    generic_value_search(ctx, method, generics, ValueResult::Index(Direction::Last))
}

#[dotnet_intrinsic("static bool System.SpanHelpers::ContainsValueType<T>(T&, T, int)")]
#[dotnet_intrinsic("static bool System.SpanHelpers::NonPackedContainsValueType<T>(T&, T, int)")]
pub fn intrinsic_span_helpers_contains_value_type<'gc, T: SpanIntrinsicHost<'gc>>(
    ctx: &mut T,
    method: MethodDescription,
    generics: &GenericLookup,
) -> StepResult {
    generic_value_search(ctx, method, generics, ValueResult::Contains)
}

#[dotnet_intrinsic("static int System.SpanHelpers::CountValueType<T>(T&, T, int)")]
pub fn intrinsic_span_helpers_count_value_type<'gc, T: SpanIntrinsicHost<'gc>>(
    ctx: &mut T,
    method: MethodDescription,
    generics: &GenericLookup,
) -> StepResult {
    generic_value_search(ctx, method, generics, ValueResult::Count)
}

#[dotnet_intrinsic("static int System.SpanHelpers::IndexOfChar(ref char, char, int)")]
#[dotnet_intrinsic("static int System.SpanHelpers::NonPackedIndexOfChar(ref char, char, int)")]
#[dotnet_intrinsic("static int System.SpanHelpers::IndexOfAnyChar(ref char, char, char, int)")]
pub fn intrinsic_span_helpers_index_of_char<'gc, T: SpanIntrinsicHost<'gc>>(
    ctx: &mut T,
    method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    match pop_value_search(ctx, &method, size_of::<u16>(), Accept::AnyOf) {
        Ok(search) => run_value_search(ctx, search, ValueResult::Index(Direction::First)),
        Err(step) => step,
    }
}

/// The operands of `(ref E first, int firstLength, ref E second, int secondLength)`, popped,
/// with lengths in bytes.
struct SequencePair<'gc> {
    first: ManagedPtr<'gc>,
    first_bytes: usize,
    second: ManagedPtr<'gc>,
    second_bytes: usize,
}

fn pop_sequence_pair<'gc, T: SpanIntrinsicHost<'gc>>(
    ctx: &mut T,
    width: usize,
) -> SequencePair<'gc> {
    let second_len = ctx.pop_i32().max(0) as usize;
    let second = ctx.pop_managed_ptr();
    let first_len = ctx.pop_i32().max(0) as usize;
    let first = ctx.pop_managed_ptr();
    SequencePair {
        first,
        first_bytes: first_len * width,
        second,
        second_bytes: second_len * width,
    }
}

/// Runs `f` over both byte ranges. An empty range is passed as an empty slice without reading
/// its pointer, which may be null.
fn with_pair_data<'gc, T: SpanIntrinsicHost<'gc>>(
    ctx: &T,
    pair: &SequencePair<'gc>,
    f: impl FnOnce(&[u8], &[u8]) -> i32,
) -> Result<i32, StepResult> {
    let with_range = |pointer: &ManagedPtr<'gc>,
                      bytes: usize,
                      g: &mut dyn FnMut(&[u8]) -> Result<i32, StepResult>| {
        if bytes == 0 {
            g(&[])
        } else {
            with_chunk_data(ctx, pointer, bytes, |slice| g(slice))
        }
    };
    let mut f = Some(f);
    with_range(&pair.first, pair.first_bytes, &mut |first| {
        with_range(&pair.second, pair.second_bytes, &mut |second| {
            let f = f.take().expect("each range closure runs once");
            Ok(f(first, second))
        })
    })
}

fn sequence_search<'gc, T: SpanIntrinsicHost<'gc>>(
    ctx: &mut T,
    width: usize,
    direction: Direction,
) -> StepResult {
    let pair = pop_sequence_pair(ctx, width);
    // An empty value matches at the start for `IndexOf` and at the end for `LastIndexOf`.
    let computed = if pair.second_bytes == 0 {
        Ok(match direction {
            Direction::First => 0,
            Direction::Last => (pair.first_bytes / width) as i32,
        })
    } else {
        with_pair_data(&*ctx, &pair, |haystack, needle| {
            index_result(with_element!(width, E => {
                sequence_position::<E>(haystack, needle, direction)
            }))
        })
    };
    match computed {
        Ok(value) => {
            ctx.push_i32(value);
            StepResult::Continue
        }
        Err(step) => step,
    }
}

fn sequence_compare_to<'gc, T: SpanIntrinsicHost<'gc>>(ctx: &mut T, width: usize) -> StepResult {
    let pair = pop_sequence_pair(ctx, width);
    let computed = with_pair_data(
        &*ctx,
        &pair,
        |first, second| with_element!(width, E => sequence_compare::<E>(first, second)),
    );
    match computed {
        Ok(value) => {
            ctx.push_i32(value);
            StepResult::Continue
        }
        Err(step) => step,
    }
}

#[dotnet_intrinsic("static int System.SpanHelpers::IndexOf(ref char, int, ref char, int)")]
pub fn intrinsic_span_helpers_index_of_char_sequence<'gc, T: SpanIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    sequence_search(ctx, size_of::<u16>(), Direction::First)
}

#[dotnet_intrinsic("static int System.SpanHelpers::LastIndexOf(ref char, int, ref char, int)")]
pub fn intrinsic_span_helpers_last_index_of_char_sequence<'gc, T: SpanIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    sequence_search(ctx, size_of::<u16>(), Direction::Last)
}

#[dotnet_intrinsic("static int System.SpanHelpers::IndexOf(ref byte, int, ref byte, int)")]
pub fn intrinsic_span_helpers_index_of_byte_sequence<'gc, T: SpanIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    sequence_search(ctx, size_of::<u8>(), Direction::First)
}

#[dotnet_intrinsic("static int System.SpanHelpers::LastIndexOf(ref byte, int, ref byte, int)")]
pub fn intrinsic_span_helpers_last_index_of_byte_sequence<'gc, T: SpanIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    sequence_search(ctx, size_of::<u8>(), Direction::Last)
}

#[dotnet_intrinsic(
    "static int System.SpanHelpers::SequenceCompareTo(ref char, int, ref char, int)"
)]
pub fn intrinsic_span_helpers_sequence_compare_to_char<'gc, T: SpanIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    sequence_compare_to(ctx, size_of::<u16>())
}

#[dotnet_intrinsic(
    "static int System.SpanHelpers::SequenceCompareTo(ref byte, int, ref byte, int)"
)]
pub fn intrinsic_span_helpers_sequence_compare_to_byte<'gc, T: SpanIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    sequence_compare_to(ctx, size_of::<u8>())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chars(text: &str) -> Vec<u8> {
        text.encode_utf16().flat_map(u16::to_ne_bytes).collect()
    }

    fn query(values: &[u16], accept: Accept) -> ValueQuery {
        let mut needles = [0u64; MAX_NEEDLES];
        for (slot, value) in needles.iter_mut().zip(values) {
            *slot = u64::from(*value);
        }
        ValueQuery {
            needles,
            count: values.len(),
            accept,
        }
    }

    #[test]
    fn value_search_finds_first_and_last() {
        let text = chars("abcabc");
        let b = query(&[u16::from(b'b')], Accept::AnyOf);
        assert_eq!(b.position::<u16>(&text, Direction::First), Some(1));
        assert_eq!(b.position::<u16>(&text, Direction::Last), Some(4));
        assert_eq!(b.count::<u16>(&text), 2);
        let missing = query(&[u16::from(b'z')], Accept::AnyOf);
        assert_eq!(missing.position::<u16>(&text, Direction::First), None);
    }

    #[test]
    fn value_search_any_and_except() {
        let text = chars("aabca");
        let values = [u16::from(b'a'), u16::from(b'b')];
        let any = query(&values, Accept::AnyOf);
        assert_eq!(any.position::<u16>(&text, Direction::Last), Some(4));
        let except = query(&values, Accept::NoneOf);
        assert_eq!(except.position::<u16>(&text, Direction::First), Some(3));
        assert_eq!(except.position::<u16>(&text, Direction::Last), Some(3));
    }

    #[test]
    fn operand_bits_truncate_sign_extended_values() {
        // A `short` of -1 arrives sign-extended; a `ushort` of 0xFFFF arrives zero-extended.
        assert_eq!(operand_bits(&StackValue::Int32(-1), 2), Some(0xFFFF));
        assert_eq!(operand_bits(&StackValue::Int32(0xFFFF), 2), Some(0xFFFF));
        assert_eq!(operand_bits(&StackValue::Int32(-1), 1), Some(0xFF));
        assert_eq!(operand_bits(&StackValue::Int64(-1), 8), Some(u64::MAX));
        assert_eq!(operand_bits(&StackValue::NativeFloat(1.0), 8), None);
    }

    #[test]
    fn sequence_position_respects_element_alignment() {
        // Bytes 'b','\0','c','\0' also occur at an odd byte offset in "\u{6200}\u{6300}";
        // only whole-element offsets count.
        let haystack: Vec<u8> = [0x6100u16, 0x6200, 0x0063, 0x0062, 0x0063]
            .into_iter()
            .flat_map(u16::to_ne_bytes)
            .collect();
        let needle = chars("bc");
        assert_eq!(
            sequence_position::<u16>(&haystack, &needle, Direction::First),
            Some(3)
        );
        assert_eq!(
            sequence_position::<u16>(&chars("abcabc"), &needle, Direction::Last),
            Some(4)
        );
        assert_eq!(
            sequence_position::<u16>(&chars("ab"), &chars("abc"), Direction::First),
            None
        );
    }

    #[test]
    fn sequence_compare_matches_corelib() {
        assert_eq!(sequence_compare::<u16>(&chars("abc"), &chars("abd")), -1);
        assert_eq!(sequence_compare::<u16>(&chars("b"), &chars("a")), 1);
        assert_eq!(sequence_compare::<u16>(&chars("abc"), &chars("ab")), 1);
        assert_eq!(sequence_compare::<u16>(&chars("ab"), &chars("abcd")), -2);
        assert_eq!(sequence_compare::<u16>(&chars(""), &chars("")), 0);
        assert_eq!(sequence_compare::<u8>(&[200], &[10]), 190);
    }
}
