//! `blokctl deploy init --target <keda|cloudrun|fly|aws-lambda|azure|compose|systemd>` — generates runtime-aware
//! minimal `Dockerfile` + serverless scale-to-zero deployment manifests for any Blok 3 project.
//!
//! The `Dockerfile` is multi-stage: every compiled polyglot language enabled in `blok.json` gets a
//! build stage with its toolchain that runs `blokctl build`; the final image copies only the built
//! workers and installs only what they need at run time (ADR 0019).

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::Path;

use blok_domain::{BlokError, ProjectRuntimeConfig, RUNTIME_BUN, RUNTIME_NODEJS, RUNTIME_PYTHON3};
use blok_triggers::PolyLang;
use blok_triggers::polyglot::deps;

use crate::commands::engine_loader::is_local_polyglot;
use serde::{Deserialize, Serialize};

use crate::commands::deploy_studio::{COMPOSE_SERVICE, Studio};
use crate::commands::managed::write_managed;
use crate::project::{BlokProjectConfig, sanitize_slug, write_project_file};

/// The image CI publishes for this very release, so a deployed app runs the blokctl that generated it.
pub(crate) const DEFAULT_BLOKCTL_IMAGE: &str =
    concat!("ghcr.io/well-prado/blokctl:", env!("CARGO_PKG_VERSION"));

/// Supported serverless deployment targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeployTarget {
    Keda,
    CloudRun,
    Fly,
    AwsLambda,
    /// Azure Container Apps: the ARM body BLOK Cloud sends, for `az rest --method put`.
    Azure,
    /// Docker Compose on one machine: the app and its Postgres.
    Compose,
    /// A `systemd` unit for a machine of your own, with no container.
    Systemd,
}

impl DeployTarget {
    pub fn parse(raw: &str) -> Result<Self, BlokError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "keda" | "k8s" | "eks" => Ok(Self::Keda),
            "cloudrun" | "cloud-run" | "gcp" => Ok(Self::CloudRun),
            "fly" | "flyio" | "fly-io" => Ok(Self::Fly),
            "aws-lambda" | "lambda" | "sam" => Ok(Self::AwsLambda),
            "azure" | "aca" | "containerapps" | "container-apps" => Ok(Self::Azure),
            "compose" | "docker-compose" => Ok(Self::Compose),
            "systemd" | "vps" => Ok(Self::Systemd),
            other => Err(BlokError::invalid_input(
                format!(
                    "Unknown deploy target \"{other}\". Supported targets: keda, cloudrun, fly, aws-lambda, azure, compose, systemd."
                ),
                "cli.deploy",
            )),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Keda => "keda",
            Self::CloudRun => "cloudrun",
            Self::Fly => "fly",
            Self::AwsLambda => "aws-lambda",
            Self::Azure => "azure",
            Self::Compose => "compose",
            Self::Systemd => "systemd",
        }
    }
}

/// What `deploy init` was asked for, kept in `.blok/deploy.json` so `blokctl upgrade` renders the
/// same files again with a newer release (and merges them into the app's edits).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DeploySettings {
    pub target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    /// Only when given: else the image of the `blokctl` that renders the files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_image: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    /// `--studio`: Studio in a process of its own beside the app.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub studio: bool,
}

/// Where `deploy init` keeps its settings.
pub(crate) const DEPLOY_SETTINGS: &str = ".blok/deploy.json";

impl DeploySettings {
    /// The settings of the last `deploy init`, when it kept them (from 3.0.0-beta.9).
    pub(crate) fn load(project_dir: &Path) -> Option<Self> {
        let raw = std::fs::read_to_string(project_dir.join(DEPLOY_SETTINGS)).ok()?;
        serde_json::from_str(&raw).ok()
    }

    /// The target of a project whose `deploy init` kept no settings, from the files it wrote.
    pub(crate) fn infer(project_dir: &Path) -> Option<Self> {
        let target = [
            ("deploy/keda", "keda"),
            ("deploy/cloudrun", "cloudrun"),
            ("fly.toml", "fly"),
            ("Dockerfile.lambda", "aws-lambda"),
            ("deploy/azure", "azure"),
        ]
        .into_iter()
        .find(|(file, _)| project_dir.join(file).exists())?
        .1;
        Some(Self {
            target: target.to_owned(),
            image: None,
            base_image: None,
            domain: None,
            studio: false,
        })
    }
}

/// Generates a runtime-minimal `Dockerfile`, `.dockerignore`, and target serverless manifests.
pub fn cmd_deploy_init(
    project_dir: &Path,
    target_raw: &str,
    image: Option<&str>,
    base_image: Option<&str>,
    host_domain: Option<&str>,
    studio: bool,
) -> Result<String, BlokError> {
    let target = DeployTarget::parse(target_raw)?;
    let project = BlokProjectConfig::load(project_dir)?;
    let settings = DeploySettings {
        target: target.as_str().to_owned(),
        image: image.map(str::to_owned),
        base_image: base_image.map(str::to_owned),
        domain: host_domain.map(str::to_owned),
        studio,
    };
    let mut written = Vec::new();
    for (rel, content) in render_deploy_files(project_dir, &project, &settings)? {
        write_managed(project_dir, &rel, &content)?;
        written.push(rel);
    }
    if matches!(target, DeployTarget::Compose) {
        // compose.yaml says that Git never gets the file its passwords are in.
        super::client::keep_from_git(project_dir, &[".env"])?;
    }
    let json = serde_json::to_string_pretty(&settings)
        .map_err(|e| BlokError::unexpected(e.to_string(), "cli.deploy"))?;
    write_project_file(
        project_dir,
        DEPLOY_SETTINGS,
        &format!("{json}\n"),
        &mut Vec::new(),
    )?;
    Ok(deploy_summary(&project, target, &written, studio))
}

/// The files `deploy init` writes for `settings`, as `(path, content)`.
pub(crate) fn render_deploy_files(
    project_dir: &Path,
    project: &BlokProjectConfig,
    settings: &DeploySettings,
) -> Result<Vec<(String, String)>, BlokError> {
    let target = DeployTarget::parse(&settings.target)?;
    let slug = Some(sanitize_slug(&project.name))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "blok-app".to_owned());
    let r = Render {
        runtimes: &project.runtimes,
        client: super::client::has_client(project_dir),
        deps_first: deps_layer_safe(project_dir),
        image: settings
            .image
            .clone()
            .unwrap_or_else(|| format!("ghcr.io/your-org/{slug}:latest")),
        base: settings
            .base_image
            .as_deref()
            .unwrap_or(DEFAULT_BLOKCTL_IMAGE),
        domain: settings
            .domain
            .clone()
            .unwrap_or_else(|| format!("{slug}.example.com")),
        min: min_replicas(project_dir),
        slug,
    };
    let mut files = Vec::new();
    if target != DeployTarget::Systemd {
        let image = (r.base, r.client, r.deps_first);
        let dockerfile = render_dockerfile_inner(r.runtimes, image, "", true);
        files.push(file("Dockerfile", dockerfile));
        let env = if target == DeployTarget::Compose {
            ".env*\n"
        } else {
            ""
        };
        files.push(file(
            ".dockerignore",
            format!("{DOCKERIGNORE_CONTENT}{env}"),
        ));
    }
    files.extend(r.target_files(target, settings.studio));
    if settings.studio {
        let studio = Studio {
            slug: &r.slug,
            image: &r.image,
            domain: &r.domain,
        };
        files.extend(studio.files(target)?);
    }
    Ok(files)
}

fn file(rel: &str, content: String) -> (String, String) {
    (rel.to_owned(), content)
}

/// The values the deploy files are rendered with.
struct Render<'a> {
    runtimes: &'a ProjectRuntimeConfig,
    client: bool,
    /// The dependency layer may be built from the manifests alone (`deps_layer_safe`).
    deps_first: bool,
    slug: String,
    image: String,
    base: &'a str,
    domain: String,
    min: u8,
}

impl Render<'_> {
    fn target_files(&self, target: DeployTarget, studio: bool) -> Vec<(String, String)> {
        let (slug, min) = (self.slug.as_str(), self.min);
        match target {
            DeployTarget::Keda => vec![
                file(
                    "deploy/keda/deployment.yaml",
                    render_keda_deployment(slug, &self.image),
                ),
                file("deploy/keda/service.yaml", render_keda_service(slug)),
                file(
                    "deploy/keda/http-scaled-object.yaml",
                    render_keda_http_route(slug, &self.domain),
                ),
                file(
                    "deploy/keda/queue-scaled-object.yaml",
                    render_keda_scaler(slug, min),
                ),
            ],
            DeployTarget::CloudRun => vec![file(
                "deploy/cloudrun/service.yaml",
                render_cloudrun_yaml(slug, &self.image, min),
            )],
            DeployTarget::Fly => vec![file("fly.toml", render_fly_toml(slug, min))],
            DeployTarget::AwsLambda => vec![
                file(
                    "Dockerfile.lambda",
                    render_lambda_dockerfile(
                        self.runtimes,
                        self.base,
                        self.client,
                        self.deps_first,
                    ),
                ),
                file("deploy/aws-lambda/template.yaml", render_sam_template(slug)),
            ],
            DeployTarget::Azure => vec![
                file(
                    "deploy/azure/containerapp.json",
                    render_azure_body(slug, &self.image, min),
                ),
                file("deploy/azure/README.md", render_azure_readme(slug)),
            ],
            DeployTarget::Compose => {
                let studio = if studio { COMPOSE_SERVICE } else { "" };
                let content = COMPOSE.replace("@studio@", studio);
                let content = content.replace("@image@", &self.image);
                vec![file("compose.yaml", content)]
            }
            DeployTarget::Systemd => vec![file(
                &format!("deploy/systemd/blok-{slug}.service"),
                SYSTEMD.replace("@slug@", slug),
            )],
        }
    }
}

