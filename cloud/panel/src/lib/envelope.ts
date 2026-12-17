// Secrets are sealed in the browser before they are sent: every route that
// writes the database is a durable run, and the run journal keeps its request
// body in plain text. Format:
//   e1.<kid>.<b64url(RSA-OAEP-256 wrapped AES key)>.<b64url(iv)>.<b64url(AES-256-GCM ciphertext+tag)>
import type { Api, NewProject, PendingPatch, PublicKey } from "./api";

export const b64url = (bytes: ArrayBuffer | Uint8Array) => {
	let bin = "";
	for (const b of new Uint8Array(bytes)) bin += String.fromCharCode(b);
	return btoa(bin).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
};

async function rsaKey(jwk: JsonWebKey) {
	// Only the key material: a key_ops of "wrapKey" or "encrypt" must not refuse the import.
	const { kty, n, e } = jwk;
	return crypto.subtle.importKey("jwk", { kty, n, e, alg: "RSA-OAEP-256", ext: true }, { name: "RSA-OAEP", hash: "SHA-256" }, false, [
		"encrypt",
	]);
}

export async function seal(value: string, key: PublicKey): Promise<string> {
	const rsa = await rsaKey(key.jwk);
	const aes = await crypto.subtle.generateKey({ name: "AES-GCM", length: 256 }, true, ["encrypt"]);
	const iv = crypto.getRandomValues(new Uint8Array(12));
	const ct = await crypto.subtle.encrypt({ name: "AES-GCM", iv }, aes, new TextEncoder().encode(value));
	const wrapped = await crypto.subtle.encrypt({ name: "RSA-OAEP" }, rsa, await crypto.subtle.exportKey("raw", aes));
	return `e1.${key.kid}.${b64url(wrapped)}.${b64url(iv)}.${b64url(ct)}`;
}

/** Seals secret env values and every connection field value of a body. */
async function sealBody<T extends { env?: NewProject["env"] | PendingPatch["env"]; connections?: PendingPatch["connections"] }>(
	body: T,
	key: () => Promise<PublicKey>,
): Promise<T> {
	const env = body.env
		? await Promise.all(
				body.env.map(async (v) =>
					"value" in v && v.kind === "secret" && typeof v.value === "string" ? { ...v, value: await seal(v.value, await key()) } : v,
				),
			)
		: undefined;
	const connections = body.connections
		? Object.fromEntries(
				await Promise.all(
					Object.entries(body.connections).map(async ([name, fields]) => [
						name,
						fields &&
							Object.fromEntries(
								await Promise.all(Object.entries(fields).map(async ([f, v]) => [f, await seal(v, await key())])),
							),
					]),
				),
			)
		: undefined;
	return { ...body, ...(env && { env }), ...(connections && { connections }) };
}

/** Wraps an Api so createProject and patchPending send sealed secrets. The key is fetched once per session. */
export function withSealedSecrets(api: Api): Api {
	let cached: Promise<PublicKey> | null = null;
	const key = () => {
		cached ??= api.publicKey().catch((e) => {
			cached = null;
			throw e;
		});
		return cached;
	};
	return {
		...api,
		createProject: async (body) => api.createProject(await sealBody(body, key)),
		patchPending: async (id, patch) => api.patchPending(id, await sealBody(patch, key)),
	};
}
