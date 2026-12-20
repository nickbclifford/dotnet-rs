using System.Reflection;
using System.Runtime.CompilerServices;

namespace DotnetRs;

internal static class MethodBodyReader
{
    [MethodImpl(MethodImplOptions.InternalCall)]
    private static extern int ReadInt(MethodBase method, int index, int kind);

    [MethodImpl(MethodImplOptions.InternalCall)]
    private static extern Type ReadType(MethodBase method, int index, bool clause);

    [MethodImpl(MethodImplOptions.InternalCall)]
    private static extern byte[] ReadIL(MethodBase method);

    internal static System.Reflection.MethodBody? Create(MethodBase method) =>
        ReadInt(method, 0, 0) == 0 ? null : new Body(method);

    private sealed class Body(MethodBase method) : System.Reflection.MethodBody
    {
        public override int LocalSignatureMetadataToken => ReadInt(method, 0, 1);
        public override int MaxStackSize => ReadInt(method, 0, 2);
        public override bool InitLocals => ReadInt(method, 0, 3) != 0;
        private byte[]? il;
        public override byte[] GetILAsByteArray() => il ??= ReadIL(method);
        public override IList<LocalVariableInfo> LocalVariables
        {
            get
            {
                var locals = new LocalVariableInfo[ReadInt(method, 0, 4)];
                for (int i = 0; i < locals.Length; i++) locals[i] = new Local(method, i);
                return new System.Collections.ObjectModel.ReadOnlyCollection<LocalVariableInfo>(locals);
            }
        }
        public override IList<ExceptionHandlingClause> ExceptionHandlingClauses
        {
            get
            {
                var clauses = new ExceptionHandlingClause[ReadInt(method, 0, 5)];
                for (int i = 0; i < clauses.Length; i++) clauses[i] = new Clause(method, i);
                return new System.Collections.ObjectModel.ReadOnlyCollection<ExceptionHandlingClause>(clauses);
            }
        }
    }

    private sealed class Local(MethodBase method, int index) : LocalVariableInfo
    {
        public override int LocalIndex => index;
        public override bool IsPinned => ReadInt(method, index, 6) != 0;
        public override Type LocalType => ReadType(method, index, false);
    }

    private sealed class Clause(MethodBase method, int index) : ExceptionHandlingClause
    {
        public override ExceptionHandlingClauseOptions Flags => (ExceptionHandlingClauseOptions)ReadInt(method, index, 7);
        public override int TryOffset => ReadInt(method, index, 8);
        public override int TryLength => ReadInt(method, index, 9);
        public override int HandlerOffset => ReadInt(method, index, 10);
        public override int HandlerLength => ReadInt(method, index, 11);
        public override int FilterOffset => Flags == ExceptionHandlingClauseOptions.Filter ? ReadInt(method, index, 12) : throw new InvalidOperationException();
        public override Type? CatchType => Flags == ExceptionHandlingClauseOptions.Clause ? ReadType(method, index, true) : throw new InvalidOperationException();
        public override string ToString()
        {
            if (Flags == ExceptionHandlingClauseOptions.Clause) return base.ToString();
            string text = $"Flags={Flags}, TryOffset={TryOffset}, TryLength={TryLength}, HandlerOffset={HandlerOffset}, HandlerLength={HandlerLength}";
            return Flags == ExceptionHandlingClauseOptions.Filter ? text + $", FilterOffset={FilterOffset}" : text;
        }
    }
}
