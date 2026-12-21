// @blok/auth passkeys (WebAuthn Level 2): a small CBOR decoder (RFC 8949) and the checks a relying
// party makes on a registration and on a sign-in, on node:crypto alone (no package). Attestation
// is conveyance "none": the attestation statement is never trusted, so any format is accepted and
// only the credential's public key is kept. The relying party id and origins come from the app's
// configuration (the workflow passes them), never from the request.
import { createHash, createPublicKey, verify as verifySignature } from "node:crypto";
import { fail } from "./lib.mjs";

// ---- CBOR (definite lengths only, as CTAP2 canonical CBOR is) ----

const MAX_DEPTH = 16;

class CborError extends Error {}

function cborFail(why) {
  throw new CborError(why);
}

/** Reads the argument of a head byte at `at` (after the initial byte). */
function readArgument(buf, info, at) {
  if (info < 24) return { value: info, at };
  const size = { 24: 1, 25: 2, 26: 4, 27: 8 }[info];
  if (!size) cborFail(info === 31 ? "indefinite lengths are not accepted" : "reserved additional information");
  if (at + size > buf.length) cborFail("truncated");
  if (size === 8) {
    const big = buf.readBigUInt64BE(at);
    if (big > BigInt(Number.MAX_SAFE_INTEGER)) cborFail("integer too large");
    return { value: Number(big), at: at + 8 };
  }
  return { value: buf.readUIntBE(at, size), at: at + size };
}

function readFloat(buf, info, at) {
  const size = { 25: 2, 26: 4, 27: 8 }[info];
  if (at + size > buf.length) cborFail("truncated");
  if (size === 4) return { value: buf.readFloatBE(at), at: at + 4 };
  if (size === 8) return { value: buf.readDoubleBE(at), at: at + 8 };
  const half = buf.readUInt16BE(at);
  const exp = (half >> 10) & 0x1f;
  const mant = half & 0x3ff;
  const sign = half & 0x8000 ? -1 : 1;
  const value = exp === 0 ? sign * mant * 2 ** -24 : exp === 31 ? (mant ? NaN : sign * Infinity) : sign * (mant + 1024) * 2 ** (exp - 25);
  return { value, at: at + 2 };
}

function readItem(buf, at, depth) {
  if (depth > MAX_DEPTH) cborFail("nested too deep");
  if (at >= buf.length) cborFail("truncated");
  const head = buf[at];
  const major = head >> 5;
  const info = head & 0x1f;
  if (major === 7) {
    if (info === 20) return { value: false, at: at + 1 };
    if (info === 21) return { value: true, at: at + 1 };
    if (info === 22) return { value: null, at: at + 1 };
    if (info === 23) return { value: undefined, at: at + 1 };
    if (info >= 25 && info <= 27) return readFloat(buf, info, at + 1);
    cborFail("unsupported simple value");
  }
  const arg = readArgument(buf, info, at + 1);
  switch (major) {
    case 0:
      return arg;
    case 1:
      return { value: -1 - arg.value, at: arg.at };
    case 2:
    case 3: {
      const end = arg.at + arg.value;
      if (end > buf.length) cborFail("truncated");
      const bytes = buf.subarray(arg.at, end);
      return { value: major === 2 ? Buffer.from(bytes) : bytes.toString("utf8"), at: end };
    }
    case 4: {
      const items = [];
      let next = arg.at;
      for (let i = 0; i < arg.value; i += 1) {
        const item = readItem(buf, next, depth + 1);
        items.push(item.value);
        next = item.at;
      }
      return { value: items, at: next };
    }
    case 5: {
      const map = new Map();
      let next = arg.at;
      for (let i = 0; i < arg.value; i += 1) {
        const key = readItem(buf, next, depth + 1);
        if (typeof key.value !== "number" && typeof key.value !== "string") cborFail("map keys must be integers or text");
        if (map.has(key.value)) cborFail("duplicate map key");
        const val = readItem(buf, key.at, depth + 1);
        map.set(key.value, val.value);
        next = val.at;
      }
      return { value: map, at: next };
    }
    default: // 6: a tag; its content is the value
      return readItem(buf, arg.at, depth + 1);
  }
}

