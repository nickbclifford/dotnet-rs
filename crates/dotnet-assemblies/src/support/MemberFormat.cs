using System.Reflection;
using System.Text;

namespace DotnetRs;

/// <summary>The text of a member's <c>ToString()</c>, as CoreLib writes it.</summary>
internal static class MemberFormat
{
    public static string Method(MethodBase method, Type returnType)
    {
        var text = new StringBuilder();
        text.Append(TypeName(returnType)).Append(' ').Append(method.Name);
        if (method.IsGenericMethod)
            text.Append('[').AppendJoin(',', (object[])method.GetGenericArguments()).Append(']');
        text.Append('(');
        AppendParameters(text, method.GetParameters(), method.CallingConvention);
        return text.Append(')').ToString();
    }

    public static string Property(System.Reflection.PropertyInfo property)
    {
        var text = new StringBuilder();
        text.Append(TypeName(property.PropertyType)).Append(' ').Append(property.Name);
        var indices = property.GetIndexParameters();
        if (indices.Length != 0)
        {
            text.Append(" [");
            AppendParameters(text, indices, CallingConventions.Standard);
            text.Append(']');
        }
        return text.ToString();
    }

    public static string Field(System.Reflection.FieldInfo field) => $"{TypeName(field.FieldType)} {field.Name}";

    private static void AppendParameters(
        StringBuilder text, System.Reflection.ParameterInfo[] parameters, CallingConventions convention)
    {
        var separator = "";
        foreach (var parameter in parameters)
        {
            var type = parameter.ParameterType;
            text.Append(separator);
            if (type.IsByRef)
                text.Append(TypeName(type).TrimEnd('&')).Append(" ByRef");
            else
                text.Append(TypeName(type));
            separator = ", ";
        }
        if ((convention & CallingConventions.VarArgs) == CallingConventions.VarArgs)
            text.Append(separator).Append("...");
    }

    private static string TypeName(Type type)
    {
        var root = type;
        while (root.HasElementType) root = root.GetElementType()!;
        // Type.IsNested asks for DeclaringType, which RuntimeType doesn't report.
        var isNested = (root.Attributes & TypeAttributes.VisibilityMask) >= TypeAttributes.NestedPublic;
        return root.IsPrimitive || isNested || root == typeof(void) || root == typeof(TypedReference)
            ? type.Name
            : type.ToString();
    }
}
