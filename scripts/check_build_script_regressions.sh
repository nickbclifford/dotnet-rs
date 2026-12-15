#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

# Keep probe clean builds isolated from the workspace target and its perf artifacts.
CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT_DIR/target}/build-script-probes"
export CARGO_TARGET_DIR

LOG_DIR="${TMPDIR:-/tmp}/dotnet-rs-build-script-probes"
mkdir -p "$LOG_DIR"

fail() {
    echo "ERROR: $*" >&2
    exit 1
}

log_step() {
    echo
    echo "==> $*"
}

require_cmd() {
    command -v "$1" >/dev/null 2>&1 || fail "required command not found: $1"
}

print_log_excerpt() {
    local log_file="$1"
    echo "---- tail: $log_file ----" >&2
    if [[ -f "$log_file" ]]; then
        tail -n 200 "$log_file" >&2
    else
        echo "(missing log file)" >&2
    fi
    echo "-------------------------" >&2
}

run_logged() {
    local log_file="$1"
    shift
    if ! "$@" >"$log_file" 2>&1; then
        print_log_excerpt "$log_file"
        fail "command failed: $* (see $log_file)"
    fi
}

assert_vm_rerun_marker_present() {
    local log_file="$1"
    local label="$2"
    if rg -n 'Dirty dotnet-vm .*src/intrinsics' "$log_file" >/dev/null; then
        return
    fi
    if rg -n 'build/dotnet-vm-.*/build-script-build' "$log_file" >/dev/null; then
        return
    fi
    print_log_excerpt "$log_file"
    fail "${label}-file rerun marker missing in $log_file"
}

support_dll_path() {
    find "$CARGO_TARGET_DIR" -path '*/build/dotnet-assemblies-*/out/support.dll' -type f | head -n1
}

assert_generated_support_slot_artifacts() {
    local dll_path="$1"
    local out_dir
    out_dir="$(dirname "$dll_path")"
    local rust_slots="$out_dir/support_slots.rs"
    local csharp_slots="$out_dir/support-generated/RuntimeSlotId.g.cs"

    [[ -f "$rust_slots" ]] || fail "generated Rust slot descriptors missing at $rust_slots"
    [[ -f "$csharp_slots" ]] || fail "generated C# runtime-slot enum missing at $csharp_slots"
    rg -q 'pub enum RuntimeSlotId' "$rust_slots" \
        || fail "generated Rust slot IDs missing from $rust_slots"
    rg -q 'RuntimeTypeHandleValue = 1' "$rust_slots" \
        || fail "generated Rust slot IDs have unexpected contents in $rust_slots"
    rg -q 'internal enum RuntimeSlotId' "$csharp_slots" \
        || fail "generated C# runtime-slot enum missing from $csharp_slots"
    rg -q 'ReadOnlySpanLength = 21' "$csharp_slots" \
        || fail "generated C# slot IDs have unexpected contents in $csharp_slots"
}

assert_no_dotnet_invocations() (
    local log_file="$1"
    shift
    local guard_dir status=0
    guard_dir="$(mktemp -d)"
    trap 'rm -rf -- "$guard_dir"' EXIT
    cat > "$guard_dir/dotnet" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$*" >> "$DOTNET_INVOCATION_LOG"
exit 86
EOF
    chmod +x "$guard_dir/dotnet"
    PATH="$guard_dir:$PATH" DOTNET_INVOCATION_LOG="$guard_dir/invocations" \
        "$@" 2>&1 | tee "$log_file" || status=$?
    if [[ -f "$guard_dir/invocations" ]]; then
        cat "$guard_dir/invocations" >&2
        fail "unexpected dotnet invocation during guarded build (see $log_file)"
    fi
    [[ $status == 0 ]] || fail "guarded build exited $status (see $log_file)"
)

assert_clippy_skips_dotnet() {
    local log_file="$LOG_DIR/clippy-clean.log"
    log_step "Probe 1/4: clean clippy should skip dotnet/MSBuild invocation paths"
    cargo clean
    assert_no_dotnet_invocations "$log_file" cargo clippy --workspace --all-targets
}

