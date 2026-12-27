// The Web Cryptography API (https://www.w3.org/TR/WebCryptoAPI/): `crypto.subtle`.
// Rust (`webcrypto.rs`) does the arithmetic; this checks parameters and reads and
// writes key formats. Compiled when a script first asks for it.
"use strict";

const fault = (name, message) => Object.assign(new Error(message), { name });
const bytesOf = (data) => {
  if (data instanceof ArrayBuffer) return new Uint8Array(data.slice(0));
  if (ArrayBuffer.isView(data)) {
    return new Uint8Array(data.buffer, data.byteOffset, data.byteLength).slice();
  }
  throw new TypeError("the data must be an ArrayBuffer or a typed array");
};
const concat = (...parts) => {
  const all = new Uint8Array(parts.reduce((length, part) => length + part.length, 0));
  let at = 0;
  for (const part of parts) {
    all.set(part, at);
    at += part.length;
  }
  return all;
};
const fromHex = (hex) => Uint8Array.from(hex.match(/../g) ?? [], (pair) => parseInt(pair, 16));
const same = (a, b) => a.length === b.length && a.every((byte, i) => byte === b[i]);
const url64 = (bytes) => __loadr_b64encode(bytes, "rawurl");
const unUrl64 = (text) => {
  if (typeof text !== "string") throw fault("DataError", "the JWK is incomplete");
  return __loadr_b64decode(text.replace(/=+$/, ""), "rawurl", true);
};
const native = (operation, name, number, ...parts) => {
  try {
    return __loadr_webcrypto(operation, name, number, ...parts);
  } catch (error) {
    throw fault("OperationError", error.message);
  }
};
const random = (length) => __loadr_random_bytes(length);

// ----- hashes -----
const HASHES = {
  "SHA-1": { id: "sha1", size: 20, block: 64 },
  "SHA-256": { id: "sha256", size: 32, block: 64 },
  "SHA-384": { id: "sha384", size: 48, block: 128 },
  "SHA-512": { id: "sha512", size: 64, block: 128 },
};
const hashOf = (algorithm) => {
  const name = String(algorithm?.name ?? algorithm).toUpperCase();
  if (!Object.hasOwn(HASHES, name)) throw fault("NotSupportedError", `unknown hash "${name}"`);
  return { name, ...HASHES[name] };
};
const digest = (hash, data) => fromHex(__loadr_digest(hash.id, data, "hex"));
const hmac = (hash, key, data) => fromHex(__loadr_hmac(hash.id, key, data, "hex"));
const hkdf = (hash, key, salt, info, length) => {
  const secret = hmac(hash, salt.length ? salt : new Uint8Array(hash.size), key);
  if (length > 255 * hash.size) throw fault("OperationError", "HKDF cannot make that much");
  let [all, last] = [new Uint8Array(), new Uint8Array()];
  for (let i = 1; all.length < length; i++) {
    last = hmac(hash, secret, concat(last, info, Uint8Array.of(i)));
    all = concat(all, last);
  }
  return all.slice(0, length);
};
const pbkdf2 = (hash, password, salt, iterations, length) =>
  native("pbkdf2", hash.id, iterations, password, salt, new Uint8Array(length));

// ----- DER -----
const der = (tag, ...parts) => {
  const body = concat(...parts);
  const size = [];
  for (let n = body.length; n > 0; n = Math.floor(n / 256)) size.unshift(n % 256);
  const length = body.length < 128 ? [body.length] : [128 + size.length, ...size];
  return concat(Uint8Array.of(tag, ...length), body);
};
const derNumber = (bytes) => {
  const start = bytes.findIndex((byte) => byte !== 0);
  const plain = start < 0 ? Uint8Array.of(0) : bytes.slice(start);
  return der(2, plain[0] & 128 ? concat(Uint8Array.of(0), plain) : plain);
};
// [{ tag, body }], and their bodies in turn if they hold more of them.
const readDer = (bytes) => {
  const items = [];
  for (let at = 0; at < bytes.length; ) {
    const tag = bytes[at++];
    let length = bytes[at++];
    if (length > 128) {
      let count = length - 128;
      length = 0;
      while (count-- > 0) length = length * 256 + bytes[at++];
    }
    if (!(at + length <= bytes.length)) throw fault("DataError", "the key is damaged");
    const body = bytes.slice(at, at + length);
    items.push({ tag, body, get items() { return readDer(body); } });
    at += length;
  }
  return items;
};
const trim = (bytes) => bytes.slice(Math.max(bytes.findIndex((byte) => byte !== 0), 0));

