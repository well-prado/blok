// One webhook at a service for one address of the app, however many times it is asked for. `ensure` finds the
// registration by the id the app kept, else by its url, and changes it or makes it; any other registration of the same
// url is deleted, so two that raced end as one. The connector's lib holds a copy of this file (scripts/index.ts, COPIES).
import { createCipheriv, randomBytes } from "node:crypto";

export type Hook = { id: string; url: string };
export type Made = { id: string; secret?: string };
export type Asked = { url: string; webhookId?: string | null; renew?: boolean };
export type Service<H extends Hook = Hook> = {
  list: () => Promise<H[]>; // every registration it could be, read to the last page
  create: () => Promise<Made>;
  // Changes one in place. null: the service cannot turn it into what is asked, so it is made again.
  update: (hook: H) => Promise<Made | null>;
  remove: (id: string) => Promise<unknown>;
  // The service gives its secret once, when the webhook is made: one whose id the app did not keep is of no use.
  secretOnce?: boolean;
  // The service refuses a second webhook at one url: the old one goes before the new one comes.
  oneByUrl?: boolean;
};
export type Ensured = { status: "created" | "updated"; webhookId: string; secret?: string };

const fail = (code: string, message: string) => Object.assign(new Error(message), { code });

export function address(url: string): string {
  if (URL.canParse(url) && new URL(url).protocol === "https:") return url;
  throw fail("invalid_input", "url must be the whole address of the app's route, starting with https://");
}

// A lost answer is safe to ask again: the next try finds what this one left.
async function again<T>(run: () => Promise<T>): Promise<T> {
  try {
    return await run();
  } catch (e: any) {
    if (e?.code !== "timeout") throw e;
    throw Object.assign(fail("upstream_unavailable", e.message), { retryable: true });
  }
}

const gone = async <T>(run: () => Promise<T>): Promise<T | null> => {
  try {
    return await run();
  } catch (e: any) {
    if (e?.code === "not_found") return null; // deleted by hand, or by the run before
    throw e;
  }
};

export const ensure = <H extends Hook>(asked: Asked, at: Service<H>): Promise<Ensured> =>
  again(async () => {
    address(asked.url);
    const hooks = await at.list();
    const own = hooks.find((h) => h.id === asked.webhookId);
    const here = hooks.filter((h) => h.url === asked.url);
    const rest = new Map([...(own ? [own] : []), ...here].map((h) => [h.id, h]));
    const clear = async () => {
      for (const id of rest.keys()) await gone(() => at.remove(id));
    };
    const known = at.secretOnce ? own : (here.find((h) => h === own) ?? here[0] ?? own);
    const kept = known && !asked.renew ? await gone(() => at.update(known)) : null;
    if (kept) {
      rest.delete(known!.id);
      await clear();
      return { status: "updated", webhookId: kept.id, secret: kept.secret };
    }
    if (at.oneByUrl) {
      for (const h of here) await gone(() => at.remove(h.id));
      for (const h of here) rest.delete(h.id);
    }
    const made = await at.create();
    rest.delete(made.id);
    await clear();
    return { status: "created", webhookId: made.id, secret: made.secret };
  });

// Deletes by id, or every registration of a url. What is not there is already deleted.
export const drop = (asked: { webhookId?: string; url?: string }, at: Pick<Service, "list" | "remove">): Promise<{ deleted: number }> =>
  again(async () => {
    if (!asked.webhookId && !asked.url) throw fail("invalid_input", "give webhookId or url");
    const ids = asked.webhookId ? [asked.webhookId] : (await at.list()).filter((h) => h.url === asked.url).map((h) => h.id);
    let deleted = 0;
    for (const id of ids) if ((await gone(async () => (await at.remove(id), true))) === true) deleted++;
    return { deleted };
  });

export type Key = { secret?: string; kid?: string };

// Encrypts a service's secret as crypto/encrypt@1 does, for a step's `sealed` to open: it never leaves the node in plain.
// Call it before anything is made at the service, so that a wrong key loses no secret.
export function sealer(key: Key | undefined, aad = ""): (secret: string) => string {
  const text = key?.secret?.trim() ?? "";
  const bytes = [/^[0-9a-f]{64}$/i.test(text) ? Buffer.from(text, "hex") : null, Buffer.from(text, "base64")].find((b) => b?.length === 32);
  const kid = key?.kid ?? "k1";
  if (!bytes || !/^[A-Za-z0-9_-]+$/.test(kid)) throw new Error("the key connection needs secret, 32 bytes in hex or base64, and a kid of letters, digits, - and _");
  return (secret) => {
    const nonce = randomBytes(12);
    const cipher = createCipheriv("aes-256-gcm", bytes, nonce);
    cipher.setAAD(Buffer.from(aad));
    const sealed = Buffer.concat([nonce, cipher.update(secret, "utf8"), cipher.final(), cipher.getAuthTag()]);
    return `${kid}.${sealed.toString("base64url")}`;
  };
}