// "set it" after `:?` is what GitGuardian takes for a password (BLOK-549).
const COMPOSE: &str = r"# The app and its Postgres on one machine: docker compose up -d --build
# The values come from .env, which Git and the image never get:
#   echo POSTGRES_PASSWORD=$(openssl rand -hex 24) >> .env
#   echo BLOK_JWT_SECRET=$(openssl rand -hex 32) >> .env
services:
  app:
    image: @image@
    build: .
    restart: unless-stopped
    stop_grace_period: 40s
    environment:
      DATABASE_URL: postgres://blok:${POSTGRES_PASSWORD:?is not in .env}@db:5432/blok
      BLOK_JWT_SECRET: ${BLOK_JWT_SECRET:?is not in .env}
      BLOK_CONNECTIONS_JSON:
      BLOK_JOURNAL_KEY:
    depends_on:
      db:
        condition: service_healthy
    ports:
      - 8080:8080
@studio@
  db:
    image: postgres:17
    restart: unless-stopped
    environment:
      POSTGRES_USER: blok
      POSTGRES_DB: blok
      POSTGRES_PASSWORD: ${POSTGRES_PASSWORD:?is not in .env}
    healthcheck:
      test: [CMD-SHELL, pg_isready -U blok -d blok]
      interval: 2s
      retries: 30
    volumes:
      - db:/var/lib/postgresql/data

volumes:
  db:
";

/// The unit of docs/guides/vps.md.
const SYSTEMD: &str = "[Unit]
Description=@slug@ (BLOK)
After=network-online.target postgresql.service
Wants=network-online.target

[Service]
User=@slug@
WorkingDirectory=/srv/@slug@/app
# DATABASE_URL, BLOK_JWT_SECRET and BLOK_CONNECTIONS_JSON, readable by root only
EnvironmentFile=/etc/blok/@slug@.env
ExecStart=/usr/local/bin/blokctl serve --workers --host 127.0.0.1 --port 8080
Restart=always
RestartSec=2
# serve answers SIGTERM by finishing the requests in flight
TimeoutStopSec=40
NoNewPrivileges=yes
ProtectSystem=strict
ReadWritePaths=/srv/@slug@
PrivateTmp=yes

[Install]
WantedBy=multi-user.target
";

/// A cron fires only on a running replica: a project with one keeps one up (so does a project
/// whose workflows do not load, since a cron may be among them).
pub(crate) fn min_replicas(project_dir: &Path) -> u8 {
    let crons = crate::project::load_project_units(project_dir).map(|p| {
        p.workflows
            .iter()
            .any(|(_, wf)| wf.trigger.as_ref().is_some_and(|t| t.cron.is_some()))
    });
    u8::from(crons.unwrap_or(true))
}

/// The files written, the languages compiled in the image's build stages, and the next steps.
fn deploy_summary(
    project: &BlokProjectConfig,
    target: DeployTarget,
    written: &[String],
    studio: bool,
) -> String {
    let mut out = format!(
        "Generated serverless deployment files for \"{}\" (target: {}):\n",
        project.name,
        target.as_str()
    );
    for rel in written {
        let _ = writeln!(&mut out, "  - {rel}");
    }
    let compiled: Vec<&str> = ImagePlan::new(&project.runtimes)
        .compiled()
        .map(PolyLang::slug)
        .collect();
    if !compiled.is_empty() && target != DeployTarget::Systemd {
        let _ = writeln!(
            out,
            "Workers compiled in the image's build stages (`blokctl build`): {}",
            compiled.join(", ")
        );
    }
    out.push_str(next_steps_hint(target));
    if studio {
        out.push_str(super::deploy_studio::next_steps(target));
    }
    out
}

/// `client`: the project has a page app client (`client/`) to build into `public/`.
/// The packages install after `COPY . .`; `render_project_dockerfile` installs them first when it can.
#[cfg(test)]
pub(crate) fn render_dockerfile(
    runtimes: &ProjectRuntimeConfig,
    blokctl_base: &str,
    client: bool,
) -> String {
    render_dockerfile_inner(runtimes, (blokctl_base, client, false), "", true)
}

/// The Dockerfile of the project in `project_dir`: its client, and its packages installed in a
/// layer of their own when `deps_layer_safe` allows it.
pub(crate) fn render_project_dockerfile(
    project_dir: &Path,
    runtimes: &ProjectRuntimeConfig,
    blokctl_base: &str,
) -> String {
    let client = super::client::has_client(project_dir);
    render_dockerfile_inner(
        runtimes,
        (blokctl_base, client, deps_layer_safe(project_dir)),
        "",
        true,
    )
}

fn render_lambda_dockerfile(
    runtimes: &ProjectRuntimeConfig,
    blokctl_base: &str,
    client: bool,
    deps_first: bool,
) -> String {
    render_dockerfile_inner(
        runtimes,
        (blokctl_base, client, deps_first),
        "# AWS Lambda Web Adapter runs `blokctl serve` directly inside AWS Lambda (scale-to-zero)\n\
         COPY --from=public.ecr.aws/awsguru/aws-lambda-adapter:0.8.4 /lambda-adapter /opt/extensions/lambda-adapter\n\
         ENV AWS_LWA_PORT=8080 AWS_LWA_READINESS_CHECK_PATH=/health\n\n",
        // Lambda freezes the process between requests: crons and queues need a server image.
        false,
    )
}

/// What the image installs: the JS/Python runtimes and the polyglot languages run by local
/// workers. A language with a gRPC `endpoint`/`port` runs elsewhere and needs nothing here.
#[derive(Debug, Default)]
struct ImagePlan {
    node: bool,
    bun: bool,
    python: bool,
    langs: BTreeSet<PolyLang>,
}

impl ImagePlan {
    fn new(runtimes: &ProjectRuntimeConfig) -> Self {
        let enabled = &runtimes.enabled;
        Self {
            node: enabled.contains_key(RUNTIME_NODEJS),
            bun: enabled.contains_key(RUNTIME_BUN),
            python: enabled.contains_key(RUNTIME_PYTHON3),
            langs: local_polyglot_langs(runtimes),
        }
    }

    fn has(&self, lang: PolyLang) -> bool {
        self.langs.contains(&lang)
    }

    fn jvm(&self) -> bool {
        self.has(PolyLang::Java) || self.has(PolyLang::Kotlin)
    }

    /// Languages whose worker is built, each in a build stage of its own (all but Ruby and PHP,
    /// which run their handlers straight from the project; Elixir's stage installs its Hex
    /// packages).
    fn compiled(&self) -> impl Iterator<Item = PolyLang> + '_ {
        self.langs
            .iter()
            .copied()
            .filter(|lang| !lang.runtime_files().is_empty())
    }
}

/// The polyglot languages `blok.json` enables that run on local workers: a language with a gRPC
/// `endpoint`/`port` runs elsewhere.
pub(crate) fn local_polyglot_langs(runtimes: &ProjectRuntimeConfig) -> BTreeSet<PolyLang> {
    runtimes
        .enabled
        .iter()
        .filter(|(id, cfg)| is_local_polyglot(id, cfg))
        .filter_map(|(id, _)| PolyLang::parse(id))
        .collect()
}

/// Build-stage toolchain of a compiled language: global `ARG`s (image defaults, overridable with
/// `docker build --build-arg`), the stage's base image, and setup run before `blokctl build`.
/// `blokctl dev --vm` builds its workers in a VM made from the same image and setup (ADR 0026).
struct Toolchain {
    args: &'static [&'static str],
    image: &'static str,
    setup: Option<Setup>,
    /// Raw Dockerfile lines for a stage with no compiler ([`stage_lines`]).
    docker: &'static str,
}

/// A shell step run on the toolchain image, and the folder it adds in front of `PATH`.
struct Setup {
    run: &'static str,
    path: &'static str,
}

const KOTLINC_SETUP: Setup = Setup {
    run: "apt-get update && apt-get install -y --no-install-recommends curl unzip \\\n\
    \t&& rm -rf /var/lib/apt/lists/* \\\n\
    \t&& curl -fsSL -o /tmp/kotlinc.zip https://github.com/JetBrains/kotlin/releases/download/v${KOTLIN_VERSION}/kotlin-compiler-${KOTLIN_VERSION}.zip \\\n\
    \t&& unzip -q /tmp/kotlinc.zip -d /opt && rm /tmp/kotlinc.zip",
    path: "/opt/kotlinc/bin",
};

/// The Elixir build stage installs the Hex packages its handlers declare (none: it builds nothing).
const ELIXIR_SETUP: &str = "RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates elixir \\\n\
    \t&& rm -rf /var/lib/apt/lists/*\n";

const JDK_ARG: &str = "ARG JDK_IMAGE=eclipse-temurin:21-jdk";

const fn toolchain(lang: PolyLang) -> Toolchain {
    let (args, image, setup): (&'static [&'static str], &'static str, Option<Setup>) = match lang {
        PolyLang::Go => (&["ARG GO_IMAGE=golang:1-trixie"], "${GO_IMAGE}", None),
        PolyLang::Rust => (&["ARG RUST_IMAGE=rust:1-trixie"], "${RUST_IMAGE}", None),
        PolyLang::Swift => (
            &["ARG SWIFT_IMAGE=swift:6.4-trixie"],
            "${SWIFT_IMAGE}",
            None,
        ),
        PolyLang::Java => (&[JDK_ARG], "${JDK_IMAGE}", None),
        PolyLang::Kotlin => (
            &[JDK_ARG, "ARG KOTLIN_VERSION=2.5.0"],
            "${JDK_IMAGE}",
            Some(KOTLINC_SETUP),
        ),
        PolyLang::CSharp => (
            &[DOTNET_ARG],
            "mcr.microsoft.com/dotnet/sdk:${DOTNET_VERSION}",
            None,
        ),
        PolyLang::Dart => (&["ARG DART_IMAGE=dart:3"], "${DART_IMAGE}", None),
        // The final image's own base: Elixir's Mix.install keys a build by Elixir and ERTS
        // versions, and Ruby and PHP install their packages with the final image's interpreter
        // (ADR 0042); their stage lines are [`stage_lines`].
        PolyLang::Ruby | PolyLang::Php | PolyLang::Elixir => (&[], BASE_IMAGE, None),
    };
    Toolchain {
        args,
        image,
        setup,
        docker: stage_lines(lang),
    }
}