assert_skip_toggle_invalidates_support_build() {
    local skip_log="$LOG_DIR/assemblies-skip.log"
    local noskip_log="$LOG_DIR/assemblies-noskip-after-skip.log"
    local dll_path=""
    local size=""

    log_step "Probe 2/4: DOTNET_SKIP_BUILD toggle must invalidate dotnet-assemblies output"
    cargo clean
    DOTNET_SKIP_BUILD=1 cargo build -p dotnet-assemblies 2>&1 | tee "$skip_log"

    dll_path="$(support_dll_path)"
    [[ -n "$dll_path" ]] || fail "support.dll was not produced under skip mode"
    size="$(stat -c%s "$dll_path")"
    [[ "$size" == "0" ]] || fail "expected stub support.dll size 0 in skip mode, got $size at $dll_path"
    assert_generated_support_slot_artifacts "$dll_path"

    cargo build -p dotnet-assemblies -vv 2>&1 | tee "$noskip_log"
    rg -n 'env variable DOTNET_SKIP_BUILD changed' "$noskip_log" >/dev/null \
        || fail "missing DOTNET_SKIP_BUILD env invalidation marker in -vv log ($noskip_log)"

    dll_path="$(support_dll_path)"
    [[ -n "$dll_path" ]] || fail "support.dll missing after non-skip rebuild"
    size="$(stat -c%s "$dll_path")"
    [[ "$size" -gt 0 ]] || fail "expected non-empty support.dll after unsetting skip, got $size at $dll_path"
    assert_generated_support_slot_artifacts "$dll_path"
}

assert_vm_directory_rerun_invalidation() {
    local baseline_log="$LOG_DIR/vm-rerun-baseline.log"
    local add_log="$LOG_DIR/vm-rerun-add.log"
    local remove_log="$LOG_DIR/vm-rerun-remove.log"
    # Keep the tracked __rerun_probe.rs fixture intact; this distinct temporary
    # filename exercises the same watched directory add/remove behavior.
    local probe_file="crates/dotnet-vm/src/intrinsics/.build_script_rerun_probe.rs"
    local probe_dir
    probe_dir="$(dirname "$probe_file")"

    log_step "Probe 3/4: dotnet-vm rerun-if-changed should retrigger on add/remove under watched root"
    cargo clean
    run_logged "$baseline_log" cargo build -p dotnet-vm --no-default-features -vv

    rm -f "$probe_file"
    cat >"$probe_file" <<'EOF'
// Temporary probe file for build-script invalidation test.
EOF
    sleep 1
    touch "$probe_dir"

    run_logged "$add_log" cargo build -p dotnet-vm --no-default-features -vv
    assert_vm_rerun_marker_present "$add_log" "add"

    rm -f "$probe_file"
    sleep 1
    touch "$probe_dir"

    run_logged "$remove_log" cargo build -p dotnet-vm --no-default-features -vv
    assert_vm_rerun_marker_present "$remove_log" "remove"
}

