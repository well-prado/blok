import { afterEach, expect, test } from "bun:test";
import {
  activateRevision,
  buildAppBody,
  deactivateRevision,
  deleteApp,
  getApp,
  putApp,
  setTraffic,
  waitReady,
  waitSucceeded,
  type AppSpec,
} from "../../lib/azure/containerapp.ts";
import { APPS, SUB, json, mockFetch, routes } from "./mock.ts";

const realFetch = globalThis.fetch;
afterEach(() => {
  globalThis.fetch = realFetch;
});

// Marker values, not credentials: each must land in exactly one ACA secret.
const spec = (over: Partial<AppSpec> = {}): AppSpec => ({
  name: "shop",
  tier: "hibernate",
  deployN: 7,
  image: "crblokcloudcus.azurecr.io/apps/shop:v1",
  registryUsername: "shop-pull",
  registryPassword: "marker-acr",
  databaseUrl: "marker-db",
  jwtSecret: "marker-jwt",
  ...over,
});

const XP = `${SUB}/resourceGroups/blokcloud-apps-centralus-rg/providers/Microsoft.App/managedEnvironments/cae-blokcloud-xp-centralus`;

/** What `container_app_body` in crates/blok-cli/src/commands/cloud.rs produces for the same app. */
const CLOUD_RS_BODY = {
  location: "centralus",
  tags: { project: "blok-cloud", "blok-app": "shop" },
  properties: {
    environmentId: XP,
    configuration: {
      activeRevisionsMode: "Single",
      ingress: { external: true, targetPort: 8080, transport: "auto" },
      registries: [{ server: "crblokcloudcus.azurecr.io", username: "shop-pull", passwordSecretRef: "acr-pull" }],
      secrets: [
        { name: "acr-pull", value: "marker-acr" },
        { name: "db-url", value: "marker-db" },
        { name: "jwt", value: "marker-jwt" },
      ],
    },
    template: {
      containers: [
        {
          name: "app",
          image: "crblokcloudcus.azurecr.io/apps/shop:v1",
          resources: { cpu: 0.5, memory: "1Gi" },
          env: [
            { name: "DATABASE_URL", secretRef: "db-url" },
            { name: "BLOK_JWT_SECRET", secretRef: "jwt" },
            { name: "BLOK_DB_POOL_MAX", value: "4" },
            { name: "PORT", value: "8080" },
          ],
          probes: [
            { type: "Readiness", httpGet: { path: "/ready", port: 8080 }, periodSeconds: 1, failureThreshold: 48 },
            { type: "Liveness", httpGet: { path: "/health", port: 8080 }, periodSeconds: 10 },
          ],
        },
      ],
      scale: { minReplicas: 0, maxReplicas: 2, rules: [{ name: "http", http: { metadata: { concurrentRequests: "50" } } }] },
    },
  },
};

test("a hibernate app's body is the one cloud.rs sends", () => {
  expect(buildAppBody(spec())).toEqual(CLOUD_RS_BODY);
});

test("always_on: standard environment, min 1, Multiple revisions with suffix d<n>", () => {
  const body = buildAppBody(spec({ tier: "always_on" }));
  expect(body.properties.environmentId).toEndWith("/managedEnvironments/cae-blokcloud-std-centralus");
  expect(body.properties.configuration.activeRevisionsMode).toBe("Multiple");
  expect(body.properties.template.revisionSuffix).toBe("d7");
  expect(body.properties.template.scale.minReplicas).toBe(1);
  expect(buildAppBody(spec()).properties.template.revisionSuffix).toBeUndefined();
});

test("connections and secret variables are ACA secrets; plain variables are not", () => {
  const body = buildAppBody(
    spec({
      connections: { asaas: { api_key: "marker-conn" } },
      variables: [
        { name: "BLOK_PUBLIC_NAME", value: "Shop" },
        { name: "WEBHOOK_TOKEN", value: "marker-var", secret: true },
      ],
    }),
  );
  const { secrets } = body.properties.configuration;
  const env = body.properties.template.containers[0].env;
  expect(secrets).toContainEqual({ name: "connections", value: JSON.stringify({ asaas: { api_key: "marker-conn" } }) });
  expect(secrets).toContainEqual({ name: "var-webhook-token", value: "marker-var" });
  expect(env).toContainEqual({ name: "BLOK_CONNECTIONS_JSON", secretRef: "connections" });
  expect(env).toContainEqual({ name: "WEBHOOK_TOKEN", secretRef: "var-webhook-token" });
  expect(env).toContainEqual({ name: "BLOK_PUBLIC_NAME", value: "Shop" });
  const template = JSON.stringify(body.properties.template);
  for (const secret of ["marker-acr", "marker-db", "marker-jwt", "marker-conn", "marker-var"]) {
    expect(template).not.toContain(secret);
  }
});