impl Toolchain {
    /// Each `ARG`'s name and default.
    fn defaults(&self) -> impl Iterator<Item = (&'static str, &'static str)> {
        self.args.iter().filter_map(|arg| {
            arg.strip_prefix("ARG ")
                .and_then(|decl| decl.split_once('='))
        })
    }

    /// The build stage's lines between `FROM` and `WORKDIR`: the setup, with the `ARG`s it reads.
    fn render_setup(&self) -> String {
        let Some(setup) = &self.setup else {
            return self.docker.to_owned();
        };
        let mut out = self.docker.to_owned();
        for (name, _) in self.defaults() {
            if setup.run.contains(&format!("${{{name}}}")) {
                let _ = writeln!(out, "ARG {name}");
            }
        }
        let _ = write!(out, "RUN {}\nENV PATH={}:$PATH\n", setup.run, setup.path);
        out
    }
}

/// The image a compiled language's worker is built on, as its `deploy init` build stage makes it
/// with the default `ARG`s: what `blokctl dev --vm` builds that worker in (ADR 0026).
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct BuildImage {
    /// The image reference, `ARG`s substituted (`golang:1-trixie`).
    pub image: String,
    /// The stage's setup as shell steps, its `ARG`s exported first.
    pub steps: Vec<String>,
    /// The folder the setup puts in front of `PATH`.
    pub path: Option<&'static str>,
}

/// `None` for a language whose worker is not compiled (Ruby, PHP, Elixir): the VM runs them on
/// the production base itself.
pub(crate) fn build_image(lang: PolyLang) -> Option<BuildImage> {
    if matches!(lang, PolyLang::Ruby | PolyLang::Php | PolyLang::Elixir) {
        return None;
    }
    let tc = toolchain(lang);
    let image = tc
        .defaults()
        .fold(tc.image.to_owned(), |image, (name, value)| {
            image.replace(&format!("${{{name}}}"), value)
        });
    let mut steps = Vec::new();
    if let Some(setup) = &tc.setup {
        steps.extend(
            tc.defaults()
                .map(|(name, value)| format!("export {name}='{value}'")),
        );
        steps.push(setup.run.to_owned());
    }
    Some(BuildImage {
        image,
        steps,
        path: tc.setup.as_ref().map(|setup| setup.path),
    })
}

/// Setup of the Ruby and PHP package stages: the final image's own interpreter (Debian's), plus
/// what installs gems with native extensions, or Composer from its official image.
const fn deps_setup(lang: PolyLang) -> &'static str {
    match lang {
        PolyLang::Ruby => {
            "RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates ruby ruby-dev ruby-bundler build-essential \\\n\
             \t&& rm -rf /var/lib/apt/lists/*\n"
        }
        _ => {
            "RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates php-cli unzip git \\\n\
             \t&& rm -rf /var/lib/apt/lists/*\n\
             COPY --from=composer:2 /usr/bin/composer /usr/local/bin/composer\n"
        }
    }
}

/// Raw Dockerfile lines of a build stage with no compiler: Elixir, Ruby and PHP install the
/// packages their handlers declare (ADR 0042).
const fn stage_lines(lang: PolyLang) -> &'static str {
    match lang {
        PolyLang::Elixir => ELIXIR_SETUP,
        PolyLang::Ruby | PolyLang::Php => deps_setup(lang),
        _ => "",
    }
}

/// The C# build stage (SDK) and run-time stage (runtime only) share one .NET version, so the
/// worker's target framework is always installed in the image.
const DOTNET_ARG: &str = "ARG DOTNET_VERSION=10.0";

fn render_toolchain_args(plan: &ImagePlan) -> String {
    let mut seen = BTreeSet::new();
    let mut out = String::new();
    for arg in plan.compiled().flat_map(|lang| toolchain(lang).args.iter()) {
        if seen.insert(*arg) {
            let _ = writeln!(out, "{arg}");
        }
    }
    out
}

fn render_build_stages(plan: &ImagePlan) -> String {
    let mut out = String::new();
    for lang in plan.compiled() {
        let tc = toolchain(lang);
        let slug = lang.slug();
        let _ = write!(
            out,
            "FROM {image} AS build-{slug}\n\
             COPY --from=blok-bin /usr/local/bin/blokctl /usr/local/bin/blokctl\n\
             {setup}\
             WORKDIR /app\n\
             {packages}\
             COPY . .\n\
             RUN blokctl build --lang {slug} --out /blok-dist\n\n",
            image = tc.image,
            setup = tc.render_setup(),
            packages = packages_layer(lang),
        );
    }
    if plan.has(PolyLang::CSharp) {
        out.push_str(
            "FROM mcr.microsoft.com/dotnet/runtime:${DOTNET_VERSION} AS dotnet-runtime\n\n",
        );
    }
    if out.is_empty() {
        return out;
    }
    format!(
        "# Build stages: each compiles one language's worker into .blok/build/<lang>/ with its\n\
         # toolchain; the final image gets only the result. Keep WORKDIR /app in every stage: a\n\
         # worker build records the absolute paths of its handlers.\n\
         {out}"
    )
}

/// The packages of a language with locks (ADR 0042), downloaded from `locks/<lang>/` alone
/// before the project is copied, so a change to the code reuses this layer. `blok.json` is always
/// there, so the `COPY` never fails on a project without `locks/`; the stage's `blokctl build`
/// then installs from the same cache. Nothing for a backend with no `docker_install` (the JVM:
/// the stage's `blokctl build` fetches the locked jars itself).
fn packages_layer(lang: PolyLang) -> String {
    let Some(backend) = deps::backend(lang).filter(|b| !b.docker_install().is_empty()) else {
        return String::new();
    };
    let slug = deps::locks_slug(lang);
    format!(
        "ENV BLOK_DEPS_CACHE=/root/.cache/blok/deps\n\
         COPY blok.json locks* /app/locks/\n\
         RUN rm -f /app/locks/blok.json && if [ -d /app/locks/{slug} ]; then {}; fi\n",
        backend.docker_install()
    )
}

/// Base of the production image, and root of the `blokctl dev --vm` workers (ADR 0026).
pub(crate) const BASE_IMAGE: &str = "debian:trixie-slim";
/// The installer is a file before it runs: piped into `bash`, a download that failed counted as an
/// empty script that worked, and the image came out without the runtime (BLOK-680).
const NODE_INSTALL: &str = "{ curl -fsSL --retry 3 -o /tmp/install-node.sh https://deb.nodesource.com/setup_26.x \\\n\
    \t|| { echo 'Node.js is not in the image: its installer did not download from https://deb.nodesource.com. Build again once this machine reaches it.' >&2; exit 1; }; } \\\n\
    \t&& bash /tmp/install-node.sh \\\n\
    \t&& apt-get install -y --no-install-recommends nodejs \\\n\
    \t&& rm -rf /tmp/install-node.sh /var/lib/apt/lists/*";
const BUN_INSTALL: &str = "{ curl -fsSL --retry 3 -o /tmp/install-bun.sh https://bun.sh/install \\\n\
    \t|| { echo 'Bun is not in the image: its installer did not download from https://bun.sh. Build again once this machine reaches it.' >&2; exit 1; }; } \\\n\
    \t&& BUN_INSTALL=/usr/local bash /tmp/install-bun.sh \\\n\
    \t&& rm /tmp/install-bun.sh";

/// The shell steps that install the JavaScript and Python run times of the final stage, in order:
/// the Dockerfile runs each as a `RUN`, and `blokctl dev --vm` runs them in its VM (ADR 0026).
pub(crate) fn runtime_steps(runtimes: &ProjectRuntimeConfig) -> Vec<String> {
    let plan = ImagePlan::new(runtimes);
    let mut steps = vec![apt_install(&plan)];
    if plan.node {
        steps.push(NODE_INSTALL.to_owned());
    }
    if plan.bun {
        steps.push(BUN_INSTALL.to_owned());
    }
    steps
}

/// Installs `requirements.txt` with the image's own pip; `blokctl dev --vm` adds `--target`.
pub(crate) const PIP_INSTALL: &str =
    "pip3 install --no-cache-dir --break-system-packages -r requirements.txt";

/// The step that installs the project's JavaScript packages, run in the project's folder.
/// `node_modules` never enters the image (.dockerignore): Linux builds of native addons come from here.
pub(crate) fn js_deps_step(runtimes: &ProjectRuntimeConfig) -> Option<&'static str> {
    let plan = ImagePlan::new(runtimes);
    if plan.node {
        Some(
            "if [ -f package-lock.json ]; then npm ci --omit=dev; \
             elif [ -f package.json ]; then npm install --omit=dev; fi",
        )
    } else if plan.bun {
        Some("if [ -f package.json ]; then bun install --production; fi")
    } else {
        None
    }
}

fn apt_install(plan: &ImagePlan) -> String {
    format!(
        "apt-get update && apt-get install -y --no-install-recommends {} \\\n\
         \t&& rm -rf /var/lib/apt/lists/*",
        apt_packages(plan)
    )
}

/// Debian packages of the final stage: base tools plus what the enabled runtimes need at run time
/// (Ruby, PHP and Elixir run handlers from source; Java/Kotlin workers need a JRE).
fn apt_packages(plan: &ImagePlan) -> String {
    let mut packages = vec!["ca-certificates", "curl", "unzip"];
    if plan.python {
        packages.extend(["python3", "python3-pip"]);
    }
    for (lang, package) in [
        (PolyLang::Ruby, "ruby"),
        (PolyLang::Php, "php-cli"),
        (PolyLang::Elixir, "elixir"),
    ] {
        if plan.has(lang) {
            packages.push(package);
        }
    }
    if plan.jvm() {
        packages.push("openjdk-21-jre-headless");
    }
    packages.join(" ")
}

