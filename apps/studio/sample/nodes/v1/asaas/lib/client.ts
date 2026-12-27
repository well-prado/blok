// The one place the asaas nodes talk HTTP to Asaas (API v3). `call` and `list` never throw for an outside failure: they
// say whether Asaas acted, refused, was busy, never got the request, or may have acted; `raise` turns that into the
// common codes (STANDARD.md). Asaas takes no idempotency key, so the nodes that write look before they send again (each
// says how), and `timeout` (it may have acted) is never retryable. Never put the key or a request body in an error
// message.

export type Ctx = {
  stepKey?: string | null;
  stepStarts?: number | null;
  connections?: { asaas?: { apiKey?: string; webhookToken?: string; apiBase?: string } };
};

export type Res =
  | { kind: "ok"; status: number; body: any } // 2xx with a readable body
  | { kind: "refused"; status: number; body: any } // 4xx but 429: Asaas answered and did nothing
  | { kind: "busy"; status: 429 } // the request budget is spent: nothing was done
  | { kind: "not_sent"; error: string } // the request never left (DNS, connection refused)
  | { kind: "lost"; status?: number; error: string }; // may have acted: timeout, reset, 5xx, unreadable body

// Errors raised before a byte reaches Asaas. Anything else may have reached it.
const NEVER_LEFT = new Set(["ECONNREFUSED", "ConnectionRefused", "ENOTFOUND", "EAI_AGAIN", "FailedToOpenSocket", "ENETUNREACH", "EHOSTUNREACH"]);
const TIMEOUT_MS = 30_000;
const label = (e: any) => (e?.name === "TimeoutError" ? "timeout" : String(e?.code ?? e?.name ?? e));

const RETRYABLE = new Set(["rate_limited", "upstream_unavailable"]);
export const fail = (code: string, message: string) => Object.assign(new Error(message), { code, retryable: RETRYABLE.has(code) });
export const errorText = (body: any) => (body?.errors ?? []).map((e: any) => e?.description).filter(Boolean).join(" | ");

export function asaas(ctx: Ctx) {
  const conn = ctx.connections?.asaas;
  if (!conn?.apiKey) throw fail("unauthorized", "the asaas connection has no apiKey field");
  const base = (conn.apiBase ?? "https://api.asaas.com/v3").replace(/\/+$/, "");
  const apiKey = conn.apiKey;

  async function call(method: string, path: string, body?: unknown, timeoutMs = TIMEOUT_MS): Promise<Res> {
    let r: Response;
    try {
      r = await fetch(base + path, {
        method,
        headers: { access_token: apiKey, "content-type": "application/json", "user-agent": "blok-catalog-asaas" },
        body: body === undefined ? undefined : JSON.stringify(body),
        signal: AbortSignal.timeout(timeoutMs),
      });
    } catch (e: any) {
      return NEVER_LEFT.has(e?.code) ? { kind: "not_sent", error: String(e.code) } : { kind: "lost", error: label(e) };
    }
    let text: string;
    try {
      text = await r.text();
    } catch (e: any) {
      return { kind: "lost", status: r.status, error: `body: ${label(e)}` };
    }
    let parsed: any = null;
    try {
      parsed = text ? JSON.parse(text) : null;
    } catch {
      if (r.ok) return { kind: "lost", status: r.status, error: "unreadable body" };
    }
    if (r.ok) return { kind: "ok", status: r.status, body: parsed };
    if (r.status === 429) return { kind: "busy", status: 429 };
    if (r.status < 500) return { kind: "refused", status: r.status, body: parsed };
    return { kind: "lost", status: r.status, error: `HTTP ${r.status}` };
  }

  // Reads a list to its end, keeping the entries `match` accepts: Asaas's own filter is not trusted. `data: null` is an
  // empty list. Only a list read in full can say that something is absent.
  async function list(path: string, query: Record<string, string>, match: (x: any) => boolean): Promise<{ ok: true; items: any[] } | { ok: false; res: Res }> {
    const seen = new Map<string, any>();
    for (let offset = 0, page = 0; ; offset += 100, page++) {
      if (page >= 50) return { ok: false, res: { kind: "lost", error: "list longer than 5000 entries" } }; // shortcut: a cap on the request budget; narrow the query if one ever holds more
      const res = await call("GET", `${path}?${new URLSearchParams({ ...query, offset: String(offset), limit: "100" })}`);
      if (res.kind !== "ok") return { ok: false, res };
      const data = res.body?.data;
      if (data !== null && !Array.isArray(data)) return { ok: false, res: { kind: "lost", status: res.status, error: "list without data" } };
      for (const x of data ?? []) if (match(x)) seen.set(x.id ?? `${seen.size}`, x); // by id: a page that shifted repeats an entry
      if (!res.body.hasMore) return { ok: true, items: [...seen.values()] };
    }
  }

  // The oldest object at `path` carrying exactly this externalReference; null when a full list shows none.
  async function byReference(path: string, ref: string) {
    const found = await list(path, { externalReference: ref }, (x) => x.externalReference === ref);
    if (!found.ok) raise(found.res, false);
    return found.items.sort((a, b) => String(a.dateCreated).localeCompare(String(b.dateCreated)))[0] ?? null;
  }

  return { call, list, byReference };
}

