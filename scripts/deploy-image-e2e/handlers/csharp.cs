using System.Text.Json.Nodes;
using Humanizer;

public static class __CLASS__
{
    public static object Execute(JsonObject input, JsonObject ctx)
    {
        var lang = input["lang"]?.GetValue<string>() ?? "";
        var row = Blok.Sql("SELECT CAST($1 AS TEXT) AS lang, version() AS db", lang)["rows"]![0]!;
        // A NuGet package (ADR 0042), installed in the build stage from locks/csharp/.
        var humanized = "ThirdPartyPackage".Humanize();
        return new Dictionary<string, object?>
        {
            ["lang"] = humanized == "Third party package" ? row["lang"]?.GetValue<string>() : humanized,
            ["db"] = row["db"]?.GetValue<string>(),
        };
    }
}
