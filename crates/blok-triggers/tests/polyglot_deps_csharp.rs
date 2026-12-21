//! ADR 0042, C#: a handler importing the `NuGet` package `Humanizer.Core` builds only once its
//! contract's `uses.packages` is locked (`locks/csharp/packages.lock.json`), runs on its worker,
//! and a contract edited without relocking is refused again. Runs with `BLOK_POLYGLOT_E2E=1` and
//! the .NET SDK; `BLOK_POLYGLOT_REQUIRE=csharp` (or `all`) turns a skip into a failure.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

#[path = "support/deps.rs"]
mod support;

use blok_triggers::PolyLang;

const HANDLER: &str = r#"using System.Text.Json.Nodes;
using Humanizer;

public static class Greet
{
    public static object Execute(JsonObject input, JsonObject ctx)
    {
        var name = input["name"]?.GetValue<string>() ?? "";
        return new Dictionary<string, object?> { ["id"] = name.Humanize() };
    }
}
"#;

#[tokio::test]
async fn a_csharp_handler_uses_a_locked_nuget_package() {
    support::prove(support::Case {
        lang: PolyLang::CSharp,
        file: "greet.cs",
        source: HANDLER,
        probe: ("dotnet", "--version"),
        package: ("Humanizer.Core", "2.14.1", "2.13.14"),
        lock_files: &["packages.lock.json"],
        input: "ThirdPartyPackage",
        expected: "Third party package",
    })
    .await;
}
