// Container apps: the ARM body (a port of `container_app_body` in crates/blok-cli/src/commands/cloud.rs),
// PUT/GET, the provisioning and readiness waits, revisions, traffic and delete.

import { API, AZURE, ArmError, armRequest, assertName, clock, groupPath } from "./arm.ts";

export type Tier = "hibernate" | "always_on";

const PORT = 8080;
/** Connections per pool and replica (`serve` keeps two pools); the B1ms server takes 35 in all. */
const DB_POOL_MAX = 4;
const MAX_REPLICAS = 2;
/** A new app can read Failed for a few seconds (its first pull, with a password minted moments before). */
const FAILED_GRACE_MS = 90_000;
const PLATFORM_VARS = new Set(["DATABASE_URL", "BLOK_JWT_SECRET", "BLOK_CONNECTIONS_JSON", "BLOK_DB_POOL_MAX", "PORT"]);

export interface AppSpec {
  /** The container app, `ca-<slug>`. */
  name: string;
  tier: Tier;
  /** Deploy number: the revision is `<name>--d<n>` on always_on (Express ignores suffixes). */
  deployN: number;
  /** `<server>/<repository>@<digest>` or `:tag`. */
  image: string;
  registryUsername: string;
  registryPassword: string;
  databaseUrl?: string;
  jwtSecret: string;
  /** Connection alias to its fields, sent as `BLOK_CONNECTIONS_JSON`. */
  connections?: Record<string, Record<string, string>>;
  /** Plain variables go in the template; `secret` ones become ACA secrets. */
  variables?: { name: string; value: string; secret?: boolean }[];
}

export const environmentId = (tier: Tier): string =>
  `${groupPath(AZURE.appsGroup)}/providers/Microsoft.App/managedEnvironments/${AZURE.environments[tier]}`;

const appPath = (name: string): string => {
  assertName(name);
  return `${groupPath(AZURE.appsGroup)}/providers/Microsoft.App/containerApps/${name}`;
};

/** The ARM body of one container app (PUT). Secret values appear only in `configuration.secrets`. */
export function buildAppBody(spec: AppSpec): any {
  const alwaysOn = spec.tier === "always_on";
  const secrets = [{ name: "acr-pull", value: spec.registryPassword }];
  const env: { name: string; value?: string; secretRef?: string }[] = [];
  if (spec.databaseUrl !== undefined) {
    secrets.push({ name: "db-url", value: spec.databaseUrl });
    env.push({ name: "DATABASE_URL", secretRef: "db-url" });
  }
  secrets.push({ name: "jwt", value: spec.jwtSecret });
  env.push({ name: "BLOK_JWT_SECRET", secretRef: "jwt" });
  if (spec.connections && Object.keys(spec.connections).length > 0) {
    secrets.push({ name: "connections", value: JSON.stringify(spec.connections) });
    env.push({ name: "BLOK_CONNECTIONS_JSON", secretRef: "connections" });
  }
  env.push({ name: "BLOK_DB_POOL_MAX", value: String(DB_POOL_MAX) }, { name: "PORT", value: String(PORT) });
  for (const v of spec.variables ?? []) {
    if (PLATFORM_VARS.has(v.name)) throw new Error(`variable ${v.name} is set by the platform`);
    if (!v.secret) {
      env.push({ name: v.name, value: v.value });
      continue;
    }
    const ref = `var-${v.name.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "")}`;
    if (secrets.some((s) => s.name === ref)) throw new Error(`variable ${v.name} clashes with another secret (${ref})`);
    secrets.push({ name: ref, value: v.value });
    env.push({ name: v.name, secretRef: ref });
  }
  return {
    location: AZURE.region,
    tags: { project: "blok-cloud", "blok-app": spec.name },
    properties: {
      environmentId: environmentId(spec.tier),
      configuration: {
        activeRevisionsMode: alwaysOn ? "Multiple" : "Single",
        ingress: { external: true, targetPort: PORT, transport: "auto" },
        registries: [{ server: AZURE.acrServer, username: spec.registryUsername, passwordSecretRef: "acr-pull" }],
        secrets,
      },
      template: {
        ...(alwaysOn ? { revisionSuffix: `d${spec.deployN}` } : {}),
        containers: [
          {
            name: "app",
            image: spec.image,
            resources: { cpu: 0.5, memory: "1Gi" },
            env,
            // ACA takes a failureThreshold of 1-48: 48 one-second tries cover a cold boot.
            probes: [
              { type: "Readiness", httpGet: { path: "/ready", port: PORT }, periodSeconds: 1, failureThreshold: 48 },
              { type: "Liveness", httpGet: { path: "/health", port: PORT }, periodSeconds: 10 },
            ],
          },
        ],
        scale: {
          minReplicas: alwaysOn ? 1 : 0,
          maxReplicas: MAX_REPLICAS,
          rules: [{ name: "http", http: { metadata: { concurrentRequests: "50" } } }],
        },
      },
    },
  };
}

