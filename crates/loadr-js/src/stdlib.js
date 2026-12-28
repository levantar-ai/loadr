"use strict";
// loadr's script modules for the V8 engine, built when a script first imports
// one. `alias` is set for the names scripts from other tools use: those expect
// form-encoded bodies, `Header-Case` names and ArrayBuffers.
const g = globalThis;
const defined = (value) => value !== undefined && value !== null;
const isBytes = (value) => value instanceof ArrayBuffer || ArrayBuffer.isView(value);
const fromHex = (hex) => Uint8Array.from(hex.match(/../g) ?? [], (h) => parseInt(h, 16)).buffer;
const once = (build) => {
  let value;
  return () => (value ??= build());
};

// ----- metrics ------------------------------------------------------------------
const metrics = once(() => {
  const declare = (Base, kind) =>
    class extends Base {
      constructor(name, isTime = false) {
        super(name);
        __loadr_declare_metric(this.name, kind, isTime);
      }
    };
  return {
    Counter: declare(g.Counter, "counter"),
    Gauge: declare(g.Gauge, "gauge"),
    Rate: declare(g.Rate, "rate"),
    Trend: declare(g.Trend, "trend"),
  };
});

// ----- JSON paths -----------------------------------------------------------------
// `users.0.name`, `users.#` (count), `users.#.name` (each), `users.#(age>30).name`
// (first match) and `users.#(age>30)#.name` (all matches).
const splitPath = (path) => {
  const parts = [];
  let part = "";
  let depth = 0;
  for (let i = 0; i < path.length; i++) {
    const c = path[i];
    if (c === "\\" && !depth) part += path[++i] ?? "";
    else if (c === "." && !depth) {
      parts.push(part);
      part = "";
    } else {
      if (c === "(") depth++;
      if (c === ")") depth--;
      part += c;
    }
  }
  return [...parts, part];
};
const compare = {
  "==": (a, b) => a === b,
  "!=": (a, b) => a !== b,
  "<": (a, b) => a < b,
  "<=": (a, b) => a <= b,
  ">": (a, b) => a > b,
  ">=": (a, b) => a >= b,
};
const select = (value, parts) => {
  if (!parts.length || !defined(value)) return value;
  const [part, ...rest] = parts;
  if (/^[@!]|\|/.test(part)) throw new Error(`json(): "${part}" is not supported in a selector`);
  if (!Array.isArray(value) || part[0] !== "#") {
    return Object.hasOwn(value, part) ? select(value[part], rest) : undefined;
  }
  const each = (items) => items.map((item) => select(item, rest)).filter((x) => x !== undefined);
  if (part === "#") return rest.length ? each(value) : value.length;
  const query = /^#\((.*?)\s*(==|!=|<=|>=|<|>)\s*(.*)\)(#?)$/.exec(part);
  if (!query) throw new Error(`json(): "${part}" is not supported in a selector`);
  const [, key, operator, text, all] = query;
  const wanted = JSON.parse(text);
  const matches = (item) =>
    compare[operator](key ? select(item, splitPath(key)) : item, wanted);
  return all ? each(value.filter(matches)) : select(value.find(matches), rest);
};

// ----- http -----------------------------------------------------------------------
class FileData {
  constructor(data, filename, contentType) {
    this.data = data;
    this.filename = filename ?? String(Date.now());
    this.content_type = contentType ?? "application/octet-stream";
  }
}

const toBytes = (value) =>
  typeof value === "string"
    ? __loadr_utf8_encode(value)
    : ArrayBuffer.isView(value)
      ? new Uint8Array(value.buffer, value.byteOffset, value.byteLength)
      : new Uint8Array(value);