// A failed Res as a common code. `write`: whether the request could have changed something at Asaas. A 5xx is
// upstream_unavailable even on a write: a retried step looks before it sends again (each node says how).
export function raise(r: Res, write: boolean): never {
  if (r.kind === "busy") throw fail("rate_limited", "Asaas answered 429 (too many requests); nothing was done");
  if (r.kind === "not_sent") throw fail("upstream_unavailable", `Asaas could not be reached (${r.error}); nothing was sent`);
  if (r.kind === "lost" && r.status !== undefined && r.status >= 500)
    throw fail("upstream_unavailable", `Asaas answered HTTP ${r.status}${write ? "; it may have acted: a retried step looks it up before sending again" : ""}`);
  if (r.kind === "ok" || r.kind === "lost") {
    const error = r.kind === "ok" ? "an answer without an id" : r.error;
    if (write) throw fail("timeout", `Asaas did not answer (${error}); it may have acted: read it with asaas/get-charge before sending again`);
    throw fail("upstream_unavailable", `Asaas did not answer (${error})`);
  }
  const said = errorText(r.body);
  if (r.status === 401) throw fail("unauthorized", `Asaas refused the API key (HTTP ${r.status})`);
  if (r.status === 403) throw fail("forbidden", said || `Asaas refused this key the request (HTTP ${r.status})`);
  if (r.status === 404) throw fail("not_found", said || "Asaas has no such object (HTTP 404)");
  if (r.status === 409) throw fail("conflict", said || "HTTP 409");
  // invalid_action is Asaas's word for a business refusal: a declined card, a charge that cannot be refunded.
  if ((r.body?.errors ?? []).some((e: any) => e?.code === "invalid_action")) throw fail("provider_rejected", said);
  throw fail("invalid_input", said || `HTTP ${r.status}`);
}

const reais = (x: unknown) => Math.round(Number(x) * 100) / 100;

// The charge as the nodes answer it (id and provider as the payment/* interfaces name them). Paid is read from its dates; refundedValue from its refunds not CANCELLED.
export function toCharge(p: any) {
  return {
    id: String(p.id),
    chargeId: String(p.id),
    provider: "asaas" as const,
    customer: String(p.customer),
    billingType: String(p.billingType),
    status: String(p.status),
    value: reais(p.value),
    netValue: typeof p.netValue === "number" ? p.netValue : null,
    dueDate: String(p.dueDate),
    externalReference: p.externalReference ?? null,
    description: p.description ?? null,
    invoiceUrl: p.invoiceUrl ?? null,
    bankSlipUrl: p.bankSlipUrl ?? null,
    paid: !!(p.confirmedDate || p.paymentDate),
    deleted: p.deleted === true,
    refundedValue: reais((Array.isArray(p.refunds) ? p.refunds : []).filter((r: any) => r?.status !== "CANCELLED").reduce((n: number, r: any) => n + Number(r.value), 0)),
  };
}
