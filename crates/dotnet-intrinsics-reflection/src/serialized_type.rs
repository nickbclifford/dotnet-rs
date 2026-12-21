use dotnet_assemblies::AssemblyLoader;
use dotnet_types::{
    generics::ConcreteType,
    resolution::ResolutionS,
    runtime::{RuntimeType, runtime_type_from_concrete},
};

// Separators in assembly-qualified generic arguments are not separators of the enclosing type.
fn split_top_level(input: &str, separator: u8) -> Result<Vec<&str>, String> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = 0;
    let mut escaped = false;
    for (i, b) in input.bytes().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        match b {
            b'\\' => escaped = true,
            b'[' => depth += 1,
            b']' => depth = depth.checked_sub(1).ok_or("unmatched bracket")?,
            b if b == separator && depth == 0 => {
                parts.push(input[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    if depth != 0 || escaped {
        return Err("invalid type name".into());
    }
    parts.push(input[start..].trim());
    Ok(parts)
}

fn matching_bracket(input: &str, start: usize) -> Result<usize, String> {
    let mut depth = 0usize;
    let mut escaped = false;
    for (offset, b) in input.as_bytes()[start..].iter().copied().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        match b {
            b'\\' => escaped = true,
            b'[' => depth += 1,
            b']' => {
                depth = depth.checked_sub(1).ok_or("unmatched bracket")?;
                if depth == 0 {
                    return Ok(start + offset);
                }
            }
            _ => {}
        }
    }
    Err("unmatched bracket".into())
}

/// Where a name without an assembly qualifier is looked up.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scope {
    /// The owner assembly, then CoreLib: `Type.GetType` and serialized attribute arguments.
    OwnerThenCoreLib,
    /// The owner assembly alone: `Assembly.GetType`. Generic arguments still fall back to
    /// CoreLib, as they do in stock .NET.
    OwnerOnly,
}

pub(crate) fn resolve(
    loader: &AssemblyLoader,
    owner: ResolutionS,
    name: &str,
) -> Result<RuntimeType, String> {
    resolve_inner(loader, &owner, name, Scope::OwnerThenCoreLib, 0)
}

pub(crate) fn resolve_in(
    loader: &AssemblyLoader,
    owner: ResolutionS,
    name: &str,
    scope: Scope,
) -> Result<RuntimeType, String> {
    resolve_inner(loader, &owner, name, scope, 0)
}

fn resolve_inner(
    loader: &AssemblyLoader,
    owner: &ResolutionS,
    name: &str,
    scope: Scope,
    depth: usize,
) -> Result<RuntimeType, String> {
    if depth > 64 {
        return Err("type name nesting too deep".into());
    }
    let parts = split_top_level(name, b',')?;
    let spec = parts[0];
    let assembly = if parts.len() > 1 {
        Some(loader.get_assembly(parts[1]).map_err(|e| e.to_string())?)
    } else {
        None
    };
    let mut escaped = false;
    let end = spec
        .bytes()
        .position(|b| {
            if escaped {
                escaped = false;
                false
            } else if b == b'\\' {
                escaped = true;
                false
            } else {
                matches!(b, b'[' | b'*' | b'&')
            }
        })
        .unwrap_or(spec.len());
    let base = &spec[..end];
    if base.is_empty() {
        return Err("empty type name".into());
    }
    let mut unescaped = String::new();
    let mut chars = base.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            unescaped.push(chars.next().ok_or("invalid escape")?);
        } else {
            unescaped.push(c);
        }
    }
    let target = assembly.as_ref().unwrap_or(owner);
    let td = loader
        .try_find_in_assembly(target.clone(), &unescaped)
        .or_else(|| {
            if assembly.is_none() && scope == Scope::OwnerThenCoreLib {
                loader.corlib_type(&unescaped).ok()
            } else {
                None
            }
        })
        .ok_or_else(|| format!("type {name} not found"))?;
    let mut ty = runtime_type_from_concrete(loader, &ConcreteType::from(td.clone()))
        .unwrap_or(RuntimeType::Type(td.clone()));
    let mut pos = end;
    if spec.as_bytes().get(pos) == Some(&b'[') {
        let close = matching_bracket(spec, pos)?;
        let contents = &spec[pos + 1..close];
        if !contents.bytes().all(|b| matches!(b, b',' | b'*')) {
            let arguments = split_top_level(contents, b',')?;
            let mut resolved = Vec::with_capacity(arguments.len());
            for arg in arguments {
                let arg = if arg.starts_with('[') && matching_bracket(arg, 0)? == arg.len() - 1 {
                    &arg[1..arg.len() - 1]
                } else {
                    arg
                };
                resolved.push(resolve_inner(
                    loader,
                    owner,
                    arg,
                    Scope::OwnerThenCoreLib,
                    depth + 1,
                )?);
            }
            if resolved.len() != td.definition().generic_parameters.len() {
                return Err(format!("invalid generic arity in {name}"));
            }
            ty = RuntimeType::Generic(td, resolved);
            pos = close + 1;
        }
    }
    while pos < spec.len() {
        match spec.as_bytes()[pos] {
            b'[' => {
                let close = matching_bracket(spec, pos)?;
                let shape = &spec[pos + 1..close];
                ty = if shape.is_empty() {
                    RuntimeType::Vector(Box::new(ty))
                } else if shape == "*" {
                    RuntimeType::Array(Box::new(ty), 1)
                } else if shape.bytes().all(|b| b == b',') {
                    RuntimeType::Array(Box::new(ty), (shape.len() + 1) as u32)
                } else {
                    return Err(format!("invalid array shape in {name}"));
                };
                pos = close + 1;
            }
            b'*' => {
                ty = RuntimeType::Pointer(Box::new(ty));
                pos += 1;
            }
            b'&' if pos + 1 == spec.len() => {
                ty = RuntimeType::ByRef(Box::new(ty));
                pos += 1;
            }
            _ => return Err(format!("invalid type suffix in {name}")),
        }
    }
    Ok(ty)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn splits_only_outside_brackets_and_escapes() {
        assert_eq!(
            split_top_level(r"G`2[[A, X],[B[], Y]], Z, Version=1", b',').unwrap(),
            ["G`2[[A, X],[B[], Y]]", "Z", "Version=1"]
        );
        assert_eq!(split_top_level(r"A\,B, X", b',').unwrap(), [r"A\,B", "X"]);
        assert!(split_top_level("A[[B]", b',').is_err());
    }
}