const multipart = (fields) => {
  const boundary = `loadr-${__loadr_uuidv4()}`;
  const quote = (s) => String(s).replace(/[\r\n"]/g, (c) => encodeURIComponent(c));
  const chunks = [];
  for (const [name, field] of Object.entries(fields)) {
    for (const value of Array.isArray(field) ? field : [field]) {
      let head = `--${boundary}\r\nContent-Disposition: form-data; name="${quote(name)}"`;
      const file = value instanceof FileData;
      if (file) {
        head += `; filename="${quote(value.filename)}"\r\nContent-Type: ${quote(value.content_type)}`;
      }
      const data = file ? value.data : String(value);
      chunks.push(toBytes(`${head}\r\n\r\n`), toBytes(data), toBytes("\r\n"));
    }
  }
  chunks.push(toBytes(`--${boundary}--\r\n`));
  const body = new Uint8Array(chunks.reduce((size, chunk) => size + chunk.length, 0));
  let at = 0;
  for (const chunk of chunks) {
    body.set(chunk, at);
    at += chunk.length;
  }
  return { body, type: `multipart/form-data; boundary=${boundary}` };
};

const encodeBody = (body, alias) => {
  if (!defined(body)) return { body: null };
  if (typeof body !== "object" || isBytes(body)) {
    return { body: isBytes(body) ? body : String(body) };
  }
  if (body instanceof String) return { body: String(body) };
  const values = Object.values(body).flat();
  if (values.some((value) => value instanceof FileData)) return multipart(body);
  if (!alias) return { body: JSON.stringify(body), type: "application/json" };
  const pairs = Object.entries(body).flatMap(([key, value]) =>
    (Array.isArray(value) ? value : [value]).map((item) => [
      key,
      typeof item === "object" ? JSON.stringify(item) : String(item),
    ])
  );
  return { body: __loadr_query_format(pairs), type: "application/x-www-form-urlencoded" };
};

const parseSetCookie = (text) => {
  const [pair, ...attributes] = text.split(";");
  const at = pair.indexOf("=");
  const cookie = {
    name: pair.slice(0, at).trim(),
    value: pair.slice(at + 1).trim(),
    domain: "", path: "", http_only: false, secure: false, max_age: 0, expires: 0,
  };
  for (const attribute of attributes) {
    const [key, ...value] = attribute.trim().split("=");
    const text = value.join("=");
    switch (key.toLowerCase()) {
      case "domain": cookie.domain = text; break;
      case "path": cookie.path = text; break;
      case "httponly": cookie.http_only = true; break;
      case "secure": cookie.secure = true; break;
      case "max-age": cookie.max_age = Number(text); break;
      case "expires": cookie.expires = Date.parse(text) || 0; break;
    }
  }
  return cookie;
};

const headerCase = (name) =>
  name.toLowerCase().replace(/(^|-)([a-z])/g, (_, dash, letter) => dash + letter.toUpperCase());

// Reads ignore case, whichever case the names are listed in.
const headerObject = (pairs, alias) => {
  const headers = {};
  for (const [name, value] of pairs) {
    const key = alias ? headerCase(name) : name.toLowerCase();
    headers[key] = key in headers ? `${headers[key]}, ${value}` : value;
  }
  const find = (name) => (alias ? headerCase(name) : name.toLowerCase());
  return new Proxy(headers, {
    get: (target, name) =>
      typeof name === "string" && !(name in target) ? target[find(name)] : target[name],
  });
};

// Where `__loadr_http_batch` puts what is read here by more than one function.
const STATUS = 0;
const HEADERS = 2;
const ERROR = 4;
const headerPairs = (raw) => {
  const parts = raw[HEADERS] ? raw[HEADERS].split("\n") : [];
  const pairs = [];
  for (let i = 0; i < parts.length; i += 2) pairs.push([parts[i], parts[i + 1]]);
  return pairs;
};

let lastJar = 0;
class CookieJar {
  #id;
  constructor(id = ++lastJar) {
    this.#id = id;
  }
  static id(jar) {
    if (!(jar instanceof CookieJar)) throw new TypeError("`jar` must be a CookieJar");
    return jar.#id;
  }
  set(url, name, value, options = {}) {
    let text = `${name}=${value}`;
    for (const [key, name] of [
      ["domain", "Domain"], ["path", "Path"], ["expires", "Expires"], ["max_age", "Max-Age"],
    ]) {
      if (options[key]) text += `; ${name}=${options[key]}`;
    }
    if (!options.path) text += "; Path=/";
    if (options.secure) text += "; Secure";
    if (options.http_only) text += "; HttpOnly";
    __loadr_jar_store(this.#id, String(url), text);
    return true;
  }
  cookiesForURL(url) {
    const cookies = {};
    for (const pair of (__loadr_jar_header(this.#id, String(url)) ?? "").split("; ")) {
      const at = pair.indexOf("=");
      if (at > 0) (cookies[pair.slice(0, at)] ??= []).push(pair.slice(at + 1));
    }
    return cookies;
  }
  clear(url) {
    __loadr_jar_remove(this.#id, String(url));
  }
  delete(url, name) {
    __loadr_jar_remove(this.#id, String(url), String(name));
  }
}

// What the script set for this VU with `setResponseCallback`.
let expected;
// Whether the test's requests throw.
let throws;

const makeHttp = (alias) => {
  class Response {
    #raw;
    #request;
    constructor(raw, request, discard) {
      this.#raw = raw;
      this.#request = request;
      this.status = raw[STATUS];
      this.status_text = raw[1];
      this.body = discard ? null : raw[3];
      this.error = raw[ERROR];
      this.url = raw[5];
      this.protocol = raw[6];
      this.duration_ms = raw[13];
      this.error_code = this.error || this.status >= 400 ? __loadr_error_code(this.status, this.error) : 0;
      if (alias) {
        this.error ??= "";
        this.proto = this.protocol === "HTTP/2" ? "HTTP/2.0" : this.protocol;
      }
    }
    // Most scripts read few of these, so each is made when first asked for.
    #keep(name, value) {
      Object.defineProperty(this, name, {
        value, writable: true, enumerable: true, configurable: true,
      });
      return value;
    }
    get headers() {
      return this.#keep("headers", headerObject(headerPairs(this.#raw), alias));
    }
    set headers(value) {
      this.#keep("headers", value);
    }
    get timings() {
      const [dns, connect, tls, sending, waiting, receiving, duration, blocked] =
        this.#raw.slice(7);
      return this.#keep("timings", {
        dns_ms: dns, connect_ms: connect, tls_ms: tls, sending_ms: sending,
        waiting_ms: waiting, receiving_ms: receiving, duration_ms: duration, blocked_ms: blocked,
        duration, blocked, looking_up: dns, connecting: connect, tls_handshaking: tls,
        sending, waiting, receiving,
      });
    }
    set timings(value) {
      this.#keep("timings", value);
    }
    // The connection it came over; absent if there was none.
    #connection(line) {
      return this.#raw[15]?.split("\n")[line];
    }
    get remote_ip() {
      return this.#connection(0) ?? "";
    }
    get remote_port() {
      return Number(this.#connection(1) ?? 0);
    }
    get tls_version() {
      return this.#connection(2) ?? "";
    }
    get tls_cipher_suite() {
      return this.#connection(3) ?? "";
    }
    // What the server sent about its certificate. Times are in seconds since 1970.
    get ocsp() {
      const nothing = {
        produced_at: 0, this_update: 0, next_update: 0, revoked_at: 0, revocation_reason: "",
        status: this.#connection(4) ?? "",
      };
      return this.#keep("ocsp", JSON.parse(this.#connection(5) ?? "null") ?? nothing);
    }
    set ocsp(value) {
      this.#keep("ocsp", value);
    }
    get cookies() {
      const cookies = {};
      for (const [name, value] of headerPairs(this.#raw)) {
        if (name.toLowerCase() !== "set-cookie") continue;
        const cookie = parseSetCookie(value);
        (cookies[cookie.name] ??= []).push(cookie);
      }
      return this.#keep("cookies", cookies);
    }
    set cookies(value) {
      this.#keep("cookies", value);
    }
    get request() {
      return this.#keep("request", this.#request());
    }
    set request(value) {
      this.#keep("request", value);
    }
    toJSON() {
      const { headers, timings, cookies, request } = this;
      const { remote_ip, remote_port, tls_version, tls_cipher_suite, ocsp } = this;
      const connection = { remote_ip, remote_port, tls_version, tls_cipher_suite, ocsp };
      return { ...this, headers, timings, cookies, request, ...connection };
    }
    json(selector) {
      if (!defined(this.body)) throw new Error("the response has no body to read as JSON");
      const text = isBytes(this.body) ? __loadr_utf8_decode(this.body) : this.body;
      const value = JSON.parse(text);
      return selector === undefined ? value : select(value, splitPath(String(selector)));
    }
    html(selector) {
      const page = html().parseHTML(this.body ?? "", this.url);
      return selector === undefined ? page : page.find(selector);
    }
    #resolve(href) {
      return new URL(href || this.url, this.url).href;
    }
    submitForm({
      formSelector = "form", fields = {}, submitSelector = '[type="submit"]', params,
    } = {}) {
      const form = this.html(formSelector).first();
      if (!form.size()) throw new Error(`submitForm(): no form matches "${formSelector}"`);
      const values = form.serializeObject();
      const submit = form.find(submitSelector).first();
      if (submit.attr("name")) values[submit.attr("name")] = submit.val() ?? "";
      Object.assign(values, fields);
      const method = (form.attr("method") ?? "GET").toUpperCase();
      const url = this.#resolve(form.attr("action"));
      if (method !== "GET") return http.request(method, url, asForm(values), withForm(params));
      const target = new URL(url);
      target.search = asForm(values);
      return http.get(target.href, params);
    }
    clickLink({ selector = "a[href]", params } = {}) {
      const link = this.html(selector).first();
      if (!link.size()) throw new Error(`clickLink(): no link matches "${selector}"`);
      return http.get(this.#resolve(link.attr("href")), params);
    }
  }
  const asForm = (values) => encodeBody(values, true).body;
  const withForm = (params) => ({
    ...params,
    headers: { "Content-Type": "application/x-www-form-urlencoded", ...params?.headers },
  });

  const prepare = (method, target, input, params) => {
    const p = params ?? {};
    // From http.url`...`: metrics are grouped by the template, not each URL.
    let url = String(target?.url ?? target);
    const { name: tagged, ...tags } = p.tags ?? {};
    let name = tagged ?? p.name ?? target?.name;
    const headers = {};
    for (const [key, value] of Object.entries(p.headers ?? {})) {
      if (defined(value)) headers[key] = String(value);
    }
    const has = (name) => Object.keys(headers).some((key) => key.toLowerCase() === name);

    let credentials;
    if (url.includes("@") && /^https?:\/\/[^/?#]*@/i.test(url)) {
      const parts = new URL(url);
      credentials = [parts.username, parts.password].map(decodeURIComponent);
      parts.username = parts.password = "";
      url = parts.href;
      name ??= url;
    }
    const auth = p.auth ?? "basic";
    if (credentials && auth === "basic" && !has("authorization")) {
      headers.Authorization = `Basic ${__loadr_b64encode(credentials.join(":"))}`;
    } else if (!["basic", "digest", "ntlm"].includes(auth)) {
      throw new Error(`auth: "${auth}" is not supported (use basic, digest or ntlm)`);
    }
    // The first request only asks how to log in; `retry` answers.
    let login = credentials && auth !== "basic" ? auth : undefined;
    if (login === "ntlm") headers.Authorization = `NTLM ${ntlm.hello}`;

    let { body, type } = encodeBody(input, alias);
    if (type && !has("content-type")) headers["Content-Type"] = type;
    if (p.compression && defined(body)) {
      const formats = String(p.compression).split(",").map((format) => format.trim());
      for (const format of formats) body = __loadr_compress(format, body);
      if (!has("content-encoding")) headers["Content-Encoding"] = formats.join(", ");
    }

    const jar = p.jar && CookieJar.id(p.jar);
    let without;
    if (p.cookies) {
      const cookies = Object.entries(p.cookies).map(([name, cookie]) =>
        defined(cookie?.value) ? { name, ...cookie } : { name, value: cookie }
      );
      headers.Cookie = [headers.Cookie, ...cookies.map((c) => `${c.name}=${c.value}`)]
        .filter(defined)
        .join("; ");
      without = cookies.filter((c) => c.replace).map((c) => c.name);
    }
    const callback = p.responseCallback === undefined ? expected : p.responseCallback;
    method = String(method).toUpperCase();
    // Native code looks up each of these, so leave out what is not set.
    let options;
    const option = (key, value) => {
      if (defined(value)) (options ??= {})[key] = value;
    };
    const discard = p.responseType === undefined ? undefined : p.responseType === "none";
    if (params || callback !== undefined) {
      option("jar", jar);
      option("without_cookies", without);
      option("timeout", p.timeout);
      option("max_redirects", p.redirects);
      option("expected", callback === null ? [] : callback?.ranges);
      option("binary", p.responseType === "binary" ? true : undefined);
      option("discard", discard);
    }
    const some = (object) => (Object.keys(object).length ? object : undefined);
    const sent = () => ({
      method, url, body: isBytes(body) ? "" : (body ?? ""), cookies: p.cookies ?? {},
      headers: Object.fromEntries(Object.entries(headers).map(([k, v]) => [k, [v]])),
    });
    const fail = p.throw ?? (throws ??= __loadr_test_options().throw === true);
    return {
      alone: auth === "ntlm",
      call() {
        const request = [method, url, body, some(headers), some(tags), name, options];
        if (login) {
          // shortcut: a 401 that does not ask for this login counts as expected too.
          const usual = options?.expected ?? [[200, 399]];
          const wanted = usual.length ? [...usual, [401, 401]] : usual;
          request[6] = { ...options, expected: wanted };
          if (login === "ntlm") request[2] = null;
        }
        return request;
      },
      finish(raw) {
        if (raw[ERROR] && fail) throw new Error(`${method} ${url}: ${raw[ERROR]}`);
        if (raw[ERROR] && alias) console.warn(`${method} ${url} failed: ${raw[ERROR]}`);
        return new Response(raw, sent, discard === true);
      },
      // The request again, with the login that `raw` asks for.
      retry(raw) {
        if (!login) return;
        const kind = login;
        login = undefined;
        // An NTLM server that wants no login has not seen the body yet.
        if (raw[STATUS] !== 401) {
          delete headers.Authorization;
          return kind === "ntlm" && defined(body) ? this.call() : undefined;
        }
        const challenge = headerPairs(raw).find(
          ([name, value]) =>
            name.toLowerCase() === "www-authenticate" && value.toLowerCase().startsWith(`${kind} `)
        );
        if (!challenge) return;
        headers.Authorization =
          kind === "ntlm"
            ? `NTLM ${ntlm.answer(challenge[1].slice(5).trim(), credentials)}`
            : digestAuth(challenge[1], credentials, method, url);
        return this.call();
      },
    };
  };

  const send = (requests) => {
    // An NTLM login belongs to one connection, which nothing else may use meanwhile.
    if (requests.length > 1 && requests.some((request) => request.alone)) {
      return requests.flatMap((request) => send([request]));
    }
    const raws = __loadr_http_batch(requests.map((request) => request.call()));
    return requests.map((request, i) => {
      const again = request.retry(raws[i]);
      return request.finish(again ? __loadr_http_batch([again])[0] : raws[i]);
    });
  };

  // Requests made in the same turn go out together.
  let queue = [];
  const flush = () => {
    const batch = queue;
    queue = [];
    try {
      send(batch.map((item) => item.request)).forEach((response, i) => batch[i].resolve(response));
    } catch (error) {
      for (const item of batch) item.reject(error);
    }
  };

  const http = {
    request: (method, url, body, params) => send([prepare(method, url, body, params)])[0],
    get: (url, params) => http.request("GET", url, null, params),
    head: (url, params) => http.request("HEAD", url, null, params),
    post: (url, body, params) => http.request("POST", url, body, params),
    put: (url, body, params) => http.request("PUT", url, body, params),
    patch: (url, body, params) => http.request("PATCH", url, body, params),
    del: (url, body, params) => http.request("DELETE", url, body, params),
    query: (url, body, params) => http.request("QUERY", url, body, params),
    // `loadr/http` takes (url, params), the other tools' (url, body, params).
    options: (url, ...rest) =>
      http.request("OPTIONS", url, alias ? rest[0] : null, rest[alias ? 1 : 0]),
    asyncRequest: (method, url, body, params) =>
      new Promise((resolve, reject) => {
        const request = prepare(method, url, body, params);
        if (queue.push({ request, resolve, reject }) === 1) queueMicrotask(flush);
      }),
    batch(requests) {
      const keys = Object.keys(requests);
      const responses = send(
        keys.map((key) => {
          const request = requests[key];
          if (typeof request === "string" || (request?.url && request.name && !request.method)) {
            return prepare("GET", request);
          }
          return Array.isArray(request)
            ? prepare(...request)
            : prepare(request.method ?? "GET", request.url, request.body, request.params);
        })
      );
      if (Array.isArray(requests)) return responses;
      return Object.fromEntries(keys.map((key, i) => [key, responses[i]]));
    },
    cookieJar: () => new CookieJar(0),
    CookieJar,
    file: (data, filename, contentType) => new FileData(data, filename, contentType),
    FileData,
    TLS_1_0: "tls1.0",
    TLS_1_1: "tls1.1",
    TLS_1_2: "tls1.2",
    TLS_1_3: "tls1.3",
    ...Object.fromEntries(
      ["status_good", "status_revoked", "status_unknown", "status_server_failed",
        "reason_unspecified", "reason_key_compromise", "reason_ca_compromise",
        "reason_affiliation_changed", "reason_superseded", "reason_cessation_of_operation",
        "reason_certificate_hold", "reason_remove_from_crl", "reason_privilege_withdrawn",
        "reason_aa_compromise",
      ].map((name) => [`OCSP_${name.toUpperCase()}`, name.replace(/^(status|reason)_/, "")]),
    ),
    url: (strings, ...values) => ({
      url: String.raw({ raw: strings }, ...values),
      name: strings.join("${}"),
    }),
    expectedStatuses(...statuses) {
      const ranges = statuses.map((s) => (typeof s === "number" ? [s, s] : [s?.min, s?.max]));
      if (!ranges.length || !ranges.flat().every(Number.isInteger)) {
        throw new TypeError("expectedStatuses() takes statuses and { min, max } ranges");
      }
      return { ranges };
    },
    setResponseCallback(callback) {
      if (callback !== null && !callback?.ranges) {
        throw new TypeError("setResponseCallback() takes expectedStatuses(...) or null");
      }
      expected = callback;
    },
    Response,
  };
  return http;
};

// NTLM version 2, from Microsoft's specification [MS-NLMP].
const ntlm = {
  md4: (data) => new Uint8Array(fromHex(__loadr_digest("md4", data, "hex"))),
  utf16: (text) => new Uint8Array(Uint16Array.from(text, (unit) => unit.charCodeAt(0)).buffer),
  hmac: (key, ...parts) => new Uint8Array(fromHex(__loadr_hmac("md5", key, ntlm.join(...parts), "hex"))),
  join: (...parts) => Uint8Array.from(parts.flatMap((part) => [...part])),
  message(type, size) {
    const bytes = new Uint8Array(size);
    bytes.set(__loadr_utf8_encode("NTLMSSP"));
    bytes[8] = type;
    return bytes;
  },
  // Unicode, NTLM, signing and session security version 2, 128 and 56 bits.
  FLAGS: 0xa0088205,
  get hello() {
    const bytes = ntlm.message(1, 32);
    new DataView(bytes.buffer).setUint32(12, ntlm.FLAGS, true);
    return __loadr_b64encode(bytes);
  },
  answer(challenge, [login, password]) {
    const given = __loadr_b64decode(challenge, "std", true);
    const view = new DataView(given.buffer, given.byteOffset, given.byteLength);
    if (given.length < 32 || given[8] !== 2) throw new Error("the server's NTLM answer is damaged");
    // `DOMAIN\\user`, `user@domain` or just `user`.
    const [, domain = "", user] = /^(?:([^\\]*)\\)?(.*)$/s.exec(login);
    const nonce = given.slice(24, 32);
    let target = new Uint8Array();
    if (given.length >= 48) {
      const at = view.getUint32(44, true);
      target = given.slice(at, at + view.getUint16(40, true));
    }
    // The server's own time, if it says: then the older response must be empty.
    let time;
    const pairs = new DataView(target.buffer);
    for (let at = 0; at + 4 <= target.length; at += 4 + pairs.getUint16(at + 2, true)) {
      const id = pairs.getUint16(at, true);
      if (id === 0) break;
      if (id === 7) time = target.slice(at + 4, at + 12);
    }
    const old = time === undefined;
    if (old) {
      // Tenths of microseconds since 1601.
      time = new Uint8Array(8);
      new DataView(time.buffer).setBigUint64(0, (BigInt(Date.now()) + 11644473600000n) * 10000n, true);
    }
    const mine = __loadr_random_bytes(8);
    const identity = ntlm.utf16(user.toUpperCase() + domain);
    const key = ntlm.hmac(ntlm.md4(ntlm.utf16(password)), identity);
    const zero = new Uint8Array(4);
    const blob = ntlm.join([1, 1], zero, [0, 0], time, mine, zero, target, zero);
    const parts = [
      old ? ntlm.join(ntlm.hmac(key, nonce, mine), mine) : new Uint8Array(24),
      ntlm.join(ntlm.hmac(key, nonce, blob), blob),
      ntlm.utf16(domain),
      ntlm.utf16(user),
      new Uint8Array(),
      new Uint8Array(),
    ];
    const header = ntlm.message(3, 64);
    const fields = new DataView(header.buffer);
    let at = header.length;
    parts.forEach((part, i) => {
      fields.setUint16(12 + i * 8, part.length, true);
      fields.setUint16(14 + i * 8, part.length, true);
      fields.setUint32(16 + i * 8, at, true);
      at += part.length;
    });
    fields.setUint32(60, ntlm.FLAGS, true);
    return __loadr_b64encode(ntlm.join(header, ...parts));
  },
};

const digestAuth = (challenge, [user, password], method, url) => {
  const given = {};
  for (const [, key, quoted, plain] of challenge
    .slice(7)
    .matchAll(/(\w+)=(?:"([^"]*)"|([^\s,]+))/g)) {
    given[key.toLowerCase()] = quoted ?? plain;
  }
  const algorithm = given.algorithm ?? "MD5";
  const kind = { "MD5": "md5", "MD5-SESS": "md5", "SHA-256": "sha256" }[algorithm.toUpperCase()];
  if (!kind) throw new Error(`digest authentication with ${algorithm} is not supported`);
  const hash = (...parts) => __loadr_digest(kind, parts.join(":"), "hex");
  const { pathname, search } = new URL(url);
  const uri = pathname + search;
  const cnonce = __loadr_uuidv4().replaceAll("-", "");
  const nc = "00000001";
  let secret = hash(user, given.realm, password);
  if (/-sess$/i.test(algorithm)) secret = hash(secret, given.nonce, cnonce);
  const action = hash(method, uri);
  const qop = given.qop?.split(",").some((q) => q.trim() === "auth") ? "auth" : undefined;
  const response = qop
    ? hash(secret, given.nonce, nc, cnonce, qop, action)
    : hash(secret, given.nonce, action);
  let text =
    `Digest username="${user}", realm="${given.realm}", nonce="${given.nonce}", ` +
    `uri="${uri}", algorithm=${algorithm}, response="${response}"`;
  if (qop) text += `, qop=${qop}, nc=${nc}, cnonce="${cnonce}"`;
  if (given.opaque) text += `, opaque="${given.opaque}"`;
  return text;
};

// ----- html -----------------------------------------------------------------------
const splitWords = (text) => String(text).split(/\s+/).filter(Boolean);
const html = once(() => {
  const module = { exports: {} };
  __loadr_bundle("html", module.exports, undefined, module);
  const { load } = module.exports;

  // One node, with the names the DOM uses.
  class Element {
    #$;
    #node;
    constructor($, node) {
      this.#$ = $;
      this.#node = node;
    }
    static node(element) {
      return element.#node;
    }
    #wrap(node) {
      return node ? new Element(this.#$, node) : undefined;
    }
    selection() {
      return new Selection(this.#$, this.#$(this.#node));
    }
    nodeName() {
      return this.#node.name ?? `#${this.#node.type}`;
    }
    nodeType() {
      return { text: 3, comment: 8, root: 9 }[this.#node.type] ?? 1;
    }
    nodeValue() {
      return this.#node.data;
    }
    id() {
      return this.getAttribute("id") ?? "";
    }
    className() {
      return this.getAttribute("class") ?? "";
    }
    getAttribute(name) {
      return this.#node.attribs?.[name];
    }
    hasAttribute(name) {
      return this.getAttribute(name) !== undefined;
    }
    attributes() {
      const list = Object.entries(this.#node.attribs ?? {});
      return Object.fromEntries(list.map(([name, value]) => [name, { name, value }]));
    }
    textContent() {
      return this.#$(this.#node).text();
    }
    innerHTML() {
      return this.#$(this.#node).html() ?? "";
    }
    value() {
      return this.#$(this.#node).val();
    }
    children() {
      return this.selection().children().toArray();
    }
    parentElement() {
      return this.#wrap(this.#node.parent?.attribs && this.#node.parent);
    }
    nextElementSibling() {
      return this.selection().next().get(0);
    }
    previousElementSibling() {
      return this.selection().prev().get(0);
    }
    querySelector(selector) {
      return this.selection().find(selector).get(0);
    }
    querySelectorAll(selector) {
      return this.selection().find(selector).toArray();
    }
    getElementsByTagName(name) {
      return this.querySelectorAll(String(name));
    }
    getElementsByClassName(names) {
      const wanted = splitWords(names);
      return this.querySelectorAll("*").filter((element) =>
        wanted.every((name) => element.classList().includes(name))
      );
    }
    matches(selector) {
      return this.selection().is(selector);
    }
    contains(other) {
      let node = other && Element.node(other);
      while (node && node !== this.#node) node = node.parent;
      return !!node;
    }
    isSameNode(other) {
      return !!other && Element.node(other) === this.#node;
    }
    isEqualNode(other) {
      const text = (element) => element.#$.html(element.#node);
      return !!other && this.nodeType() === other.nodeType() && text(this) === text(other);
    }
    classList() {
      return splitWords(this.className());
    }
    relList() {
      return splitWords(this.rel());
    }
    hasAttributes() {
      return Object.keys(this.#node.attribs ?? {}).length > 0;
    }
    getAttributeNode(name) {
      return this.attributes()[name];
    }
    childNodes() {
      return (this.#node.children ?? []).map((node) => this.#wrap(node));
    }
    hasChildNodes() {
      return this.childNodes().length > 0;
    }
    firstChild() {
      return this.childNodes()[0];
    }
    lastChild() {
      return this.childNodes().at(-1);
    }
    childElementCount() {
      return this.children().length;
    }
    firstElementChild() {
      return this.children()[0];
    }
    lastElementChild() {
      return this.children().at(-1);
    }
    nextSibling() {
      return this.#wrap(this.#node.next);
    }
    previousSibling() {
      return this.#wrap(this.#node.prev);
    }
    parentNode() {
      return this.#wrap(this.#node.parent);
    }
    ownerDocument() {
      return new Element(this.#$, this.#$.root().get(0));
    }
    namespaceURI() {
      return this.#node.namespace ?? "http://www.w3.org/1999/xhtml";
    }
    isDefaultNamespace(uri = this.namespaceURI()) {
      return uri === this.namespaceURI();
    }
    text() {
      return this.textContent();
    }
    // The address of a link: whole if it can be, else as it is written.
    #address(part) {
      const link = this.getAttribute("href") ?? "";
      const base = Selection.base(this.#$);
      if (URL.canParse(link, base)) return new URL(link, base)[part];
      const [, pathname, search, hash] = /^([^?#]*)(\?[^#]*)?(#.*)?$/s.exec(link);
      return { href: link, pathname, search, hash }[part] ?? "";
    }
    static {
      const parts = [
        "hash", "host", "hostname", "href", "origin", "password", "pathname", "port", "protocol",
        "search", "username",
      ];
      for (const part of parts) {
        Element.prototype[part] = function () {
          return this.#address(part);
        };
      }
      const attributes = [
        "accessKey", "download", "hrefLang", "lang", "referrerPolicy", "rel", "target", "type",
      ];
      for (const name of attributes) {
        Element.prototype[name] = function () {
          return this.getAttribute(name.toLowerCase()) ?? "";
        };
      }
    }
  }

  const unwrap = (value) =>
    value instanceof Selection
      ? Selection.inner(value)
      : value instanceof Element
        ? Element.node(value)
        : value;

  class Selection {
    #$;
    #inner;
    constructor($, inner) {
      this.#$ = $;
      this.#inner = inner;
    }
    static inner(selection) {
      return selection.#inner;
    }
    static #bases = new WeakMap();
    static base($) {
      return Selection.#bases.get($);
    }
    static whole($, url) {
      Selection.#bases.set($, url);
      return new Selection($, $.root());
    }
    // Of the page, if it came from a response.
    get url() {
      return Selection.base(this.#$) ?? "";
    }
    single(selector) {
      return this.find(selector).first();
    }
    index(of) {
      return this.#inner.index(unwrap(of));
    }
    static {
      const chained = [
        "add", "children", "closest", "contents", "end", "eq", "find", "first", "has", "last", "next",
        "nextAll", "nextUntil", "parent", "parents", "parentsUntil", "prev", "prevAll",
        "prevUntil", "siblings", "slice",
      ];
      for (const name of chained) {
        Selection.prototype[name] = function (...args) {
          return new Selection(this.#$, this.#inner[name](...args.map(unwrap)));
        };
      }
      for (const name of ["filter", "not", "is"]) {
        Selection.prototype[name] = function (test) {
          const $ = this.#$;
          const found = this.#inner[name](
            typeof test === "function" ? (i, node) => test(i, new Element($, node)) : unwrap(test)
          );
          return name === "is" ? found : new Selection($, found);
        };
      }
      for (const name of ["html", "serialize", "serializeArray", "text", "val"]) {
        Selection.prototype[name] = function () {
          return this.#inner[name]();
        };
      }
    }
    attr(name, fallback) {
      return this.#inner.attr(name) ?? fallback;
    }
    data(name) {
      return name === undefined ? this.#inner.data() : this.#inner.data(name);
    }
    size() {
      return this.#inner.length;
    }
    get length() {
      return this.#inner.length;
    }
    get(index) {
      const node = this.#inner.get(index);
      return node && new Element(this.#$, node);
    }
    toArray() {
      return this.#inner.toArray().map((node) => new Element(this.#$, node));
    }
    each(fn) {
      this.toArray().every((element, i) => fn(i, element) !== false);
      return this;
    }
    map(fn) {
      return this.toArray().map((element, i) => fn(i, element));
    }
    serializeObject() {
      const values = {};
      for (const { name, value } of this.serializeArray()) {
        values[name] = name in values ? [values[name], value].flat() : value;
      }
      return values;
    }
  }

  return {
    parseHTML(source, url) {
      const $ = load(isBytes(source) ? __loadr_utf8_decode(source) : String(source));
      return Selection.whole($, url);
    },
    Selection,
    Element,
  };
});

// ----- shared data ------------------------------------------------------------------
const readOnly = () => {
  throw new TypeError("a SharedArray cannot be changed");
};
class SharedArray {
  // The first VU runs `load`; every other one reads the copy that loadr keeps.
  constructor(name, load) {
    name = String(name);
    if (!name || typeof load !== "function") {
      throw new TypeError("SharedArray takes a name and a function that returns an array");
    }
    let length = __loadr_shared_length(name);
    if (length === undefined) {
      const items = load();
      if (!Array.isArray(items)) throw new TypeError("SharedArray: the function must return an array");
      length = __loadr_shared_store(name, items.map((item) => JSON.stringify(item) ?? "null"));
    }
    const at = (key) => typeof key === "string" && /^(0|[1-9]\d*)$/.test(key) && key < length;
    const item = (key) => JSON.parse(__loadr_shared_item(name, Number(key)));
    return new Proxy([], {
      get: (target, key, self) =>
        key === "length" ? length : at(key) ? item(key) : Reflect.get(target, key, self),
      has: (target, key) => at(key) || key in target,
      ownKeys: () => [...Array.from({ length }, (_, i) => String(i)), "length"],
      getOwnPropertyDescriptor: (target, key) =>
        at(key)
          ? { value: item(key), configurable: true, enumerable: true, writable: false }
          : Object.getOwnPropertyDescriptor(target, key),
      set: readOnly,
      defineProperty: readOnly,
      deleteProperty: readOnly,
      setPrototypeOf: readOnly,
      preventExtensions: readOnly,
    });
  }
}

// ----- files ------------------------------------------------------------------------
const files = once(() => {
  const SeekMode = { Start: 0, Current: 1, End: 2 };
  class File {
    #size;
    #at = 0;
    constructor(path, size) {
      this.path = path;
      this.#size = size;
    }
    static position(file) {
      if (!(file instanceof File)) throw new TypeError("needs a file from open() of loadr/fs");
      return file.#at;
    }
    // Fills `into` and gives the number of bytes; null at the end of the file.
    async read(into) {
      if (!(into instanceof Uint8Array)) throw new TypeError("read() takes a Uint8Array");
      if (!into.length) return 0;
      if (this.#at >= this.#size) return null;
      const bytes = __loadr_file_read(this.path, this.#at, into.length);
      into.set(bytes);
      this.#at += bytes.length;
      return bytes.length;
    }
    async seek(offset, whence = SeekMode.Start) {
      const from = [0, this.#at, this.#size][whence];
      if (from === undefined) throw new TypeError("seek() takes a SeekMode");
      if (!Number.isInteger(offset)) throw new TypeError("seek() takes a whole number of bytes");
      const at = from + offset;
      if (at < 0 || at > this.#size) throw new RangeError("seek() to outside of the file");
      return (this.#at = at);
    }
    async stat() {
      return { name: this.path.split(/[\\/]/).at(-1), size: this.#size };
    }
  }
  // All VUs share one copy of the contents, which later changes to the file do not reach.
  const open = async (path) => {
    const { error, kind, path: real, size } = __loadr_file_open(String(path));
    if (error) throw Object.assign(new Error(`open(${path}): ${error}`), { name: kind });
    return new File(real, size);
  };
  return { open, File, SeekMode };
});

const csv = once(() => {
  const { File } = files();
  // Records of `file` from where it was read to, `count` at a time.
  class Records {
    #file;
    #at;
    #left;
    #width = 0;
    #delimiter;
    #columns;
    #ready = [];
    #failure;
    constructor(file, options, count) {
      const {
        delimiter = ",", skipFirstLine = false, fromLine = 0, toLine = 0, asObjects = false,
      } = options ?? {};
      const whole = (value) => Number.isInteger(value) && value >= 0;
      const need = (condition, message) => {
        if (!condition) throw new TypeError(`csv: ${message}`);
      };
      need(/^[\x01-\x7f]$/.test(delimiter), "`delimiter` must be a single ASCII character");
      need(whole(fromLine ?? 0), "`fromLine` must be a whole number");
      need(whole(toLine ?? 0), "`toLine` must be a whole number");
      need(!toLine || fromLine <= toLine, "`fromLine` must not be after `toLine`");
      need(!asObjects || (!skipFirstLine && !fromLine), "`asObjects` needs the first line");
      this.#at = File.position(file);
      this.#file = file.path;
      this.#delimiter = delimiter.charCodeAt(0);
      this.#left = toLine ? toLine + 1 : Infinity;
      this.count = count;
      const skip = Math.max(fromLine ?? 0, skipFirstLine ? 1 : 0);
      for (let i = 0; i < skip; i++) this.#record();
      if (asObjects) this.#columns = this.#record() ?? [];
    }
    #record() {
      if (!this.#ready.length && !this.#failure && this.#left > 0) {
        const { records, next, error } = __loadr_csv_read(
          this.#file, this.#at, this.#delimiter, this.#width, this.count
        );
        this.#ready = records.reverse();
        this.#at = next;
        this.#width ||= records[0]?.length ?? 0;
        this.#failure = error;
      }
      if (this.#left > 0 && this.#ready.length) {
        this.#left--;
        return this.#ready.pop();
      }
      if (this.#left > 0 && this.#failure) {
        this.#left = 0;
        throw new Error(`${this.#file}: a record has ${this.#failure}`);
      }
      return undefined;
    }
    next() {
      const record = this.#record();
      if (!record || !this.#columns) return record;
      return Object.fromEntries(this.#columns.map((name, i) => [name, record[i]]));
    }
  }
  class Parser {
    #records;
    constructor(file, options) {
      this.#records = new Records(file, options, 100);
    }
    async next() {
      const value = this.#records.next();
      return { done: value === undefined, value };
    }
    async *[Symbol.asyncIterator]() {
      for (let value; (value = this.#records.next()) !== undefined; ) yield value;
    }
  }
  // The whole file, once for all VUs.
  const parse = async (file, options) => {
    const records = new Records(file, options, 10_000);
    const name = `csv:${JSON.stringify([file.path, File.position(file), options ?? {}])}`;
    return new SharedArray(name, () => {
      const all = [];
      for (let value; (value = records.next()) !== undefined; ) all.push(value);
      return all;
    });
  };
  return { parse, Parser };
});

// ----- execution --------------------------------------------------------------------
const execution = once(() => {
  const tags = new Proxy(
    {},
    {
      get: (_, name) => (typeof name === "string" ? __loadr_execution().tags[name] : undefined),
      has: (_, name) => name in __loadr_execution().tags,
      ownKeys: () => Reflect.ownKeys(__loadr_execution().tags),
      getOwnPropertyDescriptor: (_, name) => {
        const value = __loadr_execution().tags[name];
        return value === undefined ? undefined : { value, enumerable: true, configurable: true };
      },
      set: (_, name, value) => {
        __loadr_set_vu_tag(name, String(value));
        return true;
      },
      deleteProperty: (_, name) => {
        __loadr_set_vu_tag(name);
        return true;
      },
    }
  );
  const vu = {
    get idInTest() {
      return __loadr_execution().vu_in_test;
    },
    get idInInstance() {
      return g.__VU;
    },
    get iterationInInstance() {
      return __loadr_execution().iteration;
    },
    get iterationInScenario() {
      return __loadr_execution().iteration;
    },
    tags,
    // `metadata` can be set, but loadr has no output that takes it.
    metrics: { tags, metadata: {} },
  };
  const scenario = {
    get name() {
      return __loadr_execution().scenario;
    },
    get executor() {
      return __loadr_execution().executor.replaceAll("_", "-");
    },
    get startTime() {
      const { elapsed_ms, scenario_start_ms } = __loadr_execution();
      return Math.round(Date.now() - elapsed_ms + scenario_start_ms);
    },
    get progress() {
      return __loadr_execution().progress;
    },
    get iterationInTest() {
      return __loadr_execution().scenario_iteration_in_test;
    },
    get iterationInInstance() {
      return __loadr_execution().scenario_iteration;
    },
  };
  const instance = {
    get currentTestRunDuration() {
      return __loadr_execution().elapsed_ms;
    },
    get iterationsCompleted() {
      return __loadr_execution().completed;
    },
    get iterationsInterrupted() {
      return __loadr_execution().interrupted;
    },
    get vusActive() {
      return __loadr_execution().vus_active;
    },
    get vusInitialized() {
      return __loadr_execution().vus_initialized;
    },
  };
  const test = {
    abort(reason = "test aborted by the script") {
      __loadr_abort(String(reason));
      throw new Error(String(reason));
    },
    // The test goes on, but it will not have passed.
    fail(reason = "") {
      __loadr_fail_test(String(reason));
    },
    // What the script exports as `options`, with what the command line changed.
    get options() {
      return { ...globalThis.__loadr_script?.options, ...__loadr_test_options() };
    },
  };
  return { vu, scenario, instance, test };
});

// ----- crypto & encoding ------------------------------------------------------------
const encodings = (alias) => ({
  b64encode: (data, variant) => __loadr_b64encode(data, variant),
  b64decode: (data, variant, format) => {
    if (variant === "s") [variant, format] = [undefined, "s"];
    const text = !alias || format === "s";
    const bytes = __loadr_b64decode(String(data), variant, !text);
    return text ? bytes : bytes.buffer;
  },
});

const cryptoModule = (alias) => {
  const encode = (hex, encoding = "hex") => {
    switch (encoding) {
      case "hex": return hex;
      case "binary": return fromHex(hex);
      case "base64": return __loadr_b64encode(fromHex(hex), "std");
      case "base64url": return __loadr_b64encode(fromHex(hex), "url");
      case "base64rawurl": return __loadr_b64encode(fromHex(hex), "rawurl");
      default: throw new TypeError(`unsupported output encoding "${encoding}"`);
    }
  };
  const digest = (algorithm) => (data, encoding) =>
    encode(__loadr_digest(algorithm, data, "hex"), encoding);
  const hmac = (algorithm, secret, data, encoding) =>
    encode(__loadr_hmac(String(algorithm), secret, data, "hex"), encoding);
  const hasher = (finish) => {
    let data = new Uint8Array();
    return {
      update(more) {
        const bytes = toBytes(more);
        const joined = new Uint8Array(data.length + bytes.length);
        joined.set(data);
        joined.set(bytes, data.length);
        data = joined;
        return this;
      },
      digest: (encoding) => finish(data, encoding),
    };
  };
  const names = [
    "md4", "md5", "ripemd160", "sha1", "sha256", "sha384", "sha512", "sha512_224", "sha512_256",
  ];
  return {
    ...Object.fromEntries(names.map((name) => [name, digest(name)])),
    hmac,
    hexEncode: (data) =>
      Array.from(toBytes(data), (byte) => byte.toString(16).padStart(2, "0")).join(""),
    createHash: (algorithm) => hasher(digest(String(algorithm))),
    createHMAC: (algorithm, secret) =>
      hasher((data, encoding) => hmac(algorithm, secret, data, encoding)),
    randomBytes: (n) => {
      const bytes = __loadr_random_bytes(n);
      return alias ? bytes.buffer : Array.from(bytes);
    },
    uuidv4: () => __loadr_uuidv4(),
  };
};

// ----- connections ------------------------------------------------------------------
// loadr has no event loop: what happens on a connection is read by whoever
// waits, and is passed to that connection's `handler(kind, value)`.
const connections = once(() => {
  const handlers = new Map();
  const backlog = [];
  const dispatch = ([id, kind, value, last]) => {
    const handler = handlers.get(id);
    if (last) handlers.delete(id);
    handler?.(kind, value);
  };
  const self = {
    // The iteration lasts until every connection opened with `hold` is gone.
    connect(protocol, options, tags, hold, handler) {
      const id = __loadr_session_open(protocol, options, tags, hold);
      handlers.set(id, handler);
      return id;
    },
    open: () => handlers.size > 0,
    next(ms) {
      const event = backlog.shift() ?? __loadr_session_next(ms);
      if (event) dispatch(event);
      return !!event;
    },
    // Handle one event of connection `id`; those of others wait their turn.
    nextOf(id, ms) {
      const at = backlog.findIndex((event) => event[0] === id);
      const event = at < 0 ? __loadr_session_next(ms) : backlog.splice(at, 1)[0];
      if (event?.[0] === id) dispatch(event);
      else if (event) backlog.push(event);
    },
    // When the script call ends, and its connections with it.
    reset() {
      for (const handler of handlers.values()) handler("lost");
      handlers.clear();
      backlog.length = 0;
    },
  };
  __loadr_set_connections(self);
  return self;
});

const milliseconds = (value, name = "timeout") => {
  if (!defined(value) || typeof value === "number") return value ?? undefined;
  const units = { ms: 1, s: 1000, m: 60_000, h: 3_600_000 };
  let total = 0;
  const rest = String(value).replace(/(\d+(?:\.\d+)?)(ms|s|m|h)/g, (_, amount, unit) => {
    total += amount * units[unit];
    return "";
  });
  if (rest || !value) throw new TypeError(`${name}: "${value}" is not a duration such as "10s"`);
  return total;
};
// An address for the metrics, without logins, tokens and the like.
const publicPart = (url) => url.replace(/[?#].*$/s, "").replace(/\/\/[^/]*@/, "//");
const textPairs = (object) =>
  Object.entries(object ?? {}).flatMap(([name, value]) =>
    (Array.isArray(value) ? value : [value]).filter(defined).map((item) => [name, String(item)])
  );
const listed = (pairs) => {
  const values = {};
  for (const [name, value] of pairs) (values[name] ??= []).push(value);
  return values;
};

// ----- any protocol -------------------------------------------------------------------
class ProtocolResponse {
  #bytes;
  constructor({ body, status_text, duration_ms, timings, ...rest }) {
    this.#bytes = body;
    const parts = Object.entries(timings).map(([part, ms]) => [part.replace("_ms", ""), ms]);
    Object.assign(this, rest, {
      statusText: status_text,
      duration: duration_ms,
      timings: Object.fromEntries(parts),
      body: __loadr_utf8_decode(body),
    });
  }
  bytes() {
    return this.#bytes.slice(0);
  }
  json() {
    return JSON.parse(this.body);
  }
}
const requestOptions = ["method", "headers", "body", "timeout", "tags", "name", "protocol",
  "plugin", "sql", "socket"];
const request = (url, options = {}) => {
  for (const name of Object.keys(options)) {
    if (!requestOptions.includes(name)) throw new TypeError(`request(): there is no option "${name}"`);
  }
  const { method = "GET", headers, body, timeout, tags, protocol, plugin, sql, socket } = options;
  const pairs = textPairs(tags);
  const name = options.name ?? publicPart(String(url));
  const text = !defined(body) || typeof body === "string" || isBytes(body);
  return new ProtocolResponse(
    __loadr_request(
      method, String(url), text ? body : JSON.stringify(body), textPairs(headers), pairs, name,
      { timeout: milliseconds(timeout) }, protocol, plugin ?? sql, socket,
    ),
  );
};

// ----- WebSocket ----------------------------------------------------------------------
// `blobs`: binary messages are Blobs unless the script asks for ArrayBuffers.
const ws = (blobs) => {
  const { connect, nextOf } = connections();
  const openSocket = (url, protocols, params, handler) => {
    const compression = params?.compression;
    if (compression && compression !== "deflate") {
      throw new Error(`WebSocket: \`compression\` can only be "deflate", not "${compression}"`);
    }
    const { name = publicPart(url), ...tags } = params?.tags ?? {};
    const options = {
      url,
      protocols,
      headers: textPairs(params?.headers),
      timeout_ms: milliseconds(params?.timeout),
      compression: !!compression,
    };
    return connect("ws", options, { ...tags, name, method: "GET" }, true, handler);
  };
  const { Blob } = g.__loadr_streams();
  const sendable = (data) => {
    if (typeof data === "string" || isBytes(data)) return data;
    if (data instanceof Blob) return g.__loadr_streams.bytes(data);
    throw new TypeError("WebSocket: send() takes a string, a Blob, an ArrayBuffer or a typed array");
  };
  const sizeOf = (data) =>
    typeof data === "string" ? __loadr_utf8_encode(data).length : data.byteLength;
  const checkClose = (code, reason) => {
    if (code !== 1000 && !(code >= 3000 && code <= 4999)) {
      throw new RangeError("WebSocket: the close code must be 1000 or from 3000 to 4999");
    }
    if (sizeOf(String(reason)) > 123) throw new SyntaxError("WebSocket: the reason is too long");
  };
  const [CONNECTING, OPEN, CLOSING, CLOSED] = [0, 1, 2, 3];
  const states = { CONNECTING, OPEN, CLOSING, CLOSED };

  class WebSocket extends EventTarget {
    #id;
    #handlers = {};
    #binaryType;
    constructor(url, protocols, params) {
      super();
      const parsed = new URL(String(url));
      parsed.protocol = parsed.protocol.replace(/^http/, "ws");
      this.url = parsed.href;
      this.readyState = CONNECTING;
      this.protocol = "";
      this.extensions = "";
      this.bufferedAmount = 0;
      this.#binaryType = blobs ? "blob" : "arraybuffer";
      const wanted = defined(protocols) ? [protocols].flat().map(String) : [];
      this.#id = openSocket(this.url, wanted, params, (kind, value) => this.#on(kind, value));
    }
    get binaryType() {
      return this.#binaryType;
    }
    set binaryType(type) {
      if (type !== "blob" && type !== "arraybuffer") {
        throw new TypeError('WebSocket: `binaryType` must be "blob" or "arraybuffer"');
      }
      this.#binaryType = type;
    }
    #emit(type, fields) {
      this.dispatchEvent(Object.assign(new Event(type), { timestamp: Date.now() }, fields));
    }
    #on(kind, value) {
      switch (kind) {
        case "open": {
          const header = (wanted) => value.headers.find(([name]) => name === wanted)?.[1] ?? "";
          this.protocol = header("sec-websocket-protocol");
          this.extensions = header("sec-websocket-extensions");
          // Closed by the script while it was connecting.
          if (this.readyState !== CONNECTING) return;
          this.readyState = OPEN;
          return this.#emit("open");
        }
        case "sent":
          this.bufferedAmount -= value;
          return;
        case "text":
          return this.#emit("message", { data: value, origin: new URL(this.url).origin });
        case "binary":
          return this.#emit("message", {
            data: this.#binaryType === "blob" ? new Blob([value]) : value.buffer,
            origin: new URL(this.url).origin,
          });
        case "ping":
        case "pong":
          return this.#emit(kind, { data: value.buffer });
        case "error":
          return this.#emit("error", { message: value, error: value });
        case "close": {
          this.readyState = CLOSED;
          const { code, reason } = value;
          return this.#emit("close", { code, reason, wasClean: code !== 1006 });
        }
      }
    }
    send(data) {
      if (this.readyState === CONNECTING) {
        throw new Error("WebSocket: send() before the connection is open");
      }
      data = sendable(data);
      this.bufferedAmount += sizeOf(data);
      if (this.readyState === OPEN) __loadr_session_send(this.#id, "send", data);
    }
    ping(data = "") {
      if (this.readyState === OPEN) __loadr_session_send(this.#id, "ping", sendable(data));
    }
    close(code = 1000, reason = "") {
      checkClose(code, reason);
      if (this.readyState >= CLOSING) return;
      this.readyState = CLOSING;
      __loadr_session_send(this.#id, "close", { code, reason: String(reason) });
    }
    static {
      Object.assign(WebSocket, states);
      Object.assign(WebSocket.prototype, states);
      for (const type of ["open", "message", "error", "close", "ping", "pong"]) {
        Object.defineProperty(WebSocket.prototype, `on${type}`, {
          configurable: true,
          enumerable: true,
          get() {
            return this.#handlers[type] ?? null;
          },
          set(handler) {
            this.removeEventListener(type, this.#handlers[type]);
            this.#handlers[type] = typeof handler === "function" ? handler : undefined;
            this.addEventListener(type, this.#handlers[type]);
          },
        });
      }
    }
  }

  // Runs a whole connection inside one call, which returns when it is closed.
  const run = (url, params, callback) => {
    if (typeof params === "function") [params, callback] = [undefined, params];
    if (typeof callback !== "function") {
      throw new TypeError("connect() takes a URL, parameters and a function");
    }
    const listeners = {};
    const emit = (name, ...args) => {
      for (const listener of listeners[name] ?? []) listener(...args);
    };
    const timers = new Set();
    const schedule = (fn, ms, repeat) => {
      if (!(ms > 0)) throw new RangeError("socket timers take a delay above 0 ms");
      timers.add({ fn, ms, repeat, due: Date.now() + ms });
    };
    let id;
    let open = true;
    let goodbye;
    const send = (kind, data) => __loadr_session_send(id, kind, data);
    const socket = {
      on: (name, listener) => void (listeners[name] ??= []).push(listener),
      send: (text) => send("send", String(text)),
      sendBinary: (data) => {
        if (!isBytes(data)) throw new TypeError("sendBinary() takes an ArrayBuffer");
        send("send", data);
      },
      ping: () => send("ping", ""),
      setTimeout: (fn, ms) => schedule(fn, ms, false),
      setInterval: (fn, ms) => schedule(fn, ms, true),
      close: (code = 1000) => {
        goodbye ??= code;
        send("close", { code, reason: "" });
      },
    };
    const response = { url: String(url), status: 0, headers: {}, body: "", error: "" };
    id = openSocket(String(url), [], params, (kind, value) => {
      switch (kind) {
        case "open":
          response.status = value.status;
          for (const [name, text] of value.headers) response.headers[headerCase(name)] = text;
          callback(socket);
          return emit("open");
        case "text":
          return emit("message", value);
        case "binary":
          return emit("binaryMessage", value.buffer);
        case "ping":
        case "pong":
          return emit(kind, __loadr_utf8_decode(value));
        case "error":
          response.error = value;
          return emit("error", { message: value, error: () => value });
        case "close":
          open = false;
          response.status = value.status;
          // 1006: the server hung up without a goodbye of its own.
          return emit("close", value.code === 1006 ? goodbye ?? 1006 : value.code);
      }
    });
    while (open) {
      const due = Math.min(...[...timers].map((timer) => timer.due));
      nextOf(id, Math.min(Math.max(due - Date.now(), 0), 1000));
      for (const timer of timers) {
        if (!open || timer.due > Date.now()) continue;
        if (timer.repeat) timer.due = Date.now() + timer.ms;
        else timers.delete(timer);
        timer.fn();
      }
    }
    return response;
  };
  return { WebSocket, connect: run, Blob };
};
const sockets = { true: once(() => ws(true)), false: once(() => ws(false)) };

// ----- gRPC -----------------------------------------------------------------------------
const grpc = (alias) => {
  const { connect, nextOf } = connections();
  const statuses = [
    "OK", "Canceled", "Unknown", "InvalidArgument", "DeadlineExceeded", "NotFound",
    "AlreadyExists", "PermissionDenied", "ResourceExhausted", "FailedPrecondition", "Aborted",
    "OutOfRange", "Unimplemented", "Internal", "Unavailable", "DataLoss", "Unauthenticated",
  ];
  const healths = ["UNKNOWN", "SERVING", "NOT_SERVING", "SERVICE_UNKNOWN"];
  // Values of `-bin` keys are bytes, which travel in base64.
  const metadataPairs = (metadata) =>
    Object.entries(metadata ?? {}).flatMap(([name, value]) => {
      const binary = name.toLowerCase().endsWith("-bin");
      const values = Array.isArray(value) ? value : [value];
      return values.map((v) => [name, binary ? __loadr_b64encode(toBytes(v), "rawstd") : String(v)]);
    });
  let lastClient = 0;

  // Start a call; `on` has a function for each kind of event.
  const start = (client, method, params, timeout_ms, on) => {
    method = String(method).replace(/^\/?/, "/");
    const { name = method, ...tags } = params?.tags ?? {};
    const options = {
      op: "call",
      client: Client.id(client),
      method,
      metadata: metadataPairs(params?.metadata),
      timeout_ms,
    };
    const [, service, call] = /^\/(.*)\/(.*)$/.exec(method) ?? [];
    const labels = { ...tags, name, method: call ?? method, service: service ?? "" };
    return connect("grpc", options, labels, true, (kind, value) => on[kind]?.(value));
  };

  class Client {
    #id = ++lastClient;
    #protos = { files: [], includes: [], sets: [] };
    static id(client) {
      if (!(client instanceof Client)) throw new TypeError("a gRPC stream needs a Client");
      return client.#id;
    }
    // Gives the methods in the files. They are read again when the client connects.
    #load(added) {
      const methods = __loadr_protos(JSON.stringify(added));
      for (const kind of Object.keys(added)) this.#protos[kind].push(...added[kind]);
      return methods;
    }
    load(includes, ...files) {
      const dirs = (includes ?? []).map(String);
      return this.#load({ includes: dirs, files: files.map(String), sets: [] });
    }
    loadProtoset(path) {
      return this.#load({ includes: [], files: [], sets: [String(path)] });
    }
    #run(options) {
      let done = false;
      let failure;
      const id = connect("grpc", { client: this.#id, ...options }, {}, true, (kind, value) => {
        done = true;
        if (kind === "error") failure = value;
      });
      while (!done) nextOf(id, 1000);
      if (failure) throw new Error(failure);
    }
    connect(address, params = {}) {
      const [, scheme, host] = /^(?:(\w+):\/\/)?(.*?)\/?$/.exec(String(address));
      if (scheme && !/^(grpcs?|https?)$/.test(scheme)) {
        throw new Error(`connect(): "${scheme}://" is not a gRPC address`);
      }
      const { cacerts, cert, key, password, insecureSkipVerify } = params.tls ?? {};
      this.#run({
        op: "connect",
        address: host,
        plaintext: params.plaintext ?? /^(grpc|http)$/.test(scheme ?? ""),
        timeout_ms: milliseconds(params.timeout),
        reflect: !!params.reflect,
        metadata: metadataPairs(params.reflectMetadata),
        tls: { ca: [cacerts ?? []].flat(), cert, key, password, insecure: !!insecureSkipVerify },
        authority: params.authority,
        max_receive: params.maxReceiveSize,
        max_send: params.maxSendSize,
        ...this.#protos,
      });
      return true;
    }
    #call(method, message, params, settle, fail) {
      const result = { status: 0, message: null, headers: {}, trailers: {}, error: null };
      const id = start(this, method, params, milliseconds(params?.timeout), {
        headers: (pairs) => void (result.headers = listed(pairs)),
        message: (value) => void (result.message = value),
        invalid: (text) => fail(new Error(`${method}: ${text}`)),
        end({ status, message, trailers, details }) {
          result.status = status;
          result.trailers = listed(trailers);
          if (status) {
            result.message = null;
            result.error = { code: status, message, details };
          }
          settle(result);
        },
      });
      __loadr_session_send(id, "message", message ?? {});
      __loadr_session_send(id, "end");
      return id;
    }
    invoke(method, message, params) {
      let result;
      let failure;
      const id = this.#call(
        method, message, params, (value) => (result = value), (error) => (failure = error)
      );
      while (!result && !failure) nextOf(id, 1000);
      if (failure) throw failure;
      return result;
    }
    // Whether the server, or one of its services, says that it is well.
    healthCheck(service = "", params) {
      const answer = this.invoke("grpc.health.v1.Health/Check", { service: String(service) }, params);
      if (answer.error) throw new Error(`health check: ${answer.error.message}`);
      return { status: healths.indexOf(answer.message.status) };
    }
    asyncInvoke(method, message, params) {
      return new Promise((resolve, reject) => this.#call(method, message, params, resolve, reject));
    }
    close() {
      this.#run({ op: "close" });
    }
  }

  class Stream {
    #id;
    #listeners = {};
    #open = true;
    constructor(client, method, params) {
      const finish = (error) => {
        this.#open = false;
        if (error) this.#emit("error", error);
        this.#emit("end");
      };
      let headers = {};
      this.#id = start(client, method, params, milliseconds(params?.timeout) ?? 0, {
        headers: (pairs) => void (headers = listed(pairs)),
        message: (value) => this.#emit("data", value, headers),
        invalid: (message) => finish({ code: 3, message, details: [] }),
        end: ({ status, message, details }) =>
          finish(status ? { code: status, message, details } : undefined),
      });
    }
    #emit(name, ...args) {
      for (const listener of this.#listeners[name] ?? []) listener(...args);
    }
    on(name, listener) {
      if (!["data", "error", "end"].includes(name)) {
        throw new Error(`gRPC streams have no "${name}" event`);
      }
      (this.#listeners[name] ??= []).push(listener);
      return this;
    }
    write(message) {
      if (!this.#open) throw new Error("the gRPC stream has ended");
      __loadr_session_send(this.#id, "message", message ?? {});
    }
    // Nothing more to send; the server may still answer.
    end() {
      __loadr_session_send(this.#id, "end");
    }
    close() {
      __loadr_session_send(this.#id, "cancel");
    }
  }
  return {
    Client,
    Stream,
    ...Object.fromEntries(statuses.map((name, code) => [`Status${name}`, code])),
    HealthCheckUnknown: 0,
    HealthCheckServing: 1,
    HealthCheckNotServing: 2,
    HealthCheckServiceUnknown: 3,
    ...(alias && { HealthCheckServiceUnkown: 3 }),
  };
};
const clients = { true: once(() => grpc(true)), false: once(() => grpc(false)) };

// ----- modules ----------------------------------------------------------------------
const fail = (message) => {
  throw new Error(message === undefined ? "test failed" : String(message));
};
const randomSeed = (seed) => {
  let state = Number(seed) | 0;
  // mulberry32
  Math.random = () => {
    state = (state + 0x6d2b79f5) | 0;
    let t = Math.imul(state ^ (state >>> 15), 1 | state);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
};
const secretFrom = (name) => {
  const value = __loadr_secret(String(name));
  if (value === undefined) {
    throw new Error(`secret "${name}" is not set: add it to \`secrets\` or the environment`);
  }
  return value;
};
const http = { true: once(() => makeHttp(true)), false: once(() => makeHttp(false)) };
const core = { check: g.check, sleep: g.sleep, group: g.group, fail, randomSeed };
const { setTimeout, clearTimeout, setInterval, clearInterval } = g;

const redis = (alias) => {
  const known = (given, names, where) => {
    for (const name of Object.keys(given)) {
      if (!names.includes(name)) throw new TypeError(`redis: there is no ${where} "${name}"`);
    }
    return given;
  };
  const address = ({ host = "127.0.0.1", port = 6379 }) =>
    `${host.includes(":") && !host.startsWith("[") ? `[${host}]` : host}:${port}`;
  const text = (pem) => (isBytes(pem) ? new TextDecoder().decode(pem) : pem);
  const tlsFrom = ({ ca, cert, key, password, insecureSkipVerify } = {}) => ({
    ca: [ca ?? []].flat().map(text),
    cert: text(cert),
    key: text(key),
    password,
    insecure: !!insecureSkipVerify,
  });
  const fromUrl = (given) => {
    const [, tls, login, host, database] =
      /^redis(s?):\/\/(?:([^@/]*)@)?([^/?#]*)(?:\/(\d*))?$/.exec(given) ?? [];
    if (!defined(host)) {
      throw new TypeError("redis: the address must be like redis://user:password@host:6379/0");
    }
    const [username, ...password] = (login ?? "").split(":").map(decodeURIComponent);
    return {
      nodes: [/:\d+$/.test(host) ? host : `${host || "127.0.0.1"}:6379`],
      username,
      password: password.join(":"),
      database: Number(database || 0),
      tls: tls ? tlsFrom() : undefined,
    };
  };
  // Accepted for what they mean elsewhere: connections are only opened when needed.
  const pooling = ["minIdleConns", "maxConnAge", "poolTimeout", "idleTimeout", "idleCheckFrequency"];
  const retries = ["maxRetries", "minRetryBackoff", "maxRetryBackoff"];
  const fromSocket = (given = {}) => {
    const names = ["host", "port", "tls", "dialTimeout", "readTimeout", "writeTimeout", "poolSize"];
    const { tls, ...socket } = known(given, [...names, ...pooling], "socket option");
    return {
      nodes: [address(socket)],
      tls: tls && tlsFrom(tls),
      dial_timeout_ms: milliseconds(socket.dialTimeout, "dialTimeout"),
      read_timeout_ms: milliseconds(socket.readTimeout, "readTimeout"),
      write_timeout_ms: milliseconds(socket.writeTimeout, "writeTimeout"),
      pool_size: socket.poolSize,
    };
  };
  const fromObject = (given) => {
    const names = ["socket", "username", "password", "clientName", "database", "masterName"];
    names.push("sentinelUsername", "sentinelPassword", "cluster", ...retries);
    const options = known(given ?? {}, names, "option");
    return {
      ...fromSocket(options.socket),
      username: options.username,
      password: options.password,
      client_name: options.clientName,
      database: options.database,
      master_name: options.masterName,
      sentinel_username: options.sentinelUsername,
      sentinel_password: options.sentinelPassword,
    };
  };
  const from = (given) => (typeof given === "string" ? fromUrl(given) : fromObject(given));
  const fromCluster = ({ cluster, ...rest }) => {
    const names = ["nodes", "maxRedirects", "readOnly", "routeByLatency", "routeRandomly"];
    const { nodes, maxRedirects = 3, ...reads } = known(cluster, names, "cluster option");
    if (!Array.isArray(nodes) || !nodes.length) throw new TypeError("redis: a cluster needs `nodes`");
    const each = nodes.map(from);
    // Logins and the like are those of the first node.
    const shared = Object.entries({ ...from(rest) }).filter(([, value]) => defined(value));
    return {
      ...Object.fromEntries(shared),
      ...Object.fromEntries(Object.entries(each[0]).filter(([, value]) => defined(value))),
      nodes: each.flatMap((node) => node.nodes),
      cluster: true,
      max_redirects: maxRedirects,
      read_only: !!(reads.readOnly || reads.routeByLatency || reads.routeRandomly),
    };
  };
  const timeouts = { dial_timeout_ms: 5000, read_timeout_ms: 3000, write_timeout_ms: 3000 };
  const flag = (reply) => reply === 1;
  const paired = (items) => {
    const object = {};
    for (let i = 0; i < items.length; i += 2) object[items[i]] = items[i + 1];
    return object;
  };

  class Client {
    #options;
    #connected = false;
    constructor(given) {
      const options = given?.cluster ? fromCluster(given) : from(given);
      this.#options = { ...timeouts, pool_size: 10 };
      for (const [name, value] of Object.entries(options)) {
        if (defined(value)) this.#options[name] = value;
      }
    }
    isConnected() {
      return this.#connected;
    }
    sendCommand(command, ...args) {
      return new Promise((resolve, reject) => {
        const wrong = args.findIndex((arg) => !/^(string|number|boolean)$/.test(typeof arg));
        if (wrong >= 0) {
          throw new TypeError(
            `redis: argument ${wrong + 1} of ${command} is not a string, a number or a boolean`
          );
        }
        const words = args.map((arg) => String(typeof arg === "boolean" ? Number(arg) : arg));
        const call = { options: this.#options, args: [String(command), ...words] };
        const labels = { name: String(command).toUpperCase() };
        connections().connect("redis-client", call, labels, true, (kind, value) => {
          if (kind !== "lost") this.#connected = kind !== "broken";
          if (kind !== "reply") reject(new Error(value ?? "redis: the test has ended"));
          // Scripts from other tools expect a missing value to be an error.
          else if (value === null && alias) reject(new Error("redis: nil"));
          else resolve(value);
        });
      });
    }
    set(key, value, seconds = 0) {
      return this.sendCommand("SET", key, value, ...(seconds > 0 ? ["EX", seconds] : []));
    }
  }
  const commands = {
    get: "GET", getSet: "GETSET", getDel: "GETDEL", del: "DEL", exists: "EXISTS", incr: "INCR",
    incrBy: "INCRBY", decr: "DECR", decrBy: "DECRBY", randomKey: "RANDOMKEY", mget: "MGET",
    expire: ["EXPIRE", flag], ttl: "TTL", persist: ["PERSIST", flag], lpush: "LPUSH",
    rpush: "RPUSH", lpop: "LPOP", rpop: "RPOP", lrange: "LRANGE", lindex: "LINDEX", lset: "LSET",
    lrem: "LREM", llen: "LLEN", hset: "HSET", hsetnx: ["HSETNX", flag], hget: "HGET",
    hdel: "HDEL", hgetall: ["HGETALL", paired], hkeys: "HKEYS", hvals: "HVALS", hlen: "HLEN",
    hincrby: "HINCRBY", sadd: "SADD", srem: "SREM", sismember: ["SISMEMBER", flag],
    smembers: "SMEMBERS", srandmember: "SRANDMEMBER", spop: "SPOP",
  };
  for (const [name, entry] of Object.entries(commands)) {
    const [command, read] = [entry].flat();
    const method = function (...args) {
      const reply = this.sendCommand(command, ...args);
      return read ? reply.then(read) : reply;
    };
    Object.defineProperty(Client.prototype, name, { value: method, writable: true, configurable: true });
  }
  return { Client };
};
const redisClients = { true: once(() => redis(true)), false: once(() => redis(false)) };

const modules = {
  __proto__: null,
  "": (alias) => (alias ? core : { http: http.false(), ...core, ...metrics() }),
  "/http": (alias) => http[alias](),
  "/metrics": metrics,
  "/crypto": cryptoModule,
  "/crypto/x509": () => {
    const issuer = ({ postalCode, streetAddress, organizationalUnitName, ...rest }) => rest;
    const parse = (pem) => {
      if (typeof pem !== "string") throw new TypeError("a certificate is a string of PEM text");
      const about = __loadr_certificate(pem);
      const { key } = about.publicKey;
      for (const part of ["n", "x", "y"]) if (part in key) key[part] = BigInt(key[part]);
      return { ...about, issuer: issuer(about.issuer) };
    };
    return {
      parse,
      getAltNames: (pem) => parse(pem).altNames,
      getIssuer: (pem) => parse(pem).issuer,
      getSubject: (pem) => parse(pem).subject,
    };
  },
  "/webcrypto": () => ({ crypto }),
  "/encoding": encodings,
  "/data": () => ({ SharedArray }),
  "/execution": execution,
  "/html": html,
  "/ws": (alias) => sockets[alias](),
  "/grpc": (alias) => clients[alias](),
  "/browser": once(() => {
    const module = {};
    __loadr_bundle("browser", { connect: connections().connect, milliseconds, publicPart }, undefined, module);
    return module.exports;
  }),
  "/request": () => ({ request }),
  "/expect": once(() => {
    const module = {};
    const parts = { check: g.check, failTest: __loadr_fail_test, milliseconds };
    __loadr_bundle("expect", parts, undefined, module);
    return module.exports;
  }),
  "/redis": (alias) => redisClients[alias](),
  "/fs": files,
  "/csv": csv,
  "/streams": () => {
    const { Blob: _, ...streams } = g.__loadr_streams();
    return streams;
  },
  "/timers": () => ({ setTimeout, clearTimeout, setInterval, clearInterval }),
  "/secrets": () => ({
    get: async (name) => secretFrom(name),
    source: async (source) => ({
      get: async (name) => __loadr_secret(`${source}:${name}`) ?? secretFrom(name),
    }),
  }),
};

module.exports = (name) => {
  const [, tool, path] = /^(\w+)(.*)$/.exec(name);
  const others = {
    "/experimental/timers": "/timers",
    "/experimental/fs": "/fs",
    "/experimental/csv": "/csv",
    "/experimental/streams": "/streams",
    "/websockets": "/ws",
    "/experimental/browser": "/browser",
    "/experimental/webcrypto": "/webcrypto",
    "/experimental/websockets": "/ws",
    "/net/grpc": "/grpc",
    "/experimental/grpc": "/grpc",
    "/experimental/redis": "/redis",
    "/x/redis": "/redis",
  };
  const build = modules[(tool !== "loadr" && others[path]) || path];
  if (build) return build(tool !== "loadr");
  throw new Error(`'${name}' is not available to scripts`);
};
