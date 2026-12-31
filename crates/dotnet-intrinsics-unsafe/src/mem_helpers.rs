use dotnet_vm_data::StepResult;

/// Fills `total_count` bytes in one step.
///
/// # Safety
/// The destination must be valid for `total_count` bytes by the intrinsic contract.
pub(crate) unsafe fn fill_one_chunk(dst: *mut u8, total_count: usize, value: u8) -> StepResult {
    if total_count != 0 {
        // SAFETY: F10.RawMemoryAccessValid — the caller proved the destination range.
        unsafe { dotnet_simd::fill_raw(dst, total_count, value) };
    }
    StepResult::Continue
}
