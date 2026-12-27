//! What `blokctl deploy init --studio` adds to a target (BLOK-455): the app's own image a second
//! time, running `blokctl studio serve`, asleep until somebody opens it. Each file is separate from
//! the app's, so Studio is turned on and off without touching the app.

use blok_domain::BlokError;
use serde_json::json;

use super::deploy::DeployTarget;

/// What a file is written for.
pub(super) struct Studio<'a> {
    pub slug: &'a str,
    pub image: &'a str,
    /// The app's own domain; Studio answers on `studio.<domain>`.
    pub domain: &'a str,
}

impl Studio<'_> {
    fn fill(&self, template: &str) -> String {
        template
            .replace("@slug@", self.slug)
            .replace("@image@", self.image)
            .replace("@domain@", self.domain)
    }

    /// The files of `target`, as `(path, content)`.
    pub fn files(&self, target: DeployTarget) -> Result<Vec<(String, String)>, BlokError> {
        let one = |rel: &str, template| vec![(self.fill(rel), self.fill(template))];
        Ok(match target {
            DeployTarget::Keda => one("deploy/keda/studio/studio.yaml", KEDA),
            DeployTarget::CloudRun => one("deploy/cloudrun/studio.yaml", CLOUD_RUN),
            DeployTarget::Fly => one("fly.studio.toml", FLY),
            DeployTarget::Azure => vec![("deploy/azure/studio.json".to_owned(), self.azure())],
            // Its service is in compose.yaml, behind a profile.
            DeployTarget::Compose => Vec::new(),
            DeployTarget::Systemd => {
                let mut files = one("deploy/systemd/blok-@slug@-studio.service", SYSTEMD);
                files.extend(one("deploy/systemd/edge.json", EDGE));
                files.extend(one("deploy/systemd/blok-edge.service", EDGE_UNIT));
                files
            }
            DeployTarget::AwsLambda => return Err(no_lambda()),
        })
    }

    /// The app's own body, with another command and no reason to keep a replica up.
    fn azure(&self) -> String {
        let name = format!("{}-studio", self.slug);
        let mut body = super::cloud::manual_container_app_body(&name, self.image, false);
        let template = &mut body["properties"]["template"];
        let container = &mut template["containers"][0];
        container["name"] = json!("studio");
        container["command"] = json!(["blokctl", "studio", "serve", "--host", "0.0.0.0"]);
        container["resources"] = json!({ "cpu": 0.25, "memory": "0.5Gi" });
        if let Some(env) = container["env"].as_array_mut() {
            let app = "https://<the app's address, properties.configuration.ingress.fqdn>";
            env.push(json!({ "name": "BLOK_APP_URL", "value": app }));
        }
        template["scale"]["maxReplicas"] = json!(1);
        let text = serde_json::to_string_pretty(&body).unwrap_or_default();
        format!("{text}\n")
    }
}

fn no_lambda() -> BlokError {
    BlokError::invalid_input(
        "On AWS Lambda there is nothing to run Studio on. Open it on your computer, on the app's database: DATABASE_URL=<postgres-url> blokctl studio serve",
        "cli.deploy",
    )
}

/// What to do with the files, after the app's own steps.
pub(super) const fn next_steps(target: DeployTarget) -> &'static str {
    match target {
        DeployTarget::Keda => {
            "\nStudio, when you want it (it answers on studio.<domain>):\n\
             \x20 1. kubectl exec deploy/<app> -- blokctl studio keys add --name <you>\n\
             \x20 2. kubectl apply -f deploy/keda/studio/\n"
        }
        DeployTarget::CloudRun => {
            "\nStudio, when you want it:\n\
             \x20 1. DATABASE_URL=<postgres-url> blokctl studio keys add --name <you>\n\
             \x20 2. Fill in deploy/cloudrun/studio.yaml, then gcloud run services replace deploy/cloudrun/studio.yaml\n"
        }
        DeployTarget::Fly => {
            "\nStudio, when you want it:\n\
             \x20 1. DATABASE_URL=<postgres-url> blokctl studio keys add --name <you>\n\
             \x20 2. The steps at the top of fly.studio.toml\n"
        }
        DeployTarget::Azure => {
            "\nStudio, when you want it:\n\
             \x20 1. DATABASE_URL=<postgres-url> blokctl studio keys add --name <you>\n\
             \x20 2. Fill a copy of deploy/azure/studio.json and send it as the app's, to containerApps/<app>-studio\n"
        }
        DeployTarget::Compose => {
            "\nStudio, when you want it (on http://127.0.0.1:4000):\n\
             \x20 1. docker compose exec app blokctl studio keys add --name <you>\n\
             \x20 2. docker compose --profile studio up -d studio\n"
        }
        DeployTarget::Systemd => {
            "\nStudio, when you want it:\n\
             \x20 1. Make a key: blokctl studio keys add --name <you> --db <the app's DATABASE_URL>\n\
             \x20 2. Install deploy/systemd/blok-<app>-studio.service, then systemctl start blok-<app>-studio\n\
             \x20 3. For an address of its own, deploy/systemd/blok-edge.service with edge.json as /etc/blok/edge.json\n"
        }
        DeployTarget::AwsLambda => "",
    }
}