// ----- elliptic curves -----
const CURVES = {
  "P-256": { size: 32, oid: "2a8648ce3d030107" },
  "P-384": { size: 48, oid: "2b81040022" },
  "P-521": { size: 66, oid: "2b81040023" },
};
// These are types of keys themselves, and have public keys without a second half.
const PLAIN_CURVES = { Ed25519: "2b6570", X25519: "2b656e" };
const plainCurve = (oid) => Object.keys(PLAIN_CURVES).find((name) => PLAIN_CURVES[name] === oid);
const EC_OID = "2a8648ce3d0201";
const RSA_OID = "2a864886f70d010101";
const hexOf = (bytes) => Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
const ec = {
  generate: (curve) => ec.fromPrivate(curve, native("ec", curve, 0)),
  fromPrivate: (curve, d) => ({ curve, d, point: native("ec", curve, 1, d) }),
  fromPoint: (curve, point) => ({ curve, point: native("ec", curve, 2, point) }),
  sign: ({ curve, d }, hash, data) => native("ec", curve, 3, d, digest(hash, data)),
  verify: ({ curve, point }, hash, data, signature) =>
    native("ec", curve, 4, point, digest(hash, data), signature)[0] === 1,
  shared: ({ curve, d }, { point }) => native("ec", curve, 5, d, point),
  // Between r and s side by side, and DER.
  toDer: (signature) => {
    const half = signature.length / 2;
    return der(48, derNumber(signature.slice(0, half)), derNumber(signature.slice(half)));
  },
  fromDer: ({ curve }, signature) => {
    const { size } = CURVES[curve];
    const [r, s] = readDer(signature)[0].items.map(({ body }) => trim(body));
    if (!s || r.length > size || s.length > size) return new Uint8Array();
    return concat(new Uint8Array(size - r.length), r, new Uint8Array(size - s.length), s);
  },
};
const RSA_PARTS = ["n", "e", "d", "p", "q", "dp", "dq", "qi"];