/** Creates or replaces the app; returns at once (`waitSucceeded` follows the provisioning). */
export async function putApp(name: string, body: unknown): Promise<void> {
  await armRequest("PUT", `${appPath(name)}?api-version=${API.app}`, body, { wait: false });
}

/** The app as ARM returns it, or null when it does not exist. */
export async function getApp(name: string): Promise<any | null> {
  try {
    return await armRequest("GET", `${appPath(name)}?api-version=${API.app}`);
  } catch (e) {
    if (e instanceof ArmError && e.status === 404) return null;
    throw e;
  }
}

/** Polls until `Succeeded`; `Failed` counts only once it has lasted 90 s. Returns the app. */
export async function waitSucceeded(name: string, timeoutMs = 600_000): Promise<any> {
  const started = clock.now();
  let failedSince: number | undefined;
  for (;;) {
    const app = await getApp(name);
    const state: string = app?.properties?.provisioningState ?? "NotFound";
    if (state === "Succeeded") return app;
    failedSince = state === "Failed" || state === "Canceled" ? (failedSince ?? clock.now()) : undefined;
    if (failedSince !== undefined && clock.now() - failedSince > FAILED_GRACE_MS) {
      throw new Error(`container app ${name}: provisioning ${state}`);
    }
    if (clock.now() - started > timeoutMs) throw new Error(`container app ${name}: still ${state} after ${timeoutMs / 1000} s`);
    await clock.sleep(3000);
  }
}

/** Polls `<url>/ready` (which also wakes a sleeping app); returns the ms it took, or null on timeout. */
export async function waitReady(url: string, timeoutMs = 120_000): Promise<number | null> {
  const started = clock.now();
  while (clock.now() - started < timeoutMs) {
    const ok = await fetch(`${url.replace(/\/$/, "")}/ready`, { signal: AbortSignal.timeout(15_000) })
      .then((r) => r.ok)
      .catch(() => false);
    if (ok) return clock.now() - started;
    await clock.sleep(2000);
  }
  return null;
}

export interface Revision {
  name: string;
  properties: {
    active: boolean;
    createdTime: string;
    fqdn: string;
    trafficWeight?: number;
    healthState?: string;
    provisioningState?: string;
    runningState?: string;
    replicas?: number;
    template?: { containers?: { image: string }[] };
  };
}

export async function listRevisions(name: string): Promise<Revision[]> {
  const res = await armRequest<{ value: Revision[] }>("GET", `${appPath(name)}/revisions?api-version=${API.app}`);
  return res.value;
}

/** Sends 100 % of the traffic to one revision (Multiple mode only). */
export async function setTraffic(name: string, revision: string): Promise<void> {
  await armRequest("PATCH", `${appPath(name)}?api-version=${API.app}`, {
    properties: { configuration: { ingress: { traffic: [{ revisionName: revision, weight: 100 }] } } },
  });
}

export async function activateRevision(name: string, revision: string): Promise<void> {
  assertName(revision);
  await armRequest("POST", `${appPath(name)}/revisions/${revision}/activate?api-version=${API.app}`);
}

export async function deactivateRevision(name: string, revision: string): Promise<void> {
  assertName(revision);
  await armRequest("POST", `${appPath(name)}/revisions/${revision}/deactivate?api-version=${API.app}`);
}

/** Deletes the app and waits until it is gone; a missing app is fine. */
export async function deleteApp(name: string): Promise<void> {
  for (let attempt = 1; ; attempt++) {
    try {
      await armRequest("DELETE", `${appPath(name)}?api-version=${API.app}`);
      return;
    } catch (e) {
      if (e instanceof ArmError && e.status === 404) return;
      // Another operation (often this same delete, retried after a 5xx) holds the app: wait, then ask again.
      if (!(e instanceof ArmError && e.code === "ContainerAppLockConflict" && attempt < 24)) throw e;
      await clock.sleep(5000);
    }
  }
}
