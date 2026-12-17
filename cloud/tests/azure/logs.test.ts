import { afterEach, expect, test } from "bun:test";
import { parseLogText, readAppLogs } from "../../lib/azure/logs.ts";
import { json, mockFetch, routes } from "./mock.ts";

const realFetch = globalThis.fetch;
afterEach(() => {
  globalThis.fetch = realFetch;
});

const stream = (replica: string) =>
  `https://centralus.azurecontainerapps.dev/subscriptions/s/resourceGroups/g/containerApps/ca-logs/revisions/ca-logs--latest/replicas/${replica}/containers/app/logstream`;

const replica = (name: string) => ({
  name,
  properties: { containers: [{ name: "app", logStreamEndpoint: stream(name) }] },
});

test("parseLogText keeps stdout/stderr lines and drops the stream's own", () => {
  const text = [
    "2026-12-17T11:06:28.17334  Connecting to the container 'app'...",
    "2026-12-17T11:06:28.25300  Successfully Connected to container: 'app'",
    "2026-12-17T11:06:18.538900206+00:00 stderr blok serve on 0.0.0.0:8080",
    "2026-12-17T11:06:19.000000000+00:00 stdout {\"level\":\"info\"}\r",
    "2026-12-17T12:26:07.4207250Z stderr F   MCP:     http://0.0.0.0:8080/mcp",
    "",
  ].join("\n");
  expect(parseLogText(text, "r1")).toEqual([
    { at: "2026-12-17T11:06:18.538900206+00:00", replica: "r1", stream: "stderr", text: "blok serve on 0.0.0.0:8080" },
    { at: "2026-12-17T11:06:19.000000000+00:00", replica: "r1", stream: "stdout", text: "{\"level\":\"info\"}" },
    { at: "2026-12-17T12:26:07.4207250Z", replica: "r1", stream: "stderr", text: "  MCP:     http://0.0.0.0:8080/mcp" },
  ]);
});

test("readAppLogs: latest revision, every replica, one cached token, merged by time", async () => {
  const { calls } = mockFetch(
    routes({
      // First: a log-stream URL also contains /revisions/<rev>/replicas.
      "GET https://centralus.azurecontainerapps.dev/": () =>
        new Response(
          calls.at(-1)!.url.includes("/r1/")
            ? "2026-12-17T11:00:01.000000000+00:00 stdout one\n2026-12-17T11:00:03.000000000+00:00 stdout three\n"
            : "2026-12-17T11:00:02.000000000+00:00 stderr two\n",
        ),
      "GET /containerApps/ca-logs?": json({ properties: { latestRevisionName: "ca-logs--latest" } }),
      "GET /revisions/ca-logs--latest/replicas": json({ value: [replica("r1"), replica("r2")] }),
      "POST /containerApps/ca-logs/getAuthToken": json({ properties: { token: "stream-marker", expires: new Date(Date.now() + 3600_000).toISOString() } }),
    }),
  );
  const lines = await readAppLogs("ca-logs", { tailLines: 50 });
  expect(lines.map((l) => `${l.replica}:${l.text}`)).toEqual(["r1:one", "r2:two", "r1:three"]);
  const logCall = calls.find((c) => c.url.startsWith(stream("r1")))!;
  expect(new URL(logCall.url).search).toBe("?follow=false&output=text&tailLines=50");
  expect(logCall.headers.get("authorization")).toBe("Bearer stream-marker");

  await readAppLogs("ca-logs");
  expect(calls.filter((c) => c.url.includes("getAuthToken")).length).toBe(1);
});

test("a sleeping app has no replicas and no logs", async () => {
  const { calls } = mockFetch(
    routes({
      "GET /revisions/ca-logs--latest/replicas": json({ value: [] }),
    }),
  );
  expect(await readAppLogs("ca-logs", { revision: "ca-logs--latest" })).toEqual([]);
  expect(calls.length).toBe(1);
});