# Compile actual scanned handlers, including an external-crate selector with generic host bounds.
assert_async_intrinsic_wiring() (
    set -euo pipefail
    local root="crates/dotnet-intrinsics-string/src"
    local lib="$root/lib.rs" probe="$root/async_build_probe.rs"
    local conflict="crates/dotnet-vm/src/intrinsics/.async_selector_conflict.rs"
    local backup test_backup vm_backup test_file="crates/dotnet-vm/src/native_substring_tests.rs"
    local vm_lib="crates/dotnet-vm/src/intrinsics/mod.rs" vm_probe="crates/dotnet-vm/src/intrinsics/async_nested_probe.rs"
    backup="$(mktemp)"
    test_backup="$(mktemp)"
    vm_backup="$(mktemp)"
    cp "$test_file" "$test_backup"
    cp "$vm_lib" "$vm_backup"
    [[ ! -e "$probe" && ! -e "$conflict" && ! -e "$vm_probe" ]] || fail "async probe path already exists"
    cp "$lib" "$backup"
    trap 'cp "$backup" "$lib"; cp "$test_backup" "$test_file"; cp "$vm_backup" "$vm_lib"; rm -f "$probe" "$conflict" "$vm_probe" "$backup" "$test_backup" "$vm_backup"' EXIT

    log_step "Probe 4/4: async intrinsic scanner, selector and dispatch wiring"
    run_logged "$LOG_DIR/async-baseline.log" cargo build -p dotnet-vm --no-default-features
    local generated
    generated="$(find "$CARGO_TARGET_DIR/debug/build" -path '*/out/intrinsics_dispatch.rs' -printf '%T@ %p\n' | sort -nr | head -1 | cut -d' ' -f2-)"
    sed -n '/pub fn dispatch_method_intrinsic/,/^}/p' "$generated" > "$LOG_DIR/async-baseline-arms"

    printf '\npub mod async_build_probe;\n' >> "$lib"
    printf '\nmod async_nested_probe;\n' >> "$vm_lib"
    cat > "$vm_probe" <<'EOF'
use crate::{StepResult, stack::ops::VesOps};
use dotnet_macros::dotnet_intrinsic;
use dotnet_types::{generics::GenericLookup, members::MethodDescription};
use dotnetdll::prelude::MethodMemberIndex;

#[dotnet_intrinsic("static void DotnetRs.AsyncProbe::Nested()")]
pub fn nested<'gc, T: VesOps<'gc>>(ctx: &mut T, method: MethodDescription, generics: &GenericLookup) -> StepResult {
    let index = method.parent.definition().methods.iter().position(|m| m.name == "Unselected").unwrap();
    let target = MethodDescription::new(method.parent.clone(), method.parent_generics.clone(), method.resolution(), MethodMemberIndex::Method(index));
    ctx.redirect_method(target, generics.clone())
}
EOF
    cat > "$probe" <<'EOF'
use dotnet_macros::dotnet_intrinsic;
use dotnet_types::{generics::GenericLookup, members::MethodDescription};
use dotnet_vm_ops::effects::{NativeInvocation, NativeOperandView, NativeResult, NativeSelection, VmEffects};
use crate::IntrinsicStringHost;

#[cfg(any())]
fn choose() {}
#[cfg_attr(all(), cfg(any()))]
fn sync() {}
pub fn sync<'gc, T: IntrinsicStringHost<'gc>>(
    _ctx: &mut T, _method: MethodDescription, _generics: &GenericLookup,
) -> dotnet_vm_data::StepResult { dotnet_vm_data::StepResult::Continue }
pub fn choose<'gc, T: IntrinsicStringHost<'gc>>(
    _ctx: &T, _operands: NativeOperandView<'_, 'gc>, _method: &MethodDescription, _generics: &GenericLookup,
) -> NativeSelection {
    NativeSelection::Async(NativeInvocation { start: 0, length: 0, parameter_count: 0 })
}
#[dotnet_intrinsic("static void DotnetRs.AsyncProbe::First()", select = self::choose, fallback = self::sync)]
#[dotnet_intrinsic("static void DotnetRs.AsyncProbe::Second(int)", select = self::choose, fallback = self::sync)]
pub async fn selected(mut fx: VmEffects) -> NativeResult { fx.yield_now().await?; Ok(()) }
#[dotnet_intrinsic("static void DotnetRs.AsyncProbe::Unselected()", fallback = self::sync)]
pub async fn unselected(mut fx: VmEffects) -> NativeResult { fx.yield_now().await?; Ok(()) }
#[dotnet_intrinsic("static void DotnetRs.AsyncProbe::BodyOnly()")]
pub async fn body_only(mut fx: VmEffects) -> NativeResult { fx.yield_now().await?; Ok(()) }
#[dotnet_intrinsic("static void DotnetRs.AsyncProbe::SelectorOnly()", select = self::choose)]
pub async fn selector_only(mut fx: VmEffects) -> NativeResult { fx.yield_now().await?; Ok(()) }
#[dotnet_intrinsic("static void DotnetRs.AsyncProbe::WithArg(int)", fallback = self::sync)]
pub async fn routed_static(mut fx: VmEffects) -> NativeResult {
    fx.yield_now().await?; fx.vm().await?.discard_scalars(1)?; Ok(())
}
#[dotnet_intrinsic("void DotnetRs.AsyncProbe::Virtual(int)", fallback = self::sync)]
pub async fn routed_instance(mut fx: VmEffects) -> NativeResult {
    fx.yield_now().await?; let mut vm = fx.vm().await?; vm.discard_scalars(1)?; vm.pop_object()?; Ok(())
}
EOF
    cat scripts/tests/async_dispatch_probe.rs >> "$test_file"
    for config in st mt; do
        local -a features=(--no-default-features)
        [[ "$config" == st ]] || features+=(--features multithreading)
        run_logged "$LOG_DIR/async-$config.log" cargo build -p dotnet-vm "${features[@]}"
        generated="$(find "$CARGO_TARGET_DIR/debug/build" -path '*/out/intrinsics_dispatch.rs' -printf '%T@ %p\n' | sort -nr | head -1 | cut -d' ' -f2-)"
        rg -q 'Some\(dotnet_intrinsics_string::async_build_probe::selected_native_selector\)' "$generated" || fail "missing selected wiring ($config)"
        [[ "$(grep -c 'fn selector().*Some(dotnet_intrinsics_string::async_build_probe::selected_native_selector)' "$generated")" == 2 ]] || fail "expected two selector providers ($config)"
        [[ "$(grep -A1 'for NativeSelector_DotnetRs_AsyncProbe_' "$generated" | grep -c 'fn selector().*{ None }')" == 4 ]] || fail "expected four unselected providers ($config)"
        [[ "$(grep -A2 'for NativeSelector_DotnetRs_AsyncProbe_' "$generated" | grep -c 'fn fallback().*{ None }')" == 2 ]] || fail "expected two absent fallback providers ($config)"
        [[ "$(grep -c 'fn fallback().*async_build_probe::.*_native_fallback' "$generated")" == 5 ]] || fail "expected five fallback providers ($config)"
        [[ "$(grep -c '=> dotnet_intrinsics_string::async_build_probe::selected_native_entry' "$generated")" == 2 ]] || fail "expected two selected arms ($config)"
        rg -q 'unselected_native_entry::<T, NativeSelector_.*>\(ctx, method, generics, _mode\)' "$generated" || fail "missing unselected wiring ($config)"
        sed -n '/pub fn dispatch_method_intrinsic/,/^}/p' "$generated" | grep -v 'DotnetRs_AsyncProbe_' > "$LOG_DIR/async-$config-arms"
        cmp "$LOG_DIR/async-baseline-arms" "$LOG_DIR/async-$config-arms" || fail "existing dispatch arms changed ($config)"
        # The summary is parsed below, so keep CI's CARGO_TERM_COLOR=always out of it.
        run_logged "$LOG_DIR/async-dispatch-$config.log" cargo nextest run --color never -p dotnet-vm "${features[@]}" async_probe_
        rg -q '2 tests run: 2 passed' "$LOG_DIR/async-dispatch-$config.log" || fail "async dispatch probe did not pass both tests ($config)"
    done

    # The unreferenced source is scanned by build.rs but never compiled as a module.
    cat > "$conflict" <<'EOF'
#[dotnet_intrinsic("static void DotnetRs.AsyncConflict::First()", select = one, fallback = sync)]
#[dotnet_intrinsic("static void DotnetRs.AsyncConflict::Second()", select = two, fallback = sync)]
async fn conflict(_fx: VmEffects) -> NativeResult { unreachable!() }
EOF
    for case in different missing; do
        if [[ "$case" == missing ]]; then
            sed -i 's/, select = two//' "$conflict"
        fi
        if cargo build -p dotnet-vm --no-default-features >"$LOG_DIR/async-conflict-$case.log" 2>&1; then
            fail "$case selector mismatch accepted by scanner"
        fi
        grep -Fq "$(basename "$conflict"): crate::intrinsics::$(basename "$conflict" .rs)::conflict: intrinsic annotations must name the same selector" "$LOG_DIR/async-conflict-$case.log" || { print_log_excerpt "$LOG_DIR/async-conflict-$case.log"; fail "missing scanner conflict diagnostic ($case)"; }
    done
    for case in different missing; do
        cat > "$conflict" <<'EOF'
#[dotnet_intrinsic("static void DotnetRs.AsyncConflict::First()", fallback = one)]
#[dotnet_intrinsic("static void DotnetRs.AsyncConflict::Second()", fallback = two)]
async fn conflict(_fx: VmEffects) -> NativeResult { unreachable!() }
EOF
        local diagnostic='intrinsic annotations must name the same fallback'
        if [[ "$case" == missing ]]; then
            sed -i 's/, fallback = two//' "$conflict"
        fi
        if cargo build -p dotnet-vm --no-default-features >"$LOG_DIR/async-fallback-$case.log" 2>&1; then
            fail "$case fallback accepted by scanner"
        fi
        rg -q "$diagnostic" "$LOG_DIR/async-fallback-$case.log" || { print_log_excerpt "$LOG_DIR/async-fallback-$case.log"; fail "missing scanner fallback diagnostic ($case)"; }
    done

    assert_scanner_failure() {
        local config="$1" case="$2" context="$3" diagnostic="$4"
        local -a features=(--no-default-features)
        [[ "$config" == st ]] || features+=(--features multithreading)
        local log="$LOG_DIR/scanner-$config-$case.log"
        if cargo build -p dotnet-vm "${features[@]}" >"$log" 2>&1; then
            fail "scanner accepted $case ($config)"
        fi
        grep -Fq "$(basename "$conflict"): crate::intrinsics::$(basename "$conflict" .rs)::$context: $diagnostic" "$log" || {
            print_log_excerpt "$log"; fail "missing scanner context or diagnostic for $case ($config)";
        }
    }

    for config in st mt; do
        for case in unknown duplicate; do
            local option='unknown = target'
            local diagnostic='expected `select` or `fallback`'
            if [[ "$case" == duplicate ]]; then
                option='fallback = sync, fallback = other'
                diagnostic='duplicate intrinsic option'
            fi
            cat > "$conflict" <<EOF
#[dotnet_intrinsic("static void DotnetRs.Probe::Run()", $option)]
async fn handler(_fx: VmEffects) -> NativeResult { unreachable!() }
EOF
            assert_scanner_failure "$config" "$case" handler "$diagnostic"
        done

        for case in first-select first-fallback second-select second-fallback; do
            local first='' second=''
            case "$case" in
                first-select) first=', select = choose' ;;
                first-fallback) first=', fallback = sync' ;;
                second-select) second=', select = choose' ;;
                second-fallback) second=', fallback = sync' ;;
            esac
            cat > "$conflict" <<EOF
