use dotnet_assemblies::AssemblyLoader;
use dotnet_types::TypeDescription;
use dotnetdll::prelude::*;
use std::fmt::Write;

// CoreCLR's GetStringizedItfDef uses MethodDef order, including accessors, and
// appends legacy signature text and parameter flags, not member names.
pub(super) fn append_members(
    output: &mut Vec<u8>,
    td: &TypeDescription,
    loader: &AssemblyLoader,
) -> Option<()> {
    let res = td.resolution.definition();
    let mut methods = Vec::new();
    for (i, (index, _)) in res.enumerate_methods(td.index).enumerate() {
        methods.push((index, MethodMemberIndex::Method(i)));
    }
    for (i, (property, def)) in res.enumerate_properties(td.index).enumerate() {
        if let Some(index) = res.property_getter_index(property) {
            methods.push((index, MethodMemberIndex::PropertyGetter(i)));
        }
        if let Some(index) = res.property_setter_index(property) {
            methods.push((index, MethodMemberIndex::PropertySetter(i)));
        }
        for other in 0..def.other.len() {
            methods.push((
                res.property_other_index(property, other)?,
                MethodMemberIndex::PropertyOther { property: i, other },
            ));
        }
    }
    for (i, (event, def)) in res.enumerate_events(td.index).enumerate() {
        methods.push((res.event_add_index(event), MethodMemberIndex::EventAdd(i)));
        methods.push((
            res.event_remove_index(event),
            MethodMemberIndex::EventRemove(i),
        ));
        if let Some(index) = res.event_raise_index(event) {
            methods.push((index, MethodMemberIndex::EventRaise(i)));
        }
        for other in 0..def.other.len() {
            methods.push((
                res.event_other_index(event, other)?,
                MethodMemberIndex::EventOther { event: i, other },
            ));
        }
    }
    methods.sort_by_cached_key(|(_, member)| {
        td.resolution
            .raw_method_row(td.index, *member)
            .unwrap_or(usize::MAX)
    });
    for (index, member) in methods {
        let method = &res[index];
        if method.accessibility.to_mask() != 6 || !method.generic_parameters.is_empty() {
            continue;
        }
        if !visible(&res.method_attributes(index).ok()?, td, loader) {
            continue;
        }
        let sig = res.method_signature(index).ok()?;
        let convention = match sig.calling_convention {
            CallingConvention::Default => "",
            CallingConvention::Vararg => "vararg ",
            CallingConvention::Generic(_) => "generic ",
        };
        let mut text = String::new();
        signature(
            &mut text,
            sig.instance,
            convention,
            &sig.return_type,
            &sig.parameters,
            sig.varargs.as_deref(),
            res,
        )?;
        output.extend_from_slice(text.as_bytes());
        if let Some(flags) = td.resolution.raw_parameter_flags(td.index, member) {
            output.extend_from_slice(&flags);
        } else {
            for meta in method.parameter_metadata.iter().flatten() {
                output.push(
                    u8::from(meta.is_in)
                        | (u8::from(meta.is_out) << 1)
                        | (u8::from(meta.optional) << 4),
                );
            }
        }
    }
    for (index, field) in res.enumerate_fields(td.index) {
        if field.accessibility.to_mask() != 6
            || !visible(&res.field_attributes(index).ok()?, td, loader)
        {
            continue;
        }
        let mut text = String::new();
        modifiers(&mut text, &field.type_modifiers, res);
        format_type(&mut text, &MethodType::from(field.return_type.clone()), res)?;
        if field.by_ref {
            text.push('&');
        }
        // The legacy field formatter omits its terminator, but the caller still
        // drops the last byte as it does for null-terminated method signatures.
        output.extend_from_slice(&text.as_bytes()[..text.len().checked_sub(1)?]);
    }
    Some(())
}