fn render_runtime_installs(plan: &ImagePlan) -> String {
    let mut out = String::new();
    if plan.node {
        let _ = write!(
            out,
            "# Install Node.js 26 LTS (enabled in blok.json)\nRUN {NODE_INSTALL}\n\n"
        );
    }
    if plan.bun {
        let _ = write!(
            out,
            "# Install Bun runtime (enabled in blok.json)\nRUN {BUN_INSTALL}\n\n"
        );
    }
    if plan.has(PolyLang::CSharp) {
        out.push_str(
            "# .NET runtime for the C# worker (the SDK stays in its build stage)\n\
             COPY --from=dotnet-runtime /usr/share/dotnet /usr/share/dotnet\n\
             RUN ln -s /usr/share/dotnet/dotnet /usr/local/bin/dotnet\n\n",
        );
    }
    if plan.has(PolyLang::Swift) {
        out.push_str(
            "# Swift runtime libraries the Swift worker links against\n\
             COPY --from=build-swift /usr/lib/swift/linux/*.so /usr/lib/swift/linux/\n\n",
        );
    }
    out
}

fn render_prebuilt_copies(plan: &ImagePlan) -> String {
    let mut out = String::new();
    for lang in plan.compiled() {
        let _ = writeln!(out, "COPY --from=build-{} /blok-dist/ /app/", lang.slug());
    }
    if out.is_empty() {
        return out;
    }
    format!(
        "# Prebuilt workers (.blok/build/<lang>/): `serve` runs them without the compilers\n{out}"
    )
}

/// The project files the package installs read, copied before the project so that a change to
/// the project alone reuses the installed packages (the build's layer cache). `blok.json` is always
/// there, so every wildcard may match nothing.
const DEPS_MANIFESTS: &str = "COPY blok.json package.json* package-lock.json* npm-shrinkwrap.json* bun.lock* bunfig.toml* .npmrc* requirements.txt* ./\n";

/// Whether the packages install from their manifests alone: no npm workspaces, no install
/// scripts, no local (`file:`, `link:`, `workspace:`) packages, and no `requirements.txt` line
/// that includes another file or a local path. Anything unsure keeps the install after `COPY . .`.
pub(crate) fn deps_layer_safe(project_dir: &Path) -> bool {
    package_json_safe(project_dir) && requirements_safe(project_dir)
}

fn package_json_safe(project_dir: &Path) -> bool {
    let Ok(raw) = std::fs::read_to_string(project_dir.join("package.json")) else {
        return !project_dir.join("package.json").exists();
    };
    let Ok(pkg) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return false;
    };
    if pkg.get("workspaces").is_some() {
        return false;
    }
    let scripts = pkg.get("scripts").and_then(serde_json::Value::as_object);
    let hooks = ["preinstall", "install", "postinstall", "prepare"];
    if scripts.is_some_and(|s| hooks.iter().any(|h| s.contains_key(*h))) {
        return false;
    }
    let local = ["file:", "link:", "workspace:", "portal:"];
    [
        "dependencies",
        "devDependencies",
        "optionalDependencies",
        "peerDependencies",
    ]
    .iter()
    .filter_map(|k| pkg.get(*k).and_then(serde_json::Value::as_object))
    .flat_map(|deps| deps.values())
    .all(|spec| {
        spec.as_str()
            .is_some_and(|v| !local.iter().any(|l| v.starts_with(l)))
    })
}

fn requirements_safe(project_dir: &Path) -> bool {
    let Ok(raw) = std::fs::read_to_string(project_dir.join("requirements.txt")) else {
        return !project_dir.join("requirements.txt").exists();
    };
    let options = ["--index-url", "--extra-index-url", "--trusted-host"];
    raw.lines()
        .map(|l| l.split('#').next().unwrap_or_default().trim())
        .filter(|l| !l.is_empty())
        .all(|l| {
            let option = options.iter().any(|o| l.starts_with(o));
            let local = l.starts_with(['-', '.', '/']) || l.contains("file:") || l.contains(" @ ");
            option || !local
        })
}

/// The steps between `WORKDIR /app` and `USER blok`. With `deps_first`, the packages install
/// from the manifests in one layer (owned by `blok` there), then the project is copied as `blok`;
/// otherwise they install after `COPY . .` and one `chown` owns it all.
fn render_app_layers(
    plan: &ImagePlan,
    runtimes: &ProjectRuntimeConfig,
    client: bool,
    deps_first: bool,
) -> String {
    let (_, client_copy) = super::client::docker_stage(client);
    let prebuilt = render_prebuilt_copies(plan);
    let py = plan
        .python
        .then(|| format!("if [ -f requirements.txt ]; then {PIP_INSTALL}; fi"));
    let steps: Vec<String> = js_deps_step(runtimes)
        .map(str::to_owned)
        .into_iter()
        .chain(py)
        .collect();
    if deps_first && !steps.is_empty() {
        // What lands in /app belongs to `blok`; the SSR's bun in /usr/local/bin stays root's.
        let chowned = |copies: &str| {
            copies.lines().fold(String::new(), |mut out, line| {
                let into_app = line.starts_with("COPY --from=")
                    && line
                        .rsplit(' ')
                        .next()
                        .is_some_and(|to| to.starts_with("/app/"));
                let line = if into_app {
                    line.replacen("COPY ", "COPY --chown=blok:blok ", 1)
                } else {
                    line.to_owned()
                };
                let _ = writeln!(out, "{line}");
                out
            })
        };
        return format!(
            "{DEPS_MANIFESTS}\
             RUN {} \\\n\t&& chown -R blok:blok /app\n\
             COPY --chown=blok:blok . .\n\
             {}\
             {}",
            steps.join(" \\\n\t&& "),
            chowned(&prebuilt),
            chowned(client_copy),
        );
    }
    let deps = steps.iter().fold(String::new(), |mut out, step| {
        let _ = writeln!(out, "RUN {step}");
        out
    });
    format!("COPY . .\n{prebuilt}{client_copy}{deps}RUN chown -R blok:blok /app\n")
}

fn render_dockerfile_inner(
    runtimes: &ProjectRuntimeConfig,
    (blokctl_base, client, deps_first): (&str, bool, bool),
    pre_user_extra: &str,
    workers: bool,
) -> String {
    let plan = ImagePlan::new(runtimes);
    let (client_stage, _) = super::client::docker_stage(client);
    let toolchain_args = render_toolchain_args(&plan);
    let build_stages = render_build_stages(&plan);
    let apt = apt_install(&plan);
    let installs = render_runtime_installs(&plan);
    let app = render_app_layers(&plan, runtimes, client, deps_first);
    // Without --workers no cron fires, no queued job runs and no crashed durable run resumes.
    let workers = if workers { ", \"--workers\"" } else { "" };

    format!(
        "# Auto-generated by `blokctl deploy init` (minimal image tailored to blok.json)\n\
         ARG BLOKCTL_IMAGE={blokctl_base}\n\
         {toolchain_args}\
         FROM ${{BLOKCTL_IMAGE}} AS blok-bin\n\n\
         {build_stages}\
         {client_stage}\
         FROM {BASE_IMAGE}\n\
         # Base tools and the run-time packages of the enabled runtimes\n\
         RUN {apt}\n\
         ENV LANG=C.UTF-8\n\n\
         {installs}\
         COPY --from=blok-bin /usr/local/bin/blokctl /usr/local/bin/blokctl\n\
         {pre_user_extra}\
         RUN useradd --create-home --uid 10001 blok\n\
         WORKDIR /app\n\
         {app}\
         USER blok\n\
         ENV PORT=8080\n\
         EXPOSE 8080\n\
         HEALTHCHECK --interval=10s --timeout=2s --retries=3 CMD curl -fsS http://127.0.0.1:${{PORT}}/health || exit 1\n\
         ENTRYPOINT [\"blokctl\", \"serve\", \"--host\", \"0.0.0.0\"{workers}]\n"
    )
}

/// No `replicas`: the first apply boots one replica, whose migrations make the tables the queue
/// trigger counts, and a later apply leaves the number KEDA has set alone.
fn render_keda_deployment(slug: &str, image: &str) -> String {
    format!(
        "apiVersion: apps/v1\n\
         kind: Deployment\n\
         metadata:\n\
         \x20 name: {slug}\n\
         spec:\n\
         \x20 # replicas is KEDA's (queue-scaled-object.yaml): set here, every apply would reset it\n\
         \x20 selector:\n\
         \x20   matchLabels:\n\
         \x20     app: {slug}\n\
         \x20 template:\n\
         \x20   metadata:\n\
         \x20     labels:\n\
         \x20       app: {slug}\n\
         \x20   spec:\n\
         \x20     terminationGracePeriodSeconds: 30\n\
         \x20     containers:\n\
         \x20       - name: blok\n\
         \x20         image: {image}\n\
         \x20         ports:\n\
         \x20           - containerPort: 8080\n\
         \x20         env:\n\
         \x20           - name: PORT\n\
         \x20             value: \"8080\"\n\
         \x20           - name: DATABASE_URL\n\
         \x20             valueFrom:\n\
         \x20               secretKeyRef:\n\
         \x20                 name: {slug}-secrets\n\
         \x20                 key: DATABASE_URL\n\
         \x20                 optional: true\n\
         \x20           - name: BLOK_JWT_SECRET\n\
         \x20             valueFrom:\n\
         \x20               secretKeyRef:\n\
         \x20                 name: {slug}-secrets\n\
         \x20                 key: BLOK_JWT_SECRET\n\
         \x20                 optional: true\n\
         \x20           - name: BLOK_CONNECTIONS_JSON\n\
         \x20             valueFrom:\n\
         \x20               secretKeyRef:\n\
         \x20                 name: {slug}-secrets\n\
         \x20                 key: BLOK_CONNECTIONS_JSON\n\
         \x20                 optional: true\n\
         \x20         readinessProbe:\n\
         \x20           httpGet:\n\
         \x20             path: /ready\n\
         \x20             port: 8080\n\
         \x20           initialDelaySeconds: 1\n\
         \x20           periodSeconds: 3\n\
         \x20         livenessProbe:\n\
         \x20           httpGet:\n\
         \x20             path: /health\n\
         \x20             port: 8080\n\
         \x20           periodSeconds: 10\n"
    )
}