// Key material: { secret }, { curve, d?, point } or { n, e, d?, ... }.
const readKey = {
  // SubjectPublicKeyInfo
  spki(bytes) {
    const [algorithm, key] = readDer(bytes)[0].items;
    const [type, curve] = algorithm.items.map(({ body }) => hexOf(body));
    const body = key.body.slice(1);
    if (plainCurve(type)) return ec.fromPoint(plainCurve(type), body);
    if (type === RSA_OID) return readKey.rsa(readDer(body)[0].items);
    return ec.fromPoint(readKey.curve(type, curve), body);
  },
  pkcs8(bytes) {
    const [, algorithm, key] = readDer(bytes)[0].items;
    const [type, curve] = algorithm.items.map(({ body }) => hexOf(body));
    if (plainCurve(type)) return ec.fromPrivate(plainCurve(type), readDer(key.body)[0].body);
    const [, ...parts] = readDer(key.body)[0].items;
    if (type === RSA_OID) return readKey.rsa(parts);
    return ec.fromPrivate(readKey.curve(type, curve), parts[0].body);
  },
  rsa: (parts) => Object.fromEntries(parts.map(({ body }, i) => [RSA_PARTS[i], trim(body)])),
  curve(type, oid) {
    const curve = Object.keys(CURVES).find((name) => CURVES[name].oid === oid);
    if (type !== EC_OID || !curve) throw fault("NotSupportedError", "unknown type of key");
    return curve;
  },
  jwk(jwk) {
    if (jwk.kty === "oct") return { secret: unUrl64(jwk.k) };
    if (jwk.kty === "RSA") {
      const names = jwk.d === undefined ? ["n", "e"] : RSA_PARTS;
      return Object.fromEntries(names.map((name) => [name, unUrl64(jwk[name])]));
    }
    const plain = jwk.kty === "OKP" && Object.hasOwn(PLAIN_CURVES, jwk.crv);
    if (!plain && (jwk.kty !== "EC" || !Object.hasOwn(CURVES, jwk.crv))) {
      throw fault("NotSupportedError", `a JWK of type ${jwk.kty} ${jwk.crv ?? ""}`);
    }
    const point = plain ? unUrl64(jwk.x) : concat(Uint8Array.of(4), unUrl64(jwk.x), unUrl64(jwk.y));
    if (jwk.d === undefined) return ec.fromPoint(jwk.crv, point);
    const key = ec.fromPrivate(jwk.crv, unUrl64(jwk.d));
    if (!same(key.point, point)) throw fault("DataError", "the parts of the JWK do not match");
    return key;
  },
};
const oid = (hex) => der(6, fromHex(hex));
const bits = (tag, body) => der(tag, Uint8Array.of(0), body);
const algorithmId = ({ curve }) => {
  if (PLAIN_CURVES[curve]) return der(48, oid(PLAIN_CURVES[curve]));
  return curve ? der(48, oid(EC_OID), oid(CURVES[curve].oid)) : der(48, oid(RSA_OID), der(5));
};
const writeKey = {
  spki: (key) =>
    der(48, algorithmId(key), bits(3, key.curve ? key.point : der(48, derNumber(key.n), derNumber(key.e)))),
  pkcs8: (key) => {
    const own = PLAIN_CURVES[key.curve] ? der(4, key.d) : key.curve
      ? der(48, der(2, Uint8Array.of(1)), der(4, key.d), der(0xa1, bits(3, key.point)))
      : der(48, der(2, Uint8Array.of(0)), ...RSA_PARTS.map((name) => derNumber(key[name])));
    return der(48, der(2, Uint8Array.of(0)), algorithmId(key), der(4, own));
  },
  jwk: (key) => {
    if (key.secret) return { kty: "oct", k: url64(key.secret) };
    if (!key.curve) {
      const parts = RSA_PARTS.filter((name) => key[name]).map((name) => [name, url64(key[name])]);
      return { kty: "RSA", ...Object.fromEntries(parts) };
    }
    if (PLAIN_CURVES[key.curve]) {
      return { kty: "OKP", crv: key.curve, x: url64(key.point), ...(key.d && { d: url64(key.d) }) };
    }
    const { size } = CURVES[key.curve];
    const [x, y] = [key.point.slice(1, 1 + size), key.point.slice(1 + size)].map(url64);
    return { kty: "EC", crv: key.curve, x, y, ...(key.d && { d: url64(key.d) }) };
  },
};
const toPem = (label, bytes) =>
  `-----BEGIN ${label}-----\n${__loadr_b64encode(bytes).replace(/.{1,64}/g, "$&\n")}-----END ${label}-----\n`;

// ----- RSA -----
// `pss` is the length of the salt, `true` for that of the hash, or `false`.
const isUsual = (n, hash, pss) =>
  n.length >= 256 && n.length <= 512 && hash.id !== "sha1" && (pss === hash.size || pss === !!pss);