test("no database URL means no db-url secret (serve falls back to SQLite)", () => {
  const body = buildAppBody(spec({ databaseUrl: undefined }));
  expect(body.properties.configuration.secrets.map((s: any) => s.name)).toEqual(["acr-pull", "jwt"]);
});

test("a variable may not replace one the platform sets", () => {
  expect(() => buildAppBody(spec({ variables: [{ name: "DATABASE_URL", value: "x" }] }))).toThrow(/set by the platform/);
});

test("putApp does not wait; getApp is null when missing", async () => {
  const { calls } = mockFetch(
    routes({
      "PUT /containerApps/shop": json({}, 201, { "Azure-AsyncOperation": "https://management.azure.com/ops/1" }),
      "GET /containerApps/nope": json({ error: { code: "ResourceNotFound" } }, 404),
    }),
  );
  await putApp("shop", { a: 1 });
  expect(calls.length).toBe(1);
  expect(calls[0]!.url).toBe(`https://management.azure.com${APPS}/containerApps/shop?api-version=2026-07-01`);
  expect(await getApp("nope")).toBeNull();
});

const state = (s: string) => json({ properties: { provisioningState: s, configuration: { ingress: { fqdn: "shop.test" } } } });

test("waitSucceeded rides out a short Failed", async () => {
  const seq = [state("InProgress"), ...Array.from({ length: 10 }, () => state("Failed")), state("Succeeded")];
  mockFetch(routes({ "GET /containerApps/shop": seq }));
  const app = await waitSucceeded("shop");
  expect(app.properties.configuration.ingress.fqdn).toBe("shop.test");
});

test("waitSucceeded gives up when Failed lasts 90 s", async () => {
  mockFetch(routes({ "GET /containerApps/shop": state("Failed") }));
  await expect(waitSucceeded("shop")).rejects.toThrow(/provisioning Failed/);
});

test("waitReady polls /ready until it answers 200", async () => {
  const { calls } = mockFetch(routes({ "GET https://shop.test/ready": [new Response("", { status: 503 }), new Response("ok")] }));
  expect(await waitReady("https://shop.test")).toBe(2000);
  expect(calls.length).toBe(2);
});

test("deleteApp waits out a lock conflict, then takes the 404 as done", async () => {
  const lock = () => json({ error: { code: "ContainerAppLockConflict", message: "another operation is in progress" } }, 409);
  const { calls, slept } = mockFetch(
    routes({ "DELETE /containerApps/shop": [lock(), lock(), json({ error: { code: "ContainerAppNotFound" } }, 404)] }),
  );
  await deleteApp("shop");
  expect(calls.length).toBe(3);
  expect(slept).toEqual([5000, 5000]);
});

test("traffic, activate, deactivate and delete", async () => {
  const done = json({}, 200);
  const { calls } = mockFetch(
    routes({
      "PATCH /containerApps/shop": done,
      "POST /revisions/shop--d2/activate": done,
      "POST /revisions/shop--d1/deactivate": done,
      "DELETE /containerApps/shop": json({ error: { code: "ResourceNotFound" } }, 404),
    }),
  );
  await setTraffic("shop", "shop--d2");
  await activateRevision("shop", "shop--d2");
  await deactivateRevision("shop", "shop--d1");
  await deleteApp("shop");
  expect(calls[0]!.body).toEqual({
    properties: { configuration: { ingress: { traffic: [{ revisionName: "shop--d2", weight: 100 }] } } },
  });
  expect(calls.map((c) => `${c.method} ${c.path.split("/containerApps/")[1]}`)).toEqual([
    "PATCH shop",
    "POST shop/revisions/shop--d2/activate",
    "POST shop/revisions/shop--d1/deactivate",
    "DELETE shop",
  ]);
});
