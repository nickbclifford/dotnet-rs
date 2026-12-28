using System;
using System.Collections;

// Reading, setting, deleting and listing the process's environment variables.
static class Program
{
    const string Name = "DOTNET_RS_ENVIRONMENT_FIXTURE";

    static int Main()
    {
        if (Environment.GetEnvironmentVariable(Name) != null) return 1;
        Environment.SetEnvironmentVariable(Name, "a=b=c");
        if (Environment.GetEnvironmentVariable(Name) != "a=b=c") return 2;
        IDictionary all = Environment.GetEnvironmentVariables();
        if (all is not Hashtable || (string)all[Name] != "a=b=c") return 3;

        // The dictionary is a copy in both directions.
        all[Name] = "changed";
        if (Environment.GetEnvironmentVariable(Name) != "a=b=c") return 4;
        Environment.SetEnvironmentVariable(Name, "later");
        if ((string)all[Name] != "changed") return 5;
        if (ReferenceEquals(all, Environment.GetEnvironmentVariables())) return 6;

        // An empty value is kept; only null deletes.
        Environment.SetEnvironmentVariable(Name, "");
        if (Environment.GetEnvironmentVariable(Name) != "") return 10;
        if ((string)Environment.GetEnvironmentVariables()[Name] != "") return 11;
        Environment.SetEnvironmentVariable(Name, null);
        if (Environment.GetEnvironmentVariable(Name) != null) return 12;
        if (Environment.GetEnvironmentVariables().Contains(Name)) return 13;
        Environment.SetEnvironmentVariable(Name, null);

        // A value and a name end at their first NUL, and names are case-sensitive.
        Environment.SetEnvironmentVariable(Name, "head\0tail");
        if (Environment.GetEnvironmentVariable(Name) != "head") return 20;
        if (Environment.GetEnvironmentVariable(Name + "\0x") != "head") return 21;
        if (Environment.GetEnvironmentVariable(Name.ToLowerInvariant()) != null) return 22;

        // Inherited variables can be replaced and deleted too.
        if (string.IsNullOrEmpty(Environment.GetEnvironmentVariable("PATH"))) return 30;
        Environment.SetEnvironmentVariable("PATH", "replaced");
        if ((string)Environment.GetEnvironmentVariables()["PATH"] != "replaced") return 31;
        Environment.SetEnvironmentVariable("PATH", null);
        if (Environment.GetEnvironmentVariable("PATH") != null) return 32;

        foreach (string bad in new[] { "", "a=b", "\0a" })
        {
            try { Environment.SetEnvironmentVariable(bad, "x"); return 40; }
            catch (ArgumentException) { }
        }
        try { Environment.SetEnvironmentVariable(null, "x"); return 41; }
        catch (ArgumentNullException) { }
        return 42;
    }
}
