//! # dotnet-macros-core
//!
//! Shared compile-time parsing and mapping logic for macro expansion and build
//! script code generation.
//!
//! This crate is a **build-time dependency**, not a runtime VM dependency. It
//! is consumed by `dotnet-macros` (proc-macro expansion) and by
//! `dotnet-vm`'s `build.rs` support code so both sides parse instruction and
//! intrinsic metadata the same way.
//!
//! ## Core types
//!
//! - [`ParsedSignature`]: parses .NET method signatures from attribute strings
//!   into normalized class/method/parameter components.
//! - [`ParsedFieldSignature`]: parses .NET field signatures for field intrinsic
//!   and metadata mapping flows.
//! - [`InstructionMapping`]: represents unit/tuple/struct instruction-variant
//!   mapping syntax used by instruction-handler macros.
//! - [`ParsedInstruction`]: validates an instruction handler against an
//!   [`InstructionMapping`] and records the argument metadata used to generate
//!   dispatch match arms.
//!
//! See `docs/BUILD_TIME_CODE_GENERATION.md` for the end-to-end code generation
//! pipeline that uses these shared parsers.
use quote::quote;
use std::collections::HashSet;
use syn::{
    Attribute, GenericParam, Generics, Ident, Result, Token, TypeParamBound, Visibility, braced,
    ext::IdentExt,
    parenthesized,
    parse::{Parse, ParseStream},
    punctuated::Punctuated,
};

/// Arguments shared by intrinsic macro expansion and the build scanner.
pub struct IntrinsicArgs {
    pub signature: syn::LitStr,
    pub selector: Option<syn::Path>,
    pub fallback: Option<syn::Path>,
}

impl Parse for IntrinsicArgs {
    fn parse(input: ParseStream) -> Result<Self> {
        let signature = input.parse()?;
        let mut selector = None;
        let mut fallback = None;
        while !input.is_empty() {
            input.parse::<Token![,]>()?;
            if input.is_empty() {
                break;
            }
            let name: Ident = input.parse()?;
            input.parse::<Token![=]>()?;
            let path = input.parse()?;
            let slot = match name.to_string().as_str() {
                "select" => &mut selector,
                "fallback" => &mut fallback,
                _ => {
                    return Err(syn::Error::new(
                        name.span(),
                        "expected `select` or `fallback`",
                    ));
                }
            };
            if slot.replace(path).is_some() {
                return Err(syn::Error::new(name.span(), "duplicate intrinsic option"));
            }
        }
        Ok(Self {
            signature,
            selector,
            fallback,
        })
    }
}

/// Validate the options shared by all annotations on an intrinsic body.
pub fn validate_intrinsic_options(args: &[IntrinsicArgs], is_async: bool) -> Result<()> {
    if let Some(first) = args.first() {
        for arg in args {
            if !is_async && (arg.selector.is_some() || arg.fallback.is_some()) {
                return Err(syn::Error::new_spanned(
                    &arg.signature,
                    "select and fallback require an async intrinsic",
                ));
            }

            if first.selector != arg.selector {
                return Err(syn::Error::new_spanned(
                    &arg.signature,
                    "intrinsic annotations must name the same selector",
                ));
            }
            if first.fallback != arg.fallback {
                return Err(syn::Error::new_spanned(
                    &arg.signature,
                    "intrinsic annotations must name the same fallback",
                ));
            }
        }
    }
    Ok(())
}

#[derive(Debug)]
pub struct ParsedSignature {
    pub is_static: bool,
    pub return_type: String,
    pub class_name: String,
    pub method_name: String,
    /// The number of generic parameters written on the method (`Name<T, U>` is 2), or zero
    /// when the registration wrote none.
    pub method_generic_arity: usize,
    pub parameters: Vec<String>,
}

