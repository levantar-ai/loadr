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

declare module "loadr" {
  const http: LoadrHttp;
  const check: typeof globalThis.check;
  const sleep: typeof globalThis.sleep;
  const group: typeof globalThis.group;
  function fail(message?: string): never;
  const Counter: typeof LoadrMetric<number>;
  const Gauge: typeof LoadrMetric<number>;
  const Rate: typeof LoadrMetric<number | boolean>;
  const Trend: typeof LoadrMetric<number>;
  export { http, check, sleep, group, fail, Counter, Gauge, Rate, Trend };
}

declare module "loadr/http" {
  const http: LoadrHttp;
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
}

declare module "loadr/encoding" {
  const encoding: LoadrEncoding;
  export default encoding;
  export const b64encode: LoadrEncoding["b64encode"];
  export const b64decode: LoadrEncoding["b64decode"];
}
