// Types for loadr scripts. Save next to your test and add it to tsconfig.json,
// see https://loadr.io/docs/js/overview.html#typescript

type LoadrTags = Record<string, string>;
type LoadrBytes = string | ArrayBuffer | ArrayBufferView | number[];
type LoadrDigestEncoding = "hex" | "base64";

interface LoadrHttpParams {
  headers?: Record<string, string>;
  /** Milliseconds. */
  timeout?: number;
  tags?: LoadrTags;
  /** Name to report the request under. */
  name?: string;
}

interface LoadrTimings {
  dns_ms: number;
  connect_ms: number;
  tls_ms: number;
  sending_ms: number;
  waiting_ms: number;
  receiving_ms: number;
  duration_ms: number;
  blocked_ms: number;
}

interface LoadrResponse {
  status: number;
  status_text: string;
  body: string;
  /** Parses `body`; throws if it is not JSON. */
  json<T = any>(): T;
  /** Names are in lower case. */
  headers: Record<string, string>;
  duration_ms: number;
  timings: LoadrTimings;
  /** Why no response arrived, or null. */
  error: string | null;
  /** Final URL after redirects. */
  url: string;
  protocol: string;
}

interface LoadrHttp {
  request(method: string, url: string, body?: unknown, params?: LoadrHttpParams): LoadrResponse;
  get(url: string, params?: LoadrHttpParams): LoadrResponse;
  head(url: string, params?: LoadrHttpParams): LoadrResponse;
  options(url: string, params?: LoadrHttpParams): LoadrResponse;
  post(url: string, body?: unknown, params?: LoadrHttpParams): LoadrResponse;
  put(url: string, body?: unknown, params?: LoadrHttpParams): LoadrResponse;
  patch(url: string, body?: unknown, params?: LoadrHttpParams): LoadrResponse;
  del(url: string, body?: unknown, params?: LoadrHttpParams): LoadrResponse;
}

declare class LoadrMetric<V> {
  constructor(name: string);
  readonly name: string;
  add(value: V, tags?: LoadrTags): this;
}

interface LoadrCrypto {
  sha256(data: LoadrBytes, encoding?: LoadrDigestEncoding): string;
  sha384(data: LoadrBytes, encoding?: LoadrDigestEncoding): string;
  sha512(data: LoadrBytes, encoding?: LoadrDigestEncoding): string;
  sha1(data: LoadrBytes, encoding?: LoadrDigestEncoding): string;
  md5(data: LoadrBytes, encoding?: LoadrDigestEncoding): string;
  hmac(
    algorithm: string,
    secret: LoadrBytes,
    data: LoadrBytes,
    encoding?: LoadrDigestEncoding,
  ): string;
  randomBytes(size: number): number[];
  uuidv4(): string;
}

interface LoadrEncoding {
  b64encode(data: LoadrBytes, variant?: string): string;
  b64decode(data: string, variant?: string): string;
}

declare const http: LoadrHttp;
declare const Counter: typeof LoadrMetric<number>;
declare const Gauge: typeof LoadrMetric<number>;
declare const Rate: typeof LoadrMetric<number | boolean>;
declare const Trend: typeof LoadrMetric<number>;

/** Pauses the VU. */
declare function sleep(seconds: number): void;

/** Records a pass or fail for each entry; true if all passed. */
declare function check<T>(
  value: T,
  checks: Record<string, ((value: T) => unknown) | boolean>,
  tags?: LoadrTags,
): boolean;

declare function group<T>(name: string, fn: () => T): T;

declare const encoding: LoadrEncoding;
interface Crypto extends LoadrCrypto {}
declare var crypto: Crypto;

declare const __ENV: Record<string, string | undefined>;
/** VU id, from 1. */
declare const __VU: number;
/** Iteration of this VU, from 0. */
declare const __ITER: number;

/** Reads a file below the test's directory. */
declare function open(path: string): string;
declare function open(path: string, mode: "b"): Uint8Array;

declare const session: {
  /** Shared with YAML: `vars.foo` is `${foo}` there. */
  vars: Record<string, any>;
  readonly vu: number;
  readonly iteration: number;
  readonly scenario: string;
  /** The current row of a data source. */
  data(source: string): any;
  cookieGet(url: string, name: string): string | null | undefined;
  cookieSet(url: string, name: string, value: string): void;
  cookiesClear(): void;
  counterAdd(name: string, value: number, tags?: LoadrTags): void;
  gaugeSet(name: string, value: number, tags?: LoadrTags): void;
  rateAdd(name: string, value: number | boolean, tags?: LoadrTags): void;
  trendAdd(name: string, value: number, tags?: LoadrTags): void;
};

// ----- `loadr/http` on V8 -----

interface LoadrExpectedStatuses {
  readonly ranges: [number, number][];
}
interface LoadrHttpUrl {
  url: string;
  name: string;
}
type LoadrUrl = string | LoadrHttpUrl;