const saltOf = (hash, pss) => (pss === false ? 0 : 1 + (pss === true ? hash.size : pss));
const rsa = {
  generate: ({ modulusLength, publicExponent }) => {
    if (!(modulusLength >= 1024 && modulusLength <= 16384 && modulusLength % 8 === 0)) {
      throw fault("OperationError", "RSA keys have between 1024 and 16384 bits, in whole bytes");
    }
    const e = trim(bytesOf(publicExponent));
    // The search for a key with another one would never end.
    if (!(e.at(-1) & 1) || (e.length === 1 && e[0] < 3) || e.length > 4) {
      throw fault("OperationError", "the public exponent must be odd, and between 3 and 2^32");
    }
    return readKey.pkcs8(native("rsa-generate", "", modulusLength, e));
  },
  sign: (key, hash, pss, data) => {
    if (hash.size + saltOf(hash, pss) + 1 > key.n.length) {
      throw fault("OperationError", "the salt is too long for this key");
    }
    if (!isUsual(key.n, hash, pss)) {
      return native("rsa-sign", hash.id, saltOf(hash, pss), writeKey.pkcs8(key), data);
    }
    const pem = __loadr_utf8_encode(toPem("PRIVATE KEY", writeKey.pkcs8(key)));
    try {
      return __loadr_sign(hash.id, pem, data, pss !== false);
    } catch (error) {
      throw fault("OperationError", error.message);
    }
  },
  verify: ({ n, e }, hash, pss, data, signature) =>
    (isUsual(n, hash, pss)
      ? native("rsa-verify", hash.id, Number(pss !== false), n, e, data, signature)
      : native("rsa-check", hash.id, saltOf(hash, pss), writeKey.spki({ n, e }), data, signature)
    )[0] === 1,
  mask: (hash, seed, length) => {
    const blocks = [];
    for (let i = 0; i * hash.size < length; i++) {
      blocks.push(digest(hash, concat(seed, Uint8Array.of(i >>> 24, i >>> 16, i >>> 8, i))));
    }
    return concat(...blocks).slice(0, length);
  },
  // OAEP padding, RFC 8017 section 7.1.
  encrypt: ({ n, e }, hash, label, data) => {
    const room = n.length - 2 * hash.size - 2;
    if (data.length > room) throw fault("OperationError", `this key encrypts at most ${room} bytes`);
    const filler = new Uint8Array(room - data.length);
    const block = concat(digest(hash, label), filler, Uint8Array.of(1), data);
    const seed = random(hash.size);
    const mask = rsa.mask(hash, seed, block.length);
    const hidden = block.map((byte, i) => byte ^ mask[i]);
    const seedMask = rsa.mask(hash, hidden, hash.size);
    const all = concat(Uint8Array.of(0), seed.map((byte, i) => byte ^ seedMask[i]), hidden);
    return native("rsa-power", "", 0, all, e, n);
  },
  decrypt: ({ n, d }, hash, label, data) => {
    const all = native("rsa-power", "", 0, data, d, n);
    const [seedHidden, hidden] = [all.slice(1, 1 + hash.size), all.slice(1 + hash.size)];
    const seedMask = rsa.mask(hash, hidden, hash.size);
    const mask = rsa.mask(hash, seedHidden.map((byte, i) => byte ^ seedMask[i]), hidden.length);
    const block = hidden.map((byte, i) => byte ^ mask[i]);
    const start = block.findIndex((byte, i) => i >= hash.size && byte !== 0);
    if (all[0] || block[start] !== 1 || !same(block.slice(0, hash.size), digest(hash, label))) {
      throw fault("OperationError", "decryption failed");
    }
    return block.slice(start + 1);
  },
  // PKCS #1 v1.5 padding, which only Node's API has.
  encryptOld: ({ n, e }, data) => {
    if (data.length > n.length - 11) throw new Error("the data is too long for this key");
    const filler = random(n.length - 3 - data.length).map((byte) => byte || 1);
    const all = concat(Uint8Array.of(0, 2), filler, Uint8Array.of(0), data);
    return native("rsa-power", "", 0, all, e, n);
  },
};

// ----- keys -----
class CryptoKey {
  #material;
  constructor(guard, type, extractable, algorithm, usages, material) {
    if (guard !== internal) throw new TypeError("use crypto.subtle to make keys");
    Object.defineProperties(this, {
      type: { value: type, enumerable: true },
      extractable: { value: !!extractable, enumerable: true },
      algorithm: { value: Object.freeze(algorithm), enumerable: true },
      usages: { value: Object.freeze([...usages]), enumerable: true },
    });
    this.#material = material;
  }
  static material(guard, key) {
    if (guard !== internal || !(key instanceof CryptoKey)) throw new TypeError("not a CryptoKey");
    return key.#material;
  }
}
const internal = Symbol("internal");
const material = (key) => CryptoKey.material(internal, key);