fn render_keda_service(slug: &str) -> String {
    format!(
        "apiVersion: v1\n\
         kind: Service\n\
         metadata:\n\
         \x20 name: {slug}\n\
         spec:\n\
         \x20 selector:\n\
         \x20   app: {slug}\n\
         \x20 ports:\n\
         \x20   - name: http\n\
         \x20     port: 80\n\
         \x20     targetPort: 8080\n"
    )
}

fn render_keda_http_route(slug: &str, domain: &str) -> String {
    format!(
        "# Holds a request while a replica starts from zero. Requires KEDA and its HTTP Add-on (0.14 or\n\
         # later): point your ingress at keda-add-ons-http-interceptor-proxy.keda:8080, not at the app.\n\
         apiVersion: http.keda.sh/v1beta1\n\
         kind: InterceptorRoute\n\
         metadata:\n\
         \x20 name: {slug}\n\
         spec:\n\
         \x20 target:\n\
         \x20   service: {slug}\n\
         \x20   port: 80\n\
         \x20 rules:\n\
         \x20   - hosts:\n\
         \x20       - {domain}\n\
         \x20 scalingMetric:\n\
         \x20   concurrency:\n\
         \x20     targetValue: 50\n"
    )
}

/// The work that needs a replica now: jobs that are due or in a worker's hands (so a busy app is
/// not stopped under them) and durable runs that are due or running.
const KEDA_WORK_QUERY: &str = "SELECT \
    (SELECT COUNT(*) FROM blok_dispatch WHERE status = 'claimed' OR (status = 'pending' \
    AND COALESCE(run_after_ms, 0) <= EXTRACT(EPOCH FROM now()) * 1000)) + \
    (SELECT COUNT(*) FROM blok_runs WHERE status IN ('running', 'waiting', 'unwinding') \
    AND (owner IS NOT NULL OR next_at_ms <= EXTRACT(EPOCH FROM now()) * 1000))";

/// One `ScaledObject` with every trigger: KEDA refuses a second one for the same Deployment.
fn render_keda_scaler(slug: &str, min: u8) -> String {
    format!(
        "# Scales the Deployment on HTTP requests and on queued jobs and durable runs. KEDA takes one\n\
         # ScaledObject per Deployment, so every trigger goes here. Without the HTTP Add-on, delete the\n\
         # external-push trigger and http-scaled-object.yaml.\n\
         apiVersion: keda.sh/v1alpha1\n\
         kind: ScaledObject\n\
         metadata:\n\
         \x20 name: {slug}\n\
         spec:\n\
         \x20 scaleTargetRef:\n\
         \x20   name: {slug}\n\
         \x20 minReplicaCount: {min} # 1 when the app has a cron: it fires only on a running replica\n\
         \x20 maxReplicaCount: 20 # each replica opens up to BLOK_DB_POOL_MAX (10) + 5 connections and more to read\n\
         \x20 pollingInterval: 10\n\
         \x20 cooldownPeriod: 120\n\
         \x20 triggers:\n\
         \x20   - type: external-push\n\
         \x20     metadata:\n\
         \x20       scalerAddress: keda-add-ons-http-external-scaler.keda:9090\n\
         \x20       interceptorRoute: {slug}\n\
         \x20   - type: postgresql\n\
         \x20     metadata:\n\
         \x20       query: \"{KEDA_WORK_QUERY}\"\n\
         \x20       targetQueryValue: \"10\"\n\
         \x20       connectionFromEnv: DATABASE_URL\n"
    )
}

fn render_cloudrun_yaml(slug: &str, image: &str, min: u8) -> String {
    format!(
        "apiVersion: serving.knative.dev/v1\n\
         kind: Service\n\
         metadata:\n\
         \x20 name: {slug}\n\
         spec:\n\
         \x20 template:\n\
         \x20   metadata:\n\
         \x20     annotations:\n\
         \x20       autoscaling.knative.dev/minScale: \"{min}\"\n\
         \x20       # The workers (crons, queues, durable runs) run between requests too\n\
         \x20       run.googleapis.com/cpu-throttling: \"false\"\n\
         \x20       # More than one replica needs Postgres: set DATABASE_URL, or each keeps its own SQLite and loses it\n\
         \x20       autoscaling.knative.dev/maxScale: \"20\"\n\
         \x20   spec:\n\
         \x20     containerConcurrency: 80\n\
         \x20     containers:\n\
         \x20       - image: {image}\n\
         \x20         ports:\n\
         \x20           - containerPort: 8080\n\
         \x20         startupProbe:\n\
         \x20           httpGet:\n\
         \x20             path: /health\n\
         \x20           periodSeconds: 1 # Cloud Run waits 10 s between tries by default: a slow cold start\n\
         \x20           failureThreshold: 60\n"
    )
}

fn render_fly_toml(slug: &str, min: u8) -> String {
    format!(
        "app = \"{slug}\"\n\
         primary_region = \"gru\"\n\
         # Fly gives a stopping machine 5 s by default: too short for a request still running\n\
         kill_signal = \"SIGTERM\"\n\
         kill_timeout = \"30s\"\n\n\
         [http_service]\n\
         \x20 internal_port = 8080\n\
         \x20 force_https = true\n\
         \x20 auto_stop_machines = \"stop\"\n\
         \x20 auto_start_machines = true\n\
         \x20 min_machines_running = {min}\n\n\
         [[http_service.checks]]\n\
         \x20 grace_period = \"3s\"\n\
         \x20 interval = \"15s\"\n\
         \x20 method = \"GET\"\n\
         \x20 timeout = \"2s\"\n\
         \x20 path = \"/health\"\n"
    )
}

fn render_sam_template(slug: &str) -> String {
    format!(
        "AWSTemplateFormatVersion: '2010-09-09'\n\
         Transform: AWS::Serverless-2016-10-31\n\
         Description: Blok 3 serverless API ({slug}) via AWS Lambda Web Adapter\n\n\
         Parameters:\n\
         \x20 BlokJwtSecret:\n\
         \x20   Type: String\n\
         \x20   NoEcho: true\n\
         \x20   MinLength: 16\n\
         \x20   Description: HS256 JWT signing secret (inject from AWS Secrets Manager)\n\
         \x20 DatabaseUrl:\n\
         \x20   Type: String\n\
         \x20   NoEcho: true\n\
         \x20   AllowedPattern: \"postgres(ql)?://.+\"\n\
         \x20   Description: Postgres of the app. Required, a function's disk is read-only and SQLite cannot open on it\n\n\
         Resources:\n\
         \x20 BlokApiFunction:\n\
         \x20   Type: AWS::Serverless::Function\n\
         \x20   Properties:\n\
         \x20     PackageType: Image\n\
         \x20     Architectures: [arm64]\n\
         \x20     MemorySize: 512\n\
         \x20     Timeout: 30\n\
         \x20     FunctionUrlConfig:\n\
         \x20       AuthType: NONE\n\
         \x20     Environment:\n\
         \x20       Variables:\n\
         \x20         BLOK_JWT_SECRET: !Ref BlokJwtSecret\n\
         \x20         DATABASE_URL: !Ref DatabaseUrl\n\
         \x20         # A function answers one request at a time, and many of them share the database\n\
         \x20         BLOK_DB_POOL_MAX: \"2\"\n\
         \x20     Events:\n\
         \x20       # Every method and path, / included\n\
         \x20       HttpRoot:\n\
         \x20         Type: HttpApi\n\
         \x20   Metadata:\n\
         \x20     Dockerfile: Dockerfile.lambda\n\
         \x20     DockerContext: ../..\n"
    )
}

/// The container app's ARM body, as `blokctl cloud deploy` sends it, with placeholders.
fn render_azure_body(slug: &str, image: &str, min: u8) -> String {
    let body = super::cloud::manual_container_app_body(slug, image, min > 0);
    let text = serde_json::to_string_pretty(&body).unwrap_or_default();
    format!("{text}\n")
}

fn render_azure_readme(slug: &str) -> String {
    let api = super::cloud::API_VERSION;
    format!(
        "# Azure Container Apps, by hand\n\n\
         `containerapp.json` is the ARM body of `Microsoft.App/containerApps` (api-version {api}) that BLOK\n\
         Cloud sends for this app: external ingress on port 8080, readiness on `/ready`, liveness on\n\
         `/health`, min/max replicas with an http scale rule (min 1 when the app has a cron, which fires\n\
         only on a running replica), and its secrets referenced by name. It must stay JSON:\n\
         `az containerapp create --yaml` fails with the current API versions, `az rest` with the JSON works.\n\n\
         ## 1. Build and push the image\n\n\
         ```sh\n\
         az acr build --registry <registry> --image {slug}:1 .\n\
         ```\n\n\
         ## 2. Fill in the placeholders, out of the repository\n\n\
         The secrets get real values, so fill a copy that is never committed:\n\n\
         ```sh\n\
         cp deploy/azure/containerapp.json ~/{slug}.containerapp.json\n\
         ```\n\n\
         - `<location>`, and in `environmentId` `<subscription-id>`, `<resource-group>`, `<environment>` (a\n\
         \x20 Container Apps environment that exists).\n\
         - `image`, and the registry: `<registry>.azurecr.io`, `<registry-username>` and, in the\n\
         \x20 `acr-pull` secret, `<registry-password>` (an ACR token; drop `registries` and the `acr-pull`\n\
         \x20 secret for a public image).\n\
         - Secrets: `db-url` (`DATABASE_URL`, Postgres), `jwt` (`BLOK_JWT_SECRET`) and `connections`\n\
         \x20 (`BLOK_CONNECTIONS_JSON`: the compact JSON of the app's connections, `{{}}` for none).\n\
         - `BLOK_DB_POOL_MAX` is 4 per pool and replica (`serve` keeps two pools); raise it with\n\
         \x20 `maxReplicas` only if the database takes the connections.\n\n\
         ## 3. Create or update the app\n\n\
         ```sh\n\
         az rest --method put \\\n\
         \x20 --url \"https://management.azure.com/subscriptions/<subscription-id>/resourceGroups/<resource-group>/providers/Microsoft.App/containerApps/{slug}?api-version={api}\" \\\n\
         \x20 --body @$HOME/{slug}.containerapp.json\n\
         ```\n\n\
         The same PUT updates the app; its URL is `properties.configuration.ingress.fqdn` in the answer.\n"
    )
}

