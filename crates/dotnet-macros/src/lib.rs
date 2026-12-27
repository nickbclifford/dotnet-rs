//! # dotnet-macros
//!
//! Procedural macros for the dotnet-rs VM.
//! Includes `#[dotnet_intrinsic]` for BCL methods and `#[dotnet_instruction]` for CIL instructions.
extern crate proc_macro;

use dotnet_macros_core::{
    InstructionMapping, IntrinsicArgs, ParsedInstruction, ParsedSignature, expand_trait_aliases,
    validate_intrinsic_options,
};
use proc_macro::TokenStream;
use quote::quote;
use std::{
    collections::hash_map::DefaultHasher,
    hash::{Hash, Hasher},
};
use syn::{ItemFn, LitStr, parse_macro_input};

/// Returns the `BaseType` discriminator used by generated intrinsic filters.
///
/// This intentionally only recognizes primitive/base-shape aliases that can be
/// matched directly from signature metadata. `ParsedSignature` normalizes the C# keywords
/// (`byte`, `long`, ...) to the `BaseType` names (`UInt8`, `Int64`, ...), so those names must be
/// accepted here too: a name missing from this table silently disables that parameter's check. More complex shapes (arrays,
/// generics, refs, user types, etc.) are left to runtime intrinsic handlers.
fn match_primitive(type_name: &str) -> Option<proc_macro2::TokenStream> {
    match type_name {
        "bool" | "Boolean" | "System.Boolean" => Some(quote! { BaseType::<MethodType>::Boolean }),
        "char" | "Char" | "System.Char" => Some(quote! { BaseType::<MethodType>::Char }),
        "sbyte" | "SByte" | "Int8" | "System.SByte" => {
            Some(quote! { BaseType::<MethodType>::Int8 })
        }
        "byte" | "Byte" | "UInt8" | "System.Byte" => Some(quote! { BaseType::<MethodType>::UInt8 }),
        "short" | "Int16" | "System.Int16" => Some(quote! { BaseType::<MethodType>::Int16 }),
        "ushort" | "UInt16" | "System.UInt16" => Some(quote! { BaseType::<MethodType>::UInt16 }),
        "int" | "Int32" | "System.Int32" => Some(quote! { BaseType::<MethodType>::Int32 }),
        "uint" | "UInt32" | "System.UInt32" => Some(quote! { BaseType::<MethodType>::UInt32 }),
        "long" | "Int64" | "System.Int64" => Some(quote! { BaseType::<MethodType>::Int64 }),
        "ulong" | "UInt64" | "System.UInt64" => Some(quote! { BaseType::<MethodType>::UInt64 }),
        "float" | "Single" | "System.Single" | "Float32" => {
            Some(quote! { BaseType::<MethodType>::Float32 })
        }
        "double" | "Double" | "System.Double" | "Float64" => {
            Some(quote! { BaseType::<MethodType>::Float64 })
        }
        "string" | "String" | "System.String" => Some(quote! { BaseType::<MethodType>::String }),
        "object" | "Object" | "System.Object" => Some(quote! { BaseType::<MethodType>::Object }),
        "IntPtr" | "System.IntPtr" => Some(quote! { BaseType::<MethodType>::IntPtr }),
        "UIntPtr" | "System.UIntPtr" => Some(quote! { BaseType::<MethodType>::UIntPtr }),
        _ => None,
    }
}