// Which usages the public (or secret) key and the private key may have.
const SECRET = ["encrypt", "decrypt", "wrapKey", "unwrapKey"];
const ALGORITHMS = {
  "AES-CBC": { public: SECRET }, "AES-CTR": { public: SECRET }, "AES-GCM": { public: SECRET },
  HMAC: { public: ["sign", "verify"] },
  HKDF: { public: ["deriveKey", "deriveBits"] },
  PBKDF2: { public: ["deriveKey", "deriveBits"] },
  ECDSA: { public: ["verify"], private: ["sign"], pair: "curve" },
  ECDH: { public: [], private: ["deriveKey", "deriveBits"], pair: "curve" },
  Ed25519: { public: ["verify"], private: ["sign"], pair: "curve", curve: "Ed25519" },
  X25519: { public: [], private: ["deriveKey", "deriveBits"], pair: "curve", curve: "X25519" },
  "RSASSA-PKCS1-v1_5": { public: ["verify"], private: ["sign"], pair: "rsa" },
  "RSA-PSS": { public: ["verify"], private: ["sign"], pair: "rsa" },
  "RSA-OAEP": { public: ["encrypt", "wrapKey"], private: ["decrypt", "unwrapKey"], pair: "rsa" },
};
const algorithmOf = (algorithm) => {
  const given = String(algorithm?.name ?? algorithm).toUpperCase();
  const name = Object.keys(ALGORITHMS).find((name) => name.toUpperCase() === given);
  if (!name) throw fault("NotSupportedError", `the algorithm "${given}" is not supported`);
  return { ...(typeof algorithm === "object" && algorithm), name };
};
const checkUsages = (usages, allowed, needed) => {
  const wrong = [...usages].find((usage) => !allowed.includes(usage));
  if (wrong) throw fault("SyntaxError", `the key cannot be used to ${wrong}`);
  if (needed && !usages.length) throw fault("SyntaxError", "the key needs a usage");
};
// The key's material once it may be used for this.
const use = (algorithm, key, usage) => {
  const own = material(key);
  if (key.algorithm.name !== algorithm.name) {
    throw fault("InvalidAccessError", `the key is for ${key.algorithm.name}, not ${algorithm.name}`);
  }
  if (!key.usages.includes(usage)) throw fault("InvalidAccessError", `the key is not for ${usage}`);
  return own;
};
const makeKey = (algorithm, parts, extractable, usages) => {
  const { name } = algorithm;
  const rules = ALGORITHMS[name];
  const type = parts.secret ? "secret" : parts.d ? "private" : "public";
  if ((type === "secret") === !!rules.pair) {
    throw fault("DataError", `this is not a key for ${name}`);
  }
  checkUsages(usages, rules[type === "private" ? "private" : "public"], type !== "public");
  const about = { name };
  if (name.startsWith("AES-")) {
    about.length = parts.secret.length * 8;
    if (![128, 192, 256].includes(about.length)) {
      throw fault("DataError", "AES keys have 128, 192 or 256 bits");
    }
  } else if (name === "HMAC") {
    about.hash = { name: hashOf(algorithm.hash).name };
    about.length = parts.secret.length * 8;
    if (!about.length) throw fault("DataError", "the key is empty");
  } else if (rules.curve) {
    if (parts.curve !== rules.curve) throw fault("DataError", `this is not a key for ${name}`);
  } else if (rules.pair === "curve") {
    if (!CURVES[parts.curve] || (algorithm.namedCurve ?? parts.curve) !== parts.curve) {
      throw fault("DataError", `this is not a ${algorithm.namedCurve} key`);
    }
    about.namedCurve = parts.curve;
  } else if (rules.pair === "rsa") {
    if (!parts.n) throw fault("DataError", "this is not an RSA key");
    about.modulusLength = parts.n.length * 8;
    about.publicExponent = parts.e;
    about.hash = { name: hashOf(algorithm.hash).name };
  }
  // Public keys can always be exported; key derivation secrets never.
  const open = type === "public" || (extractable && !/^(HKDF|PBKDF2)$/.test(name));
  return new CryptoKey(internal, type, open, about, usages, parts);
};

// ----- encryption -----
const CIPHERS = { "AES-CBC": "cbc", "AES-CTR": "ctr", "AES-GCM": "gcm" };
const crypt = (encrypt, algorithm, key, data) => {
  const { name } = algorithm;
  if (name === "RSA-OAEP") {
    const label = algorithm.label ? bytesOf(algorithm.label) : new Uint8Array();
    return rsa[encrypt ? "encrypt" : "decrypt"](key, key.hash, label, data);
  }
  if (!CIPHERS[name]) throw fault("NotSupportedError", `${name} does not encrypt`);
  if (name === "AES-GCM" && (algorithm.tagLength ?? 128) !== 128) {
    throw fault("NotSupportedError", "AES-GCM tags have 128 bits");
  }
  const iv = bytesOf(name === "AES-CTR" ? algorithm.counter : algorithm.iv);
  const extra = algorithm.additionalData ? bytesOf(algorithm.additionalData) : new Uint8Array();
  const operation = encrypt ? "encrypt" : "decrypt";
  return native(operation, CIPHERS[name], algorithm.length ?? 0, key.secret, iv, data, extra);
};
const withHash = (key) => {
  const own = material(key);
  return key.algorithm.hash ? { ...own, hash: hashOf(key.algorithm.hash) } : own;
};

