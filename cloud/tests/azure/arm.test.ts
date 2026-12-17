import { afterEach, expect, test } from "bun:test";
import { ArmError, armRequest } from "../../lib/azure/arm.ts";
import { APPS, ARM_TOKEN, SUB, json, mockFetch, routes } from "./mock.ts";

const realFetch = globalThis.fetch;
afterEach(() => {
  globalThis.fetch = realFetch;
});

const APP = `${APPS}/containerApps/ca-x?api-version=2026-07-01`;

test("sends the bearer token and JSON body", async () => {
  const { calls } = mockFetch(routes({ "PUT /containerApps/ca-x": json({ id: "x" }) }));
  expect(await armRequest("PUT", APP, { a: 1 })).toEqual({ id: "x" });
  expect(calls[0]!.headers.get("authorization")).toBe(`Bearer ${ARM_TOKEN}`);
  expect(calls[0]!.headers.get("content-type")).toBe("application/json");
  expect(calls[0]!.body).toEqual({ a: 1 });
});

test("retries 429 after Retry-After, and 5xx with backoff", async () => {
  const { calls, slept } = mockFetch(
    routes({
      "GET /containerApps/ca-x": [
        json({ error: { code: "TooManyRequests" } }, 429, { "Retry-After": "7" }),
        json({}, 503),
        json({ ok: true }),
      ],
    }),
  );
  expect(await armRequest("GET", APP)).toEqual({ ok: true });
  expect(calls.length).toBe(3);
  expect(slept).toEqual([7000, 2000]);
});

test("gives up after 6 attempts with the ARM code", async () => {
  const { calls } = mockFetch(routes({ "GET /containerApps/ca-x": json({ error: { code: "InternalError", message: "boom" } }, 500) }));
  const err = await armRequest("GET", APP).catch((e) => e);
  expect(calls.length).toBe(6);
  expect(err).toBeInstanceOf(ArmError);
  expect(err.code).toBe("InternalError");
});

test("a 4xx is an ArmError with code and message, and no token or query", async () => {
  mockFetch(routes({ "PUT /containerApps/ca-x": json({ error: { code: "InvalidParameterValue", message: "bad probe" } }, 400) }));
  const err: ArmError = await armRequest("PUT", APP, {}).catch((e) => e);
  expect(err).toBeInstanceOf(ArmError);
  expect([err.status, err.code, err.armMessage]).toEqual([400, "InvalidParameterValue", "bad probe"]);
  expect(err.path).toBe(`${APPS}/containerApps/ca-x`);
  expect(err.message).not.toContain(ARM_TOKEN);
  expect(err.message).not.toContain("api-version");
});

test("PUT waits on Azure-AsyncOperation, then reads the resource", async () => {
  const op = "https://management.azure.com/providers/Microsoft.App/locations/centralus/containerappOperationStatuses/1?api-version=2026-07-01";
  const { calls, slept } = mockFetch(
    routes({
      "PUT /containerApps/ca-x": json({ properties: { provisioningState: "InProgress" } }, 201, { "Azure-AsyncOperation": op, "Retry-After": "1" }),
      "GET /containerappOperationStatuses/1": [json({ status: "InProgress" }), json({ status: "Succeeded" })],
      "GET /containerApps/ca-x": json({ properties: { provisioningState: "Succeeded" } }),
    }),
  );
  expect(await armRequest("PUT", APP, {})).toEqual({ properties: { provisioningState: "Succeeded" } });
  expect(calls.map((c) => c.method)).toEqual(["PUT", "GET", "GET", "GET"]);
  expect(slept).toEqual([1000, 1000]);
});

test("a failed operation throws its error", async () => {
  const op = "https://management.azure.com/ops/2";
  mockFetch(
    routes({
      "DELETE /containerApps/ca-x": json(null, 202, { "Azure-AsyncOperation": op, "Retry-After": "0" }),
      "GET /ops/2": json({ status: "Failed", error: { code: "Conflict", message: "busy" } }),
    }),
  );
  const err = await armRequest("DELETE", APP).catch((e) => e);
  expect([err.code, err.armMessage]).toEqual(["Conflict", "busy"]);
});

test("POST with only Location polls it until it stops answering 202", async () => {
  const loc = "https://management.azure.com/ops/3";
  mockFetch(
    routes({
      "POST /generateCredentials": json(null, 202, { Location: loc, "Retry-After": "0" }),
      "GET /ops/3": [json(null, 202), json({ username: "u" })],
    }),
  );
  expect(await armRequest("POST", `${SUB}/resourceGroups/blokcloud-core-centralus-rg/x/generateCredentials`)).toEqual({ username: "u" });
});

test("wait: false returns the first answer", async () => {
  const { calls } = mockFetch(
    routes({ "PUT /containerApps/ca-x": json({ p: 1 }, 201, { "Azure-AsyncOperation": "https://management.azure.com/ops/4" }) }),
  );
  expect(await armRequest("PUT", APP, {}, { wait: false })).toEqual({ p: 1 });
  expect(calls.length).toBe(1);
});

test("writes outside the blokcloud-* groups are refused before any call", async () => {
  const { calls } = mockFetch(() => json({}));
  for (const path of [`${SUB}/resourceGroups/metafour-rg/providers/x`, `${SUB}/providers/Microsoft.App/x`]) {
    const err = await armRequest("PUT", path, {}).catch((e) => e);
    expect(err.code).toBe("OutsideBlokCloud");
  }
  expect(calls.length).toBe(0);
  await armRequest("GET", `${SUB}/resourceGroups/metafour-rg`); // reads are fine
  expect(calls.length).toBe(1);
});
