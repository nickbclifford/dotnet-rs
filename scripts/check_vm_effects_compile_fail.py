#!/usr/bin/env python3
"""Check native effects and FieldType compile-fail contracts against rustc diagnostics."""

import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
SOURCE = ROOT / "crates/dotnet-vm-ops/src/effects.rs"
BORROW_CODES = {"E0373", "E0499", "E0502", "E0505", "E0521", "E0597", "E0716"}
COMPILE_FAIL_FENCE = re.compile(
    r"^/// ```compile_fail(?P<annotations>(?:,[A-Za-z0-9_-]+)*)\r?\n"
    r"(?P<code>.*?)^/// ```[ \t]*$",
    re.M | re.S,
)


def compile_project(project, code, env):
    (project / "src/lib.rs").write_text(code + "\n")
    return subprocess.run(
        ["cargo", "check", "--manifest-path", str(project / "Cargo.toml"),
         "--message-format=json"],
        env=env,
        text=True,
        capture_output=True,
    )


def compiler_errors(stdout):
    errors = []
    for line in stdout.splitlines():
        message = json.loads(line)
        if message.get("reason") == "compiler-message":
            diagnostic = message["message"]
            if diagnostic["level"] == "error":
                errors.append(diagnostic)
    return errors


def main():
    arguments = sys.argv[1:]
    field_types = arguments[:1] == ["field-types"]
    if field_types:
        arguments = arguments[1:]
    if arguments not in ([], ["multithreading"]):
        raise SystemExit("usage: check_vm_effects_compile_fail.py [field-types] [multithreading]")
    feature = 'features = ["multithreading"]' if arguments else ""
    source = ROOT / "crates/dotnet-value/src/layout.rs" if field_types else SOURCE
    text = source.read_text()
    blocks = list(COMPILE_FAIL_FENCE.finditer(text))
    if not blocks:
        raise SystemExit("found no compile-fail examples")
    with tempfile.TemporaryDirectory(prefix="vm-effects-doctest-") as temp:
        project = Path(temp)
        (project / "src").mkdir()
        shutil.copyfile(ROOT / "Cargo.lock", project / "Cargo.lock")
        (project / "Cargo.toml").write_text(f'''[package]
name = "vm-effects-doctest-probe"
version = "0.0.0"
edition = "2024"

[workspace]

[dependencies]
dotnet-vm-ops = {{ path = "{ROOT / 'crates/dotnet-vm-ops'}", default-features = false, {feature} }}
dotnet-value = {{ path = "{ROOT / 'crates/dotnet-value'}", default-features = false, {feature} }}
''')
        env = os.environ.copy()
        env.setdefault("CARGO_TARGET_DIR", str(ROOT / "target"))

        positive_control = """\
use dotnet_value::StackValue;
use dotnet_vm_ops::effects::{NativeBackendFamily, NativeFamilyOperation, NativeFuture,
    NativeOperationRoots, RootedValue, VmAccess, VmEffects};

struct RootScalar;
impl<F: NativeBackendFamily> NativeFamilyOperation<F> for RootScalar {
    type Output = RootedValue;
    fn run<'a, 'b, 'gc>(
        self, _: &mut F::Backend<'a, 'b, 'gc>, roots: NativeOperationRoots<'_, 'gc>,
    ) -> Self::Output where 'gc: 'b, 'b: 'a {
        roots.root(StackValue::Int32(1)).unwrap()
    }
}

fn use_typed_access<F: NativeBackendFamily>(vm: &mut VmAccess<'_>) {
    let _ = vm.with_family::<F, _>(RootScalar);
}
fn use_effects(_: Option<VmEffects>) {}
fn use_future(_: Option<NativeFuture>) {}
"""
        if field_types:
            positive_control = """\
use dotnet_value::{ObjectRef, layout::FieldType};

fn permitted_read(bytes: &[u8]) -> ObjectRef<'static> {
    unsafe { <ObjectRef<'static> as FieldType>::read_from(bytes) }
}
fn builtin_write(value: i32, bytes: &mut [u8]) { value.write_to(bytes); }
"""
        result = compile_project(project, positive_control, env)
        if result.returncode != 0:
            print("positive control: expected the facade types to compile", file=sys.stderr)
            print(result.stdout + result.stderr, file=sys.stderr)
            raise SystemExit(1)
        print("positive control: facade types compile")

        for index, block in enumerate(blocks, 1):
            code = "\n".join(
                line.removeprefix("/// ").removeprefix("///")
                for line in block["code"].splitlines()
            )
            if field_types:
                # Match rustdoc's item/statement context for these standalone examples.
                code = "fn main() {\n" + code + "\n}\n"
            result = compile_project(project, code, env)
            errors = compiler_errors(result.stdout)
            annotated_codes = {
                annotation
                for annotation in block["annotations"].split(",")
                if re.fullmatch(r"E\d{4}", annotation)
            }
            if field_types and not annotated_codes:
                raise SystemExit(f"FieldType example {index} must name its expected diagnostic")

            def is_borrow_error(error):
                code = error.get("code")
                if code:
                    return code["code"] in BORROW_CODES
                return bool(re.search(r"lifetime|borrow", error["message"], re.I))

            if annotated_codes:
                actual_codes = {
                    (error.get("code") or {}).get("code") for error in errors
                }
                expected_errors = (
                    result.returncode != 0
                    and bool(errors)
                    and actual_codes == annotated_codes
                    and all(error.get("code") for error in errors)
                )
                expectation = "compiler error(s) " + ", ".join(sorted(annotated_codes))
            else:
                expected_errors = (
                    result.returncode != 0
                    and bool(errors)
                    and all(map(is_borrow_error, errors))
                )
                expectation = "only lifetime/borrow errors"

            if not expected_errors:
                print(f"example {index}: expected {expectation}", file=sys.stderr)
                print(result.stdout + result.stderr, file=sys.stderr)
                raise SystemExit(1)
            print(f"example {index}: " + "; ".join(e["message"] for e in errors))
    print(f"validated {len(blocks)} compile-fail examples")


if __name__ == "__main__":
    main()