const derive = (algorithm, key, length) => {
  const parts = material(key);
  if (algorithm.name === "ECDH" || algorithm.name === "X25519") {
    const other = material(algorithm.public);
    if (other.curve !== parts.curve) throw fault("InvalidAccessError", "the keys' curves differ");
    const shared = ec.shared(parts, other);
    if ((length ?? 0) > shared.length * 8) throw fault("OperationError", "the length is too large");
    if (!length) return shared;
    const some = shared.slice(0, Math.ceil(length / 8));
    // The bits that are left over in the last byte are 0.
    if (length % 8) some[some.length - 1] &= 0xff << (8 - (length % 8));
    return some;
  }
  if (length % 8) throw fault("OperationError", "the length must be a multiple of 8 bits");
  if (!length) throw fault("OperationError", "deriveBits() needs a length");
  const hash = hashOf(algorithm.hash);
  const salt = bytesOf(algorithm.salt);
  return algorithm.name === "HKDF"
    ? hkdf(hash, parts.secret, salt, bytesOf(algorithm.info), length / 8)
    : pbkdf2(hash, parts.secret, salt, algorithm.iterations, length / 8);
};
const keyLength = (algorithm) => {
  if (algorithm.name === "HMAC") return algorithm.length ?? hashOf(algorithm.hash).block * 8;
  if (!CIPHERS[algorithm.name]) return undefined;
  if (![128, 192, 256].includes(algorithm.length)) {
    throw fault("OperationError", "AES keys have 128, 192 or 256 bits");
  }
  return algorithm.length;
};

const importKey = (format, data, algorithm, extractable, usages) => {
  let parts;
  if (format === "jwk") {
    if (data?.ext === false && extractable) throw fault("DataError", "the JWK is not extractable");
    parts = readKey.jwk(data ?? {});
  } else if (format === "raw") {
    const bytes = bytesOf(data);
    const { pair, curve } = ALGORITHMS[algorithm.name];
    if (pair === "rsa") throw fault("NotSupportedError", "RSA keys have no raw format");
    if (pair && !curve && !Object.hasOwn(CURVES, algorithm.namedCurve)) {
      throw fault("NotSupportedError", `unknown curve "${algorithm.namedCurve}"`);
    }
    parts = pair ? ec.fromPoint(curve ?? algorithm.namedCurve, bytes) : { secret: bytes };
  } else if (format === "spki" || format === "pkcs8") {
    try {
      parts = readKey[format](bytesOf(data));
    } catch (error) {
      if (error.name === "NotSupportedError") throw error;
      throw fault("DataError", `not a ${format} key: ${error.message}`);
    }
  } else {
    throw fault("NotSupportedError", `unknown key format "${format}"`);
  }
  return makeKey(algorithm, parts, extractable, usages);
};
const exportKey = (format, key) => {
  const parts = material(key);
  if (!key.extractable) throw fault("InvalidAccessError", "the key is not extractable");
  if (format === "jwk") {
    return { ...writeKey.jwk(parts), key_ops: [...key.usages], ext: key.extractable };
  }
  if (format === "raw" && parts.secret) return parts.secret.slice().buffer;
  if (format === "raw" && key.type === "public" && parts.point) return parts.point.slice().buffer;
  if (format === "spki" && key.type === "public") return writeKey.spki(parts).buffer;
  if (format === "pkcs8" && key.type === "private") return writeKey.pkcs8(parts).buffer;
  const wrongKey = /^(raw|spki|pkcs8)$/.test(format) && !parts.secret;
  const name = wrongKey ? "InvalidAccessError" : "NotSupportedError";
  throw fault(name, `a ${key.type} ${key.algorithm.name} key has no format "${format}"`);
};

const pssSalt = ({ name, saltLength }) => {
  if (name !== "RSA-PSS") return false;
  if (!Number.isInteger(saltLength) || saltLength < 0) {
    throw new TypeError("RSA-PSS needs a saltLength");
  }
  return saltLength;
};