impl ParsedSignature {
    /// The canonical spelling that names this registration's generated filter and dispatch
    /// variant. The macro and the VM build script both hash it, so it is defined once here.
    /// The generic arity is part of it, so overloads that differ only in arity stay distinct.
    pub fn normalized(&self) -> String {
        let generics = match self.method_generic_arity {
            0 => String::new(),
            arity => format!("`{arity}"),
        };
        format!(
            "{} {}::{}{}({})",
            self.return_type,
            self.class_name,
            self.method_name,
            generics,
            self.parameters.join(", ")
        )
    }
}

impl Parse for ParsedSignature {
    fn parse(input: ParseStream) -> Result<Self> {
        let is_static = input.parse::<Token![static]>().is_ok();

        let return_type = parse_type(input)?;

        let class_name = parse_class_name(input)?;

        input.parse::<Token![::]>()?;

        let method_name = if input.peek(Token![.]) {
            input.parse::<Token![.]>()?;
            let id: Ident = input.parse()?;
            format!(".{}", id)
        } else {
            input.parse::<Ident>()?.to_string()
        };

        let method_generic_arity = parse_generic_args_count(input)?;

        let content;
        syn::parenthesized!(content in input);

        // Handle empty parameters case explicitly if parse_terminated doesn't?
        // parse_terminated handles empty.
        let params_punctuated: Punctuated<String, Token![,]> =
            content.parse_terminated(parse_type, Token![,])?;

        Ok(ParsedSignature {
            is_static,
            return_type,
            class_name,
            method_name,
            method_generic_arity,
            parameters: params_punctuated.into_iter().collect(),
        })
    }
}

#[derive(Debug)]
pub struct ParsedFieldSignature {
    pub is_static: bool,
    pub class_name: String,
    pub field_name: String,
}

impl Parse for ParsedFieldSignature {
    fn parse(input: ParseStream) -> Result<Self> {
        let is_static = input.parse::<Token![static]>().is_ok();

        let _field_type = parse_type(input)?;

        let class_name = parse_class_name(input)?;

        input.parse::<Token![::]>()?;

        let field_name = input.parse::<Ident>()?.to_string();

        // Fields do not have parameters/parentheses

        Ok(ParsedFieldSignature {
            is_static,
            class_name,
            field_name,
        })
    }
}

#[derive(Debug, Clone)]
pub struct TraitAliasDecl {
    pub attrs: Vec<Attribute>,
    pub vis: Visibility,
    pub name: Ident,
    pub generics: Generics,
    pub bounds: Punctuated<TypeParamBound, Token![+]>,
}

impl Parse for TraitAliasDecl {
    fn parse(input: ParseStream) -> Result<Self> {
        let attrs = input.call(Attribute::parse_outer)?;
        let vis = input.parse()?;
        input.parse::<Token![trait]>()?;
        let name = input.parse()?;
        let generics = input.parse()?;
        input.parse::<Token![=]>()?;
        let mut bounds = Punctuated::new();
        loop {
            bounds.push_value(input.parse::<TypeParamBound>()?);
            if input.peek(Token![;]) {
                break;
            }
            bounds.push_punct(input.parse::<Token![+]>()?);
        }
        input.parse::<Token![;]>()?;

        Ok(Self {
            attrs,
            vis,
            name,
            generics,
            bounds,
        })
    }
}

#[derive(Debug, Clone, Default)]
pub struct TraitAliasDecls {
    pub declarations: Vec<TraitAliasDecl>,
}

impl Parse for TraitAliasDecls {
    fn parse(input: ParseStream) -> Result<Self> {
        let mut declarations = Vec::new();
        while !input.is_empty() {
            declarations.push(input.parse::<TraitAliasDecl>()?);
        }
        Ok(Self { declarations })
    }
}

