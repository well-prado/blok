import { publicKey } from "../../../../lib/envelope.ts";
import { loadKey } from "../../../../lib/seal.ts";

export default async function execute(_input: unknown, ctx: any) {
  return publicKey(ctx, await loadKey(ctx.connections?.["root-key"]));
}
