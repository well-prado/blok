using System.Text.Json.Nodes;
using Humanizer;

public static class __CLASS__
{
    public static object Execute(JsonObject input, JsonObject ctx)
    {
        var lang = input["lang"]?.GetValue<string>() ?? "";
        var row = Blok.Sql("SELECT CAST($1 AS TEXT) AS lang, version() AS db", lang)["rows"]![0]!;
        return new Dictionary<string, object?>
        {
            ["lang"] = row["lang"]?.GetValue<string>(),
            ["db"] = row["db"]?.GetValue<string>(),
            // A NuGet package from locks/csharp (ADR 0042).
            ["package"] = "ThirdPartyPackage".Humanize(),
        };
    }
}