const subtle = {
  async digest(algorithm, data) {
    return digest(hashOf(algorithm), bytesOf(data)).buffer;
  },
  async encrypt(algorithm, key, data) {
    algorithm = algorithmOf(algorithm);
    use(algorithm, key, "encrypt");
    return crypt(true, algorithm, withHash(key), bytesOf(data)).buffer;
  },
  async decrypt(algorithm, key, data) {
    algorithm = algorithmOf(algorithm);
    use(algorithm, key, "decrypt");
    return crypt(false, algorithm, withHash(key), bytesOf(data)).buffer;
  },
  async sign(algorithm, key, data) {
    algorithm = algorithmOf(algorithm);
    const parts = use(algorithm, key, "sign");
    const bytes = bytesOf(data);
    if (algorithm.name === "ECDSA") return ec.sign(parts, hashOf(algorithm.hash), bytes).buffer;
    if (algorithm.name === "Ed25519") return native("ec", "Ed25519", 3, parts.d, bytes).buffer;
    const hash = hashOf(key.algorithm.hash);
    if (algorithm.name === "HMAC") return hmac(hash, parts.secret, bytes).buffer;
    return rsa.sign(parts, hash, pssSalt(algorithm), bytes).buffer;
  },
  async verify(algorithm, key, signature, data) {
    algorithm = algorithmOf(algorithm);
    const parts = use(algorithm, key, "verify");
    const [given, bytes] = [bytesOf(signature), bytesOf(data)];
    if (algorithm.name === "ECDSA") return ec.verify(parts, hashOf(algorithm.hash), bytes, given);
    if (algorithm.name === "Ed25519") {
      return native("ec", "Ed25519", 4, parts.point, bytes, given)[0] === 1;
    }
    const hash = hashOf(key.algorithm.hash);
    if (algorithm.name === "HMAC") return same(hmac(hash, parts.secret, bytes), given);
    return rsa.verify(parts, hash, pssSalt(algorithm), bytes, given);
  },
  async generateKey(algorithm, extractable, usages) {
    algorithm = algorithmOf(algorithm);
    const rules = ALGORITHMS[algorithm.name];
    const length = keyLength(algorithm);
    if (length) {
      return makeKey(algorithm, { secret: random(length / 8) }, extractable, usages);
    }
    if (!rules.pair) {
      throw fault("NotSupportedError", `${algorithm.name} keys cannot be generated`);
    }
    if (rules.pair === "curve" && !rules.curve && !Object.hasOwn(CURVES, algorithm.namedCurve)) {
      throw fault("NotSupportedError", `unknown curve "${algorithm.namedCurve}"`);
    }
    checkUsages(usages, [...rules.public, ...rules.private], true);
    if (rules.pair === "rsa") hashOf(algorithm.hash);
    const own = rules.pair === "rsa" ? rsa.generate(algorithm) : ec.generate(rules.curve ?? algorithm.namedCurve);
    const { d, point, curve, n, e } = own;
    const open = curve ? { curve, point } : { n, e };
    const only = (allowed) => [...usages].filter((usage) => allowed.includes(usage));
    return {
      publicKey: makeKey(algorithm, open, true, only(rules.public)),
      privateKey: makeKey(algorithm, own, extractable, only(rules.private)),
    };
  },
  async importKey(format, data, algorithm, extractable, usages) {
    return importKey(format, data, algorithmOf(algorithm), extractable, usages);
  },
  async exportKey(format, key) {
    return exportKey(format, key);
  },
  async deriveBits(algorithm, key, length) {
    algorithm = algorithmOf(algorithm);
    use(algorithm, key, "deriveBits");
    return derive(algorithm, key, length).slice().buffer;
  },
  async deriveKey(algorithm, key, wanted, extractable, usages) {
    [algorithm, wanted] = [algorithmOf(algorithm), algorithmOf(wanted)];
    use(algorithm, key, "deriveKey");
    const secret = derive(algorithm, key, keyLength(wanted));
    return makeKey(wanted, { secret }, extractable, usages);
  },
  async wrapKey(format, key, wrappingKey, algorithm) {
    algorithm = algorithmOf(algorithm);
    use(algorithm, wrappingKey, "wrapKey");
    const data = exportKey(format, key);
    const bytes = format === "jwk" ? __loadr_utf8_encode(JSON.stringify(data)) : new Uint8Array(data);
    return crypt(true, algorithm, withHash(wrappingKey), bytes).buffer;
  },
  async unwrapKey(format, wrapped, unwrappingKey, algorithm, keyAlgorithm, extractable, usages) {
    algorithm = algorithmOf(algorithm);
    use(algorithm, unwrappingKey, "unwrapKey");
    const bytes = crypt(false, algorithm, withHash(unwrappingKey), bytesOf(wrapped));
    const data = format === "jwk" ? JSON.parse(__loadr_utf8_decode(bytes)) : bytes;
    return importKey(format, data, algorithmOf(keyAlgorithm), extractable, usages);
  },
};

module.exports = {
  subtle,
  CryptoKey,
  // For Node's `crypto`.
  native, hashOf, ec, rsa, der, readDer, readKey, writeKey, toPem, pbkdf2, hkdf,
};
