// The account's webhooks (10 at most), as ensure-webhook@1 and delete-webhook@1 read and write them.
import { asaas, type Ctx, raise, type Res } from "./client.ts";
import type { Service } from "./registration.ts";

const ok = (r: Res) => (r.kind === "ok" ? r.body : raise(r, true));

export const webhooks = (ctx: Ctx, ask?: { url: string; events: string[]; email: string; name?: string; inOrder?: boolean }): Service => {
  const { call, list } = asaas(ctx);
  // interrupted false: Asaas stops the queue after failures and sends what waited once it goes on.
  const wanted = () => ({
    name: ask!.name ?? "BLOK", url: ask!.url, email: ask!.email, enabled: true, interrupted: false, authToken: secretOf(ctx),
    sendType: ask!.inOrder === false ? "NON_SEQUENTIALLY" : "SEQUENTIALLY", events: ask!.events,
  });
  return {
    list: async () => {
      const found = await list("/webhooks", {}, () => true);
      return found.ok ? found.items.map((h) => ({ id: h.id, url: h.url })) : raise(found.res, false);
    },
    create: async () => ({ id: ok(await call("POST", "/webhooks", wanted())).id }),
    update: async (h) => ({ id: ok(await call("PUT", `/webhooks/${h.id}`, wanted())).id }),
    remove: async (id) => ok(await call("DELETE", `/webhooks/${encodeURIComponent(id)}`)),
  };
};

export function secretOf(ctx: Ctx): string {
  const secret = ctx.connections?.asaas?.webhookToken ?? "";
  if (secret.length < 32 || secret.length > 255) throw new Error("the asaas connection needs a webhookToken of 32 to 255 characters");
  return secret;
}
