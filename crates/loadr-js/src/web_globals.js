"use strict";
// Web and Node globals that npm packages expect, for the V8 engine.
(function () {
  const define = (name, value) =>
    Object.defineProperty(globalThis, name, { value, writable: true, configurable: true });

  // ----- timers ---------------------------------------------------------------
  // There is no event loop: timers fire while loadr waits for a promise that
  // the script returned, and whatever is left is dropped when the call ends.
  const timers = new Map();
  let lastId = 0;
  const schedule = (fn, delay, args, every) => {
    if (typeof fn !== "function") throw new TypeError("timer callback must be a function");
    const wait = Math.max(Number(delay) || 0, every ? 1 : 0);
    timers.set(++lastId, { due: Date.now() + wait, fn, args, every: every ? wait : undefined });
    return lastId;
  };
  define("setTimeout", (fn, delay, ...args) => schedule(fn, delay, args, false));
  define("setInterval", (fn, delay, ...args) => schedule(fn, delay, args, true));
  define("setImmediate", (fn, ...args) => schedule(fn, 0, args, false));
  for (const name of ["clearTimeout", "clearInterval", "clearImmediate"]) {
    define(name, (id) => void timers.delete(id));
  }
  define("queueMicrotask", (fn) => void Promise.resolve().then(fn));

  // Set by `stdlib.js` once the script opens a connection.
  let connections;
  globalThis.__loadr_set_connections = (value) => void (connections = value);
  let timersFirst = false;

  // Handle the next timer or connection event, else wait briefly; false when
  // there is nothing to wait for. Returning after each wait lets V8 notice the
  // script timeout, which it does on entering a function but not in a loop of
  // native calls.
  globalThis.__loadr_run_next = () => {
    let id;
    for (const [key, timer] of timers) {
      if (id === undefined || timer.due < timers.get(id).due) id = key;
    }
    const timer = timers.get(id);
    const wait = timer ? timer.due - Date.now() : Infinity;
    if (connections?.open()) {
      // Take turns, so that a flood of one does not starve the other.
      timersFirst = !timersFirst;
      if (wait > 0 || !timersFirst) {
        const handled = connections.next(Math.min(Math.max(wait, 0), 1000));
        if (handled || wait > 0) return true;
      }
    } else if (!timer) {
      return false;
    } else if (wait > 0) {
      __loadr_pause(wait);
      return true;
    }
    if (timer.every) timer.due = Date.now() + timer.every;
    else timers.delete(id);
    timer.fn(...timer.args);
    return true;
  };
  globalThis.__loadr_drop_timers = () => {
    timers.clear();
    connections?.reset();
  };

  // ----- text encoding ----------------------------------------------------------
  define(
    "TextEncoder",
    class TextEncoder {
      get encoding() {
        return "utf-8";
      }
      encode(text = "") {
        return __loadr_utf8_encode(String(text));
      }
    }
  );
  define(
    "TextDecoder",
    class TextDecoder {
      #fatal;
      #keepBom;
      // The start of a character whose end comes with the next call.
      #rest = [];
      #begun = false;
      constructor(label = "utf-8", { fatal = false, ignoreBOM = false } = {}) {
        if (!/^\s*utf-?8\s*$/i.test(label)) {
          throw new RangeError(`TextDecoder: only utf-8 is supported, not "${label}"`);
        }
        this.#fatal = fatal;
        this.#keepBom = ignoreBOM;
      }
      get encoding() {
        return "utf-8";
      }
      decode(bytes = new Uint8Array(), { stream = false } = {}) {
        if (stream || this.#rest.length) {
          const more = ArrayBuffer.isView(bytes)
            ? new Uint8Array(bytes.buffer, bytes.byteOffset, bytes.byteLength)
            : new Uint8Array(bytes);
          const rest = this.#rest;
          bytes = new Uint8Array(rest.length + more.length);
          bytes.set(rest);
          bytes.set(more, rest.length);
          let end = bytes.length;
          if (stream) {
            // Where the last character starts, if it is not complete.
            let start = end - 1;
            while (start > end - 4 && (bytes[start] & 0xc0) === 0x80) start--;
            const lead = bytes[start];
            const length = lead >= 0xf0 ? 4 : lead >= 0xe0 ? 3 : lead >= 0xc0 ? 2 : 1;
            if (start >= 0 && start + length > end) end = start;
          }
          this.#rest = bytes.slice(end);
          bytes = bytes.subarray(0, end);
        }
        const text = __loadr_utf8_decode(bytes, this.#fatal);
        const first = !this.#begun;
        this.#begun = stream && (this.#begun || text !== "");
        return first && !this.#keepBom && text.charCodeAt(0) === 0xfeff ? text.slice(1) : text;
      }
    }
  );

  // ----- Buffer -----------------------------------------------------------------
  // Evaluated on first use: most scripts never need it.
  let buffer;
  // The package has no "base64url", but reads it as "base64".
  const withBase64url = (module) => {
    const { Buffer } = module;
    const url = (encoding) => String(encoding).toLowerCase() === "base64url";
    const plain = (encoding) => (url(encoding) ? "base64" : encoding);
    const { from, byteLength, isEncoding } = Buffer;
    const { toString, write } = Buffer.prototype;
    Buffer.from = (data, encoding, length) => from(data, plain(encoding), length);
    Buffer.byteLength = (data, encoding) => byteLength(data, plain(encoding));
    Buffer.isEncoding = (encoding) => url(encoding) || isEncoding(encoding);
    Buffer.prototype.write = function (text, ...rest) {
      return write.call(this, text, ...rest.map(plain));
    };
    Buffer.prototype.toString = function (encoding, start, end) {
      const text = toString.call(this, plain(encoding), start, end);
      if (!url(encoding)) return text;
      return text.replace(/=+$/, "").replaceAll("+", "-").replaceAll("/", "_");
    };
    return module;
  };
  globalThis.__loadr_node_buffer = () =>
    (buffer ??= withBase64url((0, eval)(`(() => {${__loadr_buffer_source()}\nreturn B})()`)));
  Object.defineProperty(globalThis, "Buffer", {
    configurable: true,
    get() {
      define("Buffer", __loadr_node_buffer().Buffer);
      return globalThis.Buffer;
    },
    set: (value) => define("Buffer", value),
  });

  // ----- URL --------------------------------------------------------------------
  let reparse;
  class URLSearchParams {
    static {
      reparse = (params, search) => {
        params.#pairs = __loadr_query_parse(search.replace(/^\?/, ""));
      };
    }
    #pairs = [];
    #changed;
    constructor(init = "", changed) {
      this.#changed = changed;
      if (typeof init === "object" && init !== null) {
        const pairs = init[Symbol.iterator] ? [...init] : Object.entries(init);
        this.#pairs = pairs.map(([k, v]) => [String(k), String(v)]);
      } else {
        this.#pairs = __loadr_query_parse(String(init).replace(/^\?/, ""));
      }
    }
    #update(pairs) {
      this.#pairs = pairs;
      this.#changed?.(this.toString());
    }
    get size() {
      return this.#pairs.length;
    }
    append(key, value) {
      this.#update([...this.#pairs, [String(key), String(value)]]);
    }
    delete(key) {
      this.#update(this.#pairs.filter(([k]) => k !== String(key)));
    }
    get(key) {
      return this.#pairs.find(([k]) => k === String(key))?.[1] ?? null;
    }
    getAll(key) {
      return this.#pairs.filter(([k]) => k === String(key)).map(([, v]) => v);
    }
    has(key) {
      return this.#pairs.some(([k]) => k === String(key));
    }
    set(key, value) {
      const at = this.#pairs.findIndex(([k]) => k === String(key));
      if (at < 0) return this.append(key, value);
      this.#update(
        this.#pairs
          .filter(([k], i) => i === at || k !== String(key))
          .map((pair) => (pair[0] === String(key) ? [pair[0], String(value)] : pair))
      );
    }
    sort() {
      this.#update([...this.#pairs].sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0)));
    }
    forEach(fn, self) {
      for (const [k, v] of this) fn.call(self, v, k, this);
    }
    *entries() {
      for (const [k, v] of this.#pairs) yield [k, v];
    }
    *keys() {
      for (const [k] of this.#pairs) yield k;
    }
    *values() {
      for (const [, v] of this.#pairs) yield v;
    }
    [Symbol.iterator]() {
      return this.entries();
    }
    toString() {
      return __loadr_query_format(this.#pairs);
    }
  }
  define("URLSearchParams", URLSearchParams);

  class URL {
    #parts;
    #params;
    constructor(url, base) {
      this.#parts = __loadr_url_parse(String(url), base === undefined ? undefined : String(base));
    }
    static canParse(url, base) {
      try {
        return !!new URL(url, base);
      } catch {
        return false;
      }
    }
    get searchParams() {
      return (this.#params ??= new URLSearchParams(this.search, (query) => {
        this.#parts = __loadr_url_set(this.href, "search", query);
      }));
    }
    get origin() {
      return this.#parts.origin;
    }
    toString() {
      return this.href;
    }
    toJSON() {
      return this.href;
    }
    static {
      for (const part of [
        "href", "protocol", "username", "password", "host", "hostname", "port", "pathname",
        "search", "hash",
      ]) {
        Object.defineProperty(URL.prototype, part, {
          configurable: true,
          enumerable: true,
          get() {
            return this.#parts[part];
          },
          set(value) {
            this.#parts = __loadr_url_set(this.href, part, String(value));
            if (this.#params) reparse(this.#params, this.search);
          },
        });
      }
    }
  }
  define("URL", URL);

  // ----- events -------------------------------------------------------------------
  define(
    "Event",
    class Event {
      constructor(type, { cancelable = false } = {}) {
        this.type = String(type);
        this.cancelable = cancelable;
        this.defaultPrevented = false;
        this.target = null;
      }
      preventDefault() {
        if (this.cancelable) this.defaultPrevented = true;
      }
      stopImmediatePropagation() {
        this.stopped = true;
      }
    }
  );
  define(
    "EventTarget",
    class EventTarget {
      #listeners = [];
      addEventListener(type, listener, options) {
        if (!listener || this.#listeners.some((l) => l.type === type && l.listener === listener)) {
          return;
        }
        this.#listeners.push({ type, listener, once: !!options?.once });
      }
      removeEventListener(type, listener) {
        this.#listeners = this.#listeners.filter(
          (l) => l.type !== type || l.listener !== listener
        );
      }
      dispatchEvent(event) {
        event.target = this;
        for (const { type, listener, once } of [...this.#listeners]) {
          if (type !== event.type) continue;
          if (once) this.removeEventListener(type, listener);
          if (typeof listener === "function") listener.call(this, event);
          else listener.handleEvent(event);
          if (event.stopped) break;
        }
        return !event.defaultPrevented;
      }
    }
  );
  class AbortSignal extends EventTarget {
    aborted = false;
    reason = undefined;
    onabort = null;
    static abort(reason) {
      const controller = new AbortController();
      controller.abort(reason);
      return controller.signal;
    }
    static timeout(ms) {
      const controller = new AbortController();
      const late = Object.assign(new Error("the time is up"), { name: "TimeoutError" });
      setTimeout(() => controller.abort(late), ms);
      return controller.signal;
    }
    throwIfAborted() {
      if (this.aborted) throw this.reason;
    }
  }
  class AbortController {
    signal = new AbortSignal();
    abort(reason = Object.assign(new Error("aborted"), { name: "AbortError" })) {
      const { signal } = this;
      if (signal.aborted) return;
      Object.assign(signal, { aborted: true, reason });
      const event = new Event("abort");
      signal.onabort?.(event);
      signal.dispatchEvent(event);
    }
  }
  define("AbortSignal", AbortSignal);
  define("AbortController", AbortController);
})();