/**
 * Decodes the CBOR item at `offset` of `bytes`: `{ value, end }`, maps as `Map`, byte strings as
 * `Buffer`. Throws a CborError for malformed, truncated or indefinite-length input.
 */
export function decodeCbor(bytes, offset = 0) {
  const buf = Buffer.isBuffer(bytes) ? bytes : Buffer.from(bytes);
  const { value, at } = readItem(buf, offset, 0);
  return { value, end: at };
}

/** Decodes a buffer holding exactly one CBOR item. */
export function decodeCborAll(bytes) {
  const { value, end } = decodeCbor(bytes);
  if (end !== bytes.length) cborFail("trailing bytes after the item");
  return value;
}

// ---- base64url as browsers send it (with or without padding) ----

export const b64url = (bytes) => Buffer.from(bytes).toString("base64url");

/** The bytes of base64url (or base64 with padding) text, or null when it is not that. */
export function fromB64url(text) {
  if (typeof text !== "string" || text.length === 0 || text.length > 65536) return null;
  const bare = text.replace(/=+$/, "").replace(/\+/g, "-").replace(/\//g, "_");
  if (!/^[A-Za-z0-9_-]+$/.test(bare) || bare.length % 4 === 1) return null;
  return Buffer.from(bare, "base64url");
}

export const sha256Bytes = (data) => createHash("sha256").update(data).digest();

// ---- authenticator data (WebAuthn §6.1) ----

export const FLAG_UP = 0x01;
export const FLAG_UV = 0x04;
export const FLAG_BE = 0x08;
export const FLAG_BS = 0x10;
export const FLAG_AT = 0x40;
export const FLAG_ED = 0x80;

/** Parses authenticator data: rpIdHash, flags, signCount and, with AT, the attested credential. */
export function parseAuthenticatorData(data) {
  if (data.length < 37) cborFail("authenticator data is shorter than 37 bytes");
  const flags = data[32];
  const parsed = { rpIdHash: data.subarray(0, 32), flags, signCount: data.readUInt32BE(33), credential: null };
  let at = 37;
  if (flags & FLAG_AT) {
    if (at + 18 > data.length) cborFail("attested credential data is truncated");
    const aaguid = data.subarray(at, at + 16);
    const idLength = data.readUInt16BE(at + 16);
    at += 18;
    if (idLength === 0 || idLength > 1023 || at + idLength > data.length) cborFail("credential id length is wrong");
    const id = data.subarray(at, at + idLength);
    at += idLength;
    const key = decodeCbor(data, at);
    parsed.credential = { aaguid: Buffer.from(aaguid), id: Buffer.from(id), publicKey: Buffer.from(data.subarray(at, key.end)), cose: key.value };
    at = key.end;
  }
  if (flags & FLAG_ED) at = decodeCbor(data, at).end;
  if (at !== data.length) cborFail("authenticator data has trailing bytes");
  return parsed;
}

// ---- COSE keys (RFC 9053) to node:crypto ----

export const ES256 = -7;
export const EDDSA = -8;
export const RS256 = -257;
export const ALGORITHMS = [ES256, EDDSA, RS256];

/** The node:crypto public key of a COSE key map, checked against its algorithm; null when unusable. */
export function coseToKey(cose) {
  if (!(cose instanceof Map)) return null;
  const kty = cose.get(1);
  const alg = cose.get(3);
  const bytes = (label) => (Buffer.isBuffer(cose.get(label)) ? cose.get(label) : null);
  let jwk = null;
  if (alg === ES256 && kty === 2 && cose.get(-1) === 1 && bytes(-2)?.length === 32 && bytes(-3)?.length === 32) {
    jwk = { kty: "EC", crv: "P-256", x: b64url(bytes(-2)), y: b64url(bytes(-3)) };
  } else if (alg === EDDSA && kty === 1 && cose.get(-1) === 6 && bytes(-2)?.length === 32) {
    jwk = { kty: "OKP", crv: "Ed25519", x: b64url(bytes(-2)) };
  } else if (alg === RS256 && kty === 3 && bytes(-1) && bytes(-2)) {
    const n = bytes(-1);
    const modulusBits = (n.length - (n[0] === 0 ? 1 : 0)) * 8;
    if (modulusBits < 2048) return null;
    jwk = { kty: "RSA", n: b64url(n), e: b64url(bytes(-2)) };
  }
  if (!jwk) return null;
  try {
    return { alg, key: createPublicKey({ key: jwk, format: "jwk" }) };
  } catch {
    return null;
  }
}

/** Whether `signature` signs `data` under the COSE key (ES256 DER, EdDSA, RS256 PKCS#1 v1.5). */
export function verifyCose(coseBytes, data, signature) {
  let cose;
  try {
    cose = decodeCborAll(coseBytes);
  } catch {
    return false;
  }
  const usable = coseToKey(cose);
  if (!usable) return false;
  try {
    return usable.alg === EDDSA
      ? verifySignature(null, data, usable.key, signature)
      : verifySignature("sha256", data, usable.key, signature);
  } catch {
    return false;
  }
}

// ---- the relying party's checks ----

/** The relying party settings the workflow passes: rpId and the origins allowed (comma separated). */
export function relyingParty(input) {
  const rpId = String(input.rpId ?? "").trim().toLowerCase();
  const origins = String(input.origins ?? "")
    .split(",")
    .map((o) => o.trim().replace(/\/+$/, ""))
    .filter(Boolean);
  if (!/^[a-z0-9.-]{1,253}$/.test(rpId) || origins.length === 0) {
    fail("not_configured", "Passkeys need BLOK_PUBLIC_WEBAUTHN_RP_ID (the site's domain) and BLOK_PUBLIC_WEBAUTHN_ORIGINS.");
  }
  return { rpId, origins };
}

/**
 * Reads and checks clientDataJSON: its type, its origin (one of the configured ones, never a
 * cross-origin iframe) and answers the challenge it signed, with the raw bytes for the hash.
 */
export function checkClientData(encoded, type, origins) {
  const raw = fromB64url(encoded);
  if (!raw) fail("invalid_credential", "clientDataJSON is not base64url.");
  let data;
  try {
    data = JSON.parse(raw.toString("utf8"));
  } catch {
    fail("invalid_credential", "clientDataJSON is not JSON.");
  }
  if (data?.type !== type) fail("invalid_credential", `clientDataJSON.type is not ${type}.`);
  if (typeof data.challenge !== "string" || !fromB64url(data.challenge)) fail("invalid_credential", "clientDataJSON has no challenge.");
  if (!origins.includes(String(data.origin ?? ""))) fail("invalid_credential", "The passkey answered for another origin.");
  if (data.crossOrigin === true) fail("invalid_credential", "A passkey from a cross-origin frame is not accepted.");
  return { challenge: data.challenge, raw };
}

/** Checks the flags and rpIdHash of authenticator data. */
export function checkAuthenticator(auth, rpId, requireUserVerification) {
  if (!sha256Bytes(rpId).equals(auth.rpIdHash)) fail("invalid_credential", "The passkey belongs to another site (rpIdHash).");
  if (!(auth.flags & FLAG_UP)) fail("invalid_credential", "The authenticator did not see the user (UP flag).");
  if (requireUserVerification && !(auth.flags & FLAG_UV)) fail("invalid_credential", "The authenticator did not verify the user (UV flag).");
}

/** Parses with a business error instead of a CborError. */
export function parseOrFail(fn) {
  try {
    return fn();
  } catch (err) {
    if (err instanceof CborError) fail("invalid_credential", `Malformed authenticator data: ${err.message}.`);
    throw err;
  }
}
