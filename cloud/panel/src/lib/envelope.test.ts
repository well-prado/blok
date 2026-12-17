import type { Api } from "./api";
import { seal, withSealedSecrets } from "./envelope";

const fromB64url = (s: string) => Uint8Array.from(atob(s.replace(/-/g, "+").replace(/_/g, "/")), (c) => c.charCodeAt(0));

async function keypair() {
	const pair = await crypto.subtle.generateKey(
		{ name: "RSA-OAEP", modulusLength: 2048, publicExponent: new Uint8Array([1, 0, 1]), hash: "SHA-256" },
		true,
		["encrypt", "decrypt"],
	);
	return { jwk: await crypto.subtle.exportKey("jwk", pair.publicKey), priv: pair.privateKey };
}

async function open(sealed: string, priv: CryptoKey) {
	const [v, , wrapped, iv, ct] = sealed.split(".");
	expect(v).toBe("e1");
	const raw = await crypto.subtle.decrypt({ name: "RSA-OAEP" }, priv, fromB64url(wrapped as string));
	const aes = await crypto.subtle.importKey("raw", raw, "AES-GCM", false, ["decrypt"]);
	const pt = await crypto.subtle.decrypt({ name: "AES-GCM", iv: fromB64url(iv as string) }, aes, fromB64url(ct as string));
	return new TextDecoder().decode(pt);
}

test("seal round-trips through RSA-OAEP-256 and AES-256-GCM", async () => {
	const { jwk, priv } = await keypair();
	const sealed = await seal("sk_live_ação ✓", { kid: "k1", jwk });
	expect(sealed).toMatch(/^e1\.k1\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]{16}\.[A-Za-z0-9_-]+$/);
	expect(await open(sealed, priv)).toBe("sk_live_ação ✓");
});

test("withSealedSecrets seals secret env values and connection fields, and nothing else", async () => {
	const { jwk, priv } = await keypair();
	const sent: unknown[] = [];
	const publicKey = vi.fn(async () => ({ kid: "k1", jwk }));
	const api = withSealedSecrets({
		publicKey,
		createProject: async (b: unknown) => {
			sent.push(b);
			return { project_id: "p", deploy_id: "d" };
		},
		patchPending: async (_id: string, b: unknown) => {
			sent.push(b);
		},
	} as unknown as Api);

	await api.createProject({
		name: "gateway",
		repo: "o/r",
		branch: "main",
		root_dir: "gateway/",
		plan: "always_on",
		region: "centralus",
		env: [
			{ key: "PLAIN", kind: "variable", value: "hello" },
			{ key: "TOKEN", kind: "secret", value: "s3cret" },
		],
		connections: { asaas: { apiKey: "k-123" } },
	});
	await api.patchPending("p", { plan: "hibernate", env: [{ key: "GONE", remove: true }], connections: { mail: null } });

	const [created, patched] = sent as [any, any];
	expect(created.env[0].value).toBe("hello");
	expect(await open(created.env[1].value, priv)).toBe("s3cret");
	expect(await open(created.connections.asaas.apiKey, priv)).toBe("k-123");
	expect(patched).toEqual({ plan: "hibernate", env: [{ key: "GONE", remove: true }], connections: { mail: null } });
	expect(publicKey).toHaveBeenCalledTimes(1);
});
