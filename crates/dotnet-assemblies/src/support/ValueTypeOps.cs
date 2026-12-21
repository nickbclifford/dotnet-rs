using BindingFlags = System.Reflection.BindingFlags;

namespace DotnetRs;

/// <summary>
/// Field-by-field <c>ValueType.Equals</c> and <c>ValueType.GetHashCode</c>. CoreLib's versions read
/// the CLR <c>MethodTable</c> through a raw pointer to choose between a bitwise and a reflective
/// comparison. The VM makes that choice natively and routes the reflective case here.
/// </summary>
public static class ValueTypeOps
{
    private const BindingFlags InstanceFields =
        BindingFlags.Instance | BindingFlags.Public | BindingFlags.NonPublic;

    public static bool FieldsEqual(object self, object? other)
    {
        if (other == null || self.GetType() != other.GetType())
        {
            return false;
        }

        System.Reflection.FieldInfo[] fields = self.GetType().GetFields(InstanceFields);
        for (int i = 0; i < fields.Length; i++)
        {
            object? left = fields[i].GetValue(self);
            object? right = fields[i].GetValue(other);
            if (left == null)
            {
                if (right != null)
                {
                    return false;
                }
            }
            else if (!left.Equals(right))
            {
                return false;
            }
        }

        return true;
    }

    // The CLR hashes the first non-null field only. Hashing every field keeps the same contract
    // with FieldsEqual and spreads structs that differ in a later field.
    public static int FieldsHash(object self)
    {
        Type type = self.GetType();
        HashCode hash = default;
        hash.Add(type);
        System.Reflection.FieldInfo[] fields = type.GetFields(InstanceFields);
        for (int i = 0; i < fields.Length; i++)
        {
            hash.Add(fields[i].GetValue(self));
        }

        return hash.ToHashCode();
    }
}
