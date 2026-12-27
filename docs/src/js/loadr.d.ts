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
  /** `ntlm` takes `DOMAIN%5Cuser:password@` in the URL. */
  auth?: "basic" | "digest" | "ntlm";
  /** Compress the body: `gzip`, `deflate`, `br`, or several in order. */
  compression?: string;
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
  remote_ip: string;
  remote_port: number;
  /** Such as `tls1.3`; empty without TLS. */
  tls_version: string;
  tls_cipher_suite: string;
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
  readonly TLS_1_0: string;
  readonly TLS_1_1: string;
  readonly TLS_1_2: string;
  readonly TLS_1_3: string;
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
    /** From 0 to 1. */
    readonly progress: number;
    readonly iterationInTest: number;
    readonly iterationInInstance: number;
  };
  export const instance: {
    readonly currentTestRunDuration: number;
    readonly iterationsCompleted: number;
    readonly iterationsInterrupted: number;
    readonly vusActive: number;
    readonly vusInitialized: number;
  };
  export const test: { abort(reason?: string): never; readonly options: Record<string, any> };
  const exec: {
    vu: typeof vu;
    scenario: typeof scenario;
    instance: typeof instance;
    test: { abort(reason?: string): never; readonly options: Record<string, any> };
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

declare module "loadr/ws" {
  interface Params {
    headers?: Record<string, string>;
    tags?: LoadrTags;
    /** To connect: milliseconds, or text such as "10s". */
    timeout?: number | string;
  }
  type Data = string | ArrayBuffer | ArrayBufferView;
  export const WebSocket: {
    new (url: string, protocols?: string | string[] | null, params?: Params): WebSocket;
    readonly CONNECTING: 0;
    readonly OPEN: 1;
    readonly CLOSING: 2;
    readonly CLOSED: 3;
  };
  export interface WebSocket extends EventTarget {
    readonly url: string;
    readonly readyState: number;
    readonly protocol: string;
    readonly bufferedAmount: number;
    /** Binary messages are always ArrayBuffers. */
    binaryType: "arraybuffer";
    onopen: ((event: Event) => unknown) | null;
    /** Text, or an ArrayBuffer. */
    onmessage: ((event: Event & { data: any }) => unknown) | null;
    onerror: ((event: Event & { message: string }) => unknown) | null;
    onclose:
      | ((event: Event & { code: number; reason: string; wasClean: boolean }) => unknown)
      | null;
    onping: ((event: Event & { data: ArrayBuffer }) => unknown) | null;
    onpong: ((event: Event & { data: ArrayBuffer }) => unknown) | null;
    addEventListener(type: string, listener: (event: any) => unknown): void;
    send(data: Data): void;
    ping(data?: Data): void;
    close(code?: number, reason?: string): void;
  }
  export interface Socket {
    on(event: "open", listener: () => unknown): void;
    on(event: "message" | "ping" | "pong", listener: (text: string) => unknown): void;
    on(event: "binaryMessage", listener: (data: ArrayBuffer) => unknown): void;
    on(event: "error", listener: (error: { message: string }) => unknown): void;
    on(event: "close", listener: (code: number) => unknown): void;
    send(text: string): void;
    sendBinary(data: ArrayBuffer | ArrayBufferView): void;
    ping(): void;
    close(code?: number): void;
    setTimeout(fn: () => unknown, ms: number): void;
    setInterval(fn: () => unknown, ms: number): void;
  }
  interface Upgrade {
    url: string;
    status: number;
    headers: Record<string, string>;
    error: string;
  }
  /** Runs one connection; returns when it is closed. */
  export function connect(url: string, run: (socket: Socket) => unknown): Upgrade;
  export function connect(
    url: string,
    params: Params | null | undefined,
    run: (socket: Socket) => unknown,
  ): Upgrade;
}

declare module "loadr/grpc" {
  type Metadata = Record<string, string | ArrayBuffer | (string | ArrayBuffer)[]>;
  interface CallParams {
    metadata?: Metadata;
    tags?: LoadrTags;
    timeout?: number | string;
  }
  interface Result<T> {
    /** 0 is OK, see the `Status...` constants. */
    status: number;
    message: T;
    headers: Record<string, string[]>;
    trailers: Record<string, string[]>;
    error: { code: number; message: string } | null;
  }
  interface ConnectParams {
    plaintext?: boolean;
    /** Ask the server for its services instead of loading files. */
    reflect?: boolean;
    reflectMetadata?: Metadata;
    timeout?: number | string;
    authority?: string;
    maxReceiveSize?: number;
    maxSendSize?: number;
    /** In PEM format. */
    tls?: { cacerts?: string | string[]; cert?: string; key?: string; insecureSkipVerify?: boolean };
  }
  export class Client {
    /** Directories to search, then `.proto` files. */
    load(includes: string[] | null, ...files: string[]): void;
    loadProtoset(file: string): void;
    connect(address: string, params?: ConnectParams): true;
    invoke<T = any>(method: string, message?: object, params?: CallParams): Result<T>;
    asyncInvoke<T = any>(method: string, message?: object, params?: CallParams): Promise<Result<T>>;
    close(): void;
  }
  export class Stream {
    constructor(client: Client, method: string, params?: CallParams);
    on(event: "data", listener: (message: any) => unknown): this;
    on(event: "error", listener: (error: { code: number; message: string }) => unknown): this;
    on(event: "end", listener: (nothing?: any) => unknown): this;
    write(message: object): void;
    end(): void;
    close(): void;
  }
  export const StatusOK: 0;
  export const StatusCanceled: 1;
  export const StatusUnknown: 2;
  export const StatusInvalidArgument: 3;
  export const StatusDeadlineExceeded: 4;
  export const StatusNotFound: 5;
  export const StatusAlreadyExists: 6;
  export const StatusPermissionDenied: 7;
  export const StatusResourceExhausted: 8;
  export const StatusFailedPrecondition: 9;
  export const StatusAborted: 10;
  export const StatusOutOfRange: 11;
  export const StatusUnimplemented: 12;
  export const StatusInternal: 13;
  export const StatusUnavailable: 14;
  export const StatusDataLoss: 15;
  export const StatusUnauthenticated: 16;
  const grpc: {
    Client: typeof Client;
    Stream: typeof Stream;
    StatusOK: 0;
    StatusCanceled: 1;
    StatusUnknown: 2;
    StatusInvalidArgument: 3;
    StatusDeadlineExceeded: 4;
    StatusNotFound: 5;
    StatusAlreadyExists: 6;
    StatusPermissionDenied: 7;
    StatusResourceExhausted: 8;
    StatusFailedPrecondition: 9;
    StatusAborted: 10;
    StatusOutOfRange: 11;
    StatusUnimplemented: 12;
    StatusInternal: 13;
    StatusUnavailable: 14;
    StatusDataLoss: 15;
    StatusUnauthenticated: 16;
  };
  export default grpc;
}

declare module "loadr/browser" {
  interface Timeout {
    /** Milliseconds; the default is 30 seconds. */
    timeout?: number;
  }
  interface Navigation extends Timeout {
    waitUntil?: "load" | "domcontentloaded" | "networkidle" | "commit";
  }
  interface Action extends Timeout {
    /** Do not wait until the element can be used. */
    force?: boolean;
  }
  interface Click extends Action {
    button?: "left" | "right" | "middle";
    clickCount?: number;
    delay?: number;
    modifiers?: string[];
    position?: { x: number; y: number };
  }
  type Text = string | RegExp;
  interface Exact {
    exact?: boolean;
  }
  interface Role extends Exact {
    name?: Text;
    checked?: boolean;
    disabled?: boolean;
    expanded?: boolean;
    level?: number;
    pressed?: boolean;
    selected?: boolean;
    includeHidden?: boolean;
  }
  interface Filter {
    hasText?: Text;
    hasNotText?: Text;
    has?: Locator;
    hasNot?: Locator;
    visible?: boolean;
  }
  interface Finds {
    locator(selector: string, options?: Filter): Locator;
    frameLocator(selector: string): FrameLocator;
    getByRole(role: string, options?: Role): Locator;
    getByText(text: Text, options?: Exact): Locator;
    getByLabel(text: Text, options?: Exact): Locator;
    getByPlaceholder(text: Text, options?: Exact): Locator;
    getByAltText(text: Text, options?: Exact): Locator;
    getByTitle(text: Text, options?: Exact): Locator;
    getByTestId(id: Text): Locator;
  }
  interface UploadedFile {
    name: string;
    mimeType: string;
    buffer: string | ArrayBuffer | ArrayBufferView;
  }
  interface Screenshot extends Timeout {
    /** Where to save it: a `.png` or `.jpg` below the working directory. */
    path?: string;
    type?: "png" | "jpeg";
    quality?: number;
    fullPage?: boolean;
  }
  export interface FrameLocator extends Finds {}
  export interface Locator extends Finds {
    filter(options: Filter): Locator;
    first(): Locator;
    last(): Locator;
    nth(index: number): Locator;
    all(): Promise<Locator[]>;
    count(): Promise<number>;
    click(options?: Click): Promise<void>;
    dblclick(options?: Click): Promise<void>;
    tap(options?: Click): Promise<void>;
    hover(options?: Click): Promise<void>;
    fill(text: string, options?: Action): Promise<void>;
    clear(options?: Action): Promise<void>;
    press(keys: string, options?: Timeout & { delay?: number }): Promise<void>;
    pressSequentially(text: string, options?: Timeout & { delay?: number }): Promise<void>;
    check(options?: Click): Promise<void>;
    uncheck(options?: Click): Promise<void>;
    setChecked(checked: boolean, options?: Click): Promise<void>;
    selectOption(
      values: string | { value?: string; label?: string; index?: number } | (string | object)[],
      options?: Action,
    ): Promise<string[]>;
    setInputFiles(files: UploadedFile | UploadedFile[], options?: Timeout): Promise<void>;
    focus(options?: Timeout): Promise<void>;
    blur(options?: Timeout): Promise<void>;
    scrollIntoViewIfNeeded(options?: Timeout): Promise<void>;
    dispatchEvent(type: string, init?: object, options?: Timeout): Promise<void>;
    waitFor(
      options?: Timeout & { state?: "attached" | "detached" | "visible" | "hidden" },
    ): Promise<void>;
    textContent(options?: Timeout): Promise<string | null>;
    innerText(options?: Timeout): Promise<string>;
    innerHTML(options?: Timeout): Promise<string>;
    inputValue(options?: Timeout): Promise<string>;
    getAttribute(name: string, options?: Timeout): Promise<string | null>;
    allTextContents(): Promise<string[]>;
    allInnerTexts(): Promise<string[]>;
    isVisible(): Promise<boolean>;
    isHidden(): Promise<boolean>;
    isEnabled(options?: Timeout): Promise<boolean>;
    isDisabled(options?: Timeout): Promise<boolean>;
    isEditable(options?: Timeout): Promise<boolean>;
    isChecked(options?: Timeout): Promise<boolean>;
    boundingBox(
      options?: Timeout,
    ): Promise<{ x: number; y: number; width: number; height: number } | null>;
    evaluate<T = any>(
      fn: ((element: any, argument: any) => T | Promise<T>) | string,
      argument?: unknown,
      options?: Timeout,
    ): Promise<T>;
    screenshot(options?: Screenshot): Promise<ArrayBuffer>;
  }
  // `page.click(selector)` is short for `page.locator(selector).click()`.
  type Shortcut =
    | "click" | "dblclick" | "tap" | "hover" | "fill" | "press" | "check" | "uncheck"
    | "setChecked" | "selectOption" | "setInputFiles" | "focus" | "dispatchEvent" | "textContent"
    | "innerText" | "innerHTML" | "inputValue" | "getAttribute" | "isVisible" | "isHidden"
    | "isEnabled" | "isDisabled" | "isEditable" | "isChecked";
  type Shortcuts = {
    [K in Shortcut]: (selector: string, ...rest: Parameters<Locator[K]>) => ReturnType<Locator[K]>;
  };
  export interface JSHandle {
    evaluate<T = any>(fn: ((value: any, ...args: any[]) => T) | string, ...args: any[]): Promise<T>;
    jsonValue<T = any>(): Promise<T>;
    dispose(): Promise<void>;
    asElement(): ElementHandle | null;
  }
  /** Prefer a `Locator`, which looks its element up again each time. */
  export interface ElementHandle extends JSHandle, Pick<Locator, Shortcut | "boundingBox" | "screenshot"> {
    $(selector: string): Promise<ElementHandle | null>;
    $$(selector: string): Promise<ElementHandle[]>;
  }
  export interface Request {
    url(): string;
    method(): string;
    headers(): Record<string, string>;
    postData(): string | null;
    resourceType(): string;
    isNavigationRequest(): boolean;
    response(): Promise<Response | null>;
  }
  export interface Response {
    url(): string;
    status(): number;
    statusText(): string;
    ok(): boolean;
    headers(): Record<string, string>;
    request(): Request;
    body(): Promise<ArrayBuffer>;
    text(): Promise<string>;
    json<T = any>(): Promise<T>;
  }
  export interface Route {
    request(): Request;
    abort(reason?: string): Promise<void>;
    continue(changes?: {
      url?: string;
      method?: string;
      headers?: Record<string, string>;
      postData?: string | ArrayBuffer;
    }): Promise<void>;
    fulfill(answer?: {
      status?: number;
      headers?: Record<string, string>;
      contentType?: string;
      body?: string | ArrayBuffer;
    }): Promise<void>;
  }
  export interface Dialog {
    type(): string;
    message(): string;
    accept(text?: string): Promise<void>;
    dismiss(): Promise<void>;
  }
  interface Events {
    close: Page;
    console: { type(): string; text(): string };
    dialog: Dialog;
    pageerror: Error;
    popup: Page;
    request: Request;
    requestfailed: Request;
    requestfinished: Request;
    response: Response;
  }
  export interface Frame extends Finds, Shortcuts {
    $(selector: string): Promise<ElementHandle | null>;
    $$(selector: string): Promise<ElementHandle[]>;
    waitForSelector(
      selector: string,
      options?: Parameters<Locator["waitFor"]>[0],
    ): Promise<ElementHandle | null>;
    evaluateHandle(fn: ((...args: any[]) => unknown) | string, ...args: unknown[]): Promise<JSHandle>;
    url(): string;
    name(): string;
    title(): Promise<string>;
    content(): Promise<string>;
    setContent(html: string, options?: Navigation): Promise<void>;
    goto(url: string, options?: Navigation & { referer?: string }): Promise<Response | null>;
    evaluate<A extends unknown[], T>(
      fn: ((...args: A) => T | Promise<T>) | string,
      ...args: A
    ): Promise<T>;
    waitForFunction(
      fn: ((...args: any[]) => unknown) | string,
      options?: Timeout & { polling?: number | "raf" },
      ...args: unknown[]
    ): Promise<unknown>;
    waitForLoadState(state?: Navigation["waitUntil"], options?: Timeout): Promise<void>;
    waitForNavigation(options?: Navigation & { url?: Text }): Promise<Response | null>;
    waitForURL(url: Text, options?: Navigation): Promise<void>;
    waitForTimeout(ms: number): Promise<void>;
  }
  export interface Page extends Omit<Frame, "name"> {
    readonly keyboard: {
      press(keys: string, options?: { delay?: number }): Promise<void>;
      type(text: string, options?: { delay?: number }): Promise<void>;
      insertText(text: string): Promise<void>;
      down(key: string): Promise<void>;
      up(key: string): Promise<void>;
    };
    readonly mouse: {
      move(x: number, y: number, options?: { steps?: number }): Promise<void>;
      click(x: number, y: number, options?: Click): Promise<void>;
      dblclick(x: number, y: number, options?: Click): Promise<void>;
      down(options?: Click): Promise<void>;
      up(options?: Click): Promise<void>;
      wheel(deltaX: number, deltaY: number): Promise<void>;
    };
    readonly touchscreen: { tap(x: number, y: number): Promise<void> };
    context(): BrowserContext;
    mainFrame(): Frame;
    frames(): Frame[];
    bringToFront(): Promise<void>;
    /** Also records the web vitals of the last document. */
    close(): Promise<void>;
    isClosed(): boolean;
    reload(options?: Navigation): Promise<Response | null>;
    goBack(options?: Navigation): Promise<Response | null>;
    goForward(options?: Navigation): Promise<Response | null>;
    on<E extends keyof Events>(event: E, listener: (value: Events[E]) => unknown): void;
    off<E extends keyof Events>(event: E, listener: (value: Events[E]) => unknown): void;
    waitForEvent<E extends keyof Events>(
      event: E,
      options?: ((value: Events[E]) => boolean) | (Timeout & { predicate?: (value: Events[E]) => boolean }),
    ): Promise<Events[E]>;
    waitForRequest(
      wanted: Text | ((request: Request) => boolean),
      options?: Timeout,
    ): Promise<Request>;
    waitForResponse(
      wanted: Text | ((response: Response) => boolean),
      options?: Timeout,
    ): Promise<Response>;
    route(url: Text, handler: (route: Route, request: Request) => unknown): Promise<void>;
    unroute(url: Text, handler?: (route: Route, request: Request) => unknown): Promise<void>;
    unrouteAll(): Promise<void>;
    addInitScript(script: string | (() => unknown)): Promise<void>;
    setExtraHTTPHeaders(headers: Record<string, string>): Promise<void>;
    viewportSize(): { width: number; height: number } | null;
    setViewportSize(size: { width: number; height: number }): Promise<void>;
    emulateMedia(options?: {
      media?: "screen" | "print";
      colorScheme?: "light" | "dark" | "no-preference";
      reducedMotion?: "reduce" | "no-preference";
    }): Promise<void>;
    throttleCPU(options: { rate: number }): Promise<void>;
    throttleNetwork(profile: NetworkProfile): Promise<void>;
    setDefaultTimeout(ms: number): void;
    setDefaultNavigationTimeout(ms: number): void;
    screenshot(options?: Screenshot): Promise<ArrayBuffer>;
  }
  interface NetworkProfile {
    /** Milliseconds. */
    latency: number;
    /** Bytes per second; -1 is no limit. */
    download: number;
    upload: number;
  }
  interface ContextOptions {
    viewport?: { width: number; height: number } | null;
    userAgent?: string;
    locale?: string;
    timezoneId?: string;
    colorScheme?: "light" | "dark" | "no-preference";
    reducedMotion?: "reduce" | "no-preference";
    geolocation?: { latitude: number; longitude: number; accuracy?: number };
    permissions?: string[];
    extraHTTPHeaders?: Record<string, string>;
    httpCredentials?: { username: string; password: string; origin?: string };
    ignoreHTTPSErrors?: boolean;
    bypassCSP?: boolean;
    javaScriptEnabled?: boolean;
    offline?: boolean;
    isMobile?: boolean;
    hasTouch?: boolean;
    deviceScaleFactor?: number;
  }
  interface BrowserCookie {
    name: string;
    value: string;
    url?: string;
    domain?: string;
    path?: string;
    expires?: number;
    httpOnly?: boolean;
    secure?: boolean;
    sameSite?: "Strict" | "Lax" | "None";
  }
  export interface BrowserContext {
    newPage(): Promise<Page>;
    pages(): Page[];
    close(): Promise<void>;
    cookies(...urls: string[]): Promise<BrowserCookie[]>;
    addCookies(cookies: BrowserCookie[]): Promise<void>;
    clearCookies(filter?: { name?: Text; domain?: Text; path?: Text }): Promise<void>;
    route(url: Text, handler: (route: Route, request: Request) => unknown): Promise<void>;
    unroute(url: Text, handler?: (route: Route, request: Request) => unknown): Promise<void>;
    addInitScript(script: string | (() => unknown)): Promise<void>;
    grantPermissions(permissions: string[], options?: { origin?: string }): Promise<void>;
    clearPermissions(): Promise<void>;
    setGeolocation(place: { latitude: number; longitude: number; accuracy?: number }): Promise<void>;
    setOffline(offline: boolean): Promise<void>;
    setDefaultTimeout(ms: number): void;
    setDefaultNavigationTimeout(ms: number): void;
  }
  export const browser: {
    newPage(options?: ContextOptions): Promise<Page>;
    newContext(options?: ContextOptions): Promise<BrowserContext>;
    context(): BrowserContext | null;
    closeContext(): Promise<void>;
    isConnected(): boolean;
    version(): string;
    userAgent(): string;
  };
  export const networkProfiles: Record<"No Throttling" | "Slow 3G" | "Fast 3G", NetworkProfile>;
}