fn generate_intrinsic_filter_fn(
    func_name: &syn::Ident,
    parsed: &ParsedSignature,
) -> proc_macro2::TokenStream {
    let normalized_sig = parsed.normalized();

    // Calculate hash for unique filter name
    let mut hasher = DefaultHasher::new();
    normalized_sig.hash(&mut hasher);
    let sig_hash = hasher.finish();

    // Generate filter checks
    let param_checks = parsed.parameters.iter().enumerate().map(|(i, p)| {
        if let Some(base_type) = match_primitive(p) {
            quote! {
                // Check if parameter matches Expected Type.
                {
                    use dotnetdll::prelude::*;
                    let Some(param) = method.signature().parameters.get(#i) else { return false; };
                    match &param.1 {
                        ParameterType::Value(MethodType::Base(b)) => {
                            match b.as_ref() {
                                BaseType::ValuePointer(_, _) => {
                                    if !matches!(#base_type, BaseType::IntPtr | BaseType::UIntPtr) { return false; }
                                }
                                BaseType::Type { .. } => {
                                    // IntPtr is a struct in .NET Core
                                    if !matches!(#base_type, BaseType::IntPtr | BaseType::UIntPtr) { return false; }
                                }
                                b_val => if !matches!(b_val, #base_type) { return false; }
                            }
                        }
                        ParameterType::Ref(MethodType::Base(b)) => {
                            if !matches!(b.as_ref(), #base_type) { return false; }
                        }
                        _ => return false,
                    }
                }
            }
        } else if let Some(base_type) = p.strip_suffix('&').and_then(match_primitive) {
            // A by-reference primitive (`ref char`, `byte&`). Without this check an overload
            // on `ref char` also claims its `ref byte` and `ref T` siblings, which share its key.
            quote! {
                {
                    use dotnetdll::prelude::*;
                    let Some(param) = method.signature().parameters.get(#i) else { return false; };
                    match &param.1 {
                        ParameterType::Ref(MethodType::Base(b)) => {
                            if !matches!(b.as_ref(), #base_type) { return false; }
                        }
                        _ => return false,
                    }
                }
            }
        } else {
            // Validation boundary: non-primitive signature shapes intentionally
            // do not emit macro-level checks. Intrinsic handlers/runtime helpers
            // own null/type/generic/byref validation for those arguments.
            quote! {}
        }
    });

    let filter_name = syn::Ident::new(
        &format!("{}_filter_{:x}", func_name, sig_hash),
        func_name.span(),
    );

    // A registration that writes method generics (`Name<T>`) claims only methods of that generic
    // arity. The registry key holds the parameter count alone, so without this a handler for
    // `Find<T>(T&, T, int)` also receives `Find<TValue, TNegator>(TValue&, TValue, int)`.
    let generic_arity_check = match parsed.method_generic_arity {
        0 => quote! {},
        arity => quote! {
            if method.method().generic_parameters.len() != #arity { return false; }
        },
    };

    quote! {
        pub fn #filter_name(method: &dotnet_types::members::MethodDescription) -> bool {
            #generic_arity_check
            #(#param_checks)*
            true
        }
    }
}

fn is_named_type(ty: &syn::Type, name: &str) -> bool {
    let syn::Type::Path(path) = ty else {
        return false;
    };
    path.qself.is_none()
        && path
            .path
            .segments
            .last()
            .is_some_and(|segment| segment.ident == name)
        && path
            .path
            .segments
            .iter()
            .all(|segment| matches!(segment.arguments, syn::PathArguments::None))
}

fn validate_async_intrinsic_signature(sig: &syn::Signature) -> syn::Result<()> {
    if sig.inputs.len() != 1 {
        return Err(syn::Error::new(
            sig.paren_token.span.join(),
            "async intrinsic requires exactly one `VmEffects` parameter",
        ));
    }
    match &sig.inputs[0] {
        syn::FnArg::Typed(param) if is_named_type(&param.ty, "VmEffects") => {}
        syn::FnArg::Typed(param) => {
            return Err(syn::Error::new_spanned(
                &param.ty,
                "async intrinsic parameter must be `VmEffects`",
            ));
        }
        receiver => {
            return Err(syn::Error::new_spanned(
                receiver,
                "async intrinsic parameter must be `VmEffects`",
            ));
        }
    }
    match &sig.output {
        syn::ReturnType::Type(_, ty) if is_named_type(ty, "NativeResult") => Ok(()),
        syn::ReturnType::Type(_, ty) => Err(syn::Error::new_spanned(
            ty,
            "async intrinsic return type must be `NativeResult`",
        )),
        syn::ReturnType::Default => Err(syn::Error::new_spanned(
            &sig.ident,
            "async intrinsic return type must be `NativeResult`",
        )),
    }
}

fn expand_intrinsic(
    args: IntrinsicArgs,
    mut func: ItemFn,
) -> syn::Result<proc_macro2::TokenStream> {
    let is_async = func.sig.asyncness.is_some();
    let mut annotations = vec![args];
    if is_async {
        let mut retained = Vec::new();
        for attr in func.attrs {
            if attr.path().is_ident("dotnet_intrinsic") {
                annotations.push(attr.parse_args()?);
            } else {
                retained.push(attr);
            }
        }
        func.attrs = retained;
    }
    validate_intrinsic_options(&annotations, is_async)?;
    if is_async {
        validate_async_intrinsic_signature(&func.sig)?;
    }
    let func_name = &func.sig.ident;
    let filters = annotations
        .iter()
        .map(|attr| {
            let parsed: ParsedSignature = syn::parse_str(&attr.signature.value())?;
            Ok(generate_intrinsic_filter_fn(func_name, &parsed))
        })
        .collect::<syn::Result<Vec<_>>>()?;
    let entry = if is_async {
        let entry_name = syn::Ident::new(&format!("{}_native_entry", func_name), func_name.span());
        let selector_alias = annotations[0].selector.as_ref().map(|selector| {
            let name = syn::Ident::new(&format!("{}_native_selector", func_name), func_name.span());
            quote! { #[doc(hidden)] pub use #selector as #name; }
        });
        let fallback_alias = annotations[0].fallback.as_ref().map(|fallback| {
            let name = syn::Ident::new(&format!("{}_native_fallback", func_name), func_name.span());
            quote! { #[doc(hidden)] pub use #fallback as #name; }
        });
        quote! {
            #selector_alias
            #fallback_alias
            #[doc(hidden)]
            pub fn #entry_name<'gc, T, S>(
                ctx: &mut T,
                method: dotnet_types::members::MethodDescription,
                generics: &dotnet_types::generics::GenericLookup,
                mode: dotnet_vm_ops::effects::NativeDispatchMode,
            ) -> dotnet_vm_data::StepResult
            where
                T: dotnet_vm_ops::effects::NativeIntrinsicHost<'gc>,
                S: dotnet_vm_ops::effects::NativeSelectorProvider<'gc, T>,
            {
                ctx.start_native(method, mode, generics, S::selector(), S::fallback(), |fx| Box::pin(#func_name(fx)))
            }
        }
    } else {
        quote! {}
    };
    Ok(quote! { #func #(#filters)* #entry })
}

/// Registers a synchronous or async native implementation for a managed method.
///
/// Async handlers must take one `VmEffects` argument and return `NativeResult`; they may provide
/// `fallback = path`, `select = path`, both, or neither. The selector runs before operands are
/// consumed and chooses async execution, the registered `fallback` (`NativeSelection::Fallback`,
/// so the selector never names it), or rejection. Without a selector the whole parameter list is
/// the invocation. Admitted threading and Substring bodies validate committed arguments and
/// construct rooted managed exceptions; reflection still excludes its unsupported shapes.
/// Sleep, finalizer wait, and Monitor.Enter/TryEnter/Wait have no fallback. A measured bulk
/// intrinsic may select a synchronous fast path for valid small inputs and use its async body for
/// larger inputs: Substring does this for at most one chunk; invalid ranges reach the body.
/// The common invocation driver handles ordinary calls, constrained and tail calls, single-cast
/// delegate targets, abstract redirects and retained continuations. Synchronous registrations keep
/// their existing convention.
#[proc_macro_attribute]
pub fn dotnet_intrinsic(attr: TokenStream, item: TokenStream) -> TokenStream {
    let args = parse_macro_input!(attr as IntrinsicArgs);
    let func = parse_macro_input!(item as ItemFn);
    expand_intrinsic(args, func)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

#[proc_macro_attribute]
pub fn dotnet_intrinsic_field(attr: TokenStream, item: TokenStream) -> TokenStream {
    let _attr_str = parse_macro_input!(attr as LitStr);
    let func = parse_macro_input!(item as ItemFn);

    let output = quote! {
        #func
    };

    output.into()
}

#[proc_macro_attribute]
pub fn dotnet_instruction(attr: TokenStream, item: TokenStream) -> TokenStream {
    let mapping = parse_macro_input!(attr as InstructionMapping);
    let func = parse_macro_input!(item as ItemFn);

    let _parsed = match ParsedInstruction::parse(mapping, &func) {
        Ok(p) => p,
        Err(e) => return e.to_compile_error().into(),
    };

    let output = quote! {
        #func
    };

    output.into()
}

#[proc_macro]
pub fn trait_alias(input: TokenStream) -> TokenStream {
    match expand_trait_aliases(input.into()) {
        Ok(expanded) => expanded.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dotnet_macros_core::FieldMapping;
    use syn::{Ident, punctuated::Punctuated};

    fn primitive_variant(type_name: &str) -> Option<String> {
        let tokens = match_primitive(type_name)?;
        let syn::Expr::Path(expression) = syn::parse2::<syn::Expr>(tokens).ok()? else {
            return None;
        };
        let segments: Vec<_> = expression.path.segments.iter().collect();
        let [base_type, variant] = segments.as_slice() else {
            return None;
        };
        if base_type.ident != "BaseType"
            || !matches!(
                &base_type.arguments,
                syn::PathArguments::AngleBracketed(arguments)
                    if matches!(arguments.args.first(), Some(syn::GenericArgument::Type(syn::Type::Path(path))) if path.path.is_ident("MethodType"))
            )
        {
            return None;
        }
        Some(variant.ident.to_string())
    }

    #[test]
    fn async_intrinsic_expands_once_for_stacked_annotations() {
        let args: IntrinsicArgs = syn::parse_quote!(
            "static void Test.Type::First()",
            select = self::choose,
            fallback = self::sync
        );
        let func: ItemFn = syn::parse_quote! {
            #[dotnet_intrinsic("static void Test.Type::Second(int)", select = self::choose, fallback = self::sync)]
            pub async fn work(mut fx: VmEffects) -> NativeResult { let _ = &mut fx; Ok(()) }
        };
        let file: syn::File = syn::parse2(expand_intrinsic(args, func).unwrap()).unwrap();
        let functions: Vec<_> = file
            .items
            .iter()
            .filter_map(|item| match item {
                syn::Item::Fn(f) => Some(f.sig.ident.to_string()),
                _ => None,
            })
            .collect();
        assert_eq!(
            functions
                .iter()
                .filter(|name| name.starts_with("work_filter_"))
                .count(),
            2
        );
        assert_eq!(
            functions
                .iter()
                .filter(|name| *name == "work_native_entry")
                .count(),
            1
        );
        let output = quote!(#file).to_string();
        assert!(output.contains("start_native"));
        assert!(output.contains("work_native_selector"));
        assert!(output.contains("work_native_fallback"));
    }

    #[test]
    fn async_intrinsic_rejects_mismatched_selectors() {
        let args: IntrinsicArgs = syn::parse_quote!(
            "static void Test.Type::First()",
            select = one,
            fallback = sync
        );
        for attr in [
            syn::parse_quote!(#[dotnet_intrinsic("static void Test.Type::Second()", select = two, fallback = sync)]),
            syn::parse_quote!(#[dotnet_intrinsic("static void Test.Type::Second()", fallback = sync)]),
        ] {
            let mut func: ItemFn = syn::parse_quote!(
                async fn work(fx: VmEffects) -> NativeResult {
                    Ok(())
                }
            );
            func.attrs.push(attr);
            assert!(
                expand_intrinsic(
                    syn::parse_quote!(
                        "static void Test.Type::First()",
                        select = one,
                        fallback = sync
                    ),
                    func
                )
                .unwrap_err()
                .to_string()
                .contains("same selector")
            );
        }
        let sync: ItemFn = syn::parse_quote!(
            fn work() {}
        );
        assert!(
            expand_intrinsic(args, sync)
                .unwrap_err()
                .to_string()
                .contains("require an async")
        );
    }

    #[test]
    fn async_intrinsic_body_only_and_selector_only() {
        for args in [
            syn::parse_quote!("static void X::A()"),
            syn::parse_quote!("static void X::A()", select = choose),
        ] {
            let func: ItemFn = syn::parse_quote!(
                pub async fn work(fx: VmEffects) -> NativeResult {
                    Ok(())
                }
            );
            let output = expand_intrinsic(args, func).unwrap().to_string();
            assert!(output.contains("work_native_entry"));
            assert!(!output.contains("work_native_fallback"));
        }
    }

    #[test]
    fn async_intrinsic_requires_consistent_fallbacks() {
        for (other, expected) in [
            (
                syn::parse_quote!(#[dotnet_intrinsic("static void X::B()", fallback = other)]),
                "same fallback",
            ),
            (
                syn::parse_quote!(#[dotnet_intrinsic("static void X::B()")]),
                "same fallback",
            ),
        ] {
            let mut func: ItemFn = syn::parse_quote!(
                async fn work(fx: VmEffects) -> NativeResult {
                    Ok(())
                }
            );
            func.attrs.push(other);
            let args = syn::parse_quote!("static void X::A()", fallback = sync);
            assert!(
                expand_intrinsic(args, func)
                    .unwrap_err()
                    .to_string()
                    .contains(expected)
            );
        }
        let args = syn::parse_quote!("static void X::A()");
        let func: ItemFn = syn::parse_quote!(
            async fn work(fx: VmEffects) -> NativeResult {
                Ok(())
            }
        );
        let output = expand_intrinsic(args, func).unwrap().to_string();
        assert!(!output.contains("work_native_fallback"));
    }

    #[test]
    fn async_intrinsic_without_selector_and_sync_entry_shape() {
        let args: IntrinsicArgs =
            syn::parse_quote!("static void Test.Type::First()", fallback = sync);
        let func: ItemFn = syn::parse_quote!(
            async fn work(fx: VmEffects) -> NativeResult {
                Ok(())
            }
        );
        let output = expand_intrinsic(args, func).unwrap().to_string();
        assert!(output.contains("work_native_entry"));
        assert!(!output.contains("work_native_selector"));
        let args: IntrinsicArgs = syn::parse_quote!("static void Test.Type::First()");
        let func: ItemFn = syn::parse_quote!(
            pub fn work() {}
        );
        let output = expand_intrinsic(args, func).unwrap().to_string();
        assert!(!output.contains("native_entry"));
    }

    fn expand_async_signature(func: ItemFn) -> syn::Result<proc_macro2::TokenStream> {
        expand_intrinsic(
            syn::parse_quote!("static void Test.Type::Work()", fallback = sync),
            func,
        )
    }

    #[test]
    fn async_intrinsic_rejects_wrong_parameter_count() {
        for func in [
            syn::parse_quote!(
                async fn work() -> NativeResult {}
            ),
            syn::parse_quote!(
                async fn work(fx: VmEffects, other: VmEffects) -> NativeResult {}
            ),
        ] {
            let error = expand_async_signature(func).unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("exactly one `VmEffects` parameter")
            );
        }
    }

    #[test]
    fn async_intrinsic_rejects_wrong_parameter_type() {
        for func in [
            syn::parse_quote!(
                async fn work(fx: Other) -> NativeResult {}
            ),
            syn::parse_quote!(
                async fn work(fx: &mut VmEffects) -> NativeResult {}
            ),
            syn::parse_quote!(
                async fn work(fx: VmEffects<u8>) -> NativeResult {}
            ),
            syn::parse_quote!(
                async fn work(fx: (VmEffects,)) -> NativeResult {}
            ),
        ] {
            let error = expand_async_signature(func).unwrap_err();
            assert!(error.to_string().contains("parameter must be `VmEffects`"));
        }
    }

    #[test]
    fn async_intrinsic_rejects_wrong_return_type() {
        for func in [
            syn::parse_quote!(
                async fn work(fx: VmEffects) {}
            ),
            syn::parse_quote!(
                async fn work(fx: VmEffects) -> () {}
            ),
            syn::parse_quote!(
                async fn work(fx: VmEffects) -> Other {}
            ),
            syn::parse_quote!(
                async fn work(fx: VmEffects) -> NativeResult<u8> {}
            ),
            syn::parse_quote!(
                async fn work(fx: VmEffects) -> &NativeResult {}
            ),
        ] {
            let error = expand_async_signature(func).unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("return type must be `NativeResult`")
            );
        }
    }

    #[test]
    fn async_intrinsic_accepts_qualified_types_and_any_parameter_name() {
        for func in [
            syn::parse_quote!(
                async fn work(mut fx: VmEffects) -> NativeResult {}
            ),
            syn::parse_quote!(
                async fn work(
                    effects: dotnet_vm_ops::effects::VmEffects,
                ) -> dotnet_vm_ops::effects::NativeResult {
                }
            ),
            syn::parse_quote!(
                async fn work(
                    _: ::dotnet_vm_ops::effects::VmEffects,
                ) -> ::dotnet_vm_ops::effects::NativeResult {
                }
            ),
        ] {
            assert!(expand_async_signature(func).is_ok());
        }
    }

    #[test]
    fn test_parse_instruction_mapping() {
        let input = "Add";
        let parsed: InstructionMapping = syn::parse_str(input).unwrap();
        match parsed {
            InstructionMapping::Unit(ident) => assert_eq!(ident, "Add"),
            _ => panic!("Expected Unit"),
        }

        let input = "LoadIndirect(param0)";
        let parsed: InstructionMapping = syn::parse_str(input).unwrap();
        match parsed {
            InstructionMapping::Tuple(ident, fields) => {
                assert_eq!(ident, "LoadIndirect");
                assert_eq!(fields.len(), 1);
                assert_eq!(fields[0], "param0");
            }
            _ => panic!("Expected Tuple"),
        }

        let input = "LoadField { param0: field }";
        let parsed: InstructionMapping = syn::parse_str(input).unwrap();
        match parsed {
            InstructionMapping::Struct(ident, fields) => {
                assert_eq!(ident, "LoadField");
                assert_eq!(fields.len(), 1);
                assert_eq!(fields[0].field_name, "param0");
                assert_eq!(fields[0].binding_name, "field");
            }
            _ => panic!("Expected Struct"),
        }

        let input = "LoadField { param0 }";
        let parsed: InstructionMapping = syn::parse_str(input).unwrap();
        match parsed {
            InstructionMapping::Struct(ident, fields) => {
                assert_eq!(ident, "LoadField");
                assert_eq!(fields.len(), 1);
                assert_eq!(fields[0].field_name, "param0");
                assert_eq!(fields[0].binding_name, "param0");
            }
            _ => panic!("Expected Struct"),
        }
    }

    #[test]
    fn test_instruction_mapping_to_match_arm() {
        let func_name = Ident::new("my_func", proc_macro2::Span::call_site());
        let p0 = Ident::new("p0", proc_macro2::Span::call_site());
        let extra_arg_info = [(&p0, false)];

        // Unit
        let mapping = InstructionMapping::Unit(Ident::new("Nop", proc_macro2::Span::call_site()));
        let arm = mapping.to_match_arm(&func_name, &[]);
        let expected = quote! {
            Instruction::Nop => my_func(ctx)
        };
        assert_eq!(arm.to_string(), expected.to_string());

        // Tuple
        let mapping = InstructionMapping::Tuple(
            Ident::new("LoadIndirect", proc_macro2::Span::call_site()),
            {
                let mut p = Punctuated::new();
                p.push(p0.clone());
                p
            },
        );
        let arm = mapping.to_match_arm(&func_name, &extra_arg_info);
        let expected = quote! {
            Instruction::LoadIndirect(p0) => my_func(ctx, *p0)
        };
        assert_eq!(arm.to_string(), expected.to_string());

        // Struct
        let mapping =
            InstructionMapping::Struct(Ident::new("LoadField", proc_macro2::Span::call_site()), {
                let mut p = Punctuated::new();
                p.push(FieldMapping {
                    field_name: Ident::new("param0", proc_macro2::Span::call_site()),
                    binding_name: p0.clone(),
                });
                p
            });
        let arm = mapping.to_match_arm(&func_name, &extra_arg_info);
        let expected = quote! {
            Instruction::LoadField { param0: p0, .. } => my_func(ctx, *p0)
        };
        assert_eq!(arm.to_string(), expected.to_string());
    }

    #[test]
    fn intrinsic_filter_normalizes_keywords_to_the_expected_base_type() {
        // The executable VM registry tests cover matching and mismatching generated filters for
        // runtime-provided int/long/array shapes. This table protects every parser-normalized
        // primitive mapping without freezing the emitted Rust statement syntax.
        for (keyword, normalized, base_type) in [
            ("bool", "Boolean", "Boolean"),
            ("byte", "UInt8", "UInt8"),
            ("sbyte", "Int8", "Int8"),
            ("char", "Char", "Char"),
            ("short", "Int16", "Int16"),
            ("ushort", "UInt16", "UInt16"),
            ("int", "Int32", "Int32"),
            ("uint", "UInt32", "UInt32"),
            ("long", "Int64", "Int64"),
            ("ulong", "UInt64", "UInt64"),
            ("float", "Float32", "Float32"),
            ("double", "Float64", "Float64"),
            ("string", "String", "String"),
            ("object", "Object", "Object"),
            ("nint", "IntPtr", "IntPtr"),
            ("nuint", "UIntPtr", "UIntPtr"),
        ] {
            let signature = format!("static void DotnetRs.MacroBoundary::One({keyword})");
            let parsed: ParsedSignature =
                syn::parse_str(&signature).expect("primitive signature should parse");
            assert_eq!(parsed.parameters, [normalized], "{keyword} normalization");
            assert_eq!(
                primitive_variant(&parsed.parameters[0]).as_deref(),
                Some(base_type),
                "{keyword} BaseType mapping"
            );
        }
    }
}