interface LoadrClientParams extends Omit<LoadrHttpParams, "timeout"> {
  /** Milliseconds, or text such as "30s". */
  timeout?: number | string;
  cookies?: Record<string, string | { value: string; replace?: boolean }>;
  jar?: LoadrCookieJar;
  /** Most redirects to follow. */
  redirects?: number;
  auth?: "basic" | "digest";
  responseType?: "text" | "binary" | "none";
  responseCallback?: LoadrExpectedStatuses | null;
  /** Throw if no response arrives. */
  throw?: boolean;
}

interface LoadrCookie {
  name: string;
  value: string;
  domain: string;
  path: string;
  http_only: boolean;
  secure: boolean;
  max_age: number;
  expires: number;
}

interface LoadrClientResponse extends Omit<LoadrResponse, "json" | "timings"> {
  /** The whole body, or the part at a path such as `items.0.name`. */
  json<T = any>(selector?: string): T;
  html(selector?: string): import("loadr/html").Selection;
  submitForm(options?: {
    formSelector?: string;
    fields?: Record<string, unknown>;
    submitSelector?: string;
    params?: LoadrClientParams;
  }): LoadrClientResponse;
  clickLink(options?: { selector?: string; params?: LoadrClientParams }): LoadrClientResponse;
  timings: LoadrTimings & {
    duration: number;
    blocked: number;
    looking_up: number;
    connecting: number;
    tls_handshaking: number;
    sending: number;
    waiting: number;
    receiving: number;
  };
  cookies: Record<string, LoadrCookie[]>;
  request: { method: string; url: string; headers: Record<string, string[]>; body: string };
  error_code: number;
}

type LoadrBatchItem =
  | LoadrUrl
  | [method: string, url: LoadrUrl, body?: unknown, params?: LoadrClientParams]
  | { method?: string; url: LoadrUrl; body?: unknown; params?: LoadrClientParams };

declare class LoadrCookieJar {
  constructor();
  set(
    url: string,
    name: string,
    value: string,
    options?: {
      domain?: string;
      path?: string;
      expires?: string;
      max_age?: number;
      secure?: boolean;
      http_only?: boolean;
    },
  ): boolean;
  cookiesForURL(url: string): Record<string, string[]>;
  clear(url: string): void;
  delete(url: string, name: string): void;
}

type LoadrSend = (url: LoadrUrl, params?: LoadrClientParams) => LoadrClientResponse;
type LoadrSendBody = (
  url: LoadrUrl,
  body?: unknown,
  params?: LoadrClientParams,
) => LoadrClientResponse;

interface LoadrClient {
  request(
    method: string,
    url: LoadrUrl,
    body?: unknown,
    params?: LoadrClientParams,
  ): LoadrClientResponse;
  asyncRequest(
    method: string,
    url: LoadrUrl,
    body?: unknown,
    params?: LoadrClientParams,
  ): Promise<LoadrClientResponse>;
  get: LoadrSend;
  head: LoadrSend;
  options: LoadrSend;
  post: LoadrSendBody;
  put: LoadrSendBody;
  patch: LoadrSendBody;
  del: LoadrSendBody;
  query: LoadrSendBody;
  batch(requests: LoadrBatchItem[]): LoadrClientResponse[];
  batch<K extends string>(requests: Record<K, LoadrBatchItem>): Record<K, LoadrClientResponse>;
  cookieJar(): LoadrCookieJar;
  CookieJar: typeof LoadrCookieJar;
  file(data: string | ArrayBuffer | ArrayBufferView, name?: string, type?: string): object;
  url(strings: TemplateStringsArray, ...values: unknown[]): LoadrHttpUrl;
  expectedStatuses(...statuses: (number | { min: number; max: number })[]): LoadrExpectedStatuses;
  setResponseCallback(callback: LoadrExpectedStatuses | null): void;
}

declare module "loadr" {
  const http: LoadrClient;
  const check: typeof globalThis.check;
  const sleep: typeof globalThis.sleep;
  const group: typeof globalThis.group;
  function fail(message?: string): never;
  /** Make `Math.random()` repeat the same numbers (V8). */
  function randomSeed(seed: number): void;
  const Counter: typeof LoadrMetric<number>;
  const Gauge: typeof LoadrMetric<number>;
  const Rate: typeof LoadrMetric<number | boolean>;
  const Trend: typeof LoadrMetric<number>;
  export { http, check, sleep, group, fail, randomSeed, Counter, Gauge, Rate, Trend };
}

declare module "loadr/http" {
  const http: LoadrClient;
  export default http;
}

declare module "loadr/metrics" {
  export { Counter, Gauge, Rate, Trend } from "loadr";
}

