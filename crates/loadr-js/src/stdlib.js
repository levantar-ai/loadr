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
      constructor(name) {
        super(name);
        __loadr_declare_metric(this.name, kind);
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

const errorCode = (response) => {
  const error = response.error;
  if (!error) return response.status >= 400 ? 1000 + response.status : 0;
  if (/time(d)? ?out|deadline/i.test(error)) return 1050;
  if (/dns|resolve|lookup|name or service/i.test(error)) return 1101;
  if (/refused/i.test(error)) return 1212;
  if (/tls|certificate/i.test(error)) return 1300;
  if (/url|uri/i.test(error)) return 1020;
  return 1000;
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
      this.error_code = errorCode(this);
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
      return { ...this, headers, timings, cookies, request };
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
    } else if (auth !== "basic" && auth !== "digest") {
      throw new Error(`auth: "${auth}" is not supported (use basic or digest)`);
    }
    if (p.compression) throw new Error("the `compression` request parameter is not supported");

    const { body, type } = encodeBody(input, alias);
    if (type && !has("content-type")) headers["Content-Type"] = type;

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
    return {
      call: () => [method, url, body, some(headers), some(tags), name, options],
      finish(raw) {
        if (raw[ERROR] && p.throw) throw new Error(`${method} ${url}: ${raw[ERROR]}`);
        if (raw[ERROR] && alias) console.warn(`${method} ${url} failed: ${raw[ERROR]}`);
        return new Response(raw, sent, discard === true);
      },
      // The request again, answering a digest challenge in `raw`.
      retry(raw) {
        if (auth !== "digest" || !credentials || raw[STATUS] !== 401) return;
        const challenge = headerPairs(raw).find(
          ([name, value]) => name.toLowerCase() === "www-authenticate" && /^digest /i.test(value)
        );
        if (!challenge) return;
        headers.Authorization = digestAuth(challenge[1], credentials, method, url);
        return this.call();
      },
    };
  };

  const send = (requests) => {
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
    static {
      const chained = [
        "children", "closest", "contents", "end", "eq", "find", "first", "has", "last", "next",
        "nextAll", "nextUntil", "parent", "parents", "parentsUntil", "prev", "prevAll",
        "prevUntil", "slice",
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
    parseHTML(source) {
      const $ = load(isBytes(source) ? __loadr_utf8_decode(source) : String(source));
      return new Selection($, $.root());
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

// ----- execution --------------------------------------------------------------------
const execution = once(() => {
  const unavailable = (target, group, names) => {
    for (const name of names) {
      Object.defineProperty(target, name, {
        get() {
          throw new Error(`${group}.${name} is not available in loadr`);
        },
      });
    }
    return target;
  };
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
      return g.__VU;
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
  const scenario = unavailable(
    {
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
      // shortcut: counted per agent, needs a shared counter to be unique across
      // the agents of a distributed run.
      get iterationInTest() {
        return __loadr_execution().scenario_iteration;
      },
      get iterationInInstance() {
        return __loadr_execution().scenario_iteration;
      },
    },
    "scenario",
    ["progress"]
  );
  const instance = unavailable(
    {
      get currentTestRunDuration() {
        return __loadr_execution().elapsed_ms;
      },
    },
    "instance",
    ["iterationsCompleted", "iterationsInterrupted", "vusActive", "vusInitialized"]
  );
  const test = unavailable(
    {
      abort(reason = "test aborted by the script") {
        __loadr_abort(String(reason));
        throw new Error(String(reason));
      },
    },
    "test",
    ["options"]
  );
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
  const names = ["md5", "sha1", "sha256", "sha384", "sha512"];
  return {
    ...Object.fromEntries(names.map((name) => [name, digest(name)])),
    hmac,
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

const modules = {
  __proto__: null,
  "": (alias) => (alias ? core : { http: http.false(), ...core, ...metrics() }),
  "/http": (alias) => http[alias](),
  "/metrics": metrics,
  "/crypto": cryptoModule,
  "/encoding": encodings,
  "/data": () => ({ SharedArray }),
  "/execution": execution,
  "/html": html,
  "/timers": () => ({ setTimeout, clearTimeout, setInterval, clearInterval }),
  "/secrets": () => ({
    get: async (name) => secretFrom(name),
    source: async () => ({ get: async (name) => secretFrom(name) }),
  }),
};

module.exports = (name) => {
  const [, tool, path] = /^(\w+)(.*)$/.exec(name);
  const build = modules[path.replace(/^\/experimental\/timers$/, "/timers")];
  if (build) return build(tool !== "loadr");
  throw new Error(
    `'${name}' is not available to scripts. WebSocket, gRPC and browser traffic is ` +
      "written as steps of a YAML test"
  );
};