fn next_steps_hint(target: DeployTarget) -> &'static str {
    match target {
        DeployTarget::Keda => {
            "\nNext steps (Kubernetes + KEDA scale-to-zero):\n\
             \x20 1. Build & push your image: docker build -t <image> . && docker push <image>\n\
             \x20 2. Apply manifests: kubectl apply -f deploy/keda/\n"
        }
        DeployTarget::CloudRun => {
            "\nNext steps (Google Cloud Run):\n\
             \x20 1. Build & push your image: docker build -t <image> . && docker push <image>\n\
             \x20 2. gcloud run services replace deploy/cloudrun/service.yaml\n"
        }
        DeployTarget::Fly => {
            "\nNext steps (Fly.io scale-to-zero):\n\
             \x20 fly secrets set BLOK_JWT_SECRET=<secret> DATABASE_URL=<postgres-url>\n\
             \x20 fly deploy\n"
        }
        DeployTarget::AwsLambda => {
            "\nNext steps (AWS Lambda + Web Adapter):\n\
             \x20 sam build -t deploy/aws-lambda/template.yaml && sam deploy --guided\n"
        }
        DeployTarget::Azure => {
            "\nNext steps (Azure Container Apps, by hand):\n\
             \x20 1. Build & push your image: az acr build --registry <registry> --image <app>:1 .\n\
             \x20 2. Fill a copy of deploy/azure/containerapp.json out of the repository (secrets), then\n\
             \x20    az rest --method put --url <containerApps URL>?api-version=... --body @<copy> (deploy/azure/README.md)\n"
        }
        DeployTarget::Compose => {
            "\nNext steps (Docker Compose, one machine):\n\
             \x20 1. Put POSTGRES_PASSWORD and BLOK_JWT_SECRET in .env (openssl rand -hex 32)\n\
             \x20 2. docker compose up -d --build\n"
        }
        DeployTarget::Systemd => {
            "\nNext steps (a machine with systemd, docs/guides/vps.md):\n\
             \x20 1. Copy the app to /srv/<app>/app and its values to /etc/blok/<app>.env\n\
             \x20 2. Install deploy/systemd/blok-<app>.service in /etc/systemd/system, then systemctl enable --now blok-<app>\n"
        }
    }
}

pub(crate) const DOCKERIGNORE_CONTENT: &str = ".git\n\
target\n\
**/node_modules\n\
.blok/*.secret.json\n\
.blok/build\n\
.blok/vm\n\
.blok/*.sqlite*\n\
deploy\n\
Dockerfile*\n";

#[cfg(test)]
mod tests {
    use blok_domain::EnabledRuntimeConfig;

    use super::*;

    fn runtimes(ids: &[&str]) -> ProjectRuntimeConfig {
        ids.iter().fold(ProjectRuntimeConfig::default(), |cfg, id| {
            cfg.with_runtime(*id, EnabledRuntimeConfig::default())
        })
    }

    fn dockerfile(ids: &[&str]) -> String {
        render_dockerfile(&runtimes(ids), "blokctl:test", false)
    }

    #[test]
    fn the_image_runs_the_workers_and_a_cron_keeps_a_replica_up() {
        assert!(dockerfile(&[]).contains(r#""serve", "--host", "0.0.0.0", "--workers"]"#));
        let lambda = render_lambda_dockerfile(&runtimes(&[]), "blokctl:test", false, false);
        assert!(!lambda.contains("--workers"));

        let dir = std::env::temp_dir().join(format!("blok-deploy-min-{}", std::process::id()));
        let wf = dir.join("workflows/v1/nightly");
        std::fs::create_dir_all(&wf).unwrap();
        assert_eq!(min_replicas(&dir), 0, "no cron: scale to zero");
        let cron = r#"{"name":"nightly","trigger":{"cron":{"schedule":"0 2 * * *"}},"steps":[]}"#;
        std::fs::write(wf.join("nightly.json"), cron).unwrap();
        assert_eq!(
            min_replicas(&dir),
            1,
            "a cron fires only on a running replica"
        );
        assert!(render_fly_toml("app", 1).contains("min_machines_running = 1"));
        assert!(render_keda_scaler("app", 1).contains("FROM blok_dispatch WHERE"));
    }

    #[test]
    fn azure_is_the_cloud_body_with_placeholders_for_every_secret() {
        assert_eq!(DeployTarget::parse("azure").unwrap(), DeployTarget::Azure);
        assert_eq!(DeployTarget::parse("aca").unwrap().as_str(), "azure");
        let body: serde_json::Value =
            serde_json::from_str(&render_azure_body("shop", "img:1", 0)).unwrap();
        let config = &body["properties"]["configuration"];
        assert_eq!(config["ingress"]["external"], true);
        assert_eq!(config["ingress"]["targetPort"], 8080);
        let container = &body["properties"]["template"]["containers"][0];
        assert_eq!(container["image"], "img:1");
        let probe = |kind: &str| {
            container["probes"]
                .as_array()
                .unwrap()
                .iter()
                .find(|p| p["type"] == kind)
                .unwrap()["httpGet"]["path"]
                .clone()
        };
        assert_eq!(probe("Readiness"), "/ready");
        assert_eq!(probe("Liveness"), "/health");
        let scale = &body["properties"]["template"]["scale"];
        assert_eq!(scale["minReplicas"], 0);
        assert!(scale["maxReplicas"].as_u64().unwrap() >= 1);
        assert!(scale["rules"][0]["http"].is_object());
        for secret in config["secrets"].as_array().unwrap() {
            let value = secret["value"].as_str().unwrap();
            assert!(value.starts_with('<') || value == "{}", "{secret}");
        }
        for var in container["env"].as_array().unwrap() {
            let secret = var["secretRef"].as_str();
            assert!(secret.is_some() || !var["name"].as_str().unwrap().contains("SECRET"));
        }
        assert!(
            body["tags"].get("project").is_none(),
            "not a BLOK Cloud app"
        );

        let cron: serde_json::Value =
            serde_json::from_str(&render_azure_body("shop", "img:1", 1)).unwrap();
        assert_eq!(cron["properties"]["template"]["scale"]["minReplicas"], 1);
        let readme = render_azure_readme("shop");
        let api = super::super::cloud::API_VERSION;
        assert!(readme.contains(&format!("/containerApps/shop?api-version={api}")));
        assert!(readme.contains("az rest --method put"));
        assert!(readme.contains("--body @"));
    }

    /// The final stage's package install line.
    /// The Debian packages of the final stage (a build stage may install its own).
    fn packages(dockerfile: &str) -> &str {
        let line = final_stage(dockerfile)
            .lines()
            .find(|l| l.starts_with("RUN apt-get update") && l.contains("ca-certificates"))
            .unwrap();
        line.trim_start_matches("RUN apt-get update && apt-get install -y --no-install-recommends ")
            .trim_end_matches(" \\")
    }

    /// The text of the stage named `name`, up to the next `FROM`.
    fn stage<'a>(dockerfile: &'a str, name: &str) -> &'a str {
        let start = dockerfile.find(&format!(" AS {name}\n")).unwrap();
        let rest = &dockerfile[start..];
        &rest[..rest.find("\nFROM ").unwrap_or(rest.len())]
    }

    fn final_stage(dockerfile: &str) -> &str {
        &dockerfile[dockerfile.find("FROM debian:trixie-slim\n").unwrap()..]
    }

    #[test]
    fn js_and_python_projects_stay_a_single_runtime_stage() {
        let df = dockerfile(&[RUNTIME_NODEJS, RUNTIME_BUN, RUNTIME_PYTHON3]);
        assert!(!df.contains(" AS build-"), "{df}");
        assert!(!df.contains("blokctl build"), "{df}");
        assert_eq!(
            packages(&df),
            "ca-certificates curl unzip python3 python3-pip"
        );
        assert!(df.contains("deb.nodesource.com/setup_26.x"));
        assert!(df.contains("bun.sh/install"));
        assert!(df.contains("pip3 install --no-cache-dir"));
        assert!(df.contains("then npm ci --omit=dev;"), "{df}");
        assert!(df.contains("ARG BLOKCTL_IMAGE=blokctl:test\nFROM ${BLOKCTL_IMAGE} AS blok-bin"));
    }

