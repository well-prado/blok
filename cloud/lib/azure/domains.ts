// Custom domains on Always-on apps (the standard environment; Express has none): the DNS records
// to show, the hostname check, a free managed certificate validated by CNAME, and the binding.
// Order: domainRecords → checkHostname → createManagedCertificate → certificateStatus (poll) → bindDomain.

import { API, AZURE, ArmError, armRequest, assertName, groupPath } from "./arm.ts";

const ENV = AZURE.environments.always_on;
const envPath = (): string => `${groupPath(AZURE.appsGroup)}/providers/Microsoft.App/managedEnvironments/${ENV}`;
const appPath = (app: string): string => {
  assertName(app);
  return `${groupPath(AZURE.appsGroup)}/providers/Microsoft.App/containerApps/${app}`;
};

function assertHost(host: string): void {
  if (!/^(?=.{4,253}$)([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,63}$/.test(host)) {
    throw new Error(`"${host}" is not a hostname (lowercase, with a dot)`);
  }
}

/** The managed certificate's resource name: one per host in the environment. */
export const certificateName = (host: string): string => `mc-${host.replace(/\./g, "-")}`.slice(0, 60).replace(/-+$/, "");

export interface DnsRecords {
  cname: { name: string; value: string };
  txt: { name: string; value: string };
}

/** The records the user adds: CNAME host → the app's FQDN, TXT asuid.host → the verification id. */
export async function domainRecords(app: string, host: string): Promise<DnsRecords> {
  assertHost(host);
  const [env, ca] = await Promise.all([
    armRequest("GET", `${envPath()}?api-version=${API.app}`),
    armRequest("GET", `${appPath(app)}?api-version=${API.app}`),
  ]);
  return {
    cname: { name: host, value: ca.properties.configuration.ingress.fqdn },
    txt: { name: `asuid.${host}`, value: env.properties.customDomainConfiguration.customDomainVerificationId },
  };
}

export interface HostnameAnalysis {
  hostName: string;
  isHostnameAlreadyVerified: boolean;
  customDomainVerificationTest: "Passed" | "Failed" | "Skipped";
  customDomainVerificationFailureInfo?: { code?: string; message?: string } | null;
  hasConflictOnManagedEnvironment: boolean;
  conflictingContainerAppResourceId?: string | null;
  cNameRecords?: string[] | null;
  txtRecords?: string[] | null;
  aRecords?: string[] | null;
}

/** Azure's own DNS check of the host against the app. */
export async function checkHostname(app: string, host: string): Promise<HostnameAnalysis> {
  assertHost(host);
  return armRequest(
    "POST",
    `${appPath(app)}/listCustomHostNameAnalysis?customHostname=${host}&api-version=${API.app}`,
  );
}

async function setCustomDomains(app: string, edit: (domains: any[]) => any[]): Promise<void> {
  const ca = await armRequest("GET", `${appPath(app)}?api-version=${API.app}`);
  const customDomains = edit(ca.properties.configuration.ingress.customDomains ?? []);
  await armRequest("PATCH", `${appPath(app)}?api-version=${API.app}`, {
    properties: { configuration: { ingress: { customDomains } } },
  });
}

const without = (domains: any[], host: string) => domains.filter((d) => d.name.toLowerCase() !== host);

/**
 * Adds the host to the app unbound (Azure validates a managed certificate only for a host the app
 * has), then asks for the certificate. Returns the certificate id; poll `certificateStatus`.
 */
export async function createManagedCertificate(app: string, host: string): Promise<string> {
  assertHost(host);
  await setCustomDomains(app, (domains) =>
    domains.some((d) => d.name.toLowerCase() === host) ? domains : [...domains, { name: host, bindingType: "Disabled" }],
  );
  const cert = await armRequest(
    "PUT",
    `${envPath()}/managedCertificates/${certificateName(host)}?api-version=${API.app}`,
    { location: AZURE.region, properties: { subjectName: host, domainControlValidation: "CNAME" } },
    { wait: false }, // issuing takes minutes: the caller polls
  );
  return cert?.id ?? `${envPath()}/managedCertificates/${certificateName(host)}`;
}

/** Pending, Succeeded, Failed, Canceled or DeleteFailed, and Azure's error text when it has one. */
export async function certificateStatus(host: string): Promise<{ state: string; error?: string }> {
  assertHost(host);
  try {
    const cert = await armRequest("GET", `${envPath()}/managedCertificates/${certificateName(host)}?api-version=${API.app}`);
    return { state: cert.properties.provisioningState, error: cert.properties.error ?? undefined };
  } catch (e) {
    if (e instanceof ArmError && e.status === 404) return { state: "NotFound" };
    throw e;
  }
}

/** Serves the host with its certificate (SNI). */
export async function bindDomain(app: string, host: string, certificateId: string): Promise<void> {
  assertHost(host);
  await setCustomDomains(app, (domains) => [
    ...without(domains, host),
    { name: host, certificateId, bindingType: "SniEnabled" },
  ]);
}

/** Unbinds the host from the app, then deletes its managed certificate. */
export async function removeDomain(app: string, host: string): Promise<void> {
  assertHost(host);
  await setCustomDomains(app, (domains) => without(domains, host));
  await armRequest("DELETE", `${envPath()}/managedCertificates/${certificateName(host)}?api-version=${API.app}`).catch(
    (e) => {
      if (!(e instanceof ArmError && e.status === 404)) throw e;
    },
  );
}