impl TraitAliasDecl {
    pub fn expand(&self) -> proc_macro2::TokenStream {
        let mut keep_attrs = Vec::new();
        let mut no_blanket_impl = false;
        for attr in &self.attrs {
            if attr.path().is_ident("no_blanket_impl") {
                no_blanket_impl = true;
                continue;
            }
            keep_attrs.push(attr.clone());
        }

        let vis = &self.vis;
        let name = &self.name;
        let generics = &self.generics;
        let bounds = &self.bounds;
        let trait_def = quote! {
            #(#keep_attrs)*
            #vis trait #name #generics: #bounds {}
        };

        if no_blanket_impl {
            return trait_def;
        }

        let mut impl_generics = self.generics.clone();
        impl_generics
            .params
            .push(GenericParam::Type(syn::parse_quote!(T: #bounds + ?Sized)));
        let (impl_generics, _, where_clause) = impl_generics.split_for_impl();
        let (_, ty_generics, _) = self.generics.split_for_impl();

        quote! {
            #trait_def
            impl #impl_generics #name #ty_generics for T #where_clause {}
        }
    }
}

pub fn expand_trait_aliases(input: proc_macro2::TokenStream) -> Result<proc_macro2::TokenStream> {
    let aliases: TraitAliasDecls = syn::parse2(input)?;
    let mut expanded = proc_macro2::TokenStream::new();
    for alias in aliases.declarations {
        expanded.extend(alias.expand());
    }
    Ok(expanded)
}

#[derive(Debug, Clone)]
pub enum InstructionMapping {
    Unit(Ident),
    Tuple(Ident, Punctuated<Ident, Token![,]>),
    Struct(Ident, Punctuated<FieldMapping, Token![,]>),
}

impl InstructionMapping {
    pub fn variant_ident(&self) -> &Ident {
        match self {
            InstructionMapping::Unit(ident) => ident,
            InstructionMapping::Tuple(ident, _) => ident,
            InstructionMapping::Struct(ident, _) => ident,
        }
    }

    pub fn to_match_arm(
        &self,
        func_name: &Ident,
        extra_arg_info: &[(&Ident, bool)],
    ) -> proc_macro2::TokenStream {
        self.to_match_arm_path(func_name, extra_arg_info)
    }

    pub fn to_match_arm_path<T: quote::ToTokens>(
        &self,
        func_path: &T,
        extra_arg_info: &[(&Ident, bool)],
    ) -> proc_macro2::TokenStream {
        match self {
            InstructionMapping::Unit(variant) => {
                quote! {
                    Instruction::#variant => #func_path(ctx)
                }
            }
            InstructionMapping::Tuple(variant, bindings) => {
                let bindings_iter = bindings.iter();
                let calls = bindings.iter().enumerate().map(|(i, binding)| {
                    if extra_arg_info[i].1 {
                        quote! { #binding }
                    } else {
                        quote! { *#binding }
                    }
                });
                quote! {
                    Instruction::#variant(#(#bindings_iter),*) => #func_path(ctx, #(#calls),*)
                }
            }
            InstructionMapping::Struct(variant, fields) => {
                let patterns = fields.iter().map(|f| {
                    let field_name = &f.field_name;
                    let binding_name = &f.binding_name;
                    if field_name == binding_name {
                        quote! { #field_name }
                    } else {
                        quote! { #field_name: #binding_name }
                    }
                });

                let calls = extra_arg_info.iter().map(|(param_name, is_ref)| {
                    let field = fields
                        .iter()
                        .find(|f| &f.binding_name == *param_name)
                        .expect("Validation should have caught missing binding");
                    let binding = &field.binding_name;
                    if *is_ref {
                        quote! { #binding }
                    } else {
                        quote! { *#binding }
                    }
                });

                quote! {
                    Instruction::#variant { #(#patterns,)* .. } => #func_path(ctx, #(#calls),*)
                }
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct FieldMapping {
    pub field_name: Ident,
    pub binding_name: Ident,
}

#[derive(Debug, Clone)]
pub struct ParsedInstruction {
    pub variant_name: String,
    pub handler_name: Ident,
    pub handler_path: Option<String>,
    pub mapping: InstructionMapping,
    pub extra_arg_info: Vec<(Ident, bool)>,
}

impl ParsedInstruction {
    pub fn parse(attr_mapping: InstructionMapping, func: &syn::ItemFn) -> Result<Self> {
        let mut extra_arg_info = Vec::new();
        for arg in func.sig.inputs.iter().skip(1) {
            if let syn::FnArg::Typed(pat_type) = arg
                && let syn::Pat::Ident(pat_ident) = &*pat_type.pat
            {
                let is_ref = matches!(&*pat_type.ty, syn::Type::Reference(_));
                extra_arg_info.push((pat_ident.ident.clone(), is_ref));
            } else {
                return Err(syn::Error::new_spanned(
                    arg,
                    "Instruction handler must have named parameters",
                ));
            }
        }
        Self::with_arguments(attr_mapping, &func.sig.ident, extra_arg_info)
    }

    /// Registers a macro invocation whose operands are passed by value in mapping order.
    /// The attribute macro validates the function after expansion.
    pub fn from_macro_invocation(
        mapping: InstructionMapping,
        handler_name: &Ident,
    ) -> Result<Self> {
        let extra_arg_info = match &mapping {
            InstructionMapping::Unit(_) => Vec::new(),
            InstructionMapping::Tuple(_, bindings) => bindings
                .iter()
                .map(|binding| (binding.clone(), false))
                .collect(),
            InstructionMapping::Struct(_, fields) => fields
                .iter()
                .map(|field| (field.binding_name.clone(), false))
                .collect(),
        };
        Self::with_arguments(mapping, handler_name, extra_arg_info)
    }

    fn with_arguments(
        attr_mapping: InstructionMapping,
        handler_name: &Ident,
        extra_arg_info: Vec<(Ident, bool)>,
    ) -> Result<Self> {
        let variant_ident = attr_mapping.variant_ident();
        let variant_name = variant_ident.to_string();

        let extra_args_count = extra_arg_info.len();
        match &attr_mapping {
            InstructionMapping::Unit(_) => {
                if extra_args_count != 0 {
                    return Err(syn::Error::new(
                        variant_ident.span(),
                        format!(
                            "Instruction variant {} expects 0 parameters, but function has {}. Use explicit mapping syntax.",
                            variant_name, extra_args_count
                        ),
                    ));
                }
            }
            InstructionMapping::Tuple(_, bindings) => {
                if bindings.len() != extra_args_count {
                    return Err(syn::Error::new(
                        variant_ident.span(),
                        format!(
                            "Instruction variant {} expects {} parameters, but function has {}",
                            variant_name,
                            bindings.len(),
                            extra_args_count
                        ),
                    ));
                }
                let mut seen_bindings = HashSet::new();
                for (i, (binding, (param_name, _))) in
                    bindings.iter().zip(&extra_arg_info).enumerate()
                {
                    if !seen_bindings.insert(binding.to_string()) {
                        return Err(syn::Error::new(
                            binding.span(),
                            format!(
                                "Duplicate binding name '{}' in instruction mapping for variant {}",
                                binding, variant_name
                            ),
                        ));
                    }
                    if binding != param_name {
                        return Err(syn::Error::new(
                            binding.span(),
                            format!(
                                "Binding name '{}' at position {} does not match function parameter '{}'",
                                binding, i, param_name
                            ),
                        ));
                    }
                }
            }
            InstructionMapping::Struct(_, fields) => {
                if fields.len() != extra_args_count {
                    return Err(syn::Error::new(
                        variant_ident.span(),
                        format!(
                            "Instruction variant {} expects {} parameters, but function has {}",
                            variant_name,
                            fields.len(),
                            extra_args_count
                        ),
                    ));
                }
                let mut seen_field_names = HashSet::new();
                let mut seen_binding_names = HashSet::new();
                for field in fields {
                    if !seen_field_names.insert(field.field_name.to_string()) {
                        return Err(syn::Error::new(
                            field.field_name.span(),
                            format!(
                                "Duplicate field mapping '{}' in instruction mapping for variant {}",
                                field.field_name, variant_name
                            ),
                        ));
                    }
                    if !seen_binding_names.insert(field.binding_name.to_string()) {
                        return Err(syn::Error::new(
                            field.binding_name.span(),
                            format!(
                                "Duplicate binding name '{}' in instruction mapping for variant {}",
                                field.binding_name, variant_name
                            ),
                        ));
                    }
                    if !extra_arg_info
                        .iter()
                        .any(|(name, _)| name == &field.binding_name)
                    {
                        return Err(syn::Error::new(
                            field.binding_name.span(),
                            format!(
                                "Binding name '{}' not found in function parameters",
                                field.binding_name
                            ),
                        ));
                    }
                }
            }
        }

        Ok(ParsedInstruction {
            variant_name,
            handler_name: handler_name.clone(),
            handler_path: None,
            mapping: attr_mapping,
            extra_arg_info,
        })
    }
}

impl Parse for InstructionMapping {
    fn parse(input: ParseStream) -> Result<Self> {
        let variant_ident: Ident = input.parse()?;
        if input.peek(syn::token::Paren) {
            let content;
            parenthesized!(content in input);
            let fields = content.parse_terminated(Ident::parse, Token![,])?;
            Ok(InstructionMapping::Tuple(variant_ident, fields))
        } else if input.peek(syn::token::Brace) {
            let content;
            braced!(content in input);
            let fields = content.parse_terminated(FieldMapping::parse, Token![,])?;
            Ok(InstructionMapping::Struct(variant_ident, fields))
        } else {
            Ok(InstructionMapping::Unit(variant_ident))
        }
    }
}

impl Parse for FieldMapping {
    fn parse(input: ParseStream) -> Result<Self> {
        let field_name: Ident = input.parse()?;
        if input.peek(Token![:]) {
            input.parse::<Token![:]>()?;
            let binding_name: Ident = input.parse()?;
            Ok(FieldMapping {
                field_name,
                binding_name,
            })
        } else {
            let binding_name = field_name.clone();
            Ok(FieldMapping {
                field_name,
                binding_name,
            })
        }
    }
}

pub fn parse_type(input: ParseStream) -> Result<String> {
    let mut is_ref = false;
    if input.peek(Ident::peek_any) {
        let fork = input.fork();
        let ident: Ident = fork.call(Ident::parse_any)?;
        if ident == "ref" || ident == "out" || ident == "in" {
            input.call(Ident::parse_any)?;
            is_ref = true;
        } else if ident == "valuetype" || ident == "class" {
            // IL-style type-kind qualifier — consume and ignore, the actual type follows
            input.call(Ident::parse_any)?;
        }
    }

    let (segments, separators) = parse_dotted_segments(input)?;
    let suffix = parse_type_suffix(input)?;

    // Normalize only if all separators were '.'
    let mut type_name = if separators.iter().all(|&c| c == '.') {
        if segments.len() == 1 {
            match segments[0].as_str() {
                "void" => String::from("Void"),
                "bool" => String::from("Boolean"),
                "byte" => String::from("UInt8"),
                "sbyte" => String::from("Int8"),
                "char" => String::from("Char"),
                "short" => String::from("Int16"),
                "ushort" => String::from("UInt16"),
                "int" => String::from("Int32"),
                "uint" => String::from("UInt32"),
                "long" => String::from("Int64"),
                "ulong" => String::from("UInt64"),
                "float" => String::from("Float32"),
                "double" => String::from("Float64"),
                "string" => String::from("String"),
                "object" => String::from("Object"),
                "nint" => String::from("IntPtr"),
                "nuint" => String::from("UIntPtr"),
                _ => segments[0].clone(),
            }
        } else if segments.len() == 2 && segments[0] == "System" {
            match segments[1].as_str() {
                "Void" => String::from("Void"),
                "Boolean" => String::from("Boolean"),
                "Byte" => String::from("UInt8"),
                "SByte" => String::from("Int8"),
                "Char" => String::from("Char"),
                "Int16" => String::from("Int16"),
                "UInt16" => String::from("UInt16"),
                "Int32" => String::from("Int32"),
                "UInt32" => String::from("UInt32"),
                "Int64" => String::from("Int64"),
                "UInt64" => String::from("UInt64"),
                "Single" => String::from("Float32"),
                "Double" => String::from("Float64"),
                "String" => String::from("String"),
                "Object" => String::from("Object"),
                "IntPtr" => String::from("IntPtr"),
                "UIntPtr" => String::from("UIntPtr"),
                _ => segments.join("."),
            }
        } else {
            segments.join(".")
        }
    } else {
        // Build with separators
        let mut res = segments[0].clone();
        for i in 0..separators.len() {
            res.push(separators[i]);
            res.push_str(&segments[i + 1]);
        }
        res
    };

    type_name.push_str(&suffix);
    if is_ref {
        type_name.push('&');
    }
    Ok(type_name)
}

pub fn parse_class_name(input: ParseStream) -> Result<String> {
    let (segments, separators) = parse_dotted_segments(input)?;
    let suffix = parse_type_suffix(input)?;

    let mut res = segments[0].clone();
    for i in 0..separators.len() {
        res.push(separators[i]);
        res.push_str(&segments[i + 1]);
    }
    res.push_str(&suffix);
    Ok(res)
}

fn parse_dotted_segments(input: ParseStream) -> Result<(Vec<String>, Vec<char>)> {
    let mut segments = Vec::new();
    let mut separators = Vec::new();

    loop {
        let ident: Ident = input.call(Ident::parse_any)?;
        let mut segment = ident.to_string();

        // Check for generics <T, U> -> `2
        let count = parse_generic_args_count(input)?;
        if count > 0 {
            segment.push('`');
            segment.push_str(&count.to_string());
        }

        segments.push(segment);

        if input.peek(Token![.]) {
            input.parse::<Token![.]>()?;
            separators.push('.');
            continue;
        } else if input.peek(Token![/]) {
            input.parse::<Token![/]>()?;
            separators.push('+');
            continue;
        } else if input.peek(Token![+]) {
            input.parse::<Token![+]>()?;
            separators.push('+');
            continue;
        } else {
            break;
        }
    }
    Ok((segments, separators))
}

fn parse_type_suffix(input: ParseStream) -> Result<String> {
    let mut suffix = String::new();
    loop {
        if input.peek(syn::token::Bracket) {
            let _content;
            syn::bracketed!(_content in input);
            suffix.push_str("[]");
        } else if input.peek(Token![&]) {
            input.parse::<Token![&]>()?;
            suffix.push('&');
        } else if input.peek(Token![*]) {
            input.parse::<Token![*]>()?;
            suffix.push('*');
        } else {
            break;
        }
    }
    Ok(suffix)
}

pub fn parse_generic_args_count(input: ParseStream) -> Result<usize> {
    if input.peek(Token![<]) {
        input.parse::<Token![<]>()?;
        let mut count = 0;
        loop {
            // consume a type (recursively or just tokens until , or >)
            // simplest: call parse_type, but ignore result
            parse_type(input)?;
            count += 1;

            if input.peek(Token![,]) {
                input.parse::<Token![,]>()?;
            } else {
                break;
            }
        }
        input.parse::<Token![>]>()?;
        Ok(count)
    } else {
        Ok(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quote::quote;
    use syn::parse_str;

    #[test]
    fn optional_async_options_preserve_stacked_equality() {
        for text in ["\"s\"", "\"s\", select = choose"] {
            let args: IntrinsicArgs = syn::parse_str(text).unwrap();
            assert!(args.fallback.is_none());
            validate_intrinsic_options(&[syn::parse_str(text).unwrap(), args], true).unwrap();
        }
        for reverse in [false, true] {
            let absent: IntrinsicArgs = syn::parse_str("\"s\"").unwrap();
            let present: IntrinsicArgs = syn::parse_str("\"s\", fallback = sync").unwrap();
            let args = if reverse {
                [present, absent]
            } else {
                [absent, present]
            };
            assert!(
                validate_intrinsic_options(&args, true)
                    .unwrap_err()
                    .to_string()
                    .contains("same fallback")
            );
        }
    }

    #[test]
    fn intrinsic_argument_syntax() {
        let args: IntrinsicArgs =
            syn::parse_str("\"static void X::M()\", select = super::choose,").unwrap();
        assert_eq!(args.selector.unwrap(), syn::parse_quote!(super::choose));
        let args: IntrinsicArgs =
            syn::parse_str("\"s\", fallback = sync, select = choose,").unwrap();
        assert_eq!(args.fallback.unwrap(), syn::parse_quote!(sync));
        assert_eq!(args.selector.unwrap(), syn::parse_quote!(choose));
        for text in [
            "\"s\", fallback = one, fallback = two",
            "\"s\", other = path",
            "\"s\", select = path, select = other",
            "\"s\", select = 3",
        ] {
            assert!(
                syn::parse_str::<IntrinsicArgs>(text).is_err(),
                "accepted {text}"
            );
        }
    }

    #[test]
    fn test_parse_simple_static() {
        let sig: ParsedSignature =
            parse_str("static double System.Math::Min(double, double)").unwrap();
        assert!(sig.is_static);
        assert_eq!(sig.return_type, "Float64");
        assert_eq!(sig.class_name, "System.Math");
        assert_eq!(sig.method_name, "Min");
        assert_eq!(sig.parameters, vec!["Float64", "Float64"]);
    }

    #[test]
    fn test_parse_instance_void() {
        let sig: ParsedSignature = parse_str("void MyClass::DoSomething()").unwrap();
        assert!(!sig.is_static);
        assert_eq!(sig.return_type, "Void");
        assert_eq!(sig.class_name, "MyClass");
        assert_eq!(sig.method_name, "DoSomething");
        assert!(sig.parameters.is_empty());
    }

    #[test]
    fn test_parse_qualified_params() {
        let sig: ParsedSignature = parse_str("System.String System.Console::ReadLine()").unwrap();
        assert_eq!(sig.return_type, "String"); // Normalized

        assert_eq!(sig.class_name, "System.Console");
    }

    #[test]
    fn test_parse_nested_type() {
        let sig: ParsedSignature =
            parse_str("static bool System.Runtime.Intrinsics.X86.Sse2/X64::get_IsSupported()")
                .unwrap();
        assert_eq!(sig.class_name, "System.Runtime.Intrinsics.X86.Sse2+X64");
    }

    #[test]
    fn test_parse_nested_type_parameter() {
        let sig: ParsedSignature =
            parse_str("static void MyClass::Method(Namespace.Parent/Nested)").unwrap();
        assert_eq!(sig.parameters, vec!["Namespace.Parent+Nested"]);
    }

    #[test]
    fn test_parse_field_nested_type() {
        let sig: ParsedFieldSignature =
            parse_str("static int Namespace.Parent/Nested::Field").unwrap();
        assert_eq!(sig.class_name, "Namespace.Parent+Nested");
        assert_eq!(sig.field_name, "Field");
    }

    #[test]
    fn test_parse_ref_params() {
        let sig: ParsedSignature =
            parse_str("static bool System.SpanHelpers::SequenceEqual(ref byte, byte&, int*)")
                .unwrap();
        assert_eq!(sig.parameters, vec!["UInt8&", "UInt8&", "Int32*"]);
    }

    #[test]
    fn test_expand_trait_aliases_multi_decl() {
        let expanded = expand_trait_aliases(quote! {
            /// docs
            pub trait VariableOps<'gc> = LocalOps<'gc> + ArgumentOps<'gc>;
            #[no_blanket_impl]
            pub trait StackOps<'gc> = TypedStackOps<'gc> + LocalOps<'gc> + ArgumentOps<'gc>;
        })
        .unwrap();

        let file: syn::File = syn::parse2(expanded).unwrap();
        let mut trait_count = 0;
        let mut impl_count = 0;

        for item in file.items {
            match item {
                syn::Item::Trait(item_trait) => {
                    trait_count += 1;
                    if item_trait.ident == "VariableOps" {
                        assert!(
                            item_trait
                                .attrs
                                .iter()
                                .any(|attr| attr.path().is_ident("doc"))
                        );
                    }
                    assert!(
                        item_trait
                            .attrs
                            .iter()
                            .all(|attr| !attr.path().is_ident("no_blanket_impl"))
                    );
                }
                syn::Item::Impl(item_impl) => {
                    impl_count += 1;
                    let implemented_trait = item_impl.trait_.as_ref().unwrap().0.segments.last();
                    let implemented_trait = implemented_trait.unwrap();
                    assert_eq!(implemented_trait.ident, "VariableOps");
                    let args_len = match &implemented_trait.arguments {
                        syn::PathArguments::AngleBracketed(args) => args.args.len(),
                        syn::PathArguments::None => 0,
                        _ => panic!("unexpected trait path arguments"),
                    };
                    assert_eq!(args_len, 1);
                }
                _ => {}
            }
        }

        assert_eq!(trait_count, 2);
        assert_eq!(impl_count, 1);
    }

    #[test]
    fn test_expand_trait_alias_no_blanket_impl_generates_trait_only() {
        let expanded = expand_trait_aliases(quote! {
            #[no_blanket_impl]
            pub trait VmExceptionContext<'gc> =
                ExceptionContext<'gc>
                + TypedStackOps<'gc>
                + ResolutionOps<'gc>;
        })
        .unwrap();

        let file: syn::File = syn::parse2(expanded).unwrap();
        let trait_count = file
            .items
            .iter()
            .filter(|item| matches!(item, syn::Item::Trait(_)))
            .count();
        let impl_count = file
            .items
            .iter()
            .filter(|item| matches!(item, syn::Item::Impl(_)))
            .count();

        assert_eq!(trait_count, 1);
        assert_eq!(impl_count, 0);
    }

    #[test]
    fn test_expand_trait_alias_without_generics() {
        let expanded = expand_trait_aliases(quote! {
            pub trait Foo = Bar + Baz;
        })
        .unwrap();

        let output = expanded.to_string();
        assert!(output.contains("trait Foo : Bar + Baz { }"));
        assert!(output.contains("impl < T : Bar + Baz + ? Sized > Foo for T { }"));
    }

    #[test]
    fn test_parse_trait_alias_generics() {
        let parsed: TraitAliasDecl =
            syn::parse_str("pub trait VariableOps<'gc> = LocalOps<'gc> + ArgumentOps<'gc>;")
                .unwrap();
        assert_eq!(parsed.generics.params.len(), 1);

        let expanded = parsed.expand().to_string();
        assert!(expanded.contains("trait VariableOps < 'gc >"));
    }

    #[test]
    fn test_struct_mapping_rejects_duplicate_binding_names() {
        let mapping: InstructionMapping =
            syn::parse_str("Compare { lhs: value, rhs: value }").expect("mapping should parse");
        let func: syn::ItemFn = syn::parse_quote! {
            fn compare(ctx: &mut Ctx, value: u16, other: u16) {}
        };

        let err =
            ParsedInstruction::parse(mapping, &func).expect_err("expected duplicate binding error");
        assert!(err.to_string().contains("Duplicate binding name 'value'"));
    }

    #[test]
    fn test_struct_mapping_rejects_duplicate_field_names() {
        let mapping: InstructionMapping =
            syn::parse_str("Compare { lhs: first, lhs: second }").expect("mapping should parse");
        let func: syn::ItemFn = syn::parse_quote! {
            fn compare(ctx: &mut Ctx, first: u16, second: u16) {}
        };

        let err =
            ParsedInstruction::parse(mapping, &func).expect_err("expected duplicate field error");
        assert!(err.to_string().contains("Duplicate field mapping 'lhs'"));
    }
}