    /// Runs an install step of the image with a `curl`, a `bash` and an `apt-get` that are not the
    /// real ones: `curl` answers as `downloads` says, the others write their name in `ran`.
    #[cfg(unix)]
    fn install(step: &str, name: &str, downloads: bool) -> (bool, String, String) {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("blok-install-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let at = dir.display().to_string();
        let curl = if downloads {
            "while [ \"$1\" != -o ]; do shift; done; : > \"$2\""
        } else {
            "echo 'curl: (6) Could not resolve host' >&2; exit 6"
        };
        let ran = |tool: &str| format!("echo {tool} >> {at}/ran");
        for (tool, body) in [
            ("curl", curl.to_owned()),
            ("bash", ran("bash")),
            ("apt-get", ran("apt-get")),
        ] {
            let file = dir.join(tool);
            std::fs::write(&file, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        // Its own folders, never this machine's.
        let step = step
            .replace("/tmp/", &format!("{at}/"))
            .replace("/var/lib/apt/", &format!("{at}/apt/"));
        let done = std::process::Command::new("/bin/sh")
            .args(["-c", &step])
            .env("PATH", format!("{at}:/usr/bin:/bin"))
            .output()
            .unwrap();
        let ran = std::fs::read_to_string(dir.join("ran")).unwrap_or_default();
        std::fs::remove_dir_all(&dir).unwrap();
        let said = String::from_utf8_lossy(&done.stderr).into_owned();
        (done.status.success(), said, ran)
    }

    /// BLOK-680: with bun.sh out of reach the build passed, and the image had no Bun.
    #[test]
    #[cfg(unix)]
    fn a_runtime_that_does_not_download_stops_the_build_and_says_why() {
        let steps = runtime_steps(&runtimes(&[RUNTIME_NODEJS, RUNTIME_BUN]));
        for (step, name, host, tools) in [
            (
                &steps[1],
                "Node.js",
                "deb.nodesource.com",
                "bash\napt-get\n",
            ),
            (&steps[2], "Bun", "bun.sh", "bash\n"),
        ] {
            let (ok, said, ran) = install(step, name, false);
            assert!(!ok, "{name}: {said}");
            assert_eq!(ran, "", "{name}: nothing goes on without the download");
            assert!(said.contains("Could not resolve host"), "{said}");
            assert!(
                said.contains(&format!("{name} is not in the image")) && said.contains(host),
                "{said}"
            );
            let (ok, said, ran) = install(step, name, true);
            assert!(ok, "{name}: {said}");
            assert_eq!(ran, tools, "{name}");
        }
    }

    /// A page app's client builds in its own stage, and only its `public/` output enters the image.
    #[test]
    fn a_page_app_client_is_built_in_a_stage_and_copied_into_public() {
        let df = render_dockerfile(&runtimes(&[]), "blokctl:test", true);
        let stage = df.find("FROM oven/bun:1 AS client").unwrap();
        let base = df.find(&format!("FROM {BASE_IMAGE}\n")).unwrap();
        let copy = df
            .find("COPY --from=client /app/public/ /app/public/")
            .unwrap();
        let app = df.find("COPY . .").unwrap();
        assert!(stage < base && app < copy, "{df}");
        assert!(df.contains("RUN bun run build"), "{df}");
        assert!(!render_dockerfile(&runtimes(&[]), "blokctl:test", false).contains("AS client"));
        assert!(DOCKERIGNORE_CONTENT.contains("**/node_modules\n"));
    }

    /// With `client/src/ssr.tsx`, the client stage's `bun run build` also writes the SSR bundle:
    /// the image gets it and, only then, the bun that `serve` runs it with.
    #[test]
    fn a_page_app_ships_its_ssr_bundle_and_the_bun_that_runs_it() {
        let df = render_dockerfile(&runtimes(&[]), "blokctl:test", true);
        let client = stage(&df, "client");
        let build = client.find("RUN bun run build\n").unwrap();
        let bun = client
            .find("if [ -f /app/.blok/build/ssr/ssr.js ]; then cp \"$(command -v bun)\" /ssr-bin/; fi")
            .unwrap();
        assert!(build < bun, "{client}");
        assert!(
            client.contains("mkdir -p /app/.blok/build/ssr /ssr-bin"),
            "{client}"
        );
        let image = final_stage(&df);
        assert!(
            image.contains("COPY --from=client /app/.blok/build/ssr/ /app/.blok/build/ssr/\n"),
            "{image}"
        );
        assert!(
            image.contains("COPY --from=client /ssr-bin/ /usr/local/bin/\n"),
            "{image}"
        );
        assert!(
            !image.contains("bun.sh/install"),
            "no Bun runtime: bun comes from the client stage"
        );
    }

    /// `node_modules` is left out of the image, so the image installs the packages for Linux itself.
    #[test]
    fn js_packages_are_installed_in_the_image_not_copied_from_the_host() {
        let node = dockerfile(&[RUNTIME_NODEJS]);
        assert!(
            node.contains(
                "then npm ci --omit=dev; elif [ -f package.json ]; then npm install --omit=dev;"
            ),
            "{node}"
        );
        let bun = dockerfile(&[RUNTIME_BUN]);
        assert!(bun.contains("then bun install --production;"), "{bun}");
        assert!(!bun.contains("npm "), "{bun}");
        assert!(!dockerfile(&[RUNTIME_PYTHON3]).contains("install --omit"));
    }

    #[test]
    fn go_ruby_java_compile_in_build_stages_and_ship_only_run_times() {
        let df = dockerfile(&["runtime.go", "runtime.ruby", "runtime.java"]);
        assert!(
            df.contains("ARG GO_IMAGE=golang:1-trixie\nARG JDK_IMAGE=eclipse-temurin:21-jdk\n")
        );
        for (lang, image) in [("go", "${GO_IMAGE}"), ("java", "${JDK_IMAGE}")] {
            let build = stage(&df, &format!("build-{lang}"));
            assert!(
                df.contains(&format!("FROM {image} AS build-{lang}\n")),
                "{df}"
            );
            assert!(
                build
                    .contains("COPY --from=blok-bin /usr/local/bin/blokctl /usr/local/bin/blokctl")
            );
            let layer = packages_layer(PolyLang::parse(lang).unwrap());
            assert!(build.contains(&format!(
                "WORKDIR /app\n{layer}COPY . .\nRUN blokctl build --lang {lang} --out /blok-dist\n"
            )));
            // Go downloads its locked modules (ADR 0042) before the project is copied.
            assert_eq!(
                build.contains("COPY blok.json locks* /app/locks/\n"),
                lang == "go",
                "{build}"
            );
        }
        let ruby = stage(&df, "build-ruby");
        assert!(
            df.contains("FROM debian:trixie-slim AS build-ruby\n") && ruby.contains("ruby-dev"),
            "Ruby gems build against the final image's Ruby: {df}"
        );
        assert_eq!(
            packages(&df),
            "ca-certificates curl unzip ruby openjdk-21-jre-headless"
        );
        let runtime = final_stage(&df);
        assert!(
            !runtime.contains("golang") && !runtime.contains("jdk:"),
            "{runtime}"
        );
        let project = runtime.find("COPY . .\n").unwrap();
        let go = runtime
            .find("COPY --from=build-go /blok-dist/ /app/\n")
            .unwrap();
        let java = runtime
            .find("COPY --from=build-java /blok-dist/ /app/\n")
            .unwrap();
        let chown = runtime.find("RUN chown -R blok:blok /app").unwrap();
        assert!(project < go && go < java && java < chown, "{runtime}");
        assert!(runtime.contains("ENV LANG=C.UTF-8"));
    }

    #[test]
    fn natively_compiled_workers_need_no_run_time_package() {
        let df = dockerfile(&["runtime.go", "runtime.rust", "runtime.dart"]);
        for lang in ["go", "rust", "dart"] {
            assert!(df.contains(&format!("RUN blokctl build --lang {lang} --out /blok-dist")));
            assert!(df.contains(&format!("COPY --from=build-{lang} /blok-dist/ /app/")));
        }
        assert!(df.contains("FROM ${RUST_IMAGE} AS build-rust"));
        assert!(df.contains("FROM ${DART_IMAGE} AS build-dart"));
        assert_eq!(packages(&df), "ca-certificates curl unzip");
        assert!(!final_stage(&df).contains("COPY --from=dotnet-runtime"));
    }

    #[test]
    fn scripted_languages_install_their_interpreter_and_only_packages_build() {
        let df = dockerfile(&["runtime.ruby", "runtime.php", "runtime.elixir"]);
        assert_eq!(
            packages(&df),
            "ca-certificates curl unzip ruby php-cli elixir"
        );
        assert!(
            stage(&df, "build-php").contains("COPY --from=composer:2 /usr/bin/composer"),
            "{df}"
        );
        for lang in ["ruby", "php", "elixir"] {
            assert!(df.contains(&format!(
                "RUN blokctl build --lang {lang} --out /blok-dist\n"
            )));
        }
        let runtime = final_stage(&df);
        assert!(
            !runtime.contains("ruby-dev") && !runtime.contains("composer"),
            "no compiler or package manager in the final image: {runtime}"
        );
    }

    #[test]
    fn elixir_installs_its_packages_on_the_final_images_base() {
        let df = dockerfile(&["runtime.elixir"]);
        let build = stage(&df, "build-elixir");
        assert!(
            df.contains("FROM debian:trixie-slim AS build-elixir\n"),
            "{df}"
        );
        assert!(build.contains("install -y --no-install-recommends ca-certificates elixir"));
        assert!(build.contains("RUN blokctl build --lang elixir --out /blok-dist"));
        assert!(final_stage(&df).contains("COPY --from=build-elixir /blok-dist/ /app/"));
        assert_eq!(packages(&df), "ca-certificates curl unzip elixir");
    }

    #[test]
    fn the_dev_vm_installs_python_as_the_image_does() {
        let ids = ["runtime.python3", "runtime.nodejs"];
        let df = dockerfile(&ids);
        let steps = runtime_steps(&runtimes(&ids));
        assert!(steps[0].contains("python3 python3-pip"), "{steps:?}");
        for step in &steps {
            assert!(df.contains(&format!("RUN {step}\n")), "{step}\n{df}");
        }
        assert!(df.contains(&format!("then {PIP_INSTALL}; fi")), "{df}");
    }

    #[test]
    fn kotlin_and_java_share_one_jdk_and_one_jre() {
        let df = dockerfile(&["runtime.java", "runtime.kotlin"]);
        assert_eq!(df.matches("ARG JDK_IMAGE=").count(), 1, "{df}");
        assert!(df.contains("ARG KOTLIN_VERSION=2.5.0\n"));
        let kotlin = stage(&df, "build-kotlin");
        assert!(kotlin.contains("ARG KOTLIN_VERSION\n"), "{kotlin}");
        assert!(
            kotlin.contains("kotlin-compiler-${KOTLIN_VERSION}.zip"),
            "{kotlin}"
        );
        assert!(
            kotlin.contains("ENV PATH=/opt/kotlinc/bin:$PATH\nWORKDIR /app"),
            "{kotlin}"
        );
        assert_eq!(df.matches("openjdk-21-jre-headless").count(), 1);
    }

    #[test]
    fn csharp_ships_the_dotnet_runtime_matching_its_sdk() {
        let df = dockerfile(&["runtime.csharp"]);
        assert!(df.contains("ARG DOTNET_VERSION=10.0\n"));
        assert!(
            df.contains("FROM mcr.microsoft.com/dotnet/sdk:${DOTNET_VERSION} AS build-csharp\n")
        );
        assert!(df.contains(
            "FROM mcr.microsoft.com/dotnet/runtime:${DOTNET_VERSION} AS dotnet-runtime\n"
        ));
        let runtime = final_stage(&df);
        assert!(runtime.contains("COPY --from=dotnet-runtime /usr/share/dotnet /usr/share/dotnet"));
        assert!(runtime.contains("RUN ln -s /usr/share/dotnet/dotnet /usr/local/bin/dotnet"));
        assert_eq!(packages(&df), "ca-certificates curl unzip");
    }

    #[test]
    fn swift_copies_the_runtime_libraries_of_its_build_stage() {
        let df = dockerfile(&["runtime.swift"]);
        assert!(df.contains("ARG SWIFT_IMAGE=swift:6.4-trixie\n"));
        assert!(
            final_stage(&df).contains(
                "COPY --from=build-swift /usr/lib/swift/linux/*.so /usr/lib/swift/linux/"
            )
        );
    }

    #[test]
    fn the_dev_vm_builds_each_compiled_worker_on_its_build_stage_image() {
        for lang in PolyLang::ALL {
            let Some(image) = build_image(lang) else {
                assert!(matches!(
                    lang,
                    PolyLang::Ruby | PolyLang::Php | PolyLang::Elixir
                ));
                continue;
            };
            let df = dockerfile(&[lang.runtime_id()]);
            // The stage's `FROM`, with the Dockerfile's own `ARG` defaults put in.
            let from = df
                .lines()
                .find_map(|l| l.strip_suffix(&format!(" AS build-{}", lang.slug())))
                .and_then(|l| l.strip_prefix("FROM "))
                .unwrap();
            let resolved = df
                .lines()
                .filter_map(|l| l.strip_prefix("ARG ")?.split_once('='))
                .fold(from.to_owned(), |from, (name, value)| {
                    from.replace(&format!("${{{name}}}"), value)
                });
            assert_eq!(image.image, resolved, "{lang:?}");
            let stage = stage(&df, &format!("build-{}", lang.slug()));
            for step in image.steps.iter().filter(|s| !s.starts_with("export ")) {
                assert!(stage.contains(&format!("RUN {step}\n")), "{step}\n{stage}");
            }
            if let Some(path) = image.path {
                assert!(
                    stage.contains(&format!("ENV PATH={path}:$PATH\n")),
                    "{stage}"
                );
            }
        }
        let kotlin = build_image(PolyLang::Kotlin).unwrap();
        assert_eq!(kotlin.image, "eclipse-temurin:21-jdk");
        assert!(
            kotlin
                .steps
                .contains(&"export KOTLIN_VERSION='2.5.0'".to_owned())
        );
        assert_eq!(kotlin.path, Some("/opt/kotlinc/bin"));
        let csharp = build_image(PolyLang::CSharp).unwrap();
        assert_eq!(csharp.image, "mcr.microsoft.com/dotnet/sdk:10.0");
        assert_eq!(csharp.steps, Vec::<String>::new());
    }

    #[test]
    fn a_polyglot_runtime_reached_over_grpc_is_left_to_its_sidecar() {
        let sidecar = EnabledRuntimeConfig {
            endpoint: Some("http://go-sidecar:10001".into()),
            ..EnabledRuntimeConfig::default()
        };
        let port_only = EnabledRuntimeConfig {
            port: Some(10002),
            ..EnabledRuntimeConfig::default()
        };
        let cfg = runtimes(&["runtime.ruby"])
            .with_runtime("runtime.go", sidecar)
            .with_runtime("runtime.java", port_only);
        let df = render_dockerfile(&cfg, "blokctl:test", false);
        assert!(
            !df.contains("AS build-go") && !df.contains("AS build-java"),
            "{df}"
        );
        assert_eq!(packages(&df), "ca-certificates curl unzip ruby");
    }

    #[test]
    fn every_language_together_renders_one_build_stage_per_compiled_worker() {
        let all: Vec<&str> = PolyLang::ALL.iter().map(|lang| lang.runtime_id()).collect();
        let df = dockerfile(&all);
        for lang in PolyLang::ALL {
            let compiled = !lang.runtime_files().is_empty();
            let name = format!("build-{}", lang.slug());
            assert_eq!(df.contains(&format!(" AS {name}\n")), compiled, "{name}");
            if compiled {
                let expected = format!("WORKDIR /app\n{}COPY . .\n", packages_layer(lang));
                assert!(stage(&df, &name).contains(&expected), "{name}");
            }
        }
        assert_eq!(df.matches(" AS build-").count(), 10);
        assert_eq!(df.matches("FROM debian:trixie-slim\n").count(), 1);
        assert_eq!(
            packages(&df),
            "ca-certificates curl unzip ruby php-cli elixir openjdk-21-jre-headless"
        );
    }

    #[test]
    fn the_lambda_image_keeps_the_adapter_and_the_build_stages() {
        let df = render_lambda_dockerfile(&runtimes(&["runtime.go"]), "blokctl:test", false, false);
        assert!(df.contains("FROM ${GO_IMAGE} AS build-go"));
        let runtime = final_stage(&df);
        assert!(runtime.contains("/opt/extensions/lambda-adapter"));
        assert!(runtime.contains("COPY --from=build-go /blok-dist/ /app/"));
    }

    fn project_dir(name: &str, files: &[(&str, &str)]) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("blok-deps-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (rel, text) in files {
            std::fs::write(dir.join(rel), text).unwrap();
        }
        dir
    }

    fn deps_first(ids: &[&str], client: bool) -> String {
        render_dockerfile_inner(&runtimes(ids), ("blokctl:test", client, true), "", true)
    }

    #[test]
    fn packages_install_from_their_manifests_before_the_project_is_copied() {
        let df = deps_first(&[RUNTIME_NODEJS, RUNTIME_PYTHON3], true);
        let runtime = final_stage(&df);
        let manifests = runtime.find(DEPS_MANIFESTS).unwrap();
        let npm = runtime.find("then npm ci --omit=dev;").unwrap();
        let pip = runtime.find("pip3 install --no-cache-dir").unwrap();
        let owned = runtime.find("\t&& chown -R blok:blok /app\n").unwrap();
        let project = runtime.find("COPY --chown=blok:blok . .\n").unwrap();
        assert!(
            manifests < npm && npm < pip && pip < owned && owned < project,
            "{df}"
        );
        // The project layer is copied as `blok`, so no chown of the whole /app follows it.
        assert!(!runtime[project..].contains("RUN chown"), "{df}");
        assert!(runtime.contains("COPY --chown=blok:blok --from=client /app/public/ /app/public/"));
        assert!(
            runtime.contains("\nCOPY --from=client /ssr-bin/ /usr/local/bin/\n"),
            "{df}"
        );
        assert_eq!(runtime.matches("\nRUN ").count(), 4, "{df}"); // apt, Node.js, the packages, useradd
    }

    #[test]
    fn a_project_without_packages_keeps_one_copy_and_one_chown() {
        let df = deps_first(&["runtime.go"], false);
        let runtime = final_stage(&df);
        assert!(!runtime.contains(DEPS_MANIFESTS), "{df}");
        let tail =
            "COPY --from=build-go /blok-dist/ /app/\nRUN chown -R blok:blok /app\nUSER blok\n";
        assert!(
            runtime.contains("WORKDIR /app\nCOPY . .\n") && runtime.contains(tail),
            "{df}"
        );
        assert_eq!(dockerfile(&["runtime.go"]), df);
    }

    #[test]
    fn deps_go_first_only_when_the_manifests_alone_install_them() {
        let safe = |name: &str, files: &[(&str, &str)]| deps_layer_safe(&project_dir(name, files));
        assert!(safe("none", &[]));
        assert!(safe(
            "plain",
            &[(
                "package.json",
                r#"{"dependencies":{"pg":"^8"},"scripts":{"start":"x"}}"#
            )]
        ));
        assert!(!safe(
            "hook",
            &[("package.json", r#"{"scripts":{"postinstall":"node x.js"}}"#)]
        ));
        assert!(!safe(
            "prepare",
            &[("package.json", r#"{"scripts":{"prepare":"tsc"}}"#)]
        ));
        assert!(!safe(
            "workspaces",
            &[("package.json", r#"{"workspaces":["a"]}"#)]
        ));
        assert!(!safe(
            "local",
            &[("package.json", r#"{"dependencies":{"x":"file:../x"}}"#)]
        ));
        assert!(!safe("broken", &[("package.json", "{")]));
        assert!(safe(
            "pip",
            &[(
                "requirements.txt",
                "# pinned\nrequests==2.32 # http\n--index-url https://pypi.org/simple\n"
            )]
        ));
        assert!(!safe("include", &[("requirements.txt", "-r base.txt\n")]));
        assert!(!safe("editable", &[("requirements.txt", "-e .\n")]));
        assert!(!safe("path", &[("requirements.txt", "./wheels/x.whl\n")]));
        assert!(!safe("url", &[("requirements.txt", "x @ file:///tmp/x\n")]));
    }

    #[test]
    fn deploy_init_installs_first_only_for_a_safe_project() {
        let dir = project_dir(
            "render",
            &[(
                "blok.json",
                r#"{"name":"shop","runtimes":{"enabled":["runtime.nodejs"]}}"#,
            )],
        );
        let render = |dir: &Path| {
            render_project_dockerfile(dir, &runtimes(&[RUNTIME_NODEJS]), "blokctl:test")
        };
        assert!(render(&dir).contains(DEPS_MANIFESTS));
        std::fs::write(
            dir.join("package.json"),
            r#"{"scripts":{"postinstall":"x"}}"#,
        )
        .unwrap();
        let df = render(&dir);
        assert!(
            !df.contains(DEPS_MANIFESTS) && df.contains("WORKDIR /app\nCOPY . .\n"),
            "{df}"
        );
    }
}
