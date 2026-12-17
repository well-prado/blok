import { afterEach, expect, test } from "bun:test";
import {
  bindDomain,
  certificateName,
  certificateStatus,
  checkHostname,
  createManagedCertificate,
  domainRecords,
  removeDomain,
} from "../../lib/azure/domains.ts";
import { APPS, json, mockFetch, routes } from "./mock.ts";

const realFetch = globalThis.fetch;
afterEach(() => {
  globalThis.fetch = realFetch;
});

const ENV = `${APPS}/managedEnvironments/cae-blokcloud-std-centralus`;
const app = (customDomains: unknown[] | null) =>
  json({ properties: { configuration: { ingress: { fqdn: "ca-gw.blue.centralus.azurecontainerapps.io", customDomains } } } });

test("domainRecords: CNAME to the app, TXT asuid to the environment's verification id", async () => {
  mockFetch(
    routes({
      "GET /managedEnvironments/cae-blokcloud-std-centralus?": json({
        properties: { customDomainConfiguration: { customDomainVerificationId: "F2AB03" } },
      }),
      "GET /containerApps/ca-gw?": app(null),
    }),
  );
  expect(await domainRecords("ca-gw", "pay.example.com")).toEqual({
    cname: { name: "pay.example.com", value: "ca-gw.blue.centralus.azurecontainerapps.io" },
    txt: { name: "asuid.pay.example.com", value: "F2AB03" },
  });
});

test("checkHostname asks Azure about the host", async () => {
  const { calls } = mockFetch(
    routes({ "POST /listCustomHostNameAnalysis": json({ hostName: "pay.example.com", customDomainVerificationTest: "Passed" }) }),
  );
  expect((await checkHostname("ca-gw", "pay.example.com")).customDomainVerificationTest).toBe("Passed");
  expect(new URL(calls[0]!.url).searchParams.get("customHostname")).toBe("pay.example.com");
});

test("createManagedCertificate adds the host unbound, then asks for a CNAME-validated certificate", async () => {
  const certId = `${ENV}/managedCertificates/mc-pay-example-com`;
  const { calls } = mockFetch(
    routes({
      "GET /containerApps/ca-gw?": app([{ name: "old.example.com", bindingType: "SniEnabled", certificateId: "c0" }]),
      "PATCH /containerApps/ca-gw?": json({}),
      "PUT /managedCertificates/mc-pay-example-com": json({ id: certId, properties: { provisioningState: "Pending" } }, 201, {
        "Azure-AsyncOperation": "https://management.azure.com/ops/9",
      }),
    }),
  );
  expect(await createManagedCertificate("ca-gw", "pay.example.com")).toBe(certId);
  expect(calls[1]!.body.properties.configuration.ingress.customDomains).toEqual([
    { name: "old.example.com", bindingType: "SniEnabled", certificateId: "c0" },
    { name: "pay.example.com", bindingType: "Disabled" },
  ]);
  expect(calls[2]!.body).toEqual({
    location: "centralus",
    properties: { subjectName: "pay.example.com", domainControlValidation: "CNAME" },
  });
  expect(calls.length).toBe(3); // the certificate is polled by the caller, not here
});

test("certificateStatus reads the provisioning state", async () => {
  mockFetch(routes({ "GET /managedCertificates/mc-pay-example-com": json({ properties: { provisioningState: "Pending" } }) }));
  expect(await certificateStatus("pay.example.com")).toEqual({ state: "Pending", error: undefined });
});

test("bindDomain turns the host's entry into an SNI binding", async () => {
  const { calls } = mockFetch(
    routes({
      "GET /containerApps/ca-gw?": app([{ name: "pay.example.com", bindingType: "Disabled" }]),
      "PATCH /containerApps/ca-gw?": json({}),
    }),
  );
  await bindDomain("ca-gw", "pay.example.com", "cert-id");
  expect(calls[1]!.body.properties.configuration.ingress.customDomains).toEqual([
    { name: "pay.example.com", certificateId: "cert-id", bindingType: "SniEnabled" },
  ]);
});

test("removeDomain unbinds the host and deletes its certificate", async () => {
  const { calls } = mockFetch(
    routes({
      "GET /containerApps/ca-gw?": app([{ name: "pay.example.com", bindingType: "SniEnabled", certificateId: "c" }]),
      "PATCH /containerApps/ca-gw?": json({}),
      "DELETE /managedCertificates/mc-pay-example-com": json(null, 200),
    }),
  );
  await removeDomain("ca-gw", "pay.example.com");
  expect(calls[1]!.body.properties.configuration.ingress.customDomains).toEqual([]);
  expect(calls[2]!.method).toBe("DELETE");
});

test("hosts and certificate names are checked", async () => {
  mockFetch(() => json({}));
  for (const bad of ["Pay.Example.com", "localhost", "a/b.com", "x.com?y=1"]) {
    await expect(checkHostname("ca-gw", bad)).rejects.toThrow(/not a hostname/);
  }
  expect(certificateName("pay.example.com")).toBe("mc-pay-example-com");
  expect(certificateName(`${"a".repeat(70)}.com`).length).toBeLessThanOrEqual(60);
});