declare module "loadr/crypto" {
  const crypto: LoadrCrypto;
  export default crypto;
  export const sha256: LoadrCrypto["sha256"];
  export const sha384: LoadrCrypto["sha384"];
  export const sha512: LoadrCrypto["sha512"];
  export const sha1: LoadrCrypto["sha1"];
  export const md5: LoadrCrypto["md5"];
  export const hmac: LoadrCrypto["hmac"];
  export const randomBytes: LoadrCrypto["randomBytes"];
  interface Hasher {
    update(data: string | ArrayBuffer | ArrayBufferView): this;
    digest(encoding?: LoadrDigestEncoding | "base64url" | "base64rawurl"): string;
    digest(encoding: "binary"): ArrayBuffer;
  }
  export function createHash(algorithm: string): Hasher;
  export function createHMAC(algorithm: string, secret: LoadrBytes): Hasher;
}

declare module "loadr/encoding" {
  const encoding: LoadrEncoding;
  export default encoding;
  export const b64encode: LoadrEncoding["b64encode"];
  export const b64decode: LoadrEncoding["b64decode"];
}

declare module "loadr/data" {
  /** Items that `load` returned once, shared by all VUs. */
  export const SharedArray: new <T>(name: string, load: () => T[]) => T[];
}

declare module "loadr/execution" {
  export const vu: {
    readonly idInTest: number;
    readonly idInInstance: number;
    readonly iterationInScenario: number;
    readonly iterationInInstance: number;
    readonly tags: LoadrTags;
    readonly metrics: { readonly tags: LoadrTags };
  };
  export const scenario: {
    readonly name: string;
    readonly executor: string;
    readonly startTime: number;
    readonly iterationInTest: number;
    readonly iterationInInstance: number;
  };
  export const instance: { readonly currentTestRunDuration: number };
  export const test: { abort(reason?: string): never };
  const exec: {
    vu: typeof vu;
    scenario: typeof scenario;
    instance: typeof instance;
    test: { abort(reason?: string): never };
  };
  export default exec;
}

declare module "loadr/html" {
  type Query = string | Selection | Element;
  export function parseHTML(html: string | ArrayBuffer): Selection;
  export interface Selection {
    readonly length: number;
    size(): number;
    find(query: Query): Selection;
    filter(query: Query | ((index: number, element: Element) => boolean)): Selection;
    not(query: Query | ((index: number, element: Element) => boolean)): Selection;
    is(query: Query | ((index: number, element: Element) => boolean)): boolean;
    has(query: Query): Selection;
    closest(query: Query): Selection;
    children(query?: string): Selection;
    parent(query?: string): Selection;
    parents(query?: string): Selection;
    parentsUntil(query?: Query, filter?: string): Selection;
    next(query?: string): Selection;
    nextAll(query?: string): Selection;
    nextUntil(query?: Query, filter?: string): Selection;
    prev(query?: string): Selection;
    prevAll(query?: string): Selection;
    prevUntil(query?: Query, filter?: string): Selection;
    contents(): Selection;
    first(): Selection;
    last(): Selection;
    eq(index: number): Selection;
    slice(start: number, end?: number): Selection;
    end(): Selection;
    get(index: number): Element | undefined;
    toArray(): Element[];
    each(fn: (index: number, element: Element) => unknown): this;
    map<T>(fn: (index: number, element: Element) => T): T[];
    attr(name: string, fallback?: string): string | undefined;
    data(name?: string): any;
    text(): string;
    html(): string | null;
    val(): string | string[] | undefined;
    serialize(): string;
    serializeArray(): { name: string; value: string }[];
    serializeObject(): Record<string, string | string[]>;
  }
  export interface Element {
    selection(): Selection;
    nodeName(): string;
    nodeType(): number;
    nodeValue(): string | undefined;
    id(): string;
    className(): string;
    getAttribute(name: string): string | undefined;
    hasAttribute(name: string): boolean;
    attributes(): Record<string, { name: string; value: string }>;
    textContent(): string;
    innerHTML(): string;
    value(): string | string[] | undefined;
    children(): Element[];
    parentElement(): Element | undefined;
    nextElementSibling(): Element | undefined;
    previousElementSibling(): Element | undefined;
    querySelector(selector: string): Element | undefined;
    querySelectorAll(selector: string): Element[];
  }
}

declare module "loadr/secrets" {
  const secrets: {
    get(name: string): Promise<string>;
    source(name?: string): Promise<{ get(name: string): Promise<string> }>;
  };
  export default secrets;
}

declare module "loadr/timers" {
  const setTimeout: typeof globalThis.setTimeout;
  const clearTimeout: typeof globalThis.clearTimeout;
  const setInterval: typeof globalThis.setInterval;
  const clearInterval: typeof globalThis.clearInterval;
  export { setTimeout, clearTimeout, setInterval, clearInterval };
}
