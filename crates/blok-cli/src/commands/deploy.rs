//! `blokctl deploy init --target <keda|cloudrun|fly|aws-lambda>` — generates runtime-aware
//! minimal `Dockerfile` + serverless scale-to-zero deployment manifests for any Blok 3 project.

use std::fmt::Write as _;
use std::path::Path;

use blok_domain::{BlokError, ProjectRuntimeConfig, RUNTIME_BUN, RUNTIME_NODEJS, RUNTIME_PYTHON3};

use crate::project::{BlokProjectConfig, cli_io};

/// Supported serverless deployment targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeployTarget {
    Keda,
    CloudRun,
    Fly,
    AwsLambda,
}

impl DeployTarget {
    pub fn parse(raw: &str) -> Result<Self, BlokError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "keda" | "k8s" | "eks" => Ok(Self::Keda),
            "cloudrun" | "cloud-run" | "gcp" => Ok(Self::CloudRun),
            "fly" | "flyio" | "fly-io" => Ok(Self::Fly),
            "aws-lambda" | "lambda" | "sam" => Ok(Self::AwsLambda),
            other => Err(BlokError::invalid_input(
                format!(
                    "Unknown deploy target \"{other}\". Supported targets: keda, cloudrun, fly, aws-lambda."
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
        }
    }
}

/// Generates a runtime-minimal `Dockerfile`, `.dockerignore`, and target serverless manifests.
pub fn cmd_deploy_init(
    project_dir: &Path,
    target_raw: &str,
    image: Option<&str>,
    base_image: Option<&str>,
    host_domain: Option<&str>,
) -> Result<String, BlokError> {
    let target = DeployTarget::parse(target_raw)?;
    let project = BlokProjectConfig::load(project_dir)?;
    let slug = sanitize_dns_label(&project.name);
    let image_ref = image.map_or_else(
        || format!("ghcr.io/your-org/{slug}:latest"),
        ToOwned::to_owned,
    );
    let blokctl_base = base_image.unwrap_or("ghcr.io/well-prado/blokctl:latest");
    let domain = host_domain.map_or_else(|| format!("{slug}.example.com"), ToOwned::to_owned);

    let mut written = Vec::new();
    write_file(
        project_dir,
        "Dockerfile",
        &render_dockerfile(&project.runtimes, blokctl_base),
        &mut written,
    )?;
    write_file(
        project_dir,
        ".dockerignore",
        DOCKERIGNORE_CONTENT,
        &mut written,
    )?;

    match target {
        DeployTarget::Keda => {
            write_keda_files(project_dir, &slug, &image_ref, &domain, &mut written)?;
        }
        DeployTarget::CloudRun => write_file(
            project_dir,
            "deploy/cloudrun/service.yaml",
            &render_cloudrun_yaml(&slug, &image_ref),
            &mut written,
        )?,
        DeployTarget::Fly => write_file(
            project_dir,
            "fly.toml",
            &render_fly_toml(&slug),
            &mut written,
        )?,
        DeployTarget::AwsLambda => {
            write_file(
                project_dir,
                "Dockerfile.lambda",
                &render_lambda_dockerfile(&project.runtimes, blokctl_base),
                &mut written,
            )?;
            write_file(
                project_dir,
                "deploy/aws-lambda/template.yaml",
                &render_sam_template(&slug),
                &mut written,
            )?;
        }
    }

    let mut out = format!(
        "Generated serverless deployment files for \"{}\" (target: {}):\n",
        project.name,
        target.as_str()
    );
    for rel in &written {
        let _ = writeln!(&mut out, "  - {rel}");
    }
    out.push_str(next_steps_hint(target, &slug));
    Ok(out)
}

fn write_keda_files(
    project_dir: &Path,
    slug: &str,
    image: &str,
    domain: &str,
    written: &mut Vec<String>,
) -> Result<(), BlokError> {
    write_file(
        project_dir,
        "deploy/keda/deployment.yaml",
        &render_keda_deployment(slug, image),
        written,
    )?;
    write_file(
        project_dir,
        "deploy/keda/service.yaml",
        &render_keda_service(slug),
        written,
    )?;
    write_file(
        project_dir,
        "deploy/keda/http-scaled-object.yaml",
        &render_keda_http_scaler(slug, domain),
        written,
    )?;
    write_file(
        project_dir,
        "deploy/keda/queue-scaled-object.yaml",
        &render_keda_queue_scaler(slug),
        written,
    )
}

fn render_dockerfile(runtimes: &ProjectRuntimeConfig, blokctl_base: &str) -> String {
    render_dockerfile_inner(runtimes, blokctl_base, "")
}

fn render_lambda_dockerfile(runtimes: &ProjectRuntimeConfig, blokctl_base: &str) -> String {
    render_dockerfile_inner(
        runtimes,
        blokctl_base,
        "# AWS Lambda Web Adapter runs `blokctl serve` directly inside AWS Lambda (scale-to-zero)\n\
         COPY --from=public.ecr.aws/awsguru/aws-lambda-adapter:0.8.4 /lambda-adapter /opt/extensions/lambda-adapter\n\
         ENV AWS_LWA_PORT=8080 AWS_LWA_READINESS_CHECK_PATH=/health\n\n",
    )
}

fn render_dockerfile_inner(
    runtimes: &ProjectRuntimeConfig,
    blokctl_base: &str,
    pre_user_extra: &str,
) -> String {
    let needs_node = runtimes.enabled.contains_key(RUNTIME_NODEJS);
    let needs_bun = runtimes.enabled.contains_key(RUNTIME_BUN);
    let needs_python = runtimes.enabled.contains_key(RUNTIME_PYTHON3);

    let mut install_cmds = String::new();
    if needs_node {
        install_cmds.push_str(
            "# Install Node.js 22 LTS (enabled in blok.json)\n\
             RUN curl -fsSL https://deb.nodesource.com/setup_22.x | bash - \\\n\
             \t&& apt-get install -y --no-install-recommends nodejs \\\n\
             \t&& rm -rf /var/lib/apt/lists/*\n\n",
        );
    }
    if needs_bun {
        install_cmds.push_str(
            "# Install Bun runtime (enabled in blok.json)\n\
             RUN curl -fsSL https://bun.sh/install | BUN_INSTALL=/usr/local bash\n\n",
        );
    }
    if needs_python {
        install_cmds.push_str(
            "# Install Python 3 runtime (enabled in blok.json)\n\
             RUN apt-get update && apt-get install -y --no-install-recommends python3 python3-pip \\\n\
             \t&& rm -rf /var/lib/apt/lists/*\n\n",
        );
    }

    let py_deps = if needs_python {
        "RUN if [ -f requirements.txt ]; then pip3 install --no-cache-dir --break-system-packages -r requirements.txt; fi\n"
    } else {
        ""
    };

    format!(
        "# Auto-generated by `blokctl deploy init` (minimal image tailored to blok.json)\n\
         ARG BLOKCTL_IMAGE={blokctl_base}\n\
         FROM ${{BLOKCTL_IMAGE}} AS blok-bin\n\n\
         FROM debian:bookworm-slim\n\
         RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl unzip \\\n\
         \t&& rm -rf /var/lib/apt/lists/*\n\n\
         {install_cmds}\
         COPY --from=blok-bin /usr/local/bin/blokctl /usr/local/bin/blokctl\n\
         {pre_user_extra}\
         RUN useradd --create-home --uid 10001 blok\n\
         WORKDIR /app\n\
         COPY blok.json ./\n\
         COPY nodes ./nodes\n\
         COPY workflows ./workflows\n\
         COPY .blok ./.blok\n\
         {py_deps}\
         RUN chown -R blok:blok /app\n\
         USER blok\n\
         ENV PORT=8080\n\
         EXPOSE 8080\n\
         HEALTHCHECK --interval=10s --timeout=2s --retries=3 CMD curl -fsS http://127.0.0.1:${{PORT}}/health || exit 1\n\
         ENTRYPOINT [\"blokctl\", \"serve\", \"--host\", \"0.0.0.0\"]\n"
    )
}

fn render_keda_deployment(slug: &str, image: &str) -> String {
    format!(
        "apiVersion: apps/v1\n\
         kind: Deployment\n\
         metadata:\n\
         \x20 name: {slug}\n\
         spec:\n\
         \x20 replicas: 0 # Managed by KEDA HTTPScaledObject (scale-to-zero)\n\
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
         \x20             path: /health\n\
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

fn render_keda_http_scaler(slug: &str, domain: &str) -> String {
    format!(
        "# Requires KEDA + KEDA HTTP Add-on installed in your EKS/k3s/GKE cluster\n\
         apiVersion: http.keda.sh/v1alpha1\n\
         kind: HTTPScaledObject\n\
         metadata:\n\
         \x20 name: {slug}-http\n\
         spec:\n\
         \x20 hosts:\n\
         \x20   - {domain}\n\
         \x20 scaleTargetRef:\n\
         \x20   name: {slug}\n\
         \x20   kind: Deployment\n\
         \x20   apiVersion: apps/v1\n\
         \x20   service: {slug}\n\
         \x20   port: 80\n\
         \x20 replicas:\n\
         \x20   min: 0\n\
         \x20   max: 20\n\
         \x20 scaledownPeriod: 300\n\
         \x20 scalingMetric:\n\
         \x20   concurrency:\n\
         \x20     targetValue: 50\n"
    )
}

fn render_keda_queue_scaler(slug: &str) -> String {
    format!(
        "# Optional KEDA ScaledObject for scaling Blok Queue/Outbox workers from 0 -> N\n\
         apiVersion: keda.sh/v1alpha1\n\
         kind: ScaledObject\n\
         metadata:\n\
         \x20 name: {slug}-queue\n\
         spec:\n\
         \x20 scaleTargetRef:\n\
         \x20   name: {slug}\n\
         \x20 minReplicaCount: 0\n\
         \x20 maxReplicaCount: 20\n\
         \x20 cooldownPeriod: 120\n\
         \x20 triggers:\n\
         \x20   - type: postgresql\n\
         \x20     metadata:\n\
         \x20       query: \"SELECT COUNT(*) FROM blok_dispatch_queue WHERE status = 'pending'\"\n\
         \x20       targetQueryValue: \"10\"\n\
         \x20       connectionFromEnv: DATABASE_URL\n"
    )
}

fn render_cloudrun_yaml(slug: &str, image: &str) -> String {
    format!(
        "apiVersion: serving.knative.dev/v1\n\
         kind: Service\n\
         metadata:\n\
         \x20 name: {slug}\n\
         spec:\n\
         \x20 template:\n\
         \x20   metadata:\n\
         \x20     annotations:\n\
         \x20       autoscaling.knative.dev/minScale: \"0\"\n\
         \x20       autoscaling.knative.dev/maxScale: \"20\"\n\
         \x20   spec:\n\
         \x20     containerConcurrency: 80\n\
         \x20     containers:\n\
         \x20       - image: {image}\n\
         \x20         ports:\n\
         \x20           - containerPort: 8080\n\
         \x20         startupProbe:\n\
         \x20           httpGet:\n\
         \x20             path: /health\n"
    )
}

fn render_fly_toml(slug: &str) -> String {
    format!(
        "app = \"{slug}\"\n\
         primary_region = \"gru\"\n\n\
         [http_service]\n\
         \x20 internal_port = 8080\n\
         \x20 force_https = true\n\
         \x20 auto_stop_machines = \"stop\"\n\
         \x20 auto_start_machines = true\n\
         \x20 min_machines_running = 0\n\n\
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
         \x20         BLOK_JWT_SECRET: change-me-in-secrets-manager\n\
         \x20     Events:\n\
         \x20       HttpRoot:\n\
         \x20         Type: HttpApi\n\
         \x20         Properties:\n\
         \x20           Path: /{{proxy+}}\n\
         \x20           Method: ANY\n\
         \x20   Metadata:\n\
         \x20     Dockerfile: Dockerfile.lambda\n\
         \x20     DockerContext: ../..\n"
    )
}

fn next_steps_hint(target: DeployTarget, slug: &str) -> &'static str {
    match target {
        DeployTarget::Keda => {
            "\nNext steps (Kubernetes + KEDA scale-to-zero):\n\
             \x20 1. Build & push your image: docker build -t <image> . && docker push <image>\n\
             \x20 2. Apply manifests: kubectl apply -f deploy/keda/\n"
        }
        DeployTarget::CloudRun => {
            "\nNext steps (Google Cloud Run):\n\
             \x20 gcloud run deploy --source . --allow-unauthenticated --min-instances 0\n"
        }
        DeployTarget::Fly => {
            let _ = slug;
            "\nNext steps (Fly.io scale-to-zero):\n\
             \x20 fly secrets set BLOK_JWT_SECRET=<secret> DATABASE_URL=<postgres-url>\n\
             \x20 fly deploy\n"
        }
        DeployTarget::AwsLambda => {
            "\nNext steps (AWS Lambda + Web Adapter):\n\
             \x20 sam build -t deploy/aws-lambda/template.yaml && sam deploy --guided\n"
        }
    }
}

fn write_file(
    root: &Path,
    rel: &str,
    content: &str,
    written: &mut Vec<String>,
) -> Result<(), BlokError> {
    let dest = root.join(rel);
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| cli_io("mkdir deploy dir", &e))?;
    }
    std::fs::write(&dest, content).map_err(|e| cli_io("write deploy file", &e))?;
    written.push(rel.to_owned());
    Ok(())
}

fn sanitize_dns_label(raw: &str) -> String {
    let out: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "blok-app".to_owned()
    } else {
        trimmed.to_owned()
    }
}

const DOCKERIGNORE_CONTENT: &str = ".git\n\
target\n\
node_modules\n\
.blok/connections.secret.json\n\
.blok/*.sqlite*\n\
deploy\n";