/// The Studio service in `compose.yaml`: only `--profile studio` starts it, for this machine alone.
pub(super) const COMPOSE_SERVICE: &str = r"
  # Off until: docker compose --profile studio up -d studio
  studio:
    profiles: [studio]
    image: @image@
    build: .
    entrypoint: [blokctl, studio, serve, --host, 0.0.0.0, --port, '4000', --app, 'http://app:8080']
    restart: unless-stopped
    environment:
      DATABASE_URL: postgres://blok:${POSTGRES_PASSWORD:?set it in .env}@db:5432/blok
      BLOK_JWT_SECRET: ${BLOK_JWT_SECRET:?set it in .env}
      BLOK_CONNECTIONS_JSON:
      BLOK_JOURNAL_KEY:
    depends_on:
      db:
        condition: service_healthy
    ports:
      - 127.0.0.1:4000:4000
";

const KEDA: &str = r#"# Studio, apart from the app: no replica until somebody opens studio.@domain@.
# On:  kubectl apply -f deploy/keda/studio/     Off: kubectl delete -f deploy/keda/studio/
# Make a key first, or it does not start. While the app runs:
#      kubectl exec deploy/@slug@ -- blokctl studio keys add --name <you>
apiVersion: apps/v1
kind: Deployment
metadata:
  name: @slug@-studio
spec:
  # replicas is KEDA's: set here, every apply would reset it
  selector:
    matchLabels:
      app: @slug@-studio
  template:
    metadata:
      labels:
        app: @slug@-studio
    spec:
      containers:
        - name: studio
          image: @image@
          command: ["blokctl", "studio", "serve", "--host", "0.0.0.0"]
          ports:
            - containerPort: 8080
          env:
            - name: PORT
              value: "8080"
            # Asked for its /ready when somebody acts in Studio, which wakes the app
            - name: BLOK_APP_URL
              value: https://@domain@
            - name: DATABASE_URL
              valueFrom:
                secretKeyRef:
                  name: @slug@-secrets
                  key: DATABASE_URL
            - name: BLOK_JWT_SECRET
              valueFrom:
                secretKeyRef:
                  name: @slug@-secrets
                  key: BLOK_JWT_SECRET
                  optional: true
            - name: BLOK_CONNECTIONS_JSON
              valueFrom:
                secretKeyRef:
                  name: @slug@-secrets
                  key: BLOK_CONNECTIONS_JSON
                  optional: true
            - name: BLOK_JOURNAL_KEY
              valueFrom:
                secretKeyRef:
                  name: @slug@-secrets
                  key: BLOK_JOURNAL_KEY
                  optional: true
          readinessProbe:
            httpGet:
              path: /ready
              port: 8080
            initialDelaySeconds: 1
            periodSeconds: 3
          livenessProbe:
            httpGet:
              path: /health
              port: 8080
            periodSeconds: 10
---
apiVersion: v1
kind: Service
metadata:
  name: @slug@-studio
spec:
  selector:
    app: @slug@-studio
  ports:
    - name: http
      port: 80
      targetPort: 8080
---
# Point your ingress for studio.@domain@ at keda-add-ons-http-interceptor-proxy.keda:8080, as the app's.
apiVersion: http.keda.sh/v1beta1
kind: InterceptorRoute
metadata:
  name: @slug@-studio
spec:
  target:
    service: @slug@-studio
    port: 80
  rules:
    - hosts:
        - studio.@domain@
  scalingMetric:
    concurrency:
      targetValue: 50
---
apiVersion: keda.sh/v1alpha1
kind: ScaledObject
metadata:
  name: @slug@-studio
spec:
  scaleTargetRef:
    name: @slug@-studio
  minReplicaCount: 0
  maxReplicaCount: 1
  cooldownPeriod: 300 # an open Studio holds a request, so it does not stop under somebody
  triggers:
    - type: external-push
      metadata:
        scalerAddress: keda-add-ons-http-external-scaler.keda:9090
        interceptorRoute: @slug@-studio
"#;

const CLOUD_RUN: &str = r#"# Studio, apart from the app: no instance until somebody opens it.
# On:  gcloud run services replace deploy/cloudrun/studio.yaml     Off: gcloud run services delete @slug@-studio
# Make a key first, or it does not start: DATABASE_URL=<postgres-url> blokctl studio keys add --name <you>
apiVersion: serving.knative.dev/v1
kind: Service
metadata:
  name: @slug@-studio
spec:
  template:
    metadata:
      annotations:
        autoscaling.knative.dev/minScale: "0"
        autoscaling.knative.dev/maxScale: "1"
    spec:
      containerConcurrency: 80
      timeoutSeconds: 3600 # what a page follows live is one long request
      containers:
        - image: @image@
          command: ["blokctl"]
          args: ["studio", "serve", "--host", "0.0.0.0"]
          ports:
            - containerPort: 8080
          env:
            # Asked for its /ready when somebody acts in Studio, which wakes the app
            - name: BLOK_APP_URL
              value: https://<the address of the @slug@ service>
            # gcloud secrets create @slug@-database-url --data-file=-
            - name: DATABASE_URL
              valueFrom:
                secretKeyRef:
                  name: @slug@-database-url
                  key: latest
          startupProbe:
            httpGet:
              path: /health
            periodSeconds: 1
            failureThreshold: 60