fn visible(attributes: &[Attribute<'_>], td: &TypeDescription, loader: &AssemblyLoader) -> bool {
    for attr in attributes {
        let Ok(ctor) = loader.locate_attribute(td.resolution, attr) else {
            continue;
        };
        if ctor
            .parent
            .has_type_name("System.Runtime.InteropServices.ComVisibleAttribute")
        {
            return matches!(
                attr.instantiation_data(&AlwaysFailsResolver, td.resolution.definition())
                    .ok()
                    .and_then(|data| data.constructor_args.first().cloned()),
                Some(FixedArg::Boolean(true))
            );
        }
    }
    true
}

fn modifiers(out: &mut String, mods: &[CustomTypeModifier], res: &Resolution<'_>) {
    for modifier in mods {
        let (prefix, ty) = match modifier {
            CustomTypeModifier::Optional(ty) => ("optional_modifier ", ty),
            CustomTypeModifier::Required(ty) => ("required_modifier ", ty),
        };
        out.push_str(prefix);
        out.push_str(&ty.type_name(res));
        out.push(' ');
    }
}

fn parameter(
    out: &mut String,
    value: &ParameterType<MethodType>,
    res: &Resolution<'_>,
) -> Option<()> {
    match value {
        ParameterType::Value(ty) => format_type(out, ty, res),
        ParameterType::Ref(ty) => {
            format_type(out, ty, res)?;
            out.push('&');
            Some(())
        }
        ParameterType::TypedReference => {
            out.push_str("refany");
            Some(())
        }
    }
}

fn signature(
    out: &mut String,
    instance: bool,
    convention: &str,
    ret: &ReturnType<MethodType>,
    args: &[Parameter<MethodType>],
    varargs: Option<&[Parameter<MethodType>]>,
    res: &Resolution<'_>,
) -> Option<()> {
    if instance {
        out.push_str("instance ");
    }
    out.push_str(convention);
    modifiers(out, &ret.0, res);
    if let Some(ty) = &ret.1 {
        parameter(out, ty, res)?;
    } else {
        out.push_str("void");
    }
    out.push('(');
    let mut first = true;
    for arg in args {
        if !first {
            out.push(',');
        }
        modifiers(out, &arg.0, res);
        parameter(out, &arg.1, res)?;
        first = false;
    }
    if let Some(extra) = varargs
        && !extra.is_empty()
    {
        if !first {
            out.push(',');
        }
        out.push_str("...");
        for arg in extra {
            out.push(',');
            modifiers(out, &arg.0, res);
            parameter(out, &arg.1, res)?;
        }
    }
    out.push(')');
    Some(())
}

fn format_type(out: &mut String, ty: &MethodType, res: &Resolution<'_>) -> Option<()> {
    let base = match ty {
        MethodType::TypeGeneric(n) => {
            write!(out, "!{n}").ok()?;
            return Some(());
        }
        MethodType::MethodGeneric(n) => {
            write!(out, "!!{n}").ok()?;
            return Some(());
        }
        MethodType::Base(base) => base.as_ref(),
    };
    use BaseType::*;
    let primitive = match base {
        Boolean => "bool",
        Char => "wchar",
        Int8 => "int8",
        UInt8 => "unsigned int8",
        Int16 => "int16",
        UInt16 => "unsigned int16",
        Int32 => "int32",
        UInt32 => "unsigned int32",
        Int64 => "int64",
        UInt64 => "unsigned int64",
        Float32 => "float32",
        Float64 => "float64",
        IntPtr => "int",
        UIntPtr => "unsigned int",
        Object => "class System.Object",
        String => "class System.String",
        Type { value_kind, source } => {
            out.push_str(if matches!(value_kind, Some(ValueKind::ValueType)) {
                "value class "
            } else {
                "class "
            });
            match source {
                TypeSource::User(ty) => out.push_str(&ty.type_name(res)),
                TypeSource::Generic { base, parameters } => {
                    out.push_str(&base.type_name(res));
                    out.push('<');
                    for (i, ty) in parameters.iter().enumerate() {
                        if i > 0 {
                            out.push(',');
                        }
                        format_type(out, ty, res)?;
                    }
                    out.push('>');
                }
            }
            return Some(());
        }
        Vector(mods, ty) => {
            modifiers(out, mods, res);
            format_type(out, ty, res)?;
            out.push_str("[]");
            return Some(());
        }
        Array(ty, shape) => {
            format_type(out, ty, res)?;
            if shape.rank == 0 {
                out.push_str("[??]");
            } else {
                out.push('[');
                for i in 0..shape.rank {
                    if i > 0 {
                        out.push(',');
                    }
                    let size = shape.sizes.get(i).copied().unwrap_or_default();
                    let lower = shape.lower_bounds.get(i).copied().unwrap_or_default();
                    // PrettyPrintTypeA reads signed compressed bounds as unsigned integers.
                    let lower = legacy_array_bound(lower);
                    if size != 0 && lower != 0 {
                        write!(
                            out,
                            "{}...{}",
                            lower,
                            lower.checked_add(size)?.checked_add(1)?
                        )
                        .ok()?;
                    }
                }
                out.push(']');
            }
            return Some(());
        }
        ValuePointer(mods, ty) => {
            modifiers(out, mods, res);
            if let Some(ty) = ty {
                format_type(out, ty, res)?;
            } else {
                out.push_str("void");
            }
            out.push('*');
            return Some(());
        }
        FunctionPointer(sig) => {
            out.push_str("fnptr ");
            let convention = match sig.calling_convention {
                StandAloneCallingConvention::DefaultManaged
                | StandAloneCallingConvention::DefaultUnmanaged => "",
                StandAloneCallingConvention::Vararg => "vararg ",
                StandAloneCallingConvention::Cdecl => "unmanaged cdecl ",
                StandAloneCallingConvention::Stdcall => "unmanaged stdcall ",
                StandAloneCallingConvention::Thiscall => "unmanaged thiscall ",
                StandAloneCallingConvention::Fastcall => "unmanaged fastcall ",
            };
            return signature(
                out,
                sig.instance,
                convention,
                &sig.return_type,
                &sig.parameters,
                sig.varargs.as_deref(),
                res,
            );
        }
    };
    out.push_str(primitive);
    Some(())
}

fn legacy_array_bound(bound: isize) -> usize {
    let mask = if (-64..=63).contains(&bound) {
        0x7f
    } else if (-8192..=8191).contains(&bound) {
        0x3fff
    } else {
        0x1fff_ffff
    };
    (((bound as usize) << 1) & mask) | usize::from(bound < 0)
}

#[cfg(test)]
mod tests {
    use super::legacy_array_bound;

    #[test]
    fn legacy_array_bounds_use_unsigned_compressed_representation() {
        for (signed, encoded) in [
            (0, 0),
            (1, 2),
            (-1, 127),
            (63, 126),
            (-64, 1),
            (64, 128),
            (-65, 16255),
            (8192, 16384),
        ] {
            assert_eq!(legacy_array_bound(signed), encoded);
        }
    }
}