#[dotnet_intrinsic("static void DotnetRs.Probe::First()"$first)]
#[dotnet_intrinsic("static void DotnetRs.Probe::Second()"$second)]
fn handler() {}
EOF
            assert_scanner_failure "$config" "$case" handler 'select and fallback require an async intrinsic'
        done

        for case in selector fallback; do
            local declarations='fn choose() {}
pub fn sync() {}'
            local target='selector `choose`'
            if [[ "$case" == fallback ]]; then
                declarations='pub fn choose() {}
pub(crate) fn sync() {}'
                target='fallback `sync`'
            fi
            printf '%b\n' "$declarations" > "$conflict"
            cat >> "$conflict" <<'EOF'
#[dotnet_intrinsic("static void DotnetRs.Probe::Run()", select = choose, fallback = self::sync)]
async fn handler(_fx: VmEffects) -> NativeResult { unreachable!() }
EOF
            assert_scanner_failure "$config" "$case" handler "$target must be public for the generated re-export"
        done

        for attribute in dotnet_intrinsic dotnet_macros::dotnet_intrinsic; do
            cat > "$conflict" <<EOF
mod outer { mod inner {
    #[$attribute("static void DotnetRs.Probe::Run()", fallback = sync)]
    async fn handler(_fx: VmEffects) -> NativeResult { unreachable!() }
} }
EOF
            assert_scanner_failure "$config" inline 'outer::inner::handler' 'async intrinsic inside an inline module is not scanned'
        done
    done
    rm "$conflict"

    # Paths outside this source file are resolved by rustc, not the scanner.
    cp "$probe" "$LOG_DIR/async-public-probe.rs"
    for case in selector fallback; do
        cp "$LOG_DIR/async-public-probe.rs" "$probe"
        if [[ "$case" == selector ]]; then
            printf '\nmod hidden { pub(super) use super::choose as target; }\n' >> "$probe"
            sed -i 's/select = self::choose/select = self::hidden::target/g' "$probe"
        else
            printf '\nmod hidden { pub(super) use super::sync as target; }\n' >> "$probe"
            sed -i 's/fallback = self::sync/fallback = self::hidden::target/g' "$probe"
        fi
        local log="$LOG_DIR/async-private-$case.log"
        if cargo build -p dotnet-vm --no-default-features >"$log" 2>&1; then
            fail "non-public cross-module $case accepted"
        fi
        grep -Eq 'error\[E0364\].*(only public within the crate|private)' "$log" || {
            print_log_excerpt "$log"; fail "missing compiler visibility diagnostic for $case";
        }
    done
    cp "$LOG_DIR/async-public-probe.rs" "$probe"
)

main() {
    require_cmd cargo
    require_cmd dotnet
    require_cmd rg
    require_cmd stat
    require_cmd find
    require_cmd tee

    assert_clippy_skips_dotnet
    assert_skip_toggle_invalidates_support_build
    assert_vm_directory_rerun_invalidation
    assert_async_intrinsic_wiring

    log_step "Build-script regression probes passed"
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
    main "$@"
fi
