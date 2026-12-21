//! A C# handler importing a `NuGet` package (`Humanizer.Core`) through the generated
//! `BlokWorker.csproj`, locked in `locks/csharp/packages.lock.json` (ADR 0042). Runs with
//! `BLOK_POLYGLOT_E2E=1` and the .NET SDK; reaches nuget.org the first time.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

#[path = "support/deps_e2e.rs"]
mod support;

use blok_triggers::PolyLang;
use serde_json::json;

const HANDLER: &str = r#"using System.Text.Json.Nodes;
using Humanizer;

public static class Demo
{
    public static object Execute(JsonObject input, JsonObject ctx)
    {
        return new Dictionary<string, object?> { ["text"] = "ThirdPartyPackage".Humanize() };
    }
}
"#;

#[tokio::test]
async fn a_csharp_handler_uses_a_locked_nuget_package() {
    support::run(support::Case {
        lang: PolyLang::CSharp,
        file: "demo.cs",
        source: HANDLER,
        package: ("Humanizer.Core", "2.14.1"),
        other_version: "2.13.14",
        lock: "packages.lock.json",
        probe: ("dotnet", "--version"),
        expect: json!({ "text": "Third party package" }),
    })
    .await;
}