"#;

const FLY: &str = r#"# Studio, apart from the app: a Fly app of its own, stopped until somebody opens it.
#   fly apps create @slug@-studio
#   fly secrets set -a @slug@-studio DATABASE_URL=<postgres-url> BLOK_JWT_SECRET=<the app's>
#   DATABASE_URL=<postgres-url> blokctl studio keys add --name <you>    (without a key it does not start)
#   fly deploy -c fly.studio.toml --ha=false
# Off: fly apps destroy @slug@-studio
app = "@slug@-studio"
primary_region = "gru"
kill_signal = "SIGTERM"
kill_timeout = "30s"

[experimental]
  entrypoint = ["blokctl", "studio", "serve", "--host", "0.0.0.0"]

[env]
  PORT = "8080"
  # Asked for its /ready when somebody acts in Studio, which wakes the app
  BLOK_APP_URL = "https://@slug@.fly.dev"

[http_service]
  internal_port = 8080
  force_https = true
  auto_stop_machines = "stop"
  auto_start_machines = true
  min_machines_running = 0

[[http_service.checks]]
  grace_period = "3s"
  interval = "15s"
  method = "GET"
  timeout = "2s"
  path = "/health"
"#;

const SYSTEMD: &str =
    "# Studio, apart from the app, for this machine alone (blok-edge.service gives it an address).
# On:  systemctl start blok-@slug@-studio     Off: systemctl stop blok-@slug@-studio
# Make a key for each person, as the app's user:
#   blokctl studio keys add --name <you> --db <the app's DATABASE_URL>
[Unit]
Description=Studio of @slug@ (BLOK)
After=network-online.target blok-@slug@.service
Wants=network-online.target

[Service]
User=@slug@
WorkingDirectory=/srv/@slug@/app
EnvironmentFile=/etc/blok/@slug@.env
ExecStart=/usr/local/bin/blokctl studio serve --port 4000 --app http://127.0.0.1:8080
Restart=always
RestartSec=2
NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes

[Install]
WantedBy=multi-user.target
";

const EDGE: &str = r#"{
  "$schema": "https://raw.githubusercontent.com/well-prado/blok/main/schemas/v1/edge.schema.json",
  "routes": [
    { "hosts": ["@domain@"], "upstreams": ["127.0.0.1:8080"], "retryFor": "5s" },
    { "hosts": ["studio.@domain@"], "upstreams": ["127.0.0.1:4000"] }
  ],
  "responseTimeout": "2m",
  "acme": { "email": "ops@@domain@", "storage": "/var/lib/blok-edge" }
}
"#;

const EDGE_UNIT: &str = "# BLOK's edge: HTTPS for the app and for its Studio (deploy/systemd/edge.json, installed as /etc/blok/edge.json).
# Leave \"edge\" out of blok.json: two edges cannot share ports 80 and 443.
[Unit]
Description=BLOK edge
After=network-online.target
Wants=network-online.target

[Service]
DynamicUser=yes
StateDirectory=blok-edge
ExecStart=/usr/local/bin/blokctl edge --config /etc/blok/edge.json
Restart=always
RestartSec=2
TimeoutStopSec=40
AmbientCapabilities=CAP_NET_BIND_SERVICE
NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes

[Install]
WantedBy=multi-user.target
";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::deploy::{DeploySettings, render_deploy_files};
    use crate::project::BlokProjectConfig;

    fn rendered(target: &str, studio: bool) -> Result<Vec<(String, String)>, BlokError> {
        let project = json!({ "name": "shop", "version": "1.0.0", "runtimes": { "enabled": {} } });
        let project: BlokProjectConfig = serde_json::from_value(project).unwrap();
        let settings = DeploySettings {
            target: target.to_owned(),
            image: None,
            base_image: None,
            domain: None,
            studio,
        };
        render_deploy_files(std::path::Path::new("/none"), &project, &settings)
    }

    #[test]
    fn the_app_deploys_the_same_with_studio_and_without() {
        for target in ["keda", "cloudrun", "fly", "azure", "systemd"] {
            let app = rendered(target, false).unwrap();
            let both = rendered(target, true).unwrap();
            assert_eq!(both[..app.len()], app[..], "{target}");
            let added = &both[app.len()..];
            assert!(added[0].0.contains("studio"), "{target}: {added:?}");
            assert!(added.iter().all(|(_, text)| !text.contains("@slug@")));
        }
        let compose = |studio| rendered("compose", studio).unwrap().pop().unwrap().1;
        assert!(!compose(false).contains("studio"));
        assert!(compose(true).contains("profiles: [studio]"));
    }

    #[test]
    fn a_function_has_no_second_service_to_run_studio_on() {
        let refused = rendered("aws-lambda", true).unwrap_err();
        assert!(refused.message.contains("blokctl studio serve"));
        assert!(rendered("aws-lambda", false).is_ok());
    }
}
